// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Sample-format checks shared by the worker and the selected file's details.
//! A format can pass while the file, timing, alignment or selected model fails.

use thiserror::Error;

use crate::compare::ReferenceEndianness;
use crate::export::ExportSampleFormat;
use crate::job::ChromaLayout;
use crate::preview::{ColorMatrix, PictureColor, hdr_transfer_name};

/// Components supplied to Studio. An alpha layer in AV2 is a separate picture.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Samples {
    /// Luma alone or Y, U and V in their native layout.
    Planar(ExportSampleFormat),
    /// An RGB input file, independent of the matrix on a decoded AV2 picture.
    Rgb,
    /// An input with an extra alpha channel.
    WithAlpha,
}

/// One use of a sample format. Only fields that affect admission are required.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    /// Read native sample values. Syntax inspection is independent of sample access.
    Inspect,
    /// Decode AV2 output samples.
    Decode,
    /// Write raw planes with a layout.
    RawExport,
    /// Write Y4M without losing a declared color or chroma position.
    Y4mExport {
        /// Color description of this output.
        color: Option<PictureColor>,
        /// The output has a signaled chroma position.
        chroma_position: bool,
    },
    /// Render the decoded planes with the SDR preview transform.
    RgbPreview(Option<PictureColor>),
    /// Compare native samples of compatible, aligned outputs.
    Compare,
    /// Measure native errors. Structural metrics and VMAF have additional checks.
    Measure,
    /// Encode a source without a color conversion.
    Encode {
        /// Unstated range stays unspecified.
        full_range: Option<bool>,
        /// H.273 transfer code, when declared.
        transfer: Option<u8>,
    },
}

/// A format restriction. No refusal authorizes a conversion.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum Refusal {
    /// AV2 1.0.0, section 6.4.1, Table 6.3.
    #[error("AV2 1.0 supports 8-bit and 10-bit samples. The input has {0}-bit samples.")]
    Depth(u8),
    /// Studio has no RGB input conversion.
    #[error("Studio cannot read RGB input as native YUV. No conversion was applied.")]
    Rgb,
    /// Discarding alpha would change the input.
    #[error("Studio cannot encode the alpha channel. No channel was removed.")]
    Alpha,
    /// Full-range sources remain outside the encode contract.
    #[error("Encode cannot accept full-range samples. The sample range was not changed.")]
    FullRange,
    /// Diagnostic inspection does not enable HDR encoding.
    #[error("Encode cannot accept {0} HDR. No tone mapping was applied.")]
    Hdr(&'static str),
    /// HDR has no qualified display transform.
    #[error("RGB preview is unavailable for {0}. Select Y luma to inspect native samples.")]
    PreviewHdr(&'static str),
    /// The display transform requires limited range.
    #[error(
        "RGB preview supports limited-range SDR only. Select a native plane to inspect samples."
    )]
    PreviewRange,
    /// The display transform does not implement this matrix.
    #[error("RGB preview does not support this matrix. Select a native plane to inspect samples.")]
    PreviewMatrix,
    /// The Studio Y4M writer cannot carry this range.
    #[error("Y4M cannot preserve the signaled full sample range.")]
    Y4mRange,
    /// The Studio Y4M writer cannot carry these color codes.
    #[error("Y4M cannot preserve the signaled color description.")]
    Y4mColor,
    /// The Studio Y4M writer cannot carry the position.
    #[error("Y4M cannot preserve the signaled chroma position.")]
    Y4mPosition,
}

/// Storage width and byte order for native raw samples. Values occupy the low bits.
#[must_use]
pub const fn raw_storage(depth: u8) -> Option<(u8, ReferenceEndianness)> {
    match depth {
        8 => Some((8, ReferenceEndianness::None)),
        10 => Some((16, ReferenceEndianness::Little)),
        _ => None,
    }
}

/// Select the AV2 display transform. A missing matrix keeps the viewer's
/// labeled assumption. Reference files also require an explicit range.
///
/// # Errors
/// Returns the reason the RGB preview would misrepresent the picture.
pub fn display_matrix(
    full_range: bool,
    transfer: u8,
    matrix: u8,
    monochrome: bool,
) -> Result<Option<ColorMatrix>, Refusal> {
    if let Some(name) = hdr_transfer_name(transfer) {
        return Err(Refusal::PreviewHdr(name));
    }
    if full_range {
        return Err(Refusal::PreviewRange);
    }
    if monochrome {
        return Ok(None);
    }
    match matrix {
        1 => Ok(Some(ColorMatrix::Bt709)),
        2 => Ok(None),
        5 | 6 => Ok(Some(ColorMatrix::Bt601)),
        9 => Ok(Some(ColorMatrix::Bt2020)),
        _ => Err(Refusal::PreviewMatrix),
    }
}

impl Samples {
    /// A native sample layout, before any preview transform.
    #[must_use]
    pub const fn planar(bit_depth: u8, chroma: ChromaLayout) -> Self {
        Self::Planar(ExportSampleFormat { bit_depth, chroma })
    }

    /// Check the sample requirements of one operation without reading a file.
    ///
    /// # Errors
    /// Returns the reason the operation cannot preserve these samples or their meaning.
    pub fn check(self, operation: Operation) -> Result<(), Refusal> {
        let format = match self {
            Self::Rgb => return Err(Refusal::Rgb),
            Self::WithAlpha => return Err(Refusal::Alpha),
            Self::Planar(format) => format,
        };
        if raw_storage(format.bit_depth).is_none() {
            return Err(Refusal::Depth(format.bit_depth));
        }
        match operation {
            Operation::Encode {
                full_range,
                transfer,
            } => {
                if let Some(name) = transfer.and_then(hdr_transfer_name) {
                    return Err(Refusal::Hdr(name));
                }
                if full_range == Some(true) {
                    return Err(Refusal::FullRange);
                }
            }
            Operation::RgbPreview(color) => {
                if let Some(c) = color {
                    display_matrix(
                        c.full_range,
                        c.transfer,
                        c.matrix,
                        format.chroma == ChromaLayout::Monochrome,
                    )?;
                }
            }
            Operation::Y4mExport {
                color,
                chroma_position,
            } => {
                if let Some(c) = color {
                    if c.full_range {
                        return Err(Refusal::Y4mRange);
                    }
                    if c.primaries != 2 || c.transfer != 2 || c.matrix != 2 {
                        return Err(Refusal::Y4mColor);
                    }
                }
                if chroma_position {
                    return Err(Refusal::Y4mPosition);
                }
            }
            Operation::Inspect
            | Operation::Decode
            | Operation::RawExport
            | Operation::Compare
            | Operation::Measure => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChromaLayout::{Monochrome, Yuv420, Yuv422, Yuv444};
    use Operation::{Compare, Decode, Encode, Inspect, Measure, RawExport, RgbPreview, Y4mExport};

    #[test]
    fn c21_capabilities_keep_input_depth_storage_and_operations_separate() {
        let encode = Encode {
            full_range: Some(false),
            transfer: Some(1),
        };
        let plain = Y4mExport {
            color: None,
            chroma_position: false,
        };
        for op in [
            Inspect,
            Decode,
            RawExport,
            plain,
            Compare,
            Measure,
            encode,
            RgbPreview(None),
        ] {
            for chroma in [Monochrome, Yuv420, Yuv422, Yuv444] {
                for depth in [8, 10] {
                    assert_eq!(Samples::planar(depth, chroma).check(op), Ok(()));
                }
                for depth in [0, 9, 12, 16, u8::MAX] {
                    assert_eq!(
                        Samples::planar(depth, chroma).check(op),
                        Err(Refusal::Depth(depth))
                    );
                }
            }
            assert_eq!(Samples::Rgb.check(op), Err(Refusal::Rgb));
            assert_eq!(Samples::WithAlpha.check(op), Err(Refusal::Alpha));
        }
        assert_eq!(raw_storage(8), Some((8, ReferenceEndianness::None)));
        assert_eq!(raw_storage(10), Some((16, ReferenceEndianness::Little)));
        assert_eq!(raw_storage(12), None);
    }

    #[test]
    fn c21_capabilities_separate_native_access_from_color_transforms() {
        let samples = Samples::planar(10, Yuv444);
        let limited = PictureColor {
            primaries: 1,
            transfer: 1,
            matrix: 1,
            full_range: false,
        };
        let full = PictureColor {
            full_range: true,
            ..limited
        };
        for (color, preview, export, encode) in [
            (limited, Ok(()), Refusal::Y4mColor, Ok(())),
            (
                full,
                Err(Refusal::PreviewRange),
                Refusal::Y4mRange,
                Err(Refusal::FullRange),
            ),
            (
                PictureColor {
                    transfer: 16,
                    ..limited
                },
                Err(Refusal::PreviewHdr("PQ")),
                Refusal::Y4mColor,
                Err(Refusal::Hdr("PQ")),
            ),
            (
                PictureColor {
                    transfer: 18,
                    ..limited
                },
                Err(Refusal::PreviewHdr("HLG")),
                Refusal::Y4mColor,
                Err(Refusal::Hdr("HLG")),
            ),
        ] {
            assert_eq!(samples.check(RgbPreview(Some(color))), preview);
            assert_eq!(
                samples.check(Y4mExport {
                    color: Some(color),
                    chroma_position: false
                }),
                Err(export)
            );
            assert_eq!(
                samples.check(Encode {
                    full_range: Some(color.full_range),
                    transfer: Some(color.transfer)
                }),
                encode
            );
        }
        let identity = PictureColor {
            matrix: 0,
            ..limited
        };
        assert_eq!(
            samples.check(RgbPreview(Some(identity))),
            Err(Refusal::PreviewMatrix)
        );
        assert_eq!(
            samples.check(Y4mExport {
                color: None,
                chroma_position: true
            }),
            Err(Refusal::Y4mPosition)
        );
        assert_eq!(
            samples.check(Encode {
                full_range: None,
                transfer: None
            }),
            Ok(())
        );
    }
}
