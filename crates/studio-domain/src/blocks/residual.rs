// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One native luma sample after the primary inverse DCT.

use serde::{Deserialize, Serialize};

use super::{BlockCoefficientQuantization, coefficients::valid_scan};
use crate::preview::SampleRect;

/// Signed inputs and row results in the decoder's integer precision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DctEvidence {
    /// Native transform area, including any padding.
    pub block: SampleRect,
    /// Effective inverse quantizer values. This branch has no matrix.
    pub quantization: BlockCoefficientQuantization,
    /// Trellis-coded quantization was active.
    pub use_tcq: bool,
    /// Coded prefix length in scan order.
    pub eob: u16,
    /// Raster offset at each scan position.
    pub scan: Vec<u16>,
    /// Decoded levels and dequantized values before rectangular scaling, in raster order.
    pub coefficients: Vec<[i32; 2]>,
    /// The decoder scaled the dequantized values before the row pass.
    pub rescale: bool,
    /// Horizontal weights at the selected column.
    pub horizontal: Vec<i32>,
    /// Signed clipped row outputs and vertical weights at the selected row.
    pub vertical: Vec<[i32; 2]>,
    /// Round2 shifts for the row and column passes.
    pub shifts: [u8; 2],
}

impl DctEvidence {
    pub(super) fn valid(&self, depth: u8, budget: usize) -> bool {
        let w = self.block.width as usize;
        let h = self.block.height as usize;
        if !matches!(w, 4 | 8 | 16 | 32) || !matches!(h, 4 | 8 | 16 | 32) {
            return false;
        }
        let count = w * h;
        let q = self.quantization;
        let bound = match depth {
            8 | 10 => 1 << (depth + 7),
            _ => return false,
        };
        let eob = usize::from(self.eob);
        let weight = |v: i32| (-128..=128).contains(&v);
        4 + count * 8 + w * 4 + h * 8 <= budget
            && q.bit_depth == depth
            && q.matrix.is_none()
            && q.dc_quant > 0
            && q.ac_quant > 0
            && q.denominator.is_power_of_two()
            && matches!(self.shifts, [7, 10 | 11] | [6, 12 | 13])
            && self.horizontal.len() == w
            && self.horizontal.iter().all(|&x| weight(x))
            && self.vertical.len() == h
            && self
                .vertical
                .iter()
                .all(|&[row, y]| weight(y) && (-bound..bound).contains(&row))
            && self.coefficients.len() == count
            && self
                .coefficients
                .iter()
                .all(|&[level, dq]| (-bound..bound).contains(&dq) && (level != 0 || dq == 0))
            && (1..=count).contains(&eob)
            && valid_scan(&self.scan, count)
            && self.scan[0] == 0
            && self.coefficients[usize::from(self.scan[eob - 1])][0] != 0
            && self.scan[eob..]
                .iter()
                .all(|&i| self.coefficients[usize::from(i)] == [0, 0])
    }
}
