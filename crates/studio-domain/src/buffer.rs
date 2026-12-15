// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! AV2 Annex E coded-data buffer observations. These do not describe reference storage.

use serde::{Deserialize, Serialize};

use crate::analysis::SourceDigest;
use crate::layers::LayerDecodeSelection;
use crate::timeline::numerator;

/// Version of the event order, units and byte accounting convention.
pub const BUFFER_SCHEMA: u16 = 1;
/// Specification and section implemented by this analysis.
pub const BUFFER_SPEC: &str = "AV2 v1.0.0 Annex E";
/// A page never crosses a clock reset. Even a page of maximal values fits one message.
pub const BUFFER_PAGE: usize = 64;

/// Source of timing inputs for the requested schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingSource {
    /// Use signaled AV2 timing and level limits only.
    InBand,
    /// External timing is necessary. No external clock is available in this schema.
    ExternalRequired,
}

/// Input identity for the simulation and every subsequent page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BufferKey {
    /// Open document generation.
    pub document: u64,
    /// Indexed bytes of this generation.
    pub digest: SourceDigest,
    /// Exact worker codec build.
    pub codec_revision: String,
    /// Required [`BUFFER_SCHEMA`].
    pub schema: u16,
    /// Decoder selection, independent of the visible row filter.
    pub selection: LayerDecodeSelection,
    /// Which clocks the caller permits.
    pub timing: TimingSource,
}

/// Why the engine cannot show a schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unavailable {
    /// Only part of the source is indexed.
    Partial,
    /// The caller needs external timing.
    External,
    /// Missing in-band decoding schedule.
    MissingTiming,
    /// No presentation origin or interval.
    MissingPresentation,
    /// No applicable level rate.
    NoRate,
    /// Unsupported layer mapping or operating point.
    Layer,
    /// No supported immediate output mapping.
    OutputOrder,
    /// Incomplete frame header.
    Frame,
    /// Invalid syntax or framing.
    Malformed,
    /// Invalid decoder delay.
    InvalidDelay,
    /// Invalid removal order.
    InvalidOrder,
    /// The calculation exceeded the supported precision.
    Arithmetic,
    /// Processing budget exhausted.
    Limit,
    /// Other unsupported codec context.
    Unsupported,
}

/// Identity and result for an inspection. Each answer repeats the original request ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferReport {
    /// Exact input and policy.
    pub key: BufferKey,
    /// Original analysis request ID.
    pub pass: u64,
    /// The scope is AV2 v1.0.0 Annex E decoding schedule mode.
    pub spec_revision: String,
    /// Absolute event position, starting at zero across all epochs.
    pub first: u32,
    /// Total observations returned by the codec. No conformance verdict is implied.
    pub total: u32,
    /// Missing context never yields a numeric sample.
    pub result: Result<BufferPage, Unavailable>,
}

/// Part of one schedule in a whole extended layer with in-band timing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferPage {
    /// Clock epoch, starting at zero.
    pub epoch: u32,
    /// Absolute event position at the start of this epoch.
    pub start: u32,
    /// Number of observations in this epoch.
    pub count: u32,
    /// First maximum fullness, before the event, across this epoch.
    pub peak: Peak,
    /// Strict underflow stopped the epoch before all events were available.
    pub stopped: bool,
    /// Model inputs and exact scales.
    pub clock: Clock,
    /// Events in codec order, including ties.
    pub events: Vec<Observation>,
}

/// A location in the original event sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peak {
    /// Absolute event position.
    pub position: u32,
    /// Exact pre-event occupancy in the epoch's fullness units.
    #[serde(with = "numerator")]
    pub fullness: u128,
}

/// Signaled model parameters and derived units for this epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Clock {
    /// Whole extended layer.
    pub layer: u8,
    /// Level-derived bits per second and capacity in bits.
    pub bit_rate: u64,
    /// Maximum luma samples per second.
    pub decode_rate: u64,
    /// Content interpretation clock frequency in Hz.
    pub time_scale: u32,
    /// Clock units per decoding tick.
    pub decode_tick: u32,
    /// Clock units per picture.
    pub display_interval: u64,
    /// Decoder delay in 90 kHz ticks.
    pub decoder_delay: u32,
    /// Encoder delay in 90 kHz ticks.
    pub encoder_delay: u32,
    /// Low-delay deferral is enabled.
    pub low_delay: bool,
    /// Group index that sets the presentation origin.
    pub initial_display_delay_minus_1: u8,
    /// Divide event time by this number to get seconds.
    #[serde(with = "numerator")]
    pub ticks_per_second: u128,
    /// Divide fullness by this number to get bits.
    #[serde(with = "numerator")]
    pub units_per_bit: u128,
}

/// Source and occupancy at one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    /// Event within the smoothing buffer or output schedule.
    pub kind: EventKind,
    /// Decodable frame group within the epoch.
    pub group: u32,
    /// Time from epoch start in exact ticks.
    #[serde(with = "numerator")]
    pub time: u128,
    /// Fullness immediately before the action.
    #[serde(with = "numerator")]
    pub before: u128,
    /// Fullness immediately after the action.
    #[serde(with = "numerator")]
    pub after: u128,
    /// Pre-event fullness exceeded the capacity.
    pub overflow: bool,
    /// Absolute byte offsets and group inputs.
    pub source: Group,
}

/// Group inputs from the same source generation as the schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    /// Frame-bearing OBU header.
    pub frame: u64,
    /// Buffer removal timing OBU header.
    pub timing: u64,
    /// Active sequence header.
    pub sequence: u64,
    /// Effective content interpretation header.
    pub content: u64,
    /// Temporal layer.
    pub temporal: u8,
    /// Embedded layer.
    pub embedded: u8,
    /// Annex B bits including length prefixes, excluding IVF headers.
    pub coded_bits: u64,
    /// Length prefix bits included in the group.
    pub prefix_bits: u64,
    /// Signaled removal time in decoding ticks.
    pub removal_time: u32,
    /// A timing origin for later groups.
    pub random_access: bool,
    /// Luma sample count for decode work.
    pub luma_samples: u64,
}

/// Codec observation at an exact point in the schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Arrival starts.
    FirstBit,
    /// Arrival ends.
    LastBit,
    /// Low-delay removal must wait.
    Deferred,
    /// Complete group leaves the buffer.
    Removal,
    /// Strict removal failed. No data left the buffer.
    Underflow,
    /// Scheduled presentation.
    Output,
}

mod check;
pub use check::{BufferCheck, MAX_BUFFER_EVENTS};

/// Render a timestamp or occupancy without rounding, in the supplied clock units.
#[must_use]
pub fn exact(n: u128, d: u128) -> String {
    if d == 0 {
        return "Unavailable".into();
    }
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

impl BufferReport {
    /// Check page identity, bounds, clock units and event locations before display or export.
    #[must_use]
    pub fn matches(&self, key: &BufferKey, pass: u64, first: u32) -> bool {
        if &self.key != key
            || key.schema != BUFFER_SCHEMA
            || self.pass != pass
            || self.first != first
            || self.spec_revision != BUFFER_SPEC
        {
            return false;
        }
        let Ok(page) = &self.result else {
            return self.total == 0 && first == 0;
        };
        key.selection == LayerDecodeSelection::Default
            && key.timing == TimingSource::InBand
            && page.valid_at(first, self.total, key.digest.bytes)
    }
}

impl BufferPage {
    fn valid_at(&self, first: u32, total: u32, bytes: u64) -> bool {
        let Some(end) = self.start.checked_add(self.count) else {
            return false;
        };
        let range = self.start..end;
        end <= total
            && range.contains(&first)
            && range.contains(&self.peak.position)
            && self.clock.ticks_per_second > 0
            && self.clock.units_per_bit > 0
            && self.clock.bit_rate > 0
            && self.clock.time_scale > 0
            && self.events.len() == BUFFER_PAGE.min((end - first) as usize)
            && self
                .events
                .windows(2)
                .all(|pair| pair[0].time <= pair[1].time)
            && (first..end).zip(&self.events).all(|(position, event)| {
                let g = event.source;
                [g.frame, g.timing, g.sequence, g.content]
                    .into_iter()
                    .all(|offset| offset < bytes)
                    && g.prefix_bits <= g.coded_bits
                    && event.before <= self.peak.fullness
                    && event.after <= event.before
                    && (position != self.peak.position || event.before == self.peak.fullness)
                    && (event.kind == EventKind::Underflow) == (position == end - 1 && self.stopped)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Envelope, Event, read_event, write_message};

    fn extreme_values() -> (Observation, Clock) {
        let offset = u64::MAX - 1;
        let row = Observation {
            kind: EventKind::Deferred,
            group: u32::MAX,
            time: u128::MAX,
            before: u128::MAX,
            after: u128::MAX,
            overflow: false,
            source: Group {
                frame: offset,
                timing: offset,
                sequence: offset,
                content: offset,
                temporal: u8::MAX,
                embedded: u8::MAX,
                coded_bits: u64::MAX,
                prefix_bits: u64::MAX,
                removal_time: u32::MAX,
                random_access: false,
                luma_samples: u64::MAX,
            },
        };
        let clock = Clock {
            layer: u8::MAX,
            bit_rate: u64::MAX,
            decode_rate: u64::MAX,
            time_scale: u32::MAX,
            decode_tick: u32::MAX,
            display_interval: u64::MAX,
            decoder_delay: u32::MAX,
            encoder_delay: u32::MAX,
            low_delay: false,
            initial_display_delay_minus_1: u8::MAX,
            ticks_per_second: u128::MAX,
            units_per_bit: u128::MAX,
        };
        (row, clock)
    }

    #[test]
    fn maximum_page_preserves_large_values_and_rejects_stale_or_invalid_rows()
    -> Result<(), Box<dyn std::error::Error>> {
        let key = BufferKey {
            document: u64::MAX,
            digest: SourceDigest {
                sha256: "f".repeat(64),
                bytes: u64::MAX,
            },
            codec_revision: "a".repeat(40),
            schema: BUFFER_SCHEMA,
            selection: LayerDecodeSelection::Default,
            timing: TimingSource::InBand,
        };
        let (row, clock) = extreme_values();
        let count = u32::try_from(BUFFER_PAGE)?;
        let first = u32::MAX - count;
        let report = Box::new(BufferReport {
            key: key.clone(),
            pass: u64::MAX,
            spec_revision: BUFFER_SPEC.into(),
            first,
            total: u32::MAX,
            result: Ok(BufferPage {
                epoch: u32::MAX,
                start: first,
                count,
                peak: Peak {
                    position: first,
                    fullness: u128::MAX,
                },
                stopped: false,
                clock,
                events: vec![row; BUFFER_PAGE],
            }),
        });
        let mut bytes = Vec::new();
        write_message(
            &mut bytes,
            &Envelope::new(
                u64::MAX,
                Event::AnalysisBufferReady {
                    report: report.clone(),
                },
            ),
        )?;
        let (answer, _) = read_event(&mut bytes.as_slice())?.ok_or("Missing page")?;
        let Event::AnalysisBufferReady {
            report: mut received,
        } = answer.body
        else {
            return Err("Wrong reply".into());
        };
        assert_eq!(received, report);
        assert!(received.matches(&key, u64::MAX, first));
        assert!(!received.matches(&key, 1, first));
        let mut changed = key.clone();
        changed.timing = TimingSource::ExternalRequired;
        assert!(!received.matches(&changed, u64::MAX, first));
        for change in [
            |p: &mut BufferPage| p.clock.units_per_bit = 0,
            |p: &mut BufferPage| p.events[1].time = 0,
            |p: &mut BufferPage| p.count += 1,
            |p: &mut BufferPage| p.events[1].source.timing = u64::MAX,
            |p: &mut BufferPage| p.events[1].kind = EventKind::Underflow,
        ] {
            received.clone_from(&report);
            change(received.result.as_mut().map_err(|_| "Missing schedule")?);
            assert!(!received.matches(&key, u64::MAX, first));
        }
        Ok(())
    }
}
