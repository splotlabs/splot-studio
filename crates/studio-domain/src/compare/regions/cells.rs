// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::{Correspondence, Facts, HeaderSource, RegionError, RegionReport, RegionRequest};
use crate::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockRect, BlockTransform,
};
use crate::protocol::{Command, Envelope, Event};

/// Replay of a selected transform pair. The two owners can have different IDs.
#[derive(Debug)]
pub struct CoefficientRequest {
    request: RegionRequest,
    luma: BlockRect,
    visible: Option<BlockRect>,
    depth: u8,
}

impl RegionReport {
    /// Select one unique pair with the same full transform geometry.
    ///
    /// # Errors
    /// Refuses partial, ambiguous and incompatible regions.
    pub fn coefficients(&self, index: usize) -> Result<CoefficientRequest, RegionError> {
        let region = self.regions.get(index).ok_or(RegionError::Transform)?;
        if !matches!(
            region.correspondence,
            Correspondence::Paired {
                facts: Facts::Transform,
                ..
            }
        ) {
            return Err(RegionError::Transform);
        }
        let mut request = self.request.clone();
        let depth = request.common_depth.ok_or(RegionError::Transform)?;
        let a = &self.captures[0].records[region.a.ok_or(RegionError::Transform)?];
        let b = &self.captures[1].records[region.b.ok_or(RegionError::Transform)?];
        let (BlockData::Transform { transform: x }, BlockData::Transform { transform: y }) =
            (&a.data, &b.data)
        else {
            return Err(RegionError::Transform);
        };
        if x.id.coded != y.id.coded || x.luma_coded != y.luma_coded || a.visible != b.visible {
            return Err(RegionError::Transform);
        }
        for (query, transform) in request.queries.iter_mut().zip([x, y]) {
            query.kind = BlockEvidenceKind::Coefficients;
            query.detail = Some(transform.id);
            query.max_events = 1;
            query.region = None;
        }
        Ok(CoefficientRequest {
            request,
            luma: x.luma_coded,
            visible: a.visible,
            depth,
        })
    }
}

/// Signed B minus A at one raster index. Widen both i32 inputs before subtraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellDifference {
    /// Index in both native grids, before scan ordering.
    pub raster: usize,
    /// Difference between quantized levels.
    pub quantized: i64,
    /// Difference between dequantizer outputs.
    pub dequantized: i64,
}

/// Coefficient comparison within a selected transform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoefficientComparison {
    /// Incomplete replay or missing levels, scan, scale or transform type.
    Unknown([BlockCoverage; 2]),
    /// No verified common transform basis or scale.
    Incompatible,
    /// All cells were comparable. Only the changed cells are listed.
    Compared {
        /// Number of columns in each grid.
        width: u8,
        /// Number of rows in each grid.
        height: u8,
        /// Exact changes in raster order.
        differences: Vec<CellDifference>,
    },
}

impl CoefficientRequest {
    /// Request the two native coefficient grids only on selection.
    #[must_use]
    pub fn commands(&self) -> [Command; 2] {
        self.request.commands()
    }

    fn transform<'a>(
        &self,
        capture: &'a BlockEvidence,
    ) -> Result<Option<&'a BlockTransform>, RegionError> {
        let [record] = capture.records.as_slice() else {
            return Ok(None);
        };
        let BlockData::Transform { transform } = &record.data else {
            return Err(RegionError::Stale);
        };
        if transform.luma_coded != self.luma
            || record.visible != self.visible
            || capture
                .coefficients
                .as_ref()
                .is_some_and(|c| c.codec_revision != self.request.revision)
        {
            return Err(RegionError::Stale);
        }
        Ok(Some(transform))
    }

    /// Compare only equal native transform domains, scans and scales.
    ///
    /// # Errors
    /// Rejects stale replies, mismatched transform locators and cancellation.
    pub fn compare(
        &self,
        live: &[HeaderSource; 2],
        ids: [u64; 2],
        events: [Envelope<Event>; 2],
        stop: impl Fn() -> bool,
    ) -> Result<CoefficientComparison, RegionError> {
        let [a, b] = self.request.captures(live, ids, events)?;
        if stop() {
            return Err(RegionError::Cancelled);
        }
        let unknown = CoefficientComparison::Unknown([a.coverage, b.coverage]);
        let (Some(x), Some(y), Some(left), Some(right)) = (
            self.transform(&a)?.and_then(|t| t.details.as_ref()),
            self.transform(&b)?.and_then(|t| t.details.as_ref()),
            a.coefficients.as_deref(),
            b.coefficients.as_deref(),
        ) else {
            return Ok(unknown);
        };
        let (Some(qx), Some(qy)) = (left.quantization, right.quantization) else {
            return Ok(unknown);
        };
        if x.plane_tx_type.is_none()
            || y.plane_tx_type.is_none()
            || left.scan.is_none()
            || right.scan.is_none()
        {
            return Ok(unknown);
        }
        if x != y
            || left.domain != right.domain
            || left.scan != right.scan
            || left.forward_scan != right.forward_scan
            || left.use_tcq != right.use_tcq
            || left.secondary != right.secondary
            || qx != qy
            || qx.bit_depth != self.depth
            || qx.matrix.is_some_and(|matrix| matrix.user_defined)
        {
            return Ok(CoefficientComparison::Incompatible);
        }
        let mut differences = Vec::new();
        for raster in 0..left.quantized.len() {
            if raster % usize::from(left.width) == 0 && stop() {
                return Err(RegionError::Cancelled);
            }
            let quantized = i64::from(right.quantized[raster]) - i64::from(left.quantized[raster]);
            let dequantized =
                i64::from(right.dequantized[raster]) - i64::from(left.dequantized[raster]);
            if quantized != 0 || dequantized != 0 {
                differences.push(CellDifference {
                    raster,
                    quantized,
                    dequantized,
                });
            }
        }
        Ok(CoefficientComparison::Compared {
            width: left.width,
            height: left.height,
            differences,
        })
    }
}
