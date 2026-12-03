// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Explicit layouts for independently produced reference samples.

use serde::{Deserialize, Deserializer, Serialize};

use crate::export::ExportSampleFormat;
use crate::job::{ChromaLayout, Rational, WirePath};
use crate::preview::{GrainPolicy, SamplePlane};

/// A local reference file and the sample variant it contains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalReference {
    /// The sample file.
    pub path: WirePath,
    /// The user declares whether the samples contain synthesized film grain.
    pub grain: GrainPolicy,
    /// The description of the sample layout.
    pub format: ReferenceFormat,
}

/// Where a reference gets its layout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferenceFormat {
    /// Use the declarations in the YUV4MPEG2 header.
    Y4m,
    /// Use the explicit descriptor for a raw planar file.
    Raw(RawReferenceLayout),
}

/// Byte order for each sample word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceEndianness {
    /// One byte per sample.
    None,
    /// Least significant byte first.
    Little,
    /// Most significant byte first. Studio refuses this layout.
    Big,
}

/// The visible geometry and stored row stride of one plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePlane {
    /// The component in file order.
    pub name: SamplePlane,
    /// The visible width in samples.
    pub width: u32,
    /// The visible height in samples.
    pub height: u32,
    /// The stride in bytes, including any padding after the visible samples.
    pub row_bytes: u64,
}

/// All layout fields for a raw planar file. Optional values require an explicit
/// null in JSON when the producer did not declare them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawReferenceLayout {
    /// Visible luma width.
    pub width: u32,
    /// Visible luma height.
    pub height: u32,
    /// The native bit depth and chroma layout.
    #[serde(deserialize_with = "sample_format")]
    pub sample_format: ExportSampleFormat,
    /// Stored bits per sample, including the unused bits of a word.
    pub storage_bits: u8,
    /// The byte order of a stored word. Samples occupy its least significant bits.
    pub endianness: ReferenceEndianness,
    /// Plane descriptors in file order. Each frame stores Y, then U and V if present.
    pub planes: Vec<ReferencePlane>,
    /// Bytes in one frame, including row padding.
    pub frame_bytes: u64,
    /// The number of frames in the file.
    pub frames: u64,
    /// Frames per second for a constant clock starting at zero, if known.
    #[serde(deserialize_with = "frame_rate")]
    pub frame_rate: Option<Rational>,
    /// H.273 color primaries, if known.
    #[serde(deserialize_with = "declared")]
    pub primaries: Option<u8>,
    /// H.273 transfer characteristics, if known.
    #[serde(deserialize_with = "declared")]
    pub transfer: Option<u8>,
    /// H.273 matrix coefficients, if known.
    #[serde(deserialize_with = "declared")]
    pub matrix: Option<u8>,
    /// Full range if true and limited range if false, when declared.
    #[serde(deserialize_with = "declared")]
    pub full_range: Option<bool>,
    /// AV2 top and bottom chroma position codes, if known.
    #[serde(deserialize_with = "declared")]
    pub chroma_position: Option<(u32, u32)>,
}

fn declared<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer)
}

fn sample_format<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<ExportSampleFormat, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DeclaredFormat {
        bit_depth: u8,
        chroma: ChromaLayout,
    }

    let DeclaredFormat { bit_depth, chroma } = DeclaredFormat::deserialize(deserializer)?;
    Ok(ExportSampleFormat { bit_depth, chroma })
}

fn frame_rate<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Rational>, D::Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Rate {
        num: u32,
        den: u32,
    }

    let rate = Option::<Rate>::deserialize(deserializer)?;
    Ok(rate.map(|Rate { num, den }| Rational { num, den }))
}
