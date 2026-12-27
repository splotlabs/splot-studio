// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Presents the frames of a stream as a chart and a table, and relays view
//! changes. The facts are made once for each set of frames, and a table row
//! when the table shows it.

use std::borrow::Cow;
use std::fmt::Write;
use std::sync::Arc;

use slint::{ComponentHandle, SharedString};
use studio_domain::identity::IdentityCompletion;
use studio_domain::timeline::{
    TimelineClock, TimelineEntry, TimelinePage, TimelineQuantizer, TimelineSelection, TimelineTime,
    TimelineView,
};

use crate::analysis::layers::selection_name;
use crate::analysis::{Analysis, ChartInput, Document, Input, Phase, Rows};
use crate::present::{count, number};
use studio_ui::{AppWindow, ChartMove, Fact, FrameRow, TimelineUi};

pub(super) mod chart;

pub(super) fn render(window: &AppWindow, analysis: &Analysis) {
    let ui = window.global::<TimelineUi>();
    super::buffer::render(window, analysis);
    super::statistics::render(window, analysis);
    let doc = analysis.shown();
    ui.set_available(doc.is_some_and(|doc| matches!(doc.phase(), Phase::Open(_))));
    let Some(doc) = doc else {
        ui.set_built(false);
        ui.set_can_refresh(false);
        ui.set_page_id(SharedString::new());
        ui.set_has_report(false);
        return;
    };
    let timeline = doc.timeline();
    let page = timeline.page();
    ui.set_view(if timeline.statistics.visible {
        1
    } else if timeline.buffer.visible {
        2
    } else {
        0
    });
    ui.set_has_buffer(doc.has_decoder_timing());
    ui.set_built(timeline.shown());
    ui.set_can_build(timeline.can_build());
    ui.set_can_cancel(timeline.can_cancel());
    ui.set_can_refresh(timeline.can_refresh());
    let coverage = if timeline.reordering() {
        READING.into()
    } else {
        status(page, timeline.busy(), timeline.completion())
    };
    ui.set_status(timeline.notice().unwrap_or(coverage.as_ref()).into());
    ui.set_order(order_index(timeline.order()));
    ui.set_has_times(timeline.has_times());
    ui.set_total(page.map_or(0, |page| page.total).to_string().into());
    ui.set_rows_order(order_index(page.map_or(timeline.order(), |page| page.view)));
    let document = i32::try_from(doc.id()).unwrap_or_default();
    if ui.get_document() != document {
        ui.set_document(document);
        ui.set_export_status(SharedString::new());
    }

    let frames = timeline.frames();
    let selected = timeline.selected();
    let entry = selected
        .and_then(|frame| frames.get(usize::try_from(frame).ok()?))
        .map(entry_detail);
    ui.set_selection_detail(
        entry
            .or_else(|| timeline.selection().map(selection_line))
            .unwrap_or_default()
            .into(),
    );
    let page_id = format!("{}-{:?}-{}", doc.id(), timeline.scan(), timeline.revision());
    ui.set_chart(chart::draw(
        ui.get_chart(),
        &page_id,
        frames.as_ref(),
        timeline.chart(),
        analysis.chart_room(),
        selected,
    ));
    if let Some(rows) = super::lazy(
        &ui.get_rows(),
        super::Same(Arc::clone(frames)),
        frames.len(),
        |frames, row| frames.0.get(row).map(frame_row),
    ) {
        ui.set_rows(rows);
    }
    ui.set_selected_row(
        selected
            .and_then(|frame| i32::try_from(frame).ok())
            .unwrap_or(-1),
    );
    if ui.get_page_id() != page_id {
        ui.set_page_id(page_id.into());
        ui.set_facts(super::model(
            page.map_or_else(Vec::new, |page| facts(page, frames)),
        ));
    }
    ui.set_has_report(page.is_some() && !frames.is_empty());
}

const READING: &str = "Reading frames…";

/// The row of `view` in the order field.
fn order_index(view: TimelineView) -> i32 {
    (view == TimelineView::Output).into()
}

/// What the user must know about the scan. A complete and verified scan needs
/// no words.
fn status(
    page: Option<&TimelinePage>,
    busy: bool,
    completion: Option<&IdentityCompletion>,
) -> Cow<'static, str> {
    match completion {
        Some(IdentityCompletion::Stopped { message }) => {
            return format!("The frame scan stopped. {message}").into();
        }
        Some(IdentityCompletion::Cancelled) => {
            return "The frame scan was cancelled. Some frames are missing.".into();
        }
        _ => {}
    }
    match page {
        Some(page) if page.complete && page.verified => "",
        Some(page) if page.complete => "All frames are here, but the source is not verified.",
        _ if busy => READING,
        Some(_) => "Some frames are missing.",
        None => "Read the stream to see its frames.",
    }
    .into()
}

pub(super) fn fact(label: &str, value: String) -> Fact {
    Fact {
        label: label.into(),
        value: value.into(),
    }
}

/// The stream in a few numbers.
fn facts(page: &TimelinePage, frames: &Rows) -> Vec<Fact> {
    let total: u64 = frames.iter().map(|frame| frame.bytes).sum();
    let frame_count = frames.len() as u64;
    let largest = frames
        .iter()
        .reduce(|a, b| if b.bytes > a.bytes { b } else { a });
    let Some(largest) = largest else {
        return Vec::new();
    };
    let keys = frames.iter().filter(|frame| frame.random_access).count();
    let mut facts = vec![
        fact("Frames", count(frame_count)),
        fact("Key frames", count(keys as u64)),
        fact(
            "Average size",
            size(total.saturating_add(frame_count / 2) / frame_count),
        ),
        fact("Largest", size(largest.bytes)),
        fact("Total", size(total)),
    ];
    if let Some(rate) = bit_rate(page, frames) {
        facts.push(fact("Bit rate", rate));
    }
    facts
}

/// The bits of the pictures over their display time. The last picture has no
/// known end, so it does not count.
#[allow(clippy::cast_precision_loss)]
fn bit_rate(page: &TimelinePage, frames: &Rows) -> Option<String> {
    if page.view != TimelineView::Output || page.clock != TimelineClock::Ivf {
        return None;
    }
    let before = || frames.iter().take(frames.len() - 1);
    let at = |time: TimelineTime| time.num as f64 / time.den.max(1) as f64;
    let time = at(frames.last()?.time?) - at(before().next()?.time?);
    let bits = before().map(|frame| frame.bytes).sum::<u64>() as f64 * 8.0;
    let rate = Some(bits / time).filter(|rate| rate.is_finite())?;
    Some(if rate < 1e6 {
        format!("{:.0} kbps", rate / 1e3)
    } else {
        format!("{:.2} Mbps", rate / 1e6)
    })
}

/// `512 B`, `41.2 KiB`, `1.5 MiB`.
#[allow(clippy::cast_precision_loss)]
fn size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = "KiB";
    for next in ["MiB", "GiB"] {
        if value >= 1024.0 {
            value /= 1024.0;
            unit = next;
        }
    }
    format!("{value:.1} {unit}")
}

/// Seconds with a fixed number of digits, for a column. The full detail of a
/// frame has the exact fraction.
fn seconds(time: TimelineTime) -> String {
    let den = u128::from(time.den);
    let millis = time.num.saturating_mul(1000).saturating_add(den / 2) / den.max(1);
    format!("{}.{:03}", millis / 1000, millis % 1000)
}

fn fraction(time: TimelineTime) -> String {
    if time.den == 1 {
        time.num.to_string()
    } else {
        format!("{}/{}", time.num, time.den)
    }
}

/// The base quantizer, with its origin when the frame does not signal it.
fn quantizer(entry: &TimelineEntry) -> Option<String> {
    Some(match entry.quantizer {
        TimelineQuantizer::HeaderBase { value } => value.to_string(),
        TimelineQuantizer::DerivedBase { value } => format!("{value} (derived)"),
        TimelineQuantizer::InheritedBase { value } => format!("{value} (inherited)"),
        TimelineQuantizer::Unavailable => return None,
    })
}

fn entry_detail(entry: &TimelineEntry) -> String {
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

fn selection_line(selection: &TimelineSelection) -> String {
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

/// One table row. The column titles have the units.
fn frame_row(entry: &TimelineEntry) -> FrameRow {
    let known = |value: Option<String>| SharedString::from(value.unwrap_or_else(|| "—".into()));
    FrameRow {
        number: count(number(entry.ordinal)).into(),
        keyframe: entry.random_access,
        bytes: count(entry.bytes).into(),
        coded: count(number(entry.coded_ordinal)).into(),
        output: known(entry.output_ordinal.map(|output| count(number(output)))),
        time: known(entry.time.map(seconds)),
        quantizer: known(quantizer(entry)),
        offset: count(entry.coded_offset).into(),
        detail: entry_detail(entry).into(),
    }
}

/// Makes the text of all frames, for the clipboard and a file. A long stream
/// makes a long text, so the thread that saves the file makes it.
#[must_use]
pub fn report(doc: &Document) -> Option<impl FnOnce() -> String + Send + use<>> {
    let timeline = doc.timeline();
    let page = timeline.page()?;
    let frames = timeline.frames();
    let (order, scope) = match page.view {
        TimelineView::Coded => (
            "Coded order",
            "Each size is one coded frame with its continuation OBUs.",
        ),
        TimelineView::Output => (
            "Display order",
            "Each size is one picture in display order. It counts its display OBU once.",
        ),
    };
    let coverage = status(Some(page), false, timeline.completion());
    let coverage = match coverage.as_ref() {
        "" => "All frames read. Source verified.",
        text => text,
    };
    let file = page.file_bytes;
    let mut report = format!(
        "Source {}\n{order} · {} of {} frames\nOperating-point request {}\n{coverage}\n{scope}\n",
        doc.path().display(),
        count(frames.len() as u64),
        count(page.total),
        selection_name(page.decode_selection),
    );
    for fact in facts(page, frames) {
        let _ = writeln!(report, "{}\t{}", fact.label, fact.value);
    }
    let _ = writeln!(
        report,
        "File {} bytes · framing {} · unclassified {}. OBU {} bytes · assigned {} · other OBU {}.",
        count(file.file),
        count(file.framing),
        count(file.unclassified),
        count(file.obu),
        count(file.assigned_obu),
        count(file.unassigned_obu)
    );
    if let Some(selection) = timeline.selection() {
        let _ = writeln!(report, "Selection\t{}", selection_line(selection));
    }
    let frames = Arc::clone(frames);
    Some(move || {
        for frame in frames.iter() {
            let _ = writeln!(
                report,
                "{}\t{}",
                count(number(frame.ordinal)),
                entry_detail(frame)
            );
        }
        report
    })
}

/// What the user did with a chart. `owner` is the input of its view.
#[allow(clippy::cast_possible_truncation)]
pub(super) fn chart_move(
    kind: ChartMove,
    value: f32,
    at: f32,
    owner: impl Fn(ChartInput) -> Input,
) -> Input {
    owner(match kind {
        ChartMove::Fit => return Input::TimelineBars(value as i32),
        ChartMove::Scroll => ChartInput::Scroll(value),
        ChartMove::ScrollTo => ChartInput::ScrollTo(value),
        ChartMove::Zoom => ChartInput::Zoom {
            factor: value,
            at: (at >= 0.0).then_some(at),
        },
        ChartMove::All => ChartInput::All,
    })
}

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let ui = window.global::<TimelineUi>();
    let on = |input: Input| {
        let send = send.clone();
        move || send(input.clone())
    };
    ui.on_build(on(Input::TimelineBuild));
    ui.on_cancel(on(Input::TimelineCancel));
    ui.on_refresh(on(Input::TimelineRefresh));
    ui.on_findings(on(Input::TimelineLinkFindings));
    let input = send.clone();
    ui.on_choose_view(move |view| input(Input::StatisticsView(view)));
    let input = send.clone();
    ui.on_step(move |step| input(Input::TimelineStep(step)));
    let input = send.clone();
    ui.on_pick(move |frame| input(Input::TimelinePick(frame)));
    let input = send.clone();
    ui.on_go_to(move |text| input(Input::TimelineGoTo(text.into())));
    let input = send.clone();
    ui.on_move_chart(move |kind, value, at| input(chart_move(kind, value, at, Input::Chart)));
    ui.on_reorder(move |order| {
        send(Input::TimelineOrder(if order == 1 {
            TimelineView::Output
        } else {
            TimelineView::Coded
        }));
    });
}
