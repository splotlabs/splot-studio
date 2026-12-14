// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Observed operands for one native sample in a coded frame.

use serde::{Deserialize, Serialize};

use super::{BlockCoverage, BlockEvidence, BlockVector, CcsoBranch, DctEvidence, ResidualInput};
use crate::preview::{SamplePlane, SampleRect};
use crate::stages::{DecodeStage, StageScope, StageStatus};

/// Decoder storage budget for one operation, up to 64 reads and the stage samples.
pub const MAX_PREDICTION_BYTES: u32 = 2048;

/// A native plane coordinate after edge extension. The value follows the stage in binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleOperand {
    /// Column in the source plane.
    pub x: u32,
    /// Row in the source plane.
    pub y: u32,
    /// Unscaled native value.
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
    pub operands: Vec<SampleOperand>,
}

/// A complete operation on one stage sample. The result travels in the binary stage payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SampleOperation {
    /// Actual prediction inputs.
    Prediction(PredictionEvidence),
    /// Luma region with no residual transform.
    SkippedResidual {
        /// Full native rectangle including any padding.
        block: SampleRect,
    },
    /// Primary inverse DCT on luma.
    Dct(DctEvidence),
    /// Luma addition before loop filters.
    Reconstruction {
        /// Sample before residual addition.
        #[serde(skip)]
        prediction: u16,
        /// Actual residual path.
        residual: ResidualInput,
    },
    /// Cross-component sample offset before restoration.
    Ccso {
        /// Destination sample after CDEF.
        #[serde(skip)]
        input: u16,
        /// Local branch, independent of the stripe status.
        branch: CcsoBranch,
    },
}

// A calculation stores the nine stage samples inline with one fixed operation.
const CALCULATION_BYTES: u32 = 9 * 4;

/// Maximum decoder sample storage in bytes. Zero means the operation is unsupported.
#[must_use]
pub const fn operation_budget(stage: DecodeStage, plane: SamplePlane) -> u32 {
    match (stage, plane) {
        (DecodeStage::Prediction, _) => MAX_PREDICTION_BYTES,
        // Splot borrows a static scan. It charges the 32 × 32 grid of signed
        // pairs, 32 weights, 32 row pairs and nine stage samples.
        (DecodeStage::Residual, SamplePlane::Y) => 8192 + 128 + 256 + CALCULATION_BYTES,
        (DecodeStage::Reconstruction, SamplePlane::Y) | (DecodeStage::Ccso, _) => CALCULATION_BYTES,
        _ => 0,
    }
}

impl BlockEvidence {
    /// Reference reads exist only for a complete prediction operation.
    #[must_use]
    pub fn prediction(&self) -> Option<&PredictionEvidence> {
        match self.operation.as_deref()? {
            SampleOperation::Prediction(p) => Some(p),
            _ => None,
        }
    }

    /// Stable within the source digest, codec revision and operating point.
    #[must_use]
    pub fn operation_id(&self) -> Option<String> {
        let super::BlockEvidenceKind::Explain(scope, _) = self.query.kind else {
            return None;
        };
        let (stage, branch) = match self.operation.as_deref()? {
            SampleOperation::Prediction(p) => (
                "prediction",
                match p.operation {
                    PredictionOperation::DcLeft { .. } => "dc-left",
                    PredictionOperation::DcAbove { .. } => "dc-above",
                    PredictionOperation::Horizontal { .. } => "horizontal",
                },
            ),
            SampleOperation::SkippedResidual { .. } => ("residual", "skipped"),
            SampleOperation::Dct(_) => ("residual", "dct-dct"),
            SampleOperation::Reconstruction { residual, .. } => (
                "reconstruction",
                match residual {
                    ResidualInput::Skipped => "prediction-only",
                    ResidualInput::Applied { .. } => "add",
                },
            ),
            SampleOperation::Ccso { branch, .. } => (
                "ccso",
                match branch {
                    CcsoBranch::PlaneDisabled => "plane-disabled",
                    CcsoBranch::UnitDisabled => "unit-disabled",
                    CcsoBranch::Applied(_) => "edge",
                },
            ),
        };
        Some(format!(
            "{stage}/{}/{:?}/{}/{}/{branch}",
            self.frame?.coded_offset, scope.plane, scope.region.x, scope.region.y
        ))
    }

    pub(super) fn valid_result(&self) -> bool {
        match self.operation.as_deref() {
            Some(SampleOperation::SkippedResidual { .. }) => {
                matches!(self.stages.as_slice(), [s] if s.samples == [0])
            }
            Some(SampleOperation::Dct(_)) => {
                matches!(self.stages.as_slice(), [s] if matches!(s.bit_depth, 8 | 10)
                && matches!(s.samples.as_slice(), [v] if (-(1 << s.bit_depth)..(1 << s.bit_depth)).contains(v)))
            }
            Some(op @ (SampleOperation::Reconstruction { .. } | SampleOperation::Ccso { .. })) => {
                matches!(self.stages.as_slice(), [s] if op.valid_calculation(s))
            }
            _ => true,
        }
    }

    pub(super) fn valid_operation(&self, scope: StageScope, requested: DecodeStage) -> bool {
        if self.coverage != BlockCoverage::Complete {
            return self.operation.is_none() && self.stages.is_empty();
        }
        let (Some(operation), [stage]) = (self.operation.as_deref(), self.stages.as_slice()) else {
            return false;
        };
        let Some(extent) = stage.plane_extent else {
            return false;
        };
        if self.frame.is_none()
            || stage.stage != requested
            || stage.region != Some(scope.region)
            || stage.length(scope) != Some(1)
        {
            return false;
        }
        let budget = self.query.max_bytes as usize;
        match (operation, requested, stage.status) {
            (
                SampleOperation::Reconstruction { .. },
                DecodeStage::Reconstruction,
                StageStatus::Applied,
            ) => self.query.max_bytes == CALCULATION_BYTES,
            (SampleOperation::Ccso { branch, .. }, DecodeStage::Ccso, status) => {
                self.query.max_bytes == CALCULATION_BYTES
                    && branch.valid_layout(scope, stage.bit_depth, status)
            }
            (
                SampleOperation::SkippedResidual { block },
                DecodeStage::Residual,
                StageStatus::Skipped,
            ) => contains(*block, scope.region),
            (SampleOperation::Dct(d), DecodeStage::Residual, StageStatus::Applied) => {
                contains(d.block, scope.region) && d.valid(stage.bit_depth, budget)
            }
            (SampleOperation::Prediction(p), DecodeStage::Prediction, StageStatus::Applied) => {
                (1..=64).contains(&p.operands.len())
                    && 4 + p.operands.len() * 2 <= budget
                    && p.operands.iter().all(|o| {
                        u16::try_from(o.x).is_ok()
                            && u16::try_from(o.y).is_ok()
                            && o.value < 1 << stage.bit_depth
                    })
                    && p.valid_geometry(scope.region, extent)
            }
            _ => false,
        }
    }
}

fn contains(block: SampleRect, point: SampleRect) -> bool {
    block
        .x
        .checked_add(block.width)
        .is_some_and(|end| (block.x..end).contains(&point.x))
        && block
            .y
            .checked_add(block.height)
            .is_some_and(|end| (block.y..end).contains(&point.y))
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
        // Splot reports actual storage coordinates, including padding outside the
        // visible crop. The last tap is the furthest read on this row. Validate
        // the complete sequence against the smallest bounds consistent with both
        // the observed reads and the visible extent. Never crop reference reads.
        let Some(last) = self.operands.last() else {
            return false;
        };
        let right = last.x.max(extent.x + extent.width - 1);
        let bottom = last.y.max(extent.y + extent.height - 1);
        let x = i64::from(origin[0]) + i64::from(point.x - self.block.x);
        let y = i64::from(origin[1]) + i64::from(point.y - self.block.y);
        let row = y.clamp(0, i64::from(bottom));
        self.operands.iter().zip(x..).all(|(o, col)| {
            i64::from(o.y) == row && i64::from(o.x) == col.clamp(0, i64::from(right))
        }) && self
            .operands
            .windows(2)
            .all(|pair| pair[0].x != pair[1].x || pair[0].value == pair[1].value)
    }
}

fn valid_edge(count: usize, shift: u8, size: u32) -> bool {
    (2..=6).contains(&shift) && count == 1 << shift && size == 1 << shift
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_taps_can_extend_past_the_crop_on_both_axes() {
        // Wire example with a 270 × 69 crop in 272 × 72 storage. A run
        // ends at storage column 271 and repeats its value after clipping.
        let extent = SampleRect {
            x: 0,
            y: 0,
            width: 270,
            height: 69,
        };
        let point = SampleRect {
            x: 269,
            y: 68,
            width: 1,
            height: 1,
        };
        let mut p = PredictionEvidence {
            block: SampleRect {
                x: 264,
                y: 64,
                width: 8,
                height: 8,
            },
            operation: PredictionOperation::Horizontal {
                list_index: 0,
                slot: 1,
                vector: BlockVector { col: 4, row: 40 },
                interpolation: "EightTapSharp".into(),
                origin: [261, 69],
                phase: 8,
                weights: vec![-4, 12, -24, 80, 80, -24, 12, -4],
                shifts: [3, 11],
            },
            operands: [266, 267, 268, 269, 270, 271, 271, 271]
                .map(|x| SampleOperand {
                    x,
                    y: 71,
                    value: 100,
                })
                .to_vec(),
        };
        assert!(p.valid_geometry(point, extent));
        p.operands[6].value = 101;
        assert!(!p.valid_geometry(point, extent));
        p.operands[6].value = 100;
        p.operands[4].x = 269;
        assert!(!p.valid_geometry(point, extent));
        p.operands[4].x = 270;
        p.operands[0].y = 68;
        assert!(!p.valid_geometry(point, extent));
    }
}
