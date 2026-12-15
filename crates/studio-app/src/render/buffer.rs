// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Buffer graph and exact event rows share one ordered page.

use slint::{ComponentHandle, SharedString};
use studio_domain::buffer::{
    BUFFER_SPEC, BufferPage, EventKind, Observation, TimingSource, Unavailable,
};

use crate::analysis::layers::selection_name;
use crate::analysis::{Analysis, BufferInput, BufferLink, Input};
use crate::ui::{AppWindow, BufferRow, BufferUi, TimelineBar};

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let ui = window.global::<BufferUi>();
    let action = |input| {
        let send = send.clone();
        move || send(Input::Buffer(input))
    };
    ui.on_toggle(action(BufferInput::Toggle));
    ui.on_read(action(BufferInput::Read));
    ui.on_cancel(action(BufferInput::Cancel));
    ui.on_follow_timing(action(BufferInput::Follow(BufferLink::Timing)));
    ui.on_follow_frame(action(BufferInput::Follow(BufferLink::Frame)));
    ui.on_follow_sequence(action(BufferInput::Follow(BufferLink::Sequence)));
    ui.on_follow_content(action(BufferInput::Follow(BufferLink::Content)));
    ui.on_show_picture(action(BufferInput::Follow(BufferLink::Picture)));
    let change = send.clone();
    ui.on_change_policy(move |index| {
        let timing = if index == 0 {
            TimingSource::InBand
        } else {
            TimingSource::ExternalRequired
        };
        change(Input::Buffer(BufferInput::Policy(timing)));
    });
    ui.on_select_event(move |position| {
        if let Ok(index) = u32::try_from(position) {
            send(Input::Buffer(BufferInput::Select(index)));
        }
    });
}

fn reason(why: Unavailable) -> &'static str {
    match why {
        Unavailable::Partial => "Only part of the stream is indexed. The schedule is unknown.",
        Unavailable::External => {
            "External timing is unavailable. Select Stream timing to use signaled values."
        }
        Unavailable::MissingTiming => "The stream has no usable buffer removal timing.",
        Unavailable::MissingPresentation => "The presentation origin or interval is missing.",
        Unavailable::NoRate => "The signaled level has no available rate.",
        Unavailable::Layer => "This layer or operating point has no supported schedule.",
        Unavailable::OutputOrder => "This output order is unsupported.",
        Unavailable::Frame => "The frame header is incomplete.",
        Unavailable::Malformed => "The stream has damaged syntax or framing.",
        Unavailable::InvalidDelay => "The decoder delay is invalid.",
        Unavailable::InvalidOrder => "The removal order is invalid.",
        Unavailable::Arithmetic => "The calculation exceeds the available precision.",
        Unavailable::Limit => "The schedule exceeds the analysis limit.",
        Unavailable::Unsupported => "This decoder model is unsupported.",
    }
}

pub(super) fn render(window: &AppWindow, analysis: &Analysis) {
    let ui = window.global::<BufferUi>();
    let doc = analysis.shown().filter(|d| d.timeline().buffer.visible);
    ui.set_shown(doc.is_some());
    let Some(doc) = doc else {
        if ui.get_total() != 0 {
            clear(&ui);
        }
        return;
    };
    let view = &doc.timeline().buffer;
    let selection = doc.layer_decode_selection();
    ui.set_can_show_picture(doc.timeline().has_verified_index(selection));
    ui.set_policy(i32::from(view.external));
    ui.set_busy(view.pending.is_some());
    ui.set_paging(view.pending.is_some() && view.report.is_some());
    ui.set_scope(format!(
        "{BUFFER_SPEC} · {}. This model tracks coded bits in one whole extended layer. It assumes immediate output and a constant picture interval. It includes Annex B length prefixes and excludes IVF headers. It does not measure network traffic or reference storage.",
        selection_name(selection)
    ).into());
    let unavailable = doc.buffer_unavailable();
    ui.set_can_read(unavailable.is_none());
    if let Some(report) = view.report.as_deref().filter(|_| view.pending.is_none()) {
        match &report.result {
            Ok(page) => {
                render_page(&ui, page, report.first, report.total, view.selected);
                return;
            }
            Err(why) => ui.set_status(reason(*why).into()),
        }
    } else {
        let message = if view.notice.is_empty() {
            unavailable.map_or(
                "Select Run to inspect coded-data arrivals, removals and output times.",
                reason,
            )
        } else {
            &view.notice
        };
        ui.set_status(message.into());
    }
    clear(&ui);
}

fn clear(ui: &BufferUi<'_>) {
    ui.set_total(0);
    ui.set_bars(slint::ModelRc::default());
    ui.set_rows(slint::ModelRc::default());
    ui.set_detail(SharedString::new());
    ui.set_group(SharedString::new());
    ui.set_clock(SharedString::new());
    ui.set_timing(SharedString::new());
    ui.set_sequence(SharedString::new());
    ui.set_frame(SharedString::new());
    ui.set_content(SharedString::new());
}

fn exact(n: u128, d: u128) -> String {
    let (mut a, mut b) = (n, d);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    if a == d {
        (n / d).to_string()
    } else {
        format!("{}/{}", n / a, d / a)
    }
}

fn label(row: &Observation) -> String {
    let name = match row.kind {
        EventKind::FirstBit => "First bit",
        EventKind::LastBit => "Last bit",
        EventKind::Removal => "Removal",
        EventKind::Deferred => "Deferred removal",
        EventKind::Underflow => "Underflow",
        EventKind::Output => "Output",
    };
    let flag = if row.overflow { " · Overflow" } else { "" };
    format!("{name}{flag}")
}

// Only graph coordinates use floating point. The exact table also covers
// values too large for f32 and fractions too small to draw.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn height(value: u128, peak: u128) -> f32 {
    (value as f64 / peak.max(1) as f64) as f32
}

fn bar(
    page: &BufferPage,
    event: &Observation,
    position: u32,
    selected: u32,
) -> (TimelineBar, BufferRow) {
    let clock = page.clock;
    let before = exact(event.before, clock.units_per_bit);
    let after = exact(event.after, clock.units_per_bit);
    let time = exact(event.time, clock.ticks_per_second);
    let marker = if event.overflow || event.kind == EventKind::Underflow {
        "!"
    } else if page.peak.position == position {
        "◆"
    } else {
        ""
    };
    let minimum = height(event.after, page.peak.fullness);
    let kind = label(event);
    let row = BufferRow {
        kind: kind.as_str().into(),
        group: event.group.to_string().into(),
        time: time.as_str().into(),
        before: before.as_str().into(),
        after: after.as_str().into(),
    };
    (
        TimelineBar {
            first: position.to_string().into(),
            count: "1".into(),
            label: format!("{kind} · Group {}", event.group).into(),
            detail: format!("{time} s · {before} → {after} bits").into(),
            minimum,
            maximum: height(event.before, page.peak.fullness),
            mean: minimum,
            known: true,
            selected: position == selected,
            marker: marker.into(),
        },
        row,
    )
}

fn render_page(ui: &BufferUi<'_>, page: &BufferPage, first: u32, total: u32, selected: u32) {
    let clock = page.clock;
    let peak = page.peak;
    let Some(&event) = page.events.get((selected - first) as usize) else {
        return;
    };
    let (rows, table): (Vec<_>, Vec<_>) = (first..)
        .zip(&page.events)
        .map(|(i, event)| bar(page, event, i, selected))
        .unzip();
    let row = &rows[(selected - first) as usize];
    let last = page.start + page.count - 1;
    let stop = if page.stopped {
        " · Stopped at underflow"
    } else {
        ""
    };
    ui.set_status(
        format!(
            "Epoch {} · Events {first}–{} of {total} · Peak {} bits at {}{stop}",
            page.epoch,
            rows.last()
                .map_or_else(SharedString::new, |r| r.first.clone()),
            exact(peak.fullness, clock.units_per_bit),
            peak.position
        )
        .into(),
    );
    ui.set_detail(format!("Event {selected} · {} · {}", row.label, row.detail).into());
    ui.set_first(i32::try_from(first).unwrap_or_default());
    ui.set_total(i32::try_from(total).unwrap_or_default());
    ui.set_selected(i32::try_from(selected).unwrap_or_default());
    ui.set_peak(i32::try_from(peak.position).unwrap_or_default());
    ui.set_underflow(if page.stopped {
        i32::try_from(last).unwrap_or(-1)
    } else {
        -1
    });
    if let Some(bars) = super::refill(&ui.get_bars(), rows) {
        ui.set_bars(bars);
    }
    if let Some(table) = super::refill(&ui.get_rows(), table) {
        ui.set_rows(table);
    }
    let g = event.source;
    ui.set_timing(g.timing.to_string().into());
    ui.set_frame(g.frame.to_string().into());
    ui.set_sequence(g.sequence.to_string().into());
    ui.set_content(g.content.to_string().into());
    ui.set_group(format!(
        "OBU links use byte offsets. Group {} · {} bits including {} prefix bits · br_time {} decode ticks · Capacity {} bits",
        event.group, g.coded_bits, g.prefix_bits, g.removal_time, clock.bit_rate
    ).into());
    ui.set_clock(format!(
        "Stream clock {} Hz · Decode tick {} units · Picture interval {} units\nDecoder and encoder delays {} and {} ticks at 90 kHz · Low delay {} · Display origin group {}\nLevel limits · {} bits/s · {} luma samples/s\nExtended layer {} · Temporal {} · Embedded {} · Random access {} · {} luma samples",
        clock.time_scale, clock.decode_tick, clock.display_interval, clock.decoder_delay, clock.encoder_delay, clock.low_delay,
        clock.initial_display_delay_minus_1, clock.bit_rate, clock.decode_rate,
        clock.layer, g.temporal, g.embedded, g.random_access, g.luma_samples
    ).into());
}
