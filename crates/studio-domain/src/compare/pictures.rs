// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The pictures of one comparison row: what the app asks for and what the
//! engine sends.
//!
//! One answer carries all pictures of one row, so the two sides on screen
//! always belong to the same request. A difference picture shows exact
//! sample differences `A - B` of one native plane. Its amplification is a
//! display effect. The sample values and the differences that the engine
//! reports are never amplified.

use serde::{Deserialize, Serialize};

use crate::preview::{
    MAX_PICTURE_BYTES, PICTURE_BYTES_PER_PIXEL, PictureBox, PictureFailure, PictureHeader,
    PictureTarget, PictureView, SamplePlane,
};

/// The largest display amplification of a difference picture.
pub const MAX_DIFFERENCE_GAIN: u8 = 64;

/// The largest payload of one [`PairHeader`]: two pictures.
pub const MAX_PAIR_BYTES: u32 = 2 * MAX_PICTURE_BYTES;

/// One output of one side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedOutput {
    /// The source or the stream of the side.
    pub target: PictureTarget,
    /// The output ordinal in display order.
    pub ordinal: u64,
}

/// How a difference picture shows the exact differences. Display only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DifferenceDisplay {
    /// Signed: mid grey is zero, a lighter pixel means side A is larger and
    /// a darker pixel means side B is larger. Not signed: black is zero and
    /// the brightness is the absolute difference.
    pub signed: bool,
    /// The differences are multiplied by this before the display clips
    /// them, `1..=`[`MAX_DIFFERENCE_GAIN`].
    pub gain: u8,
}

impl DifferenceDisplay {
    /// Whether the amplification is in range.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.gain >= 1 && self.gain <= MAX_DIFFERENCE_GAIN
    }
}

/// Which pictures the engine makes for a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PairContent {
    /// One picture of each side that the request names.
    Sides,
    /// One picture of the exact differences of the selected plane. Both
    /// sides must have the same plane size and bit depth.
    Difference {
        /// How the differences are shown.
        display: DifferenceDisplay,
    },
}

/// Describes a difference picture. Its pixels are `width * height * 3`
/// bytes, rows top to bottom, R, G, B, no padding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DifferenceHeader {
    /// The plane whose samples were subtracted.
    pub plane: SamplePlane,
    /// Bits per sample of both sides.
    pub bit_depth: u8,
    /// How the differences are shown.
    pub display: DifferenceDisplay,
    /// Picture width in pixels.
    pub width: u16,
    /// Picture height in pixels.
    pub height: u16,
    /// The full visible plane width in samples.
    pub frame_width: u32,
    /// The full visible plane height in samples.
    pub frame_height: u32,
    /// The view that was produced, with the origin actually used.
    pub view: PictureView,
}

/// Why the engine made no picture of one side. The picture of the other
/// side is still in the answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideRefusal {
    /// The machine-readable reason.
    pub code: PictureFailure,
    /// A human-readable explanation.
    pub message: String,
}

impl SideRefusal {
    /// Whether the engine can refuse one side only with this code. A changed
    /// file ends the whole request, so no picture of the other side stays on
    /// screen. Only playback has no timing.
    #[must_use]
    pub const fn is_side_only(&self) -> bool {
        matches!(
            self.code,
            PictureFailure::Unreadable
                | PictureFailure::Unsupported
                | PictureFailure::OutOfRange
                | PictureFailure::PartialCoverage
                | PictureFailure::MediaToolMissing
                | PictureFailure::InvalidRequest
        )
    }
}

/// Describes the pictures of one comparison row. On the wire their pixels
/// follow immediately, in the order side A, side B, difference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairHeader {
    /// The generation of the request this answers.
    pub generation: u64,
    /// For paired playback, the row index in the verified [`super::Mapping`].
    /// `None` for single-row requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<u64>,
    /// The picture of side A.
    pub a: Option<Box<PictureHeader>>,
    /// The picture of side B.
    pub b: Option<Box<PictureHeader>>,
    /// The difference picture.
    pub difference: Option<DifferenceHeader>,
    /// Why side A, then side B, has no picture. A side has a picture or a
    /// refusal, not both. A difference has no refusal: it needs both sides.
    pub refused: [Option<SideRefusal>; 2],
}

impl PairHeader {
    /// The payload lengths of side A, side B and the difference, or `None`
    /// when a size is outside the supported range, the header names no
    /// picture, a side has a picture and a refusal, a difference has a
    /// refusal, a refusal must end the whole request, or the sum exceeds
    /// [`MAX_PAIR_BYTES`]. Checked before anything is allocated or read.
    #[must_use]
    pub fn payload_lens(&self) -> Option<[u32; 3]> {
        let [refused_a, refused_b] = self.refused.each_ref().map(Option::is_some);
        if (refused_a && self.a.is_some())
            || (refused_b && self.b.is_some())
            || ((refused_a || refused_b) && self.difference.is_some())
            || !self.refused.iter().flatten().all(SideRefusal::is_side_only)
        {
            return None;
        }
        let side = |header: &Option<Box<PictureHeader>>| match header {
            Some(header) if header.planar => None,
            Some(header) => header.payload_len(),
            None => Some(0),
        };
        let difference = match self.difference {
            Some(header) => {
                let bounds = PictureBox {
                    width: header.width,
                    height: header.height,
                };
                (bounds.is_valid() && header.display.is_valid()).then(|| {
                    u32::from(header.width) * u32::from(header.height) * PICTURE_BYTES_PER_PIXEL
                })?
            }
            None => 0,
        };
        let lens = [side(&self.a)?, side(&self.b)?, difference];
        let total: u32 = lens.iter().sum();
        (total > 0 && total <= MAX_PAIR_BYTES).then_some(lens)
    }
}
