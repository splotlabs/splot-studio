// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Presents the coded-data buffer: its fullness at each event as a chart and
//! a list, and the facts of the selected event and its clock.

use std::ops::Range;
use std::sync::Arc;

use slint::{ComponentHandle, Model, SharedString};
use studio_domain::buffer::{BUFFER_SPEC, BufferPage, EventKind, Observation, Unavailable, exact};

use super::timeline::chart::{Plot, draw, title};
use super::timeline::{chart_move, fact};
use crate::analysis::buffer::{Schedule, View};
use crate::analysis::layers::selection_name;
use crate::analysis::{Analysis, BufferInput, BufferLink, Input};
use crate::present::{count, number};
use studio_ui::{AppWindow, BarTone, BufferRow, BufferUi, ChartBar, ChartData, Fact};

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let ui = window.global::<BufferUi>();
    let action = |input| {
        let send = send.clone();
        move || send(Input::Buffer(input))
    };
    ui.on_read(action(BufferInput::Read));
    ui.on_cancel(action(BufferInput::Cancel));
    ui.on_follow_timing(action(BufferInput::Follow(BufferLink::Timing)));
    ui.on_follow_frame(action(BufferInput::Follow(BufferLink::Frame)));
    ui.on_follow_sequence(action(BufferInput::Follow(BufferLink::Sequence)));
    ui.on_follow_content(action(BufferInput::Follow(BufferLink::Content)));
    ui.on_show_picture(action(BufferInput::Follow(BufferLink::Picture)));
    let input = send.clone();
    ui.on_step(move |events| input(Input::Buffer(BufferInput::Step(events))));
    let input = send.clone();
    ui.on_move_chart(move |kind, value, at| {
        input(chart_move(kind, value, at, |to| {
            Input::Buffer(BufferInput::Chart(to))
        }));
    });
    ui.on_select_event(move |event| {
        if let Ok(event) = u32::try_from(event) {
            send(Input::Buffer(BufferInput::Select(event)));
        }
    });
}

pub(super) fn render(window: &AppWindow, analysis: &Analysis) {
    let ui = window.global::<BufferUi>();
    let doc = analysis.shown().filter(|d| d.timeline().buffer.visible);
    let Some(doc) = doc else {
        clear(&ui);
        return;
    };
    let view = &doc.timeline().buffer;
    let unavailable = doc.buffer_unavailable();
    ui.set_busy(view.pending.is_some());
    // The check runs when the pane is shown. After a stop or a failure the
    // user runs it again.
    ui.set_can_run(unavailable.is_none() && view.pending.is_none() && !view.notice.is_empty());
    let Some(all) = view.schedule() else {
        clear(&ui);
        let why = match &view.result {
            Some(Err(why)) => Some(*why),
            _ => unavailable,
        };
        ui.set_status(if view.notice.is_empty() {
            why.map_or("", reason).into()
        } else {
            view.notice.as_str().into()
        });
        return;
    };
    let selection = doc.layer_decode_selection();
    ui.set_status(SharedString::new());
    ui.set_can_show_picture(doc.timeline().has_verified_index(selection));
    ui.set_document(i32::try_from(doc.id()).unwrap_or_default());
    ui.set_chart(draw(
        ui.get_chart(),
        &format!("{}-{:?}", doc.id(), view.pass()),
        all.as_ref(),
        view.chart,
        analysis.chart_room(),
        Some(view.selected.into()),
    ));
    let events = all.events.len();
    if let Some(rows) = super::lazy(
        &ui.get_rows(),
        super::Same(Arc::clone(all)),
        events,
        |all, event| row(&all.0, event),
    ) {
        ui.set_rows(rows);
        summary(&ui, all);
    }
    ui.set_selected(i32::try_from(view.selected).unwrap_or(-1));
    show_event(&ui, all, view);
    let facts = model_facts(&selection_name(selection));
    if let Some(facts) = super::refill(&ui.get_model(), facts) {
        ui.set_model(facts);
    }
}

/// Why there is no schedule, in plain words.
fn reason(why: Unavailable) -> &'static str {
    match why {
        Unavailable::MissingTiming => {
            "This stream has no decoder timing, so its buffer is unknown."
        }
        why => why.description(),
    }
}

fn clear(ui: &BufferUi<'_>) {
    if ui.get_rows().row_count() == 0 {
        return;
    }
    ui.set_chart(ChartData {
        view_size: 1.0,
        bar_share: 1.0,
        ..ChartData::default()
    });
    ui.set_rows(slint::ModelRc::default());
    ui.set_selected(-1);
    ui.set_event(slint::ModelRc::default());
    ui.set_clock(slint::ModelRc::default());
}

impl Plot for Schedule {
    fn total(&self) -> usize {
        self.events.len()
    }

    /// The bits before the event.
    fn size(&self, event: usize) -> f64 {
        self.epoch(event).map_or(0.0, |(_, epoch)| {
            ratio(self.events[event].before, epoch.clock.units_per_bit)
        })
    }

    fn units(&self) -> (f64, &'static [&'static str]) {
        (1000.0, &["bits", "kbit", "Mbit", "Gbit"])
    }

    /// One line needs one capacity for all events.
    #[allow(clippy::cast_precision_loss)]
    fn capacity(&self) -> Option<f64> {
        let (least, most) = self.capacities()?;
        (least == most).then_some(most as f64)
    }

    fn bar(&self, events: Range<usize>, largest: usize) -> ChartBar {
        // A problem is never behind a larger event of the same bar.
        let problem = events
            .clone()
            .find(|&at| problem(&self.events[at]).is_some());
        let at = problem.unwrap_or(largest);
        let event = &self.events[at];
        let why = problem.and_then(|_| self::problem(event));
        let Some((_, epoch)) = self.epoch(at) else {
            return ChartBar::default();
        };
        let clock = &epoch.clock;
        ChartBar {
            tone: match why {
                Some(_) => BarTone::Problem,
                None if epoch.peak.position as usize == at => BarTone::Key,
                None => BarTone::Normal,
            },
            item: i32::try_from(at).unwrap_or(-1),
            title: title("Event", &events, why.unwrap_or("largest"), at).into(),
            detail: format!(
                "{} · {} → {} bits · {} s",
                action(event),
                bits(event.before, clock.units_per_bit),
                bits(event.after, clock.units_per_bit),
                seconds(event.time, clock.ticks_per_second),
            )
            .into(),
            ..ChartBar::default()
        }
    }
}

impl Schedule {
    /// The least and the largest capacity, in bits.
    fn capacities(&self) -> Option<(u64, u64)> {
        let each = || self.epochs.iter().map(|epoch| epoch.clock.bit_rate);
        Some((each().min()?, each().max()?))
    }
}

/// What went wrong at an event.
fn problem(event: &Observation) -> Option<&'static str> {
    if event.kind == EventKind::Underflow {
        Some("underflow")
    } else {
        event.overflow.then_some("overflow")
    }
}

fn action(event: &Observation) -> String {
    let name = match event.kind {
        EventKind::FirstBit => "First bit arrives",
        EventKind::LastBit => "Last bit arrives",
        EventKind::Removal => "Removal",
        EventKind::Deferred => "Removal must wait",
        EventKind::Underflow => "Underflow",
        EventKind::Output => "Output",
    };
    if event.overflow {
        format!("{name}, overflow")
    } else {
        name.to_owned()
    }
}

#[allow(clippy::cast_precision_loss)]
fn ratio(n: u128, d: u128) -> f64 {
    n as f64 / d.max(1) as f64
}

/// `n / d` with this many digits after the point.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn decimal(n: u128, d: u128, digits: u32) -> String {
    let unit = 10_u64.pow(digits);
    let (mut whole, rest) = (n / d.max(1), n % d.max(1));
    #[allow(clippy::cast_precision_loss)]
    let mut part = (ratio(rest, d) * unit as f64).round() as u64;
    if part >= unit {
        (whole, part) = (whole.saturating_add(1), 0);
    }
    let whole = u64::try_from(whole).map_or_else(|_| whole.to_string(), count);
    format!("{whole}.{part:0width$}", width = digits as usize)
}

/// Seconds for a column.
fn seconds(n: u128, d: u128) -> String {
    decimal(n, d, 6)
}

/// A number of bits, with a fraction only when it has one.
fn bits(n: u128, d: u128) -> String {
    let text = decimal(n, d, 3);
    match text.split_once('.') {
        Some((whole, _)) if n.is_multiple_of(d.max(1)) => whole.to_owned(),
        _ => text,
    }
}

/// A value and its unit, with the exact fraction when it is not whole.
fn precise(text: &str, unit: &str, n: u128, d: u128) -> String {
    if n.is_multiple_of(d.max(1)) {
        format!("{text} {unit}")
    } else {
        format!("{text} {unit} ({})", exact(n, d))
    }
}

fn place(position: u32) -> String {
    count(number(position.into()))
}

/// One row of the list. The column titles have the units.
fn row(all: &Schedule, at: usize) -> Option<BufferRow> {
    let event = all.events.get(at)?;
    let (clock_at, epoch) = all.epoch(at)?;
    let clock = &epoch.clock;
    let row = BufferRow {
        number: count(number(at as u64)).into(),
        problem: problem(event).is_some(),
        action: action(event).into(),
        clock: count(number(clock_at as u64)).into(),
        group: place(event.group).into(),
        time: seconds(event.time, clock.ticks_per_second).into(),
        before: bits(event.before, clock.units_per_bit).into(),
        after: bits(event.after, clock.units_per_bit).into(),
        detail: SharedString::new(),
    };
    Some(BufferRow {
        detail: format!(
            "{}. Group {}. {} seconds. {} bits before, {} bits after",
            row.action, row.group, row.time, row.before, row.after
        )
        .into(),
        ..row
    })
}

/// The schedule in a few facts. They change only with the events.
fn summary(ui: &BufferUi<'_>, all: &Schedule) {
    ui.set_events(count(all.events.len() as u64).into());
    ui.set_clocks(i32::try_from(all.epochs.len()).unwrap_or(i32::MAX));
    let highest = all.epochs.iter().reduce(|a, b| {
        let fullness = |epoch: &BufferPage| ratio(epoch.peak.fullness, epoch.clock.units_per_bit);
        if fullness(b) > fullness(a) { b } else { a }
    });
    let Some(highest) = highest else { return };
    ui.set_peak(peak(highest).into());
    ui.set_peak_event(i32::try_from(highest.peak.position).unwrap_or(-1));
    ui.set_capacity(
        all.capacities()
            .map_or_else(String::new, |(least, most)| {
                if least == most {
                    format!("{} bits", count(most))
                } else {
                    format!("{}–{} bits", count(least), count(most))
                }
            })
            .into(),
    );
    let mut stops = all.epochs.iter().filter(|epoch| epoch.stopped);
    let last = stops.next().map(|epoch| epoch.start + epoch.count - 1);
    let more = stops.count() as u64;
    ui.set_underflow(
        last.map_or_else(String::new, |event| {
            if more == 0 {
                format!("Event {}", place(event))
            } else {
                format!("Event {}, first of {}", place(event), count(more + 1))
            }
        })
        .into(),
    );
    ui.set_underflow_event(
        last.and_then(|event| i32::try_from(event).ok())
            .unwrap_or(-1),
    );
    let marked = |epoch: &BufferPage| {
        let event = all.events.get(epoch.peak.position as usize);
        event.is_some_and(|event| problem(event).is_none())
    };
    ui.set_peak_marked(all.epochs.iter().any(marked));
    let overflow = all.events.iter().any(|event| event.overflow);
    ui.set_problems(
        match (overflow, last.is_some()) {
            (true, true) => "Overflow or underflow",
            (true, false) => "Overflow",
            (false, true) => "Underflow",
            (false, false) => "",
        }
        .into(),
    );
}

/// The largest fullness of an epoch and its share of the capacity.
#[allow(clippy::cast_precision_loss)]
fn peak(epoch: &BufferPage) -> String {
    let (n, d) = (epoch.peak.fullness, epoch.clock.units_per_bit);
    let share = ratio(n, d) / epoch.clock.bit_rate.max(1) as f64 * 100.0;
    let share = if share > 0.0 && share < 0.1 {
        "less than 0.1%".to_owned()
    } else {
        format!("{share:.1}%")
    };
    format!("{} bits, {share} of capacity", bits(n, d))
}

fn yes(value: bool) -> String {
    if value { "Yes" } else { "No" }.to_owned()
}

/// The facts of the selected event and of its clock.
fn show_event(ui: &BufferUi<'_>, all: &Schedule, view: &View) {
    let (Some(event), Some((at, epoch))) = (view.event(), all.epoch(view.selected as usize)) else {
        return;
    };
    if let Some(facts) = super::refill(&ui.get_event(), event_facts(event, epoch)) {
        ui.set_event(facts);
    }
    let facts = clock_facts(epoch, at, all.epochs.len());
    if let Some(facts) = super::refill(&ui.get_clock(), facts) {
        ui.set_clock(facts);
    }
}

fn event_facts(event: &Observation, epoch: &BufferPage) -> Vec<Fact> {
    let (clock, group) = (&epoch.clock, event.source);
    let amount = |n| {
        precise(
            &bits(n, clock.units_per_bit),
            "bits",
            n,
            clock.units_per_bit,
        )
    };
    let time = seconds(event.time, clock.ticks_per_second);
    let time = time.trim_end_matches('0').trim_end_matches('.');
    vec![
        fact("Action", action(event)),
        fact(
            "Time",
            precise(time, "s", event.time, clock.ticks_per_second),
        ),
        fact("Before", amount(event.before)),
        fact("After", amount(event.after)),
        fact("Group", place(event.group)),
        fact("Group size", format!("{} bits", count(group.coded_bits))),
        fact(
            "Length prefixes",
            format!("{} bits of the group", count(group.prefix_bits)),
        ),
        fact(
            "Removal time",
            format!("{} decoding ticks", count(group.removal_time.into())),
        ),
        fact(
            "Picture size",
            format!("{} luma samples", count(group.luma_samples)),
        ),
        fact("Random access", yes(group.random_access)),
        fact("Temporal layer", group.temporal.to_string()),
        fact("Embedded layer", group.embedded.to_string()),
    ]
}

fn clock_facts(epoch: &BufferPage, at: usize, epochs: usize) -> Vec<Fact> {
    let clock = &epoch.clock;
    let span = |units: u128| format!("{} s", exact(units, clock.time_scale.into()));
    let mut facts = Vec::new();
    if epochs > 1 {
        facts.push(fact(
            "Clock",
            format!("{} of {}", count(number(at as u64)), count(epochs as u64)),
        ));
        facts.push(fact("Starts at", format!("Event {}", place(epoch.start))));
        facts.push(fact(
            "Peak",
            format!("{}, event {}", peak(epoch), place(epoch.peak.position)),
        ));
    }
    facts.extend([
        fact("Capacity", format!("{} bits", count(clock.bit_rate))),
        fact(
            "Level bit rate",
            format!("{} bits/s", count(clock.bit_rate)),
        ),
        fact(
            "Level decode rate",
            format!("{} luma samples/s", count(clock.decode_rate)),
        ),
        fact(
            "Clock rate",
            format!("{} Hz", count(clock.time_scale.into())),
        ),
        fact("Decoding tick", span(clock.decode_tick.into())),
        fact("Picture interval", span(clock.display_interval.into())),
        fact(
            "Decoder delay",
            format!("{} ticks at 90 kHz", count(clock.decoder_delay.into())),
        ),
        fact(
            "Encoder delay",
            format!("{} ticks at 90 kHz", count(clock.encoder_delay.into())),
        ),
        fact("Low delay", yes(clock.low_delay)),
        fact(
            "Output origin",
            format!(
                "Group {}",
                place(clock.initial_display_delay_minus_1.into())
            ),
        ),
        fact("Extended layer", clock.layer.to_string()),
    ]);
    facts
}

/// What the numbers assume and leave out.
fn model_facts(selection: &str) -> Vec<Fact> {
    [
        ("Standard", BUFFER_SPEC),
        ("Operating point", selection),
        ("Scope", "One whole extended layer"),
        ("Output", "Immediate, at a constant interval"),
        ("Counted", "Coded data with Annex B length prefixes"),
        (
            "Not counted",
            "IVF headers, network traffic and reference pictures",
        ),
    ]
    .map(|(label, value)| fact(label, value.to_owned()))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_short_in_a_column_and_exact_in_the_facts() {
        for (n, d, time, amount) in [
            (13, 15_625, "0.000832", "0.001"),
            (1, 2, "0.500000", "0.500"),
            (50, 3, "16.666667", "16.667"),
            (3_376, 2, "1,688.000000", "1,688"),
            (1_999_999_999, 1_000_000_000, "2.000000", "2.000"),
            (0, 7, "0.000000", "0"),
        ] {
            assert_eq!(
                (seconds(n, d).as_str(), bits(n, d).as_str()),
                (time, amount)
            );
        }
        assert_eq!(precise("0.5", "s", 1, 2), "0.5 s (1/2)");
        assert_eq!(precise("4", "bits", 8, 2), "4 bits");
        // The largest values that a page can have.
        assert_eq!(bits(u128::MAX, u128::MAX), "1");
        assert_eq!(bits(u128::MAX, 1), u128::MAX.to_string());
    }

    #[test]
    fn a_bar_of_several_events_does_not_hide_a_problem() {
        use studio_domain::buffer::{Clock, Group, Peak};
        let event = |before, kind| Observation {
            kind,
            group: 0,
            time: before,
            before,
            after: 0,
            overflow: false,
            source: Group {
                frame: 0,
                timing: 0,
                sequence: 0,
                content: 0,
                temporal: 0,
                embedded: 0,
                coded_bits: 0,
                prefix_bits: 0,
                removal_time: 0,
                random_access: false,
                luma_samples: 0,
            },
        };
        let clock = Clock {
            layer: 0,
            bit_rate: 1_000,
            decode_rate: 1,
            time_scale: 1,
            decode_tick: 1,
            display_interval: 1,
            decoder_delay: 0,
            encoder_delay: 0,
            low_delay: false,
            initial_display_delay_minus_1: 0,
            ticks_per_second: 1_000,
            units_per_bit: 2,
        };
        let epoch = |epoch, start, count, position, bit_rate| BufferPage {
            epoch,
            start,
            count,
            peak: Peak {
                position,
                fullness: 80,
            },
            stopped: epoch == 1,
            clock: Clock { bit_rate, ..clock },
            events: Vec::new(),
        };
        let all = Schedule {
            events: vec![
                event(20, EventKind::LastBit),
                event(80, EventKind::Removal),
                event(80, EventKind::Removal),
                event(6, EventKind::Underflow),
            ],
            epochs: vec![epoch(0, 0, 2, 1, 1_000), epoch(1, 2, 2, 2, 1_000)],
        };
        assert_eq!(all.epoch(1).map(|(at, _)| at), Some(0));
        assert_eq!(all.epoch(2).map(|(at, _)| at), Some(1));
        assert_eq!(all.capacity(), Some(1_000.0));
        let peak = all.bar(0..2, 1);
        assert_eq!((peak.tone, peak.item), (BarTone::Key, 1));
        assert_eq!(peak.title, "Events 1–2, largest: 2");
        assert_eq!(peak.detail, "Removal · 40 → 0 bits · 0.080000 s");
        let failed = all.bar(2..4, 2);
        assert_eq!((failed.tone, failed.item), (BarTone::Problem, 3));
        assert_eq!(failed.title, "Events 3–4, underflow: 4");
        // Clocks with other capacities have no common line.
        let other = Schedule {
            epochs: vec![epoch(0, 0, 2, 1, 1_000), epoch(1, 2, 2, 2, 2_000)],
            ..all
        };
        assert_eq!(other.capacity(), None);
        assert_eq!(other.capacities(), Some((1_000, 2_000)));
    }
}
