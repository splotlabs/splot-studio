// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use serde::{Deserialize, Serialize};

use super::{SampleOperand, SampleOperation};
use crate::preview::SamplePlane;
use crate::stages::{StageSamples, StageScope, StageStatus};

/// Input to luma reconstruction. A transformed zero differs from a skipped transform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResidualInput {
    /// No inverse transform.
    Skipped,
    /// Signed transform output in native units.
    Applied {
        /// The wire carries this sample after the prediction.
        #[serde(skip)]
        value: i32,
    },
}

/// Local CCSO decision for one destination sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CcsoBranch {
    /// CCSO was off for this plane.
    PlaneDisabled,
    /// The plane was active but this unit was off.
    UnitDisabled,
    /// Observed lookup, including zero offsets.
    Applied(CcsoLookup),
}

/// A recorded edge lookup. All three luma samples precede CDEF.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CcsoLookup {
    /// Horizontal and vertical subsampling of the destination relative to luma.
    pub subsampling: [bool; 2],
    /// Center, first tap and second tap after edge extension.
    pub luma: [SampleOperand; 3],
    /// Number of low bits discarded for the band.
    pub band_shift: u8,
    /// Number of bands per class pair.
    pub bands: u8,
    /// Number of classes per edge.
    pub intervals: u8,
    /// Threshold in native luma units.
    pub quant_step: i32,
    /// Actual lookup index in class, class, band order.
    pub index: u8,
    /// Scaled signed offset in destination units.
    pub offset: i8,
}

impl CcsoBranch {
    pub(super) fn valid_layout(self, scope: StageScope, depth: u8, status: StageStatus) -> bool {
        if status != StageStatus::Applied {
            return status == StageStatus::Skipped && self == Self::PlaneDisabled;
        }
        let Self::Applied(table) = self else {
            return self == Self::UnitDisabled;
        };
        let [center, a, b] = table.luma;
        let [sx, sy] = table.subsampling;
        let aligned = |luma, point: u32, subsampled| {
            point.checked_mul(if subsampled { 2 } else { 1 }) == Some(luma)
        };
        // A tap can read padding outside the visible extent.
        matches!(depth, 8 | 10)
            && (!sy || sx)
            && (scope.plane != SamplePlane::Y || !sx)
            && aligned(center.x, scope.region.x, sx)
            && aligned(center.y, scope.region.y, sy)
            && [a, b]
                .iter()
                .all(|t| t.x.abs_diff(center.x) <= 2 && t.y.abs_diff(center.y) <= 1)
            && (2..=3).contains(&table.intervals)
            && (1..=8).contains(&table.bands)
            && table.band_shift <= depth
            && 1_u16 << (depth - table.band_shift) == u16::from(table.bands)
            && table.index < table.intervals * table.intervals * table.bands
            && (0..=256).contains(&table.quant_step)
            && (-40..=28).contains(&table.offset)
    }
}

impl CcsoLookup {
    /// Unpack the two recorded edge classes and the band from a validated lookup.
    #[must_use]
    pub fn classes(self) -> Option<([u8; 2], u8)> {
        let pair = self.index.checked_div(self.bands)?;
        let first = pair.checked_div(self.intervals)?;
        (first < self.intervals)
            .then_some(([first, pair % self.intervals], self.index % self.bands))
    }

    // Check the recorded index against the binary operands. The decoder owns
    // the offset table and supplies the actual offset and output sample.
    fn agrees(self, limit: u16) -> bool {
        let [center, a, b] = self.luma;
        let Some((classes, band)) = self.classes() else {
            return false;
        };
        self.luma.iter().all(|s| s.value < limit)
            && center.value >> self.band_shift == u16::from(band)
            && [a, b].into_iter().zip(classes).all(|(tap, class)| {
                let difference = i32::from(tap.value) - i32::from(center.value);
                match class {
                    0 => difference < -self.quant_step,
                    1 => {
                        difference >= -self.quant_step
                            && (self.intervals == 2 || difference <= self.quant_step)
                    }
                    2 => difference > self.quant_step,
                    _ => false,
                }
            })
    }
}

impl SampleOperation {
    // Called after stage_lengths has checked the layout and depth.
    pub(super) fn valid_calculation(&self, stage: &StageSamples) -> bool {
        let limit = 1_u16 << stage.bit_depth;
        let (sample, delta) = match *self {
            Self::Reconstruction {
                prediction,
                residual,
            } => (
                prediction,
                match residual {
                    ResidualInput::Skipped => 0,
                    ResidualInput::Applied { value } => value,
                },
            ),
            Self::Ccso { input, branch } => (
                input,
                match branch {
                    CcsoBranch::Applied(t) if t.agrees(limit) => i32::from(t.offset),
                    CcsoBranch::Applied(_) => return false,
                    CcsoBranch::PlaneDisabled | CcsoBranch::UnitDisabled => 0,
                },
            ),
            _ => return false,
        };
        sample < limit
            && i32::from(sample)
                .checked_add(delta)
                .is_some_and(|sum| stage.samples == [sum.clamp(0, i32::from(limit - 1))])
    }
}
