// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pull one stage tile at a time. Each request replays the coded frame with
//! its dependencies. The tile limits the observation, not the decoder input.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{DecodeStage, MAX_STAGE_BYTES, STAGE_SIDE, StageSamples, StageScope, StageStatus};
use crate::analysis::SourceDigest;
use crate::blocks::{BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockQuery};
use crate::layers::LayerDecodeSelection;
use crate::preview::{SamplePlane, SampleRect};
use crate::protocol::Command;

/// Immutable identity of a stage region. Use the complete value and tile
/// index for cache lookups. Obtain frame and extent from a stage probe.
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
    /// Number of tiles in raster order. No allocation depends on this count.
    #[must_use]
    pub fn tile_count(&self) -> Option<u64> {
        let r = self.region;
        let e = self.extent;
        if r.width == 0
            || r.height == 0
            || r.x < e.x
            || r.y < e.y
            || r.x.checked_add(r.width)? > e.x.checked_add(e.width)?
            || r.y.checked_add(r.height)? > e.y.checked_add(e.height)?
            || !matches!(self.bit_depth, 8 | 10)
            || (self.stage == DecodeStage::Grain && !self.include_grain)
            || self.frame.coded_offset >= self.digest.bytes
        {
            return None;
        }
        Some(u64::from(r.width.div_ceil(STAGE_SIDE)) * u64::from(r.height.div_ceil(STAGE_SIDE)))
    }

    /// Returns the exact tile, including a short right or bottom edge.
    #[must_use]
    pub fn tile(&self, index: u64) -> Option<SampleRect> {
        if index >= self.tile_count()? {
            return None;
        }
        let r = self.region;
        let columns = u64::from(r.width.div_ceil(STAGE_SIDE));
        let dx = u32::try_from(index % columns).ok()? * STAGE_SIDE;
        let dy = u32::try_from(index / columns).ok()? * STAGE_SIDE;
        Some(SampleRect {
            x: r.x + dx,
            y: r.y + dy,
            width: STAGE_SIDE.min(r.width - dx),
            height: STAGE_SIDE.min(r.height - dy),
        })
    }
}

/// One independently addressable tile. Samples travel in the existing binary
/// block reply. A request ID ties that reply to this immutable selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageTile {
    /// Request the prediction operands for a one-sample region.
    pub explain: bool,
    /// Source, frame, stage and geometry.
    pub capture: StageRegion,
    /// Zero-based raster index relative to the requested rectangle.
    pub index: u64,
}

impl StageTile {
    /// Regular tiles use the stage budget. An explanation has a smaller, separate limit.
    #[must_use]
    pub fn query(&self) -> Option<BlockQuery> {
        let capture = &self.capture;
        let scope = StageScope {
            plane: capture.plane,
            include_grain: capture.include_grain,
            region: capture.tile(self.index)?,
        };
        let (kind, max_bytes) = if self.explain {
            if capture.stage != DecodeStage::Prediction
                || capture.include_grain
                || capture.region.width != 1
                || capture.region.height != 1
            {
                return None;
            }
            (
                BlockEvidenceKind::Prediction(scope),
                crate::blocks::MAX_PREDICTION_BYTES,
            )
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
    /// supply actual samples. Missing samples cannot complete a tile.
    ///
    /// # Errors
    /// Returns the capture status if the tile is incomplete or unavailable.
    /// Returns [`TileError::Mismatch`] for a different frame, query or sample domain.
    pub fn samples<'a>(&self, evidence: &'a BlockEvidence) -> Result<&'a StageSamples, TileError> {
        let query = self.query().ok_or(TileError::Mismatch)?;
        if !evidence.matches(query) || evidence.replayed_through > self.capture.digest.bytes {
            return Err(TileError::Mismatch);
        }
        if evidence
            .frame
            .is_some_and(|frame| frame != self.capture.frame)
        {
            return Err(TileError::Mismatch);
        }
        if evidence.coverage != BlockCoverage::Complete {
            return Err(TileError::Incomplete(evidence.coverage));
        }
        let [samples] = evidence.stages.as_slice() else {
            return Err(if evidence.stages.is_empty() {
                TileError::Unavailable(StageStatus::Uncaptured)
            } else {
                TileError::Mismatch
            });
        };
        if samples.stage != self.capture.stage
            || samples.bit_depth != self.capture.bit_depth
            || samples
                .plane_extent
                .is_some_and(|extent| extent != self.capture.extent)
        {
            return Err(TileError::Mismatch);
        }
        if samples.region.is_none() {
            return Err(TileError::Unavailable(samples.status));
        }
        if samples.region != self.capture.tile(self.index) {
            return Err(TileError::Mismatch);
        }
        Ok(samples)
    }
}

/// Reason a tile did not advance coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TileError {
    /// Another request or document generation.
    #[error("The stage tile belongs to another request.")]
    Stale,
    /// Invalid region, frame, domain, geometry or samples.
    #[error("The stage tile does not match the capture.")]
    Mismatch,
    /// The decoder stopped before it finished the request.
    #[error("Stage capture did not finish ({0:?}).")]
    Incomplete(BlockCoverage),
    /// The decoder supplied no samples for this stage.
    #[error("The stage has no captured samples ({0:?}).")]
    Unavailable(StageStatus),
}

/// Constant-space, single-flight raster traversal. Process each returned
/// tile before requesting the next. Drop or stop on worker or send failure.
#[derive(Debug)]
pub struct StageStream {
    capture: StageRegion,
    total: u64,
    completed: u64,
    last: Option<u64>,
    pending: bool,
    stopped: bool,
}

impl StageStream {
    /// Starts a traversal without allocating a tile list or any sample storage.
    #[must_use]
    pub fn new(capture: StageRegion) -> Option<Self> {
        Some(Self {
            total: capture.tile_count()?,
            capture,
            completed: 0,
            last: None,
            pending: false,
            stopped: false,
        })
    }

    /// Number of verified tiles, including any short edge tiles.
    #[must_use]
    pub const fn completed(&self) -> u64 {
        self.completed
    }

    /// True only after every tile supplied all its samples exactly once.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.completed == self.total
    }

    fn current(&self) -> StageTile {
        StageTile {
            explain: false,
            capture: self.capture.clone(),
            index: self.completed,
        }
    }

    /// Reserves the next tile for a fresh, increasing worker request ID.
    pub fn request(&mut self, id: u64) -> Option<Command> {
        if self.pending
            || self.stopped
            || self.is_complete()
            || self.last.is_some_and(|last| id <= last)
        {
            return None;
        }
        self.last = Some(id);
        self.pending = true;
        Some(Command::AnalysisStageTile {
            tile: Box::new(self.current()),
        })
    }

    /// Consumes the matching block reply. A late reply cannot change coverage.
    ///
    /// # Errors
    /// [`TileError::Stale`] leaves the current request pending. Any error
    /// from [`StageTile::samples`] stops the stream at the first missing tile.
    pub fn accept<'a>(
        &mut self,
        id: u64,
        document: u64,
        evidence: &'a BlockEvidence,
    ) -> Result<&'a StageSamples, TileError> {
        if !self.pending || self.last != Some(id) || document != self.capture.document {
            return Err(TileError::Stale);
        }
        self.pending = false;
        let result = self.current().samples(evidence);
        if result.is_ok() {
            self.completed += 1;
        } else {
            self.stopped = true;
        }
        result
    }

    /// Stops immediately and cancels any in-flight replay. Replies that race
    /// the cancellation cannot complete this stream.
    pub fn stop(&mut self) -> Option<Command> {
        self.stopped = true;
        if !std::mem::take(&mut self.pending) {
            return None;
        }
        Some(Command::AnalysisCancelBlocks {
            document: self.capture.document,
            blocks: self.last?,
        })
    }
}
