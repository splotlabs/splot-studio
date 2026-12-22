// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Presents the timeline page and relays view changes. The bars, the rows and
//! the report are made once for each page and selection.

use std::borrow::Cow;
use std::fmt::Write;
use std::path::Path;

use slint::{ComponentHandle, SharedString};
use studio_domain::identity::IdentityCompletion;
use studio_domain::timeline::{
    ByteDistribution, TimelineBucket, TimelineClock, TimelineEntry, TimelinePage,
    TimelineQuantizer, TimelineSelection, TimelineTarget, TimelineTime, TimelineView,
};

use crate::analysis::layers::selection_name;
use crate::analysis::{Analysis, Document, Input, Phase, TimelineRange};
use crate::present::{count, number};
use crate::ui::{AppWindow, TimelineBar, TimelineRow, TimelineUi};

pub(super) fn render(window: &AppWindow, analysis: &Analysis) {
    let ui = window.global::<TimelineUi>();
    super::buffer::render(window, analysis);
    super::statistics::render(window, analysis);
    let layout = analysis.layout();
    ui.set_expanded(layout.timeline);
    ui.set_show_table(layout.timeline_table);
    let doc = analysis.shown();
    ui.set_available(doc.is_some_and(|doc| matches!(doc.phase(), Phase::Open(_))));
    let Some(doc) = doc else {
        ui.set_built(false);
        ui.set_can_refresh(false);
        ui.set_page_id(SharedString::new());
        ui.set_exact_statistics(SharedString::new());
        return;
    };
    let timeline = doc.timeline();
    let page = timeline.page();
    ui.set_built(timeline.shown());
    ui.set_can_build(!timeline.busy());
    ui.set_can_cancel(timeline.can_cancel());
    ui.set_can_refresh(timeline.can_refresh());
    let coverage = status(page, timeline.busy(), timeline.completion());
    ui.set_status(timeline.notice().unwrap_or(coverage.as_ref()).into());
    let range = timeline.range();
    let view = range.view;
    let first = range.first;
    let limit = range.limit;
    ui.set_order(i32::from(view == TimelineView::Output));
    ui.set_first(first.to_string().into());
    ui.set_count(limit.to_string().into());
    ui.set_scope(
        format!(
            "{} Operating-point request {}.",
            scope(view, page.is_some_and(grouped)),
            selection_name(doc.layer_decode_selection())
        )
        .into(),
    );
    let selection = timeline.selection().copied();
    ui.set_selected(selection.is_some());
    ui.set_selected_index(
        selection
            .and_then(|item| item.ordinal(view))
            .map_or_else(String::new, |index| number(index).to_string())
            .into(),
    );
    ui.set_selection_detail(selection.map_or_else(String::new, selection_line).into());
    let page_id = format!(
        "{}-{:?}-{}-{:?}-{:?}",
        doc.id(),
        timeline.scan(),
        timeline.revision(),
        selection,
        timeline.completion()
    );
    render_page(&ui, doc, &page_id);
}

fn render_page(ui: &TimelineUi<'_>, doc: &Document, page_id: &str) {
    let timeline = doc.timeline();
    let TimelineRange { view, first, limit } = timeline.range();
    let page = timeline.page().filter(|page| page.view == view);
    let total = page.map_or(0, |page| page.total);
    let visible = total.saturating_sub(first).min(limit);
    ui.set_total(total.to_string().into());
    ui.set_can_pan_back(first > 0 && total > 0);
    ui.set_can_pan_forward(first.saturating_add(limit) < total);
    ui.set_can_zoom_in(visible > 1);
    ui.set_can_zoom_out(visible < total);
    ui.set_can_go_to_time(
        page.is_some_and(|page| page.complete && page.verified && page.clock == TimelineClock::Ivf),
    );
    let Some(page) = page.filter(|page| {
        page.first == first
            && page.buckets.iter().map(|bucket| bucket.count).sum::<u64>() == visible
    }) else {
        ui.set_range_label(SharedString::new());
        ui.set_summary(SharedString::new());
        ui.set_bars(super::model(Vec::new()));
        ui.set_rows(super::model(Vec::new()));
        ui.set_page_id(SharedString::new());
        ui.set_exact_statistics(SharedString::new());
        return;
    };
    let selection = timeline.selection().copied();
    let selected = selection.and_then(|selection| selection.ordinal(view));
    let exact_entry = page
        .buckets
        .iter()
        .filter_map(|bucket| bucket.entry)
        .find(|entry| Some(entry.ordinal) == selected);
    if let Some(entry) = exact_entry {
        ui.set_selection_detail(entry_detail(entry).into());
    }
    if ui.get_page_id() == page_id {
        return;
    }
    ui.set_page_id(page_id.into());
    let maximum = page.bytes.map_or(1, |bytes| bytes.max.max(1));
    let mut sequence = None;
    let bars = page
        .buckets
        .iter()
        .map(|bucket| {
            let entry_sequence = bucket.entry.map(|entry| entry.sequence_offset);
            let boundary = entry_sequence.is_some()
                && (sequence.is_some() && sequence != entry_sequence || bucket.first == 0);
            sequence = entry_sequence;
            bar(bucket, maximum, selected, boundary)
        })
        .collect();
    if let Some(bars) = super::refill(&ui.get_bars(), bars) {
        ui.set_bars(bars);
    }
    let rows = page
        .buckets
        .iter()
        .map(|bucket| row(bucket, selected))
        .collect();
    if let Some(rows) = super::refill(&ui.get_rows(), rows) {
        ui.set_rows(rows);
    }
    ui.set_grouped(grouped(page));
    ui.set_selected_row(
        page.buckets
            .iter()
            .position(|bucket| holds(bucket, selected))
            .and_then(|row| i32::try_from(row).ok())
            .unwrap_or(-1),
    );
    let label = range_label(page);
    ui.set_range_label(label.clone().into());
    let summary = statistics(page);
    ui.set_summary(summary.clone().into());
    let completion = timeline.completion();
    let report = report(page, &label, &summary, selection, doc.path(), completion);
    ui.set_exact_statistics(report.into());
}

fn status(
    page: Option<&TimelinePage>,
    busy: bool,
    completion: Option<&IdentityCompletion>,
) -> Cow<'static, str> {
    match completion {
        Some(IdentityCompletion::Stopped { message }) => {
            return format!("Timeline scan stopped. {message}").into();
        }
        Some(IdentityCompletion::Cancelled) => {
            return "Timeline scan cancelled. The timeline shows partial coverage.".into();
        }
        _ => {}
    }
    match page {
        Some(page) if page.complete && page.verified => "Timeline complete. Source verified.",
        Some(page) if page.complete => {
            "Timeline complete. Full source verification is unavailable."
        }
        Some(_) if busy => "Reading picture identities. The timeline shows partial coverage.",
        Some(_) => "The timeline shows partial coverage.",
        None if busy => "Reading picture identities…",
        None => "Build a timeline to inspect coded frames and output pictures.",
    }
    .into()
}

const fn scope(view: TimelineView, grouped: bool) -> &'static str {
    match (view, grouped) {
        (TimelineView::Coded, false) => "Each bar is one coded frame, with its continuation OBUs.",
        (TimelineView::Output, false) => {
            "Each bar is one picture in output order. It counts its display OBU once."
        }
        (TimelineView::Coded, true) => {
            "Coded frame OBU bytes include continuation OBUs. Bars show maximum, with mean and minimum marks."
        }
        (TimelineView::Output, true) => {
            "Output order counts each display OBU once. Bars show maximum, with mean and minimum marks."
        }
    }
}

fn grouped(page: &TimelinePage) -> bool {
    page.buckets.iter().any(|bucket| bucket.count > 1)
}

fn range_label(page: &TimelinePage) -> String {
    let order = match page.view {
        TimelineView::Coded => "Coded",
        TimelineView::Output => "Output",
    };
    page.buckets.last().map_or_else(
        || format!("No {order} rows in this range."),
        |bucket| {
            format!(
                "{order} {}–{} · {} indexed",
                count(number(page.first)),
                count(bucket.first.saturating_add(bucket.count)),
                count(page.total),
            )
        },
    )
}

fn statistics(page: &TimelinePage) -> String {
    let rows: u64 = page.buckets.iter().map(|bucket| bucket.count).sum();
    let distribution = distribution_line(page.bytes, rows);
    let file = page.file_bytes;
    format!(
        "{distribution}. File {} bytes · framing {} · unclassified {}. OBU {} bytes · assigned {} · other OBU {}. {}",
        count(file.file),
        count(file.framing),
        count(file.unclassified),
        count(file.obu),
        count(file.assigned_obu),
        count(file.unassigned_obu),
        rate_line(page)
    )
}

fn rate_line(page: &TimelinePage) -> String {
    if let Some(rate) = page.rate {
        return format!(
            "Rate {} bit/s over the output timestamp window.",
            count(u64::try_from(rate.num / u128::from(rate.den.max(1))).unwrap_or(u64::MAX))
        );
    }
    let reason = match (page.view, page.clock) {
        (TimelineView::Coded, _) => "Switch to output order to inspect the display OBU rate.",
        (_, TimelineClock::Unavailable) => {
            "Bitrate unavailable. There is no absolute output clock."
        }
        (_, TimelineClock::Discontinuous) => {
            "Bitrate unavailable. The output clock is discontinuous."
        }
        (_, TimelineClock::Ivf) => "Bitrate unavailable. This range needs a valid end timestamp.",
        (_, TimelineClock::Conflicting) => {
            "Bitrate unavailable. The IVF timestamps do not identify each temporal unit."
        }
    };
    reason.into()
}

fn distribution_line(distribution: Option<ByteDistribution>, rows: u64) -> String {
    match distribution {
        Some(bytes) if rows == 1 => format!("{} bytes", count(bytes.sum)),
        Some(bytes) if rows > 1 => format!(
            "{} bytes total · min {} · max {} · mean {} bytes",
            count(bytes.sum),
            count(bytes.min),
            count(bytes.max),
            count(bytes.sum.saturating_add(rows / 2) / rows)
        ),
        _ => "Byte statistics unavailable".into(),
    }
}

/// The time for a list. The detail of the entry shows the exact fraction.
fn seconds(time: TimelineTime) -> String {
    let den = u128::from(time.den);
    let millis = time.num.saturating_mul(1000).saturating_add(den / 2) / den.max(1);
    format!("{}.{:03} s", millis / 1000, millis % 1000)
}

fn fraction(time: TimelineTime) -> String {
    if time.den == 1 {
        time.num.to_string()
    } else {
        format!("{}/{}", time.num, time.den)
    }
}

fn entry_detail(entry: TimelineEntry) -> String {
    let samples = entry.output_ordinal.map_or_else(
        || "No output indexed".into(),
        |output| format!("Output {}", number(output)),
    );
    let quantizer = match entry.quantizer {
        TimelineQuantizer::HeaderBase { value } => {
            format!("Header base quantizer {value} (signaled)")
        }
        TimelineQuantizer::DerivedBase { value } => format!("Base quantizer {value} (derived)"),
        TimelineQuantizer::InheritedBase { value } => format!("Base quantizer {value} (inherited)"),
        TimelineQuantizer::Unavailable => "Header base quantizer unavailable".into(),
    };
    let access = if entry.random_access {
        " · Random access"
    } else {
        ""
    };
    let time = entry.time.map_or_else(
        || "Time unavailable".into(),
        |time| format!("{} s", fraction(time)),
    );
    let interval = entry.interval.map_or_else(String::new, |interval| {
        format!(" · Signaled interval {} s", fraction(interval))
    });
    let showing = entry.showing_offset.map_or_else(String::new, |offset| {
        format!(" · Display OBU byte {offset}")
    });
    format!(
        "{} bytes · Coded {} · {samples} · Coded OBU byte {}{showing} · Sequence byte {} · {time}{interval} · {quantizer}{access}",
        entry.bytes,
        number(entry.coded_ordinal),
        entry.coded_offset,
        entry.sequence_offset
    )
}

fn selection_line(selection: TimelineSelection) -> String {
    let output = selection.output_ordinal.map_or_else(
        || "No output indexed".into(),
        |output| format!("Output {}", number(output)),
    );
    format!(
        "Coded {} · {output} · Coded OBU byte {}",
        number(selection.coded_ordinal),
        selection.coded_offset
    )
}

fn bucket_label(bucket: &TimelineBucket) -> String {
    if bucket.count == 1 {
        count(number(bucket.first))
    } else {
        format!(
            "{}–{}",
            count(number(bucket.first)),
            count(bucket.first.saturating_add(bucket.count))
        )
    }
}

#[allow(clippy::cast_precision_loss)]
fn bar(bucket: &TimelineBucket, scale: u64, selected: Option<u64>, boundary: bool) -> TimelineBar {
    let (minimum, maximum, mean) = bucket.bytes.map_or((0.0, 0.0, 0.0), |bytes| {
        let scale = scale as f32;
        (
            bytes.min as f32 / scale,
            bytes.max as f32 / scale,
            bytes.sum as f32 / bucket.count.max(1) as f32 / scale,
        )
    });
    let mut marker = String::new();
    if boundary {
        marker.push('|');
    }
    match bucket.entry {
        Some(entry) if entry.random_access => marker.push('◆'),
        Some(entry) if entry.output_ordinal.is_none() => marker.push('–'),
        _ if bucket.bytes.is_none() => marker.push('?'),
        _ => {}
    }
    TimelineBar {
        first: bucket.first.to_string().into(),
        count: bucket.count.to_string().into(),
        minimum,
        maximum,
        mean,
        known: bucket.bytes.is_some(),
        selected: holds(bucket, selected),
        marker: marker.into(),
        ..TimelineBar::default()
    }
}

fn holds(bucket: &TimelineBucket, selected: Option<u64>) -> bool {
    selected.is_some_and(|i| i >= bucket.first && i - bucket.first < bucket.count)
}

/// One table row: exact facts for one picture, a range for a group.
fn row(bucket: &TimelineBucket, selected: Option<u64>) -> TimelineRow {
    let unknown = || "—".to_owned();
    let entry = bucket.entry;
    let bytes = match (entry, bucket.bytes) {
        (Some(entry), _) => count(entry.bytes),
        (None, Some(bytes)) => count(bytes.sum),
        (None, None) => unknown(),
    };
    let quantizer = entry.map_or_else(unknown, |entry| match entry.quantizer {
        TimelineQuantizer::HeaderBase { value } => value.to_string(),
        TimelineQuantizer::DerivedBase { value } => format!("{value} (derived)"),
        TimelineQuantizer::InheritedBase { value } => format!("{value} (inherited)"),
        TimelineQuantizer::Unavailable => unknown(),
    });
    TimelineRow {
        label: bucket_label(bucket).into(),
        coded: entry
            .map_or_else(unknown, |entry| count(number(entry.coded_ordinal)))
            .into(),
        output: entry
            .and_then(|entry| entry.output_ordinal)
            .map_or_else(unknown, |output| count(number(output)))
            .into(),
        time: entry
            .and_then(|entry| entry.time)
            .map_or_else(unknown, seconds)
            .into(),
        bytes: bytes.into(),
        quantizer: quantizer.into(),
        keyframe: entry.is_some_and(|entry| entry.random_access),
        selected: holds(bucket, selected),
        detail: entry
            .map_or_else(
                || distribution_line(bucket.bytes, bucket.count),
                entry_detail,
            )
            .into(),
    }
}

fn report(
    page: &TimelinePage,
    label: &str,
    summary: &str,
    selection: Option<TimelineSelection>,
    source: &Path,
    completion: Option<&IdentityCompletion>,
) -> String {
    let mut report = format!(
        "Source {}\n{label}\nOperating-point request {}\n{}\n{}\n{summary}\n",
        source.display(),
        selection_name(page.decode_selection),
        status(Some(page), false, completion),
        scope(page.view, grouped(page))
    );
    if let Some(selection) = selection {
        let _ = writeln!(report, "Selection\t{}", selection_line(selection));
    }
    for bucket in &page.buckets {
        let detail = bucket.entry.map_or_else(
            || distribution_line(bucket.bytes, bucket.count),
            entry_detail,
        );
        let _ = writeln!(report, "{}\t{detail}", bucket_label(bucket));
    }
    report
}

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let ui = window.global::<TimelineUi>();
    let on = |input: Input| {
        let send = send.clone();
        move || send(input.clone())
    };
    ui.on_layout({
        let send = send.clone();
        move |timeline, timeline_table| {
            send(Input::TimelineLayout(crate::analysis::Layout {
                timeline,
                timeline_table,
            }));
        }
    });
    ui.on_build(on(Input::TimelineBuild));
    ui.on_cancel(on(Input::TimelineCancel));
    ui.on_refresh(on(Input::TimelineRefresh));
    ui.on_findings(on(Input::TimelineLinkFindings));
    ui.on_step({
        let send = send.clone();
        move |step| send(Input::TimelineStep(step))
    });
    ui.on_fit({
        let send = send.clone();
        move |bars| send(Input::TimelineBars(bars))
    });
    ui.on_reorder({
        let send = send.clone();
        move |order| send(range(view(order), 0, TimelineRange::PICTURES))
    });
    ui.on_go_to({
        let send = send.clone();
        let window = window.as_weak();
        move |kind, text| {
            if let Some(input) = target(kind, &text) {
                send(Input::TimelineSelect(input));
            } else if let Some(window) = window.upgrade() {
                window.global::<TimelineUi>().set_status(
                    if kind == 2 {
                        "Enter non-negative seconds or a fraction with a positive denominator."
                    } else {
                        "Enter a frame number from 1."
                    }
                    .into(),
                );
            }
        }
    });
    ui.on_pick({
        let send = send.clone();
        let window = window.as_weak();
        move |slot| {
            if let Some(window) = window.upgrade() {
                let ui = window.global::<TimelineUi>();
                if let Some(input) = pick(&ui, slot) {
                    send(input);
                }
            }
        }
    });
    ui.on_pan({
        let send = send.clone();
        let window = window.as_weak();
        move |direction| {
            if let Some(window) = window.upgrade() {
                let ui = window.global::<TimelineUi>();
                if let Some(input) = change_range(&ui, direction, false) {
                    send(input);
                }
            }
        }
    });
    ui.on_zoom({
        let window = window.as_weak();
        move |direction| {
            if let Some(window) = window.upgrade() {
                let ui = window.global::<TimelineUi>();
                if let Some(input) = change_range(&ui, direction, true) {
                    send(input);
                }
            }
        }
    });
}

fn pick(ui: &TimelineUi<'_>, slot: i32) -> Option<Input> {
    use slint::Model;
    let bucket = ui.get_bars().row_data(usize::try_from(slot).ok()?)?;
    let first: u64 = bucket.first.parse().ok()?;
    let count: u64 = bucket.count.parse().ok()?;
    let view = view(ui.get_order());
    if count == 1 {
        let target = match view {
            TimelineView::Coded => TimelineTarget::Coded { index: first },
            TimelineView::Output => TimelineTarget::Output { index: first },
        };
        Some(Input::TimelineSelect(target))
    } else {
        // A group opens as single pictures around its middle.
        let total: u64 = ui.get_total().parse().ok()?;
        let limit = TimelineRange::PICTURES;
        let middle = first.saturating_add(count / 2);
        let first = middle
            .saturating_sub(limit / 2)
            .min(total.saturating_sub(limit));
        Some(range(view, first, limit))
    }
}

fn change_range(ui: &TimelineUi<'_>, direction: i32, zoom: bool) -> Option<Input> {
    let first: u64 = ui.get_first().parse().ok()?;
    let limit: u64 = ui.get_count().parse().ok()?;
    let total: u64 = ui.get_total().parse().ok()?;
    let visible = total.saturating_sub(first).min(limit);
    if visible == 0 || direction == 0 {
        return None;
    }
    let (first, limit) = if zoom {
        let size = if direction > 0 {
            visible.div_ceil(2)
        } else {
            visible.saturating_mul(2).min(total)
        };
        let anchor = ui
            .get_selected_index()
            .parse::<u64>()
            .ok()
            .filter(|index| *index >= first && *index - first < visible)
            .unwrap_or_else(|| first + visible / 2);
        (anchor.saturating_sub(size / 2).min(total - size), size)
    } else if direction < 0 {
        (first.saturating_sub(limit), limit)
    } else {
        (first.saturating_add(limit).min(total - 1), limit)
    };
    Some(range(view(ui.get_order()), first, limit))
}

const fn range(view: TimelineView, first: u64, limit: u64) -> Input {
    Input::TimelineRange { view, first, limit }
}

const fn view(order: i32) -> TimelineView {
    if order == 1 {
        TimelineView::Output
    } else {
        TimelineView::Coded
    }
}

fn target(kind: i32, text: &str) -> Option<TimelineTarget> {
    let text = text.trim();
    match kind {
        0 => Some(TimelineTarget::Coded {
            index: text.parse::<u64>().ok()?.checked_sub(1)?,
        }),
        1 => Some(TimelineTarget::Output {
            index: text.parse::<u64>().ok()?.checked_sub(1)?,
        }),
        2 => Some(TimelineTarget::Time {
            time: parse_seconds(text)?,
        }),
        _ => None,
    }
}

fn parse_seconds(text: &str) -> Option<TimelineTime> {
    if let Some((num, den)) = text.split_once('/') {
        return Some(TimelineTime {
            num: num.trim().parse().ok()?,
            den: den.trim().parse::<u64>().ok().filter(|den| *den != 0)?,
        });
    }
    if let Some((whole, tail)) = text.split_once('.') {
        let den = 10_u64.checked_pow(u32::try_from(tail.len()).ok()?)?;
        let num = whole
            .parse::<u128>()
            .ok()?
            .checked_mul(u128::from(den))?
            .checked_add(tail.parse::<u128>().ok()?)?;
        return Some(TimelineTime { num, den });
    }
    Some(TimelineTime {
        num: text.parse().ok()?,
        den: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_entry_preserves_fraction_and_rejects_invalid_time() {
        assert_eq!(
            parse_seconds("12.34"),
            Some(TimelineTime {
                num: 1234,
                den: 100
            })
        );
        assert_eq!(
            parse_seconds("24000/1001"),
            Some(TimelineTime {
                num: 24000,
                den: 1001
            })
        );
        assert_eq!(parse_seconds("1/0"), None);
        assert_eq!(parse_seconds("-1"), None);
        assert_eq!(parse_seconds("1.100000000000000000000"), None);
    }
}
