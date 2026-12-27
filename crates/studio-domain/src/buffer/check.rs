// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Recorded scope and coverage of the optional batch decoder-model check.

use super::{
    BUFFER_SCHEMA, BUFFER_SPEC, BufferKey, BufferPage, EventKind, LayerDecodeSelection,
    SourceDigest, TimingSource, Unavailable,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write;

/// Splot retains at most 4096 groups with at most five events each.
pub const MAX_BUFFER_EVENTS: u32 = 4096 * 5;

impl Unavailable {
    /// Reason shown for an unavailable decoder model.
    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::Partial => "Studio read only part of the stream, so its buffer is unknown.",
            Self::External => "Studio cannot read external timing, only the timing in the stream.",
            Self::MissingTiming => {
                "The stream does not have decoder timing for each frame, so its buffer is unknown."
            }
            Self::MissingPresentation => {
                "The stream does not say when to show its pictures, so its buffer is unknown."
            }
            Self::NoRate => {
                "The level of the stream has no bit rate limit, so its buffer is unknown."
            }
            Self::Layer => {
                "Studio can calculate the buffer only for one layer and the default operating point."
            }
            Self::OutputOrder => {
                "Studio can calculate the buffer only if each frame is shown as soon as it is decoded. This stream has another order."
            }
            Self::Frame => "A frame header is incomplete, so the buffer is unknown.",
            Self::Malformed => "The stream is damaged, so its buffer is unknown.",
            Self::InvalidDelay => "The decoder delay in the stream is outside the AV2 limits.",
            Self::InvalidOrder => "The decoder times in the stream do not increase.",
            Self::Arithmetic => "The numbers in the stream are too large for this calculation.",
            Self::Limit => "The stream is longer than the limit of this calculation.",
            Self::Unsupported => "Studio cannot calculate the buffer of this stream.",
        }
    }
}

const SCOPE: &str = "One whole extended layer with constant picture interval and immediate output. Count Annex B length prefixes. Exclude IVF headers. No external timing or measured traffic.";

/// Requested model, coverage and first violations. Positions are global and zero based.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BufferCheck {
    /// Event and accounting schema.
    pub schema: u16,
    /// Normative decoder-model section.
    pub spec_revision: String,
    /// Assumptions and byte convention.
    pub scope: String,
    /// Operating point policy.
    pub selection: LayerDecodeSelection,
    /// Timing policy.
    pub timing: TimingSource,
    /// Why the simulator could not supply a schedule.
    pub unavailable: Option<Unavailable>,
    /// Retained observations, including any terminal underflow.
    pub events: u32,
    /// Number of independent clock epochs.
    pub epochs: u32,
    /// First failed removal. The remaining events of that epoch are unknown.
    pub underflow: Option<u32>,
    /// First event with a pre-event level above capacity.
    pub overflow: Option<u32>,
    /// The batch reports had no memory left for the events. The other fields still cover them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub omitted: bool,
}

impl BufferCheck {
    /// Identity of a batch simulation. Its request owns one source generation.
    #[must_use]
    pub fn key(validation: u64, digest: SourceDigest, codec_revision: String) -> BufferKey {
        BufferKey {
            document: validation,
            digest,
            codec_revision,
            schema: BUFFER_SCHEMA,
            selection: LayerDecodeSelection::Default,
            timing: TimingSource::InBand,
        }
    }

    /// Build the summary from the same ordered pages used by the inspector.
    /// Reject gaps, overlapping resets and changes of clock within an epoch.
    #[must_use]
    pub fn collect(
        pages: &[BufferPage],
        unavailable: Option<Unavailable>,
        bytes: u64,
    ) -> Option<Self> {
        if pages.is_empty() != unavailable.is_some() {
            return None;
        }
        let mut check = Self {
            schema: BUFFER_SCHEMA,
            spec_revision: BUFFER_SPEC.into(),
            scope: SCOPE.into(),
            selection: LayerDecodeSelection::Default,
            timing: TimingSource::InBand,
            unavailable,
            events: 0,
            epochs: 0,
            underflow: None,
            overflow: None,
            omitted: false,
        };
        let mut end = 0;
        let mut previous: Option<&BufferPage> = None;
        for page in pages {
            let first = check.events;
            let clock = page.clock;
            if !page.valid_at(first, MAX_BUFFER_EVENTS, bytes)
                || clock.decode_rate == 0
                || clock.decode_tick == 0
                || clock.display_interval == 0
                || clock.units_per_bit.checked_mul(u128::from(clock.bit_rate))
                    != Some(clock.ticks_per_second)
            {
                return None;
            }
            if first == end {
                if page.start != first || page.epoch != check.epochs {
                    return None;
                }
                check.epochs += 1;
                end = page.start + page.count;
            } else {
                let prior = previous?;
                if prior.epoch != page.epoch
                    || prior.start != page.start
                    || prior.count != page.count
                    || prior.clock != page.clock
                    || prior.peak != page.peak
                    || prior.stopped != page.stopped
                    || prior.events.last()?.time > page.events.first()?.time
                {
                    return None;
                }
            }
            for event in &page.events {
                if event.overflow != (event.before > clock.ticks_per_second) {
                    return None;
                }
                if event.overflow {
                    check.overflow.get_or_insert(check.events);
                }
                if event.kind == EventKind::Underflow {
                    check.underflow.get_or_insert(check.events);
                }
                check.events += 1;
            }
            previous = Some(page);
        }
        (check.events == end).then_some(check)
    }

    /// Validate the compact worker reply before a client has requested the pages.
    #[must_use]
    pub fn valid_summary(&self) -> bool {
        self.schema == BUFFER_SCHEMA
            && self.spec_revision == BUFFER_SPEC
            && self.scope == SCOPE
            && self.selection == LayerDecodeSelection::Default
            && self.timing == TimingSource::InBand
            && self.events <= MAX_BUFFER_EVENTS
            && self.epochs <= self.events
            && (self.epochs == 0) == (self.events == 0)
            && (self.events == 0) == self.unavailable.is_some()
            && !(self.omitted && self.events == 0)
            && self.underflow.is_none_or(|position| position < self.events)
            && self.overflow.is_none_or(|position| position < self.events)
    }

    /// Whether this check covers every event in its supported scope.
    #[must_use]
    pub fn complete(&self) -> bool {
        self.unavailable.is_none() && self.events != 0 && self.underflow.is_none()
    }

    /// Whether a supported model violation occurred, even in a stopped epoch.
    #[must_use]
    pub fn violation(&self) -> bool {
        self.underflow.is_some() || self.overflow.is_some()
    }

    /// Brief result for Jobs and imported reports.
    #[must_use]
    pub fn description(&self) -> String {
        if let Some(reason) = self.unavailable {
            return format!("Buffer check unavailable. {}", reason.description());
        }
        let mut text = format!(
            "Buffer check. {} events in {} clock {}.",
            self.events,
            self.epochs,
            if self.epochs == 1 { "epoch" } else { "epochs" }
        );
        if let Some(at) = self.underflow {
            let _ = write!(text, " Underflow at event {at}. The epoch stopped.");
        }
        if let Some(at) = self.overflow {
            let _ = write!(text, " Overflow at event {at}.");
        }
        if self.omitted {
            text.push_str(" The report leaves out its events to limit memory.");
        }
        text
    }
}
