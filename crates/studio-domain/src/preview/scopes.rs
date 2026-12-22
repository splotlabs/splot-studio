// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Native plane measurements in visible sample coordinates.

use super::{DocumentPictureInfo, GrainPolicy, OutputEvent, SamplePlane, SampleRect};
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

/// Keep even a page of 10-bit extrema with 1024 counts below the IPC limit.
pub const PAGE_COLUMNS: usize = 2048;
/// Maximum number of columns retained for one completed measurement.
pub const MAX_COLUMNS: u32 = 65_536;

/// Identity and area of one complete native measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeQuery {
    /// Displayed output and its coding context.
    pub output: OutputEvent,
    /// Expected geometry and color declarations.
    pub info: DocumentPictureInfo,
    /// Match the visible picture.
    pub grain: GrainPolicy,
    /// Measured plane.
    pub plane: SamplePlane,
    /// Zero-based origin relative to the visible plane.
    pub region: SampleRect,
}

impl ScopeQuery {
    /// H.273 digital coding range. Do not infer the range from a transfer code.
    #[must_use]
    pub fn nominal(&self) -> Option<RangeInclusive<u16>> {
        let color = self.info.color?;
        let shift = match self.info.bit_depth {
            8 => 0,
            10 => 2,
            _ => return None,
        };
        if color.full_range {
            return Some(0..=(256 << shift) - 1);
        }
        let high = match (self.plane, color.matrix) {
            (SamplePlane::Y, _) | (_, 0) => 235,
            (_, 1 | 4..=7 | 9..=14) => 240,
            _ => return None,
        };
        Some((16 << shift)..=(high << shift))
    }
}

/// A complete measurement of one rectangle. Each sample has weight one.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalScope {
    /// HDR declarations at this output's display OBU, on the first page only.
    /// None means the worker could not establish the metadata context.
    pub hdr: Option<Box<crate::layers::LayerRow>>,
    /// Counts indexed by the original 8-bit or 10-bit code.
    pub histogram: Vec<u32>,
    /// Minimum and maximum code for each column, from the left edge.
    pub columns: Vec<[u16; 2]>,
}

impl SignalScope {
    /// Counts below and above an inclusive nominal range. An invalid range
    /// has no counts. No color interpretation is inferred from the samples.
    #[must_use]
    pub fn outside(&self, nominal: RangeInclusive<u16>) -> Option<[u64; 2]> {
        let low = usize::from(*nominal.start());
        let high = usize::from(*nominal.end());
        if low > high || high >= self.histogram.len() {
            return None;
        }
        Some([
            self.histogram[..low].iter().copied().map(u64::from).sum(),
            self.histogram[high + 1..]
                .iter()
                .copied()
                .map(u64::from)
                .sum(),
        ])
    }
}
