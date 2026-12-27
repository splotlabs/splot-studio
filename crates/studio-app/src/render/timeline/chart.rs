// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The bars, the scale and the numbers of a chart, for the frame sizes and
//! the buffer.

use std::ops::Range;

use slint::SharedString;
use studio_domain::timeline::TimelineEntry;

use super::{quantizer, seconds, size};
use crate::analysis::ChartView;
use crate::present::{count, number};
use studio_ui::{BarTone, ChartBar, ChartData, ChartTick};

/// The logical pixels of one bar and its gap when the chart is full.
const BAR_PIXELS: f64 = 4.0;
/// The least distance between two numbers below the chart.
const TICK_PIXELS: f64 = 90.0;

/// Items in the order of the stream that a chart shows as bars.
pub(in crate::render) trait Plot {
    fn total(&self) -> usize;
    /// The height of the bar of `item`, in the unit of the scale.
    fn size(&self, item: usize) -> f64;
    /// The base of the units and their names.
    fn units(&self) -> (f64, &'static [&'static str]);
    /// A limit of the size, for a line across the chart.
    fn capacity(&self) -> Option<f64> {
        None
    }
    /// The colour and the words of the bar of `items`, and the item that a
    /// click selects.
    fn bar(&self, items: Range<usize>, largest: usize) -> ChartBar;
}

impl Plot for [TimelineEntry] {
    fn total(&self) -> usize {
        self.len()
    }

    #[allow(clippy::cast_precision_loss)]
    fn size(&self, item: usize) -> f64 {
        self[item].bytes as f64
    }

    fn units(&self) -> (f64, &'static [&'static str]) {
        (1024.0, &["B", "KiB", "MiB", "GiB"])
    }

    fn bar(&self, items: Range<usize>, largest: usize) -> ChartBar {
        ChartBar {
            tone: if self[largest].random_access {
                BarTone::Key
            } else {
                BarTone::Normal
            },
            item: i32::try_from(largest).unwrap_or(-1),
            title: title("Frame", &items, "largest", largest).into(),
            detail: facts(&self[largest]).into(),
            ..ChartBar::default()
        }
    }
}

/// `Frame 12`, or `Frames 12–15, largest: 13` for a bar of several.
pub(in crate::render) fn title(
    name: &str,
    items: &Range<usize>,
    why: &str,
    shown: usize,
) -> String {
    let place = |item: usize| count(number(item as u64));
    if items.len() == 1 {
        format!("{name} {}", place(shown))
    } else {
        format!(
            "{name}s {}–{}, {why}: {}",
            place(items.start),
            place(items.end - 1),
            place(shown)
        )
    }
}

/// The items that each bar stands for, and where the bars are.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bars {
    /// Items of one bar. A power of two, so that a zoom divides whole bars.
    group: u64,
    /// The first bar, counted from the start of the stream.
    first: u64,
    /// The part of the first bar that is left of the view.
    shift: f64,
    /// The width of a bar as a part of the view.
    share: f64,
    /// The bars in view, with a cut bar at each end.
    slots: usize,
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn bars(view: ChartView, total: u64, room: u32) -> Bars {
    let (first, span) = (view.first(total), view.span(total));
    let group = ((span / f64::from(room.max(1))).ceil().max(1.0) as u64)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX);
    let place = first / group as f64;
    Bars {
        group,
        first: place as u64,
        shift: place.fract(),
        share: group as f64 / span,
        slots: (span / group as f64).ceil() as usize + 1,
    }
}

/// The chart of `plot`. `page_id` names the items. It makes the bars again
/// only when `old` has others.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub(in crate::render) fn draw(
    old: ChartData,
    page_id: &str,
    plot: &(impl Plot + ?Sized),
    view: ChartView,
    room: u32,
    selected: Option<u64>,
) -> ChartData {
    let total = plot.total() as u64;
    let bars = bars(view, total, room);
    let all = total.max(1) as f64;
    let mut chart = ChartData {
        view_start: (view.first(total) / all) as f32,
        view_size: (view.span(total) / all).min(1.0) as f32,
        can_zoom_in: view.can_zoom_in(total),
        bar_shift: bars.shift as f32,
        bar_share: bars.share as f32,
        ..old
    };
    let ticks = ticks(view, total, room);
    if let Some(ticks) = crate::render::refill(&chart.ticks, ticks) {
        chart.ticks = ticks;
    }
    let id = format!(
        "{page_id}-{}-{}-{}-{selected:?}",
        bars.group, bars.first, bars.slots
    );
    if chart.id == id {
        return chart;
    }
    chart.id = id.into();
    let selected = selected.and_then(|item| usize::try_from(item).ok());
    let shown: Vec<_> = (0..bars.slots as u64)
        .map(|slot| {
            let from = (bars.first + slot).saturating_mul(bars.group).min(total);
            let to = from.saturating_add(bars.group).min(total);
            let items = from as usize..to as usize;
            largest(plot, items.clone()).map(|largest| (items, largest))
        })
        .collect();
    let highest = shown.iter().flatten().map(|(_, item)| plot.size(*item));
    let highest = highest.fold(0.0, f64::max);
    // A capacity far above the bars would press them flat.
    let capacity = plot.capacity().filter(|most| *most <= 2.0 * highest);
    let top = scale(highest.max(capacity.unwrap_or(0.0)), plot.units());
    let shown = shown
        .into_iter()
        .map(|bar| {
            bar.map_or_else(
                || ChartBar {
                    height: -1.0,
                    item: -1,
                    ..ChartBar::default()
                },
                |(items, largest)| ChartBar {
                    height: (plot.size(largest) / top.0) as f32,
                    selected: selected.is_some_and(|item| items.contains(&item)),
                    ..plot.bar(items, largest)
                },
            )
        })
        .collect();
    if let Some(shown) = crate::render::refill(&chart.bars, shown) {
        chart.bars = shown;
    }
    chart.capacity = capacity.map_or(0.0, |most| (most / top.0) as f32);
    (chart.scale_top, chart.scale_middle) = if total == 0 {
        Default::default()
    } else {
        (top.1, top.2)
    };
    chart
}

/// The first of the largest items.
fn largest(plot: &(impl Plot + ?Sized), items: Range<usize>) -> Option<usize> {
    items.reduce(|a, b| if plot.size(b) > plot.size(a) { b } else { a })
}

/// The facts of one frame for the tooltip.
pub(super) fn facts(frame: &TimelineEntry) -> String {
    let mut facts = Vec::new();
    if frame.random_access {
        facts.push("Key frame".to_owned());
    }
    facts.push(size(frame.bytes));
    if let Some(quantizer) = quantizer(frame) {
        facts.push(format!("Quantizer {quantizer}"));
    }
    if let Some(time) = frame.time {
        facts.push(format!("{} s", seconds(time)));
    }
    facts.join(" · ")
}

/// The top of the scale, with its label and the label of its middle. It is a
/// round number of units not below `largest`, and so is its half.
#[allow(clippy::cast_possible_truncation)]
fn scale(largest: f64, (base, units): (f64, &[&str])) -> (f64, SharedString, SharedString) {
    let mut value = largest.max(1.0);
    let mut unit = 0;
    let mut unit_size = 1.0;
    while value > 1000.0 && unit + 1 < units.len() {
        value /= base;
        unit_size *= base;
        unit += 1;
    }
    let decade = 10_f64.powi(value.log10().floor().max(0.0) as i32);
    let top = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0]
        .map(|step| step * decade)
        .into_iter()
        .find(|top| *top >= value)
        .unwrap_or(10.0 * decade);
    let label = |value: f64| SharedString::from(format!("{value} {}", units[unit]));
    (top * unit_size, label(top), label(top / 2.0))
}

/// Round item numbers, each at the middle of its item.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn ticks(view: ChartView, total: u64, room: u32) -> Vec<ChartTick> {
    let (first, span) = (view.first(total), view.span(total));
    let frame_pixels = f64::from(room) * BAR_PIXELS / span;
    let step = (0..18)
        .flat_map(|decade| [1, 2, 5].map(|step| step * 10_u64.pow(decade)))
        .find(|step| *step as f64 * frame_pixels >= TICK_PIXELS)
        .unwrap_or(u64::MAX);
    let from = (first as u64 / step).max(1);
    // The first item has its number too, unless the next number is close.
    let start = (step > 1).then_some(1);
    start
        .into_iter()
        .chain((from..).map_while(|n| n.checked_mul(step)))
        .take_while(|n| *n <= total && *n as f64 <= first + span + 1.0)
        .map(|n| (n, (n as f64 - 0.5 - first) / span))
        .filter(|(_, at)| (0.0..=1.0).contains(at))
        .map(|(n, at)| ChartTick {
            label: count(n).into(),
            at: at as f32,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::ChartInput;
    use slint::Model;
    use studio_domain::timeline::{TimelineQuantizer, TimelineTime};

    fn frame(ordinal: u64, bytes: u64) -> TimelineEntry {
        TimelineEntry {
            ordinal,
            coded_offset: ordinal,
            showing_offset: None,
            sequence_offset: 0,
            coded_ordinal: ordinal,
            output_ordinal: None,
            bytes,
            time: Some(TimelineTime {
                num: ordinal.into(),
                den: 2,
            }),
            interval: None,
            random_access: ordinal == 0,
            quantizer: TimelineQuantizer::HeaderBase { value: 198 },
        }
    }

    #[test]
    fn a_bar_shows_and_names_the_largest_of_its_frames() {
        let sizes = [9, 100, 90, 2048, 2048, 7, 1, 1];
        let frames: Vec<_> = sizes
            .into_iter()
            .zip(0..)
            .map(|(b, n)| frame(n, b))
            .collect();
        let (none, view) = (ChartData::default(), ChartView::default());
        let all = draw(none, "", frames.as_slice(), view, 2, Some(1));
        assert_eq!((all.scale_top.as_str(), all.capacity), ("2 KiB", 0.0));
        let bar = |chart: &ChartData, at| chart.bars.row_data(at).unwrap_or_default();
        let group = bar(&all, 0);
        assert_eq!(group.title, "Frames 1–4, largest: 4");
        assert_eq!(group.detail, "2.0 KiB · Quantizer 198 · 1.500 s");
        assert_eq!((group.item, group.selected), (3, true));
        assert!((group.height - 1.0).abs() < f32::EPSILON);
        assert_eq!((bar(&all, 1).item, bar(&all, 1).selected), (4, false));
        assert!(bar(&all, 2).height < 0.0, "a bar without frames");
        let one = frames.as_slice().bar(0..1, 0);
        assert_eq!((one.title.as_str(), one.tone), ("Frame 1", BarTone::Key));
        assert_eq!(one.detail, "Key frame · 9 B · Quantizer 198 · 0.000 s");
    }

    #[test]
    fn the_bars_cover_the_view_and_stay_whole_during_a_scroll() {
        let mut view = ChartView::default();
        let all = bars(view, 1_000, 96);
        assert_eq!((all.group, all.first, all.slots), (16, 0, 64));
        view.apply(
            ChartInput::Zoom {
                factor: 5.0,
                at: Some(0.0),
            },
            1_000,
            None,
        );
        let still = bars(view, 1_000, 96);
        assert_eq!((still.group, still.first), (4, 0));
        view.apply(ChartInput::Scroll(0.0125), 1_000, None);
        let moved = bars(view, 1_000, 96);
        assert_eq!((moved.group, moved.first, moved.slots), (4, 0, still.slots));
        assert!((moved.shift - 0.625).abs() < 1e-6, "{moved:?}");
        // No frames and no room give no bars and no panic.
        assert_eq!(bars(ChartView::default(), 0, 0).group, 1);
    }

    #[test]
    fn the_scale_and_the_frame_numbers_are_round() {
        let bytes = <[TimelineEntry]>::units(&[]);
        for (largest, units, size, top, middle) in [
            (0.0, bytes, 1.0, "1 B", "0.5 B"),
            (37.0, bytes, 40.0, "40 B", "20 B"),
            (1_010.0, bytes, 1_024.0, "1 KiB", "0.5 KiB"),
            (42_189.0, bytes, 51_200.0, "50 KiB", "25 KiB"),
            (3_145_728.0, bytes, 3_145_728.0, "3 MiB", "1.5 MiB"),
            (
                1_688.0,
                (1000.0, &["bits", "kbit"]),
                2_000.0,
                "2 kbit",
                "1 kbit",
            ),
        ] {
            assert_eq!(scale(largest, units), (size, top.into(), middle.into()));
        }
        let labels = |view: ChartView, total| -> Vec<_> {
            ticks(view, total, 200)
                .into_iter()
                .map(|tick| tick.label.to_string())
                .collect()
        };
        assert_eq!(
            labels(ChartView::default(), 3_000),
            ["1", "500", "1,000", "1,500", "2,000", "2,500", "3,000"]
        );
        assert_eq!(labels(ChartView::default(), 3), ["1", "2", "3"]);
        assert_eq!(labels(ChartView::default(), 0), [""; 0]);
    }
}
