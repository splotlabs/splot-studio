// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A read-only independent range for one directly displayed base-layer output.

use serde::{Deserialize, Serialize};

use crate::analysis::SourceDigest;
use crate::export::ExportSampleFormat;
use crate::layers::LayerDecodeSelection;
use crate::references::ReferenceQuery;

/// Keep the entire answer inside one inspect message. Never truncate a range.
pub const MAX_RETAINED: usize = 128;

/// A complete temporal unit with one coded frame and one direct output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedUnit {
    /// Half-open source payload range, including the Annex B lengths.
    pub payload: std::ops::Range<u64>,
    /// Original IVF timestamp, absent for raw Annex B.
    pub pts: Option<u64>,
    /// File offset of the coded OBU header.
    pub coded: u64,
    /// OBU that displays this frame.
    pub display: u64,
    /// Candidate coded offsets in decoder order. Blocks can use fewer inputs.
    pub candidates: Vec<u64>,
}

/// Active display timing from the content interpretation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayTiming {
    /// Seconds per display tick as declared.
    pub tick: (u32, u32),
    /// Fixed interval when signaled.
    pub ticks_per_picture: Option<u64>,
}

/// Verified for the default operating point, layer zero, without film grain.
/// The last unit is the selected output. All previous units are retained context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractionPlan {
    /// Selected coded offset, policy and generation.
    pub query: ReferenceQuery,
    /// Identity of the complete immutable input.
    pub source: SourceDigest,
    /// Splot commit that verified this plan.
    pub codec_revision: String,
    /// Native sample format of the selected output.
    pub samples: ExportSampleFormat,
    /// Original zero-based unit, coded and output index of the independent start.
    pub first: u64,
    /// Sequence header offset in the first unit.
    pub sequence: u64,
    /// Active content interpretation OBU in the first unit.
    pub interpretation: Option<u64>,
    /// Seconds per IVF tick. Absent for raw Annex B.
    pub ivf_tick: Option<(u32, u32)>,
    /// Display timing independent of container timestamps.
    pub timing: Option<DisplayTiming>,
    /// Complete units from the independent start through the target.
    pub units: Vec<RetainedUnit>,
}

impl ExtractionPlan {
    /// The selected zero-based output in the source.
    #[must_use]
    pub fn last_index(&self) -> Option<u64> {
        self.first
            .checked_add(self.units.len().checked_sub(1)? as u64)
    }

    /// Check the wire result before showing the range as verified.
    #[must_use]
    pub fn matches(&self, query: ReferenceQuery, source: &SourceDigest) -> bool {
        let Some(first) = self.units.first() else {
            return false;
        };
        self.query == query
            && query.selection == LayerDecodeSelection::Default
            && &self.source == source
            && self.codec_revision.len() == 40
            && self.codec_revision.bytes().all(|b| b.is_ascii_hexdigit())
            && self.units.len() <= MAX_RETAINED
            && self.last_index().is_some()
            && matches!(self.samples.bit_depth, 8 | 10)
            && self
                .units
                .last()
                .is_some_and(|u| u.coded == query.coded_offset)
            && first.payload.contains(&self.sequence)
            && self.sequence < first.coded
            && self
                .interpretation
                .is_none_or(|ci| self.sequence < ci && ci < first.coded)
            && self.ivf_tick.is_none_or(|(n, d)| n > 0 && d > 0)
            && self.timing.is_none_or(|t| {
                self.interpretation.is_some()
                    && t.tick.0 > 0
                    && t.tick.1 > 0
                    && t.ticks_per_picture != Some(0)
            })
            && self.units.iter().enumerate().all(|(i, unit)| {
                unit.payload.end <= source.bytes
                    && unit.payload.contains(&unit.coded)
                    && unit.display == unit.coded
                    && unit.pts.is_some() == self.ivf_tick.is_some()
                    && (i == 0
                        || self.units[i - 1]
                            .payload
                            .end
                            .checked_add(if unit.pts.is_some() { 12 } else { 0 })
                            == Some(unit.payload.start))
                    && unit.candidates.len() <= 8
                    && unit.candidates.iter().all(|offset| {
                        self.units[..i]
                            .binary_search_by_key(offset, |prev| prev.coded)
                            .is_ok()
                    })
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Envelope, Event, ProtocolError, write_inspect_event};

    #[test]
    fn largest_preview_fits_one_message() -> Result<(), ProtocolError> {
        let query = ReferenceQuery {
            coded_offset: u64::MAX,
            generation: u64::MAX,
            selection: LayerDecodeSelection::Default,
        };
        let plan = ExtractionPlan {
            query,
            source: SourceDigest {
                sha256: "f".repeat(64),
                bytes: u64::MAX,
            },
            codec_revision: "a".repeat(40),
            samples: ExportSampleFormat {
                bit_depth: 10,
                chroma: crate::job::ChromaLayout::Yuv420,
            },
            first: u64::MAX,
            sequence: u64::MAX,
            interpretation: Some(u64::MAX),
            ivf_tick: Some((u32::MAX, u32::MAX)),
            timing: Some(DisplayTiming {
                tick: (u32::MAX, u32::MAX),
                ticks_per_picture: Some(u64::MAX),
            }),
            units: vec![
                RetainedUnit {
                    payload: u64::MAX..u64::MAX,
                    pts: Some(u64::MAX),
                    coded: u64::MAX,
                    display: u64::MAX,
                    candidates: vec![u64::MAX; 8]
                };
                MAX_RETAINED
            ],
        };
        assert!(!plan.matches(query, &plan.source));
        write_inspect_event(
            &mut Vec::new(),
            &Envelope::new(
                u64::MAX,
                Event::AnalysisExtractionReady {
                    document: u64::MAX,
                    plan: Box::new(plan),
                },
            ),
        )
    }
}
