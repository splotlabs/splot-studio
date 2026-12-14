// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Reference reads for one native prediction sample in a coded frame.

use serde::{Deserialize, Serialize};

use super::{BlockCoverage, BlockEvidence, BlockVector};
use crate::preview::SampleRect;
use crate::stages::{DecodeStage, StageScope, StageStatus};

/// Decoder storage budget for one operation, up to 64 reads and the stage samples.
pub const MAX_PREDICTION_BYTES: u32 = 2048;

/// A native plane coordinate after edge extension. The value follows the stage in binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionOperand {
    /// Column in the reference plane.
    pub x: u32,
    /// Row in the reference plane.
    pub y: u32,
    /// Unscaled reconstructed value.
    #[serde(skip)]
    pub value: u16,
}

/// Operation observed by Splot. The result is the accompanying prediction stage sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PredictionOperation {
    /// Single left edge, in increasing row order.
    DcLeft {
        /// Round2 shift for the sum.
        shift: u8,
    },
    /// Single upper edge, in increasing column order.
    DcAbove {
        /// Round2 shift for the sum.
        shift: u8,
    },
    /// Horizontal subpixel interpolation on one unscaled reference.
    Horizontal {
        /// Reference list index in this coded frame.
        list_index: u8,
        /// Input buffer slot for that list entry.
        slot: u32,
        /// Displacement in eighths of a luma sample.
        vector: BlockVector,
        /// Signalled filter before small-block adjustments.
        interpolation: String,
        /// First tap for the top left output before edge extension.
        origin: [i32; 2],
        /// Horizontal phase in sixteenths of a plane sample.
        phase: u8,
        /// Active horizontal coefficients with seven fractional bits.
        weights: Vec<i32>,
        /// Round2 shifts for the dot product and the vertical identity pass.
        shifts: [u32; 2],
    },
}

/// Input side of one complete observation, in decoder read order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredictionEvidence {
    /// Prediction unit in the native plane.
    pub block: SampleRect,
    /// Exact operation and precision.
    pub operation: PredictionOperation,
    /// All reference reads, including repeated border values.
    pub operands: Vec<PredictionOperand>,
}

impl BlockEvidence {
    pub(super) fn valid_prediction(&self, scope: StageScope) -> bool {
        if self.coverage != BlockCoverage::Complete {
            return self.prediction.is_none() && self.stages.is_empty();
        }
        let (Some(p), [stage]) = (self.prediction.as_deref(), self.stages.as_slice()) else {
            return false;
        };
        let Some(extent) = stage.plane_extent else {
            return false;
        };
        self.frame.is_some()
            && stage.stage == DecodeStage::Prediction
            && stage.status == StageStatus::Applied
            && stage.region == Some(scope.region)
            && stage.length(scope) == Some(1)
            && (1..=64).contains(&p.operands.len())
            && 4 + p.operands.len() * 2 <= self.query.max_bytes as usize
            && p.operands.iter().all(|o| o.value < 1 << stage.bit_depth)
            && p.valid_geometry(scope.region, extent)
    }
}

impl PredictionEvidence {
    fn valid_geometry(&self, point: SampleRect, extent: SampleRect) -> bool {
        let b = self.block;
        let (Some(right), Some(bottom)) = (b.x.checked_add(b.width), b.y.checked_add(b.height))
        else {
            return false;
        };
        if !(b.x..right).contains(&point.x) || !(b.y..bottom).contains(&point.y) {
            return false;
        }
        let n = self.operands.len();
        match &self.operation {
            PredictionOperation::DcLeft { shift } => {
                valid_edge(n, *shift, b.height)
                    && b.x > 0
                    && self
                        .operands
                        .iter()
                        .zip(b.y..bottom)
                        .all(|(o, y)| o.x == b.x - 1 && o.y == y)
            }
            PredictionOperation::DcAbove { shift } => {
                valid_edge(n, *shift, b.width)
                    && b.y > 0
                    && self
                        .operands
                        .iter()
                        .zip(b.x..right)
                        .all(|(o, x)| o.x == x && o.y == b.y - 1)
            }
            PredictionOperation::Horizontal {
                list_index,
                slot,
                interpolation,
                origin,
                phase,
                weights,
                shifts,
                ..
            } => {
                *list_index < 7
                    && *slot < 16
                    && matches!(
                        interpolation.as_str(),
                        "EightTap" | "EightTapSmooth" | "EightTapSharp" | "Bilinear"
                    )
                    && (1..16).contains(phase)
                    && *shifts == [3, 11]
                    && matches!(n, 2 | 4 | 6 | 8)
                    && weights.len() == n
                    && weights.iter().all(|w| (-128..=128).contains(w))
                    && weights.iter().sum::<i32>() == 128
                    && self.valid_taps(point, extent, *origin)
            }
        }
    }

    fn valid_taps(&self, point: SampleRect, extent: SampleRect, origin: [i32; 2]) -> bool {
        // Stage length validation guarantees a nonempty extent with representable edges.
        let x = i64::from(origin[0]) + i64::from(point.x - self.block.x);
        let y = i64::from(origin[1]) + i64::from(point.y - self.block.y);
        let row = y.clamp(i64::from(extent.y), i64::from(extent.y + extent.height - 1));
        self.operands.iter().zip(x..).all(|(o, col)| {
            i64::from(o.y) == row
                && i64::from(o.x)
                    == col.clamp(i64::from(extent.x), i64::from(extent.x + extent.width - 1))
        }) && self
            .operands
            .windows(2)
            .all(|pair| pair[0].x != pair[1].x || pair[0].value == pair[1].value)
    }
}

fn valid_edge(count: usize, shift: u8, size: u32) -> bool {
    (2..=6).contains(&shift) && count == 1 << shift && size == 1 << shift
}
