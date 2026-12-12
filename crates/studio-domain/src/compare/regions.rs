// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Spatial correspondence on a verified output pair. Use the existing inspect
//! requests for both sides. Discard pending requests when the worker restarts.

mod cells;
mod geometry;

use thiserror::Error;

use super::headers::{
    HEADER_SCHEMA, HeaderEvidence, HeaderMatch, HeaderReport, HeaderRole, HeaderSource,
};
use super::{ComparisonSession, Compatibility, Position, Reference};
use crate::analysis::AnalysisFailure;
use crate::blocks::{
    BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockQuery, BlockRect,
    MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS,
};
use crate::identity::DecodeLayers;
use crate::job::ChromaLayout;
use crate::preview::SamplePlane;
use crate::protocol::{Command, Envelope, Event, PROTOCOL_VERSION};

pub use cells::{CellDifference, CoefficientComparison, CoefficientRequest};
pub use geometry::{Correspondence, Facts, Region, Relation};

/// Why Studio could not compare this selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RegionError {
    /// The output, sources or comparison policy changed.
    #[error("Select a matched output. Compare the coded headers again.")]
    Identity,
    /// There is no common visible grid for this selection.
    #[error("Select a valid rectangle and plane on pictures of the same size.")]
    Geometry,
    /// The reply belongs to another request or cannot prove its scope.
    #[error("Discard the block results. Check both sources and repeat the capture.")]
    Stale,
    /// The current inspection failed. Retain the document ID and the worker reason.
    #[error("The block capture failed for document {0} ({1:?}).")]
    Capture(u64, AnalysisFailure),
    /// The caller stopped the operation.
    #[error("The block comparison stopped.")]
    Cancelled,
    /// A coefficient query needs two unique, compatible transform regions.
    #[error("Select two complete transforms with the same geometry and compatible planes.")]
    Transform,
}

/// Requested level of structural detail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionKind {
    /// Partitions, coding blocks and resolved motion.
    Blocks,
    /// Transform geometry. Request coefficient arrays separately.
    Transforms,
}

/// Two captures bound to one pair of coded frames.
#[derive(Debug, Clone)]
pub struct RegionRequest {
    sources: [HeaderSource; 2],
    frames: [BlockFrame; 2],
    queries: [BlockQuery; 2],
    position: Position,
    region: BlockRect,
    plane: SamplePlane,
    kind: RegionKind,
    revision: String,
    common_depth: Option<u8>,
}

fn frame(header: &HeaderEvidence) -> BlockFrame {
    BlockFrame {
        coded_offset: header.entry.coded_offset,
        sequence_offset: header.entry.sequence_offset,
        layers: DecodeLayers {
            extended: header.obu.extended_layer_id.value,
            embedded: header.obu.embedded_layer_id.value,
            temporal: header.obu.temporal_layer_id.value,
        },
    }
}

impl RegionRequest {
    /// Bind the two verified coded header locations to the selected display row.
    /// The region uses luma coordinates for all planes.
    ///
    /// # Errors
    /// Rejects unpaired outputs, stale headers and incompatible spatial grids.
    pub fn new(
        session: &ComparisonSession,
        headers: &HeaderReport,
        position: Position,
        region: BlockRect,
        plane: SamplePlane,
        kind: RegionKind,
    ) -> Result<Self, RegionError> {
        let (Reference::Stream(input), Some(a), Some(b)) =
            (&session.setup.a, &headers.a, &headers.b)
        else {
            return Err(RegionError::Identity);
        };
        if headers.schema != HEADER_SCHEMA
            || headers.role != HeaderRole::Coded
            || !matches!(headers.result, HeaderMatch::Matched { .. })
            || headers.codec_revision != session.codec_revision
            || headers.basis != session.setup.basis
            || headers.grain != session.setup.grain
            || headers.sources[0].document == headers.sources[1].document
            || session.a.digest.as_ref() != Some(&headers.sources[0].digest)
            || session.b.digest.as_ref() != Some(&headers.sources[1].digest)
            || a.selection != input.selection
            || b.selection != session.setup.b.selection
            || !position.is_matched()
            || position.a != a.entry.output_ordinal
            || position.b != b.entry.output_ordinal
            || session
                .alignment()
                .ok()
                .and_then(|m| m.index_of(position))
                .is_none()
            || [a, b].into_iter().zip(&headers.sources).any(|(e, source)| {
                e.entry.coded_offset != e.obu.header.offset
                    || e.entry.coded_offset >= source.digest.bytes
                    || e.entry.sequence_offset > e.entry.coded_offset
            })
        {
            return Err(RegionError::Identity);
        }
        let (Some(left), Some(right)) = (session.a.domain, session.b.domain) else {
            return Err(RegionError::Geometry);
        };
        if !region.is_valid()
            || region.x + region.width > left.width
            || region.y + region.height > left.height
            || (left.width, left.height) != (right.width, right.height)
            || (plane != SamplePlane::Y
                && (left.chroma == ChromaLayout::Monochrome
                    || left.chroma != right.chroma
                    || left.chroma_position != right.chroma_position))
        {
            return Err(RegionError::Geometry);
        }
        let queries = [a, b].map(|header| BlockQuery {
            coded_offset: header.entry.coded_offset,
            selection: header.selection,
            kind: match kind {
                RegionKind::Blocks => BlockEvidenceKind::Structure,
                RegionKind::Transforms => BlockEvidenceKind::Transforms,
            },
            region: Some(region),
            detail: None,
            max_events: MAX_BLOCK_RECORDS,
            max_bytes: MAX_BLOCK_BYTES,
        });
        Ok(Self {
            sources: headers.sources.clone(),
            frames: [frame(a), frame(b)],
            queries,
            position,
            region,
            plane,
            kind,
            revision: headers.codec_revision.clone(),
            common_depth: matches!(session.compatibility(), Compatibility::Exact { .. })
                .then_some(left.bit_depth),
        })
    }

    /// Submit in A, B order. Cancel each pending request with its document and request ID.
    #[must_use]
    pub fn commands(&self) -> [Command; 2] {
        [0, 1].map(|i| Command::AnalysisBlocks {
            document: self.sources[i].document,
            query: self.queries[i],
        })
    }

    fn captures(
        &self,
        live: &[HeaderSource; 2],
        ids: [u64; 2],
        events: [Envelope<Event>; 2],
    ) -> Result<[Box<BlockEvidence>; 2], RegionError> {
        if live != &self.sources || ids[0] == ids[1] {
            return Err(RegionError::Stale);
        }
        let read = |i: usize, event: Envelope<Event>| {
            if event.protocol_version != PROTOCOL_VERSION || ids[i] != event.request_id {
                return Err(RegionError::Stale);
            }
            let evidence = match event.body {
                Event::AnalysisBlocksReady { document, evidence }
                    if document == live[i].document =>
                {
                    evidence
                }
                Event::AnalysisFailed { document, code, .. } if document == live[i].document => {
                    return Err(match code {
                        AnalysisFailure::Cancelled => RegionError::Cancelled,
                        _ => RegionError::Capture(document, code),
                    });
                }
                _ => return Err(RegionError::Stale),
            };
            if !evidence.matches(self.queries[i])
                || evidence.replayed_through > live[i].digest.bytes
                || evidence.frame.is_some_and(|f| f != self.frames[i])
            {
                return Err(RegionError::Stale);
            }
            if evidence.coverage == BlockCoverage::Cancelled {
                return Err(RegionError::Cancelled);
            }
            Ok(evidence)
        };
        let [a, b] = events;
        Ok([read(0, a)?, read(1, b)?])
    }

    /// Compare only the visible intersection with the requested region.
    ///
    /// # Errors
    /// Rejects stale generations, invalid replies and cancelled work.
    pub fn compare(
        &self,
        live: &[HeaderSource; 2],
        ids: [u64; 2],
        events: [Envelope<Event>; 2],
        stop: impl Fn() -> bool,
    ) -> Result<RegionReport, RegionError> {
        let captures = self.captures(live, ids, events)?;
        let regions = geometry::map(self, &captures, &stop)?;
        Ok(RegionReport {
            request: self.clone(),
            captures,
            regions,
        })
    }
}

/// A bounded map and the original evidence. No aggregate equality is inferred.
#[derive(Debug)]
pub struct RegionReport {
    request: RegionRequest,
    captures: [Box<BlockEvidence>; 2],
    regions: Vec<Region>,
}

impl RegionReport {
    /// Original block IDs, parents, frame layers and coverage in A, B order.
    #[must_use]
    pub fn captures(&self) -> [&BlockEvidence; 2] {
        self.captures.each_ref().map(Box::as_ref)
    }

    /// Matched output ordinals and selected plane.
    #[must_use]
    pub fn selection(&self) -> (Position, SamplePlane) {
        (self.request.position, self.request.plane)
    }

    /// Rectangles within each type of record. Partition nodes can nest.
    #[must_use]
    pub fn regions(&self) -> &[Region] {
        &self.regions
    }
}
