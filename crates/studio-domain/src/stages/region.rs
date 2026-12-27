// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One region of a plane at one stage. A request replays the coded frame with
//! its dependencies. The region limits the observation, not the decoder input.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{DecodeStage, MAX_STAGE_BYTES, StageSamples, StageScope, StageStatus};
use crate::analysis::SourceDigest;
use crate::blocks::{BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockQuery};
use crate::layers::LayerDecodeSelection;
use crate::preview::{SamplePlane, SampleRect};

/// Immutable identity of a stage region. Use the complete value for cache
/// lookups. Obtain frame and extent from a stage probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageRegion {
    /// Open document generation.
    pub document: u64,
    /// Indexed source bytes, including the prefix length.
    pub digest: SourceDigest,
    /// Exact worker codec revision.
    pub codec_revision: String,
    /// Coded OBU, sequence and actual layers.
    pub frame: BlockFrame,
    /// Operating point for replay.
    pub selection: LayerDecodeSelection,
    /// Native plane.
    pub plane: SamplePlane,
    /// Selected boundary. Residuals are signed. All values use one native
    /// sample unit per integer step, with no display gain or rescaling.
    pub stage: DecodeStage,
    /// Allow presentation grain on a direct output.
    pub include_grain: bool,
    /// Native sample depth.
    pub bit_depth: u8,
    /// Visible extent at this boundary, in plane coordinates.
    pub extent: SampleRect,
    /// Exact requested rectangle within the extent.
    pub region: SampleRect,
}

impl StageRegion {
    fn scope(&self) -> StageScope {
        StageScope {
            plane: self.plane,
            include_grain: self.include_grain,
            region: self.region,
        }
    }

    /// Checks the geometry, the sample domain and the capture limit.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let (r, e) = (self.region, self.extent);
        let inside = |at: u32, count: u32, first: u32, extent: u32| {
            at >= first && u64::from(at) + u64::from(count) <= u64::from(first) + u64::from(extent)
        };
        self.scope().is_valid()
            && inside(r.x, r.width, e.x, e.width)
            && inside(r.y, r.height, e.y, e.height)
            && matches!(self.bit_depth, 8 | 10)
            && (self.stage != DecodeStage::Grain || self.include_grain)
            && self.frame.coded_offset < self.digest.bytes
    }
}

/// One capture. Samples travel in the existing binary block reply. A request
/// ID ties that reply to this immutable selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageRequest {
    /// Request the operation operands for a one-sample region.
    pub explain: bool,
    /// Source, frame, stage and geometry.
    pub capture: StageRegion,
}

impl StageRequest {
    /// A capture uses the stage budget. An explanation has a smaller, separate limit.
    #[must_use]
    pub fn query(&self) -> Option<BlockQuery> {
        let capture = &self.capture;
        if !capture.is_valid() {
            return None;
        }
        let scope = capture.scope();
        let (kind, max_bytes) = if self.explain {
            let budget = crate::blocks::operation_budget(capture.stage, capture.plane);
            if budget == 0
                || capture.include_grain
                || capture.region.width != 1
                || capture.region.height != 1
            {
                return None;
            }
            (BlockEvidenceKind::Explain(scope, capture.stage), budget)
        } else {
            (BlockEvidenceKind::Stages(scope), MAX_STAGE_BYTES)
        };
        Some(BlockQuery {
            coded_offset: capture.frame.coded_offset,
            selection: capture.selection,
            kind,
            region: None,
            detail: None,
            max_events: 1,
            max_bytes,
        })
    }

    /// Checks exact geometry and provenance. A skipped filter may still
    /// supply actual samples. Missing samples cannot complete a capture.
    ///
    /// # Errors
    /// Returns the capture status if the samples are incomplete or unavailable.
    /// Returns [`StageError::Mismatch`] for a different frame, query or sample domain.
    pub fn samples<'a>(&self, evidence: &'a BlockEvidence) -> Result<&'a StageSamples, StageError> {
        let query = self.query().ok_or(StageError::Mismatch)?;
        if !evidence.matches(query) || evidence.replayed_through > self.capture.digest.bytes {
            return Err(StageError::Mismatch);
        }
        if evidence
            .frame
            .is_some_and(|frame| frame != self.capture.frame)
        {
            return Err(StageError::Mismatch);
        }
        if evidence.coverage != BlockCoverage::Complete {
            return Err(StageError::Incomplete(evidence.coverage));
        }
        let [samples] = evidence.stages.as_slice() else {
            return Err(if evidence.stages.is_empty() {
                StageError::Unavailable(StageStatus::Uncaptured)
            } else {
                StageError::Mismatch
            });
        };
        if samples.stage != self.capture.stage
            || samples.bit_depth != self.capture.bit_depth
            || samples
                .plane_extent
                .is_some_and(|extent| extent != self.capture.extent)
        {
            return Err(StageError::Mismatch);
        }
        if samples.region.is_none() {
            return Err(StageError::Unavailable(samples.status));
        }
        if samples.region != Some(self.capture.region) {
            return Err(StageError::Mismatch);
        }
        Ok(samples)
    }
}

/// Reason that a capture has no samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StageError {
    /// Invalid region, frame, domain, geometry or samples.
    #[error("The stage samples do not match the capture.")]
    Mismatch,
    /// The decoder stopped before it finished the request.
    #[error("Stage capture did not finish ({0:?}).")]
    Incomplete(BlockCoverage),
    /// The decoder supplied no samples for this stage.
    #[error("The stage has no captured samples ({0:?}).")]
    Unavailable(StageStatus),
}
