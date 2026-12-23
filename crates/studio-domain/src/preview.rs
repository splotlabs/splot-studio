// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Preview pictures: what the app may ask to see and what the engine sends.
//!
//! Pictures carry packed RGB or, for negotiated document playback, visible
//! YUV planes for conversion on the display device. The engine sends at most
//! [`MAX_PICTURE_BYTES`] of it. The header travels as JSON; the pixels follow
//! as raw bytes (see [`crate::protocol::write_picture`]), never inside JSON.
//!
//! This is an SDR approximation for comparing a source with its result. It is
//! not colour-managed and makes no claim of reference-monitor accuracy.

pub mod scopes;

use serde::{Deserialize, Serialize};

use crate::analysis::SourceDigest;
use crate::job::{ChromaLayout, SourceFingerprint, WirePath};

/// Bound a viewer RGB payload to 48 MiB, allowing 4K in either orientation.
pub const MAX_PICTURE_EDGE: u16 = 4096;
/// Bytes per pixel of a picture payload: 8-bit R, G, B.
pub const PICTURE_BYTES_PER_PIXEL: u32 = 3;
/// The largest supported integer zoom.
pub const MAX_PICTURE_ZOOM: u8 = 16;

/// The largest picture payload.
pub const MAX_PICTURE_BYTES: u32 =
    MAX_PICTURE_EDGE as u32 * MAX_PICTURE_EDGE as u32 * PICTURE_BYTES_PER_PIXEL;

/// A physical viewport on request, or the sample dimensions of an RGB payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PictureBox {
    /// Width in pixels.
    pub width: u16,
    /// Height in pixels.
    pub height: u16,
}

/// How many thumbnails of one document stay on disk and in memory.
pub const SAVED_THUMBNAILS: u64 = 1024;

impl PictureBox {
    /// Shared backing size for the 96 × 54 logical filmstrip cell at up to 2× DPI.
    pub const FILMSTRIP: Self = Self {
        width: 192,
        height: 108,
    };

    /// Live encoding previews and thumbnails have a smaller transfer budget.
    pub const PREVIEW_LIMIT: Self = Self {
        width: 1280,
        height: 720,
    };

    /// Bound a lightweight preview independently of the inspection viewport.
    #[must_use]
    pub fn preview(self) -> Self {
        Self {
            width: self.width.min(Self::PREVIEW_LIMIT.width),
            height: self.height.min(Self::PREVIEW_LIMIT.height),
        }
    }

    /// Preserve physical dimensions until the magnification is known.
    #[must_use]
    pub fn viewport(width: u32, height: u32) -> Self {
        let axis = |value: u32| u16::try_from(value.max(1)).unwrap_or(u16::MAX);
        Self {
            width: axis(width),
            height: axis(height),
        }
    }

    /// The request covers whole samples, including partially visible edge pixels.
    /// Fit and 1:1 use the unscaled payload bounds.
    #[must_use]
    pub fn for_zoom(self, zoom: u8) -> Self {
        let factor = u16::from(zoom.clamp(1, MAX_PICTURE_ZOOM));
        let factor = if factor <= self.width.min(self.height) {
            factor
        } else {
            1
        };
        // The wire carries physical pixels as u16, even at 16×.
        let samples = MAX_PICTURE_EDGE.min(u16::MAX / factor);
        Self {
            width: self.width.div_ceil(factor).min(samples) * factor,
            height: self.height.div_ceil(factor).min(samples) * factor,
        }
    }

    /// A box clamped into the supported payload range.
    #[must_use]
    pub fn clamped(width: u32, height: u32) -> Self {
        Self::viewport(width, height).for_zoom(1)
    }

    /// Whether both sides are inside the supported range.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.width >= 1
            && self.width <= MAX_PICTURE_EDGE
            && self.height >= 1
            && self.height <= MAX_PICTURE_EDGE
    }
}

/// Which part of the frame a picture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PictureView {
    /// The whole frame, scaled down to fit the box (never up), aspect kept.
    Fit,
    /// Show one visible sample per physical pixel. The origin uses coordinates
    /// in the selected surface. The engine reports the origin after clamping.
    Native {
        /// Left edge in the visible grid of the selected surface.
        x: u32,
        /// Top edge in the visible grid of the selected surface.
        y: u32,
    },
    /// A crop for nearest-neighbor display at an integer scale.
    Zoom {
        /// Left edge in the visible grid of the selected surface.
        x: u32,
        /// Top edge in the visible grid of the selected surface.
        y: u32,
        /// Physical pixels per sample, from 2 through [`MAX_PICTURE_ZOOM`].
        factor: u8,
    },
}

/// The surface to display in the picture.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureSurface {
    /// The RGB presentation of the full picture.
    #[default]
    Rgb,
    /// Diagnostic grayscale of the Y plane.
    Y,
    /// Diagnostic grayscale of the U plane.
    U,
    /// Diagnostic grayscale of the V plane.
    V,
}

/// Whether the decoder applies film grain if the stream signals it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrainPolicy {
    /// Apply film grain.
    #[default]
    Apply,
    /// Inspect reconstructed samples before film grain.
    Skip,
}

/// The display surface and film grain policy for a request.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PictureOptions {
    /// Which surface to display.
    pub surface: PictureSurface,
    /// Which sample variant to use.
    pub grain: GrainPolicy,
}

/// A plane to inspect for its exact sample values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SamplePlane {
    /// Luma.
    Y,
    /// Blue-difference chroma.
    U,
    /// Red-difference chroma.
    V,
}

/// A zero-based sample coordinate relative to its plane's visible rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SamplePoint {
    /// The plane that contains the sample.
    pub plane: SamplePlane,
    /// The sample's column.
    pub x: u32,
    /// The sample's row.
    pub y: u32,
}

/// The decoded codes at one sample and the color that the RGB view shows there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleColor {
    /// The Y, U and V codes. A chroma sample can cover several pixels, so it
    /// has no Y code. A monochrome picture has only Y.
    pub codes: [Option<u16>; 3],
    /// The 8-bit R, G and B of one pixel. `None` for a chroma sample and for
    /// colors that Studio cannot show.
    pub rgb: Option<[u8; 3]>,
}

impl SampleColor {
    /// One known code, without the rest of the pixel.
    #[must_use]
    pub const fn single(plane: SamplePlane, code: u16) -> Self {
        let mut codes = [None; 3];
        codes[plane as usize] = Some(code);
        Self { codes, rgb: None }
    }

    /// The code of `plane`.
    #[must_use]
    pub const fn code(&self, plane: SamplePlane) -> Option<u16> {
        self.codes[plane as usize]
    }

    /// The codes fit the bit depth, and `plane` has one.
    #[must_use]
    pub fn valid(&self, plane: SamplePlane, bit_depth: u8) -> bool {
        self.code(plane).is_some()
            && self
                .codes
                .iter()
                .flatten()
                .all(|&code| u32::from(code) < 1_u32 << bit_depth.min(16))
    }
}

/// A visible rectangle in the plane's decoded sample grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SampleRect {
    /// The column of the first visible sample.
    pub x: u32,
    /// The row of the first visible sample.
    pub y: u32,
    /// The visible width in samples.
    pub width: u32,
    /// The visible height in samples.
    pub height: u32,
}

/// Signaled color information for a decoded picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PictureColor {
    /// H.273 color primaries.
    pub primaries: u8,
    /// H.273 transfer characteristics.
    pub transfer: u8,
    /// H.273 matrix coefficients.
    pub matrix: u8,
    /// The stream signals full range when true and limited range when false.
    pub full_range: bool,
}

/// Names explicit HDR transfers. Other H.273 codes do not establish SDR.
#[must_use]
pub const fn hdr_transfer_name(code: u8) -> Option<&'static str> {
    match code {
        16 => Some("PQ"),
        18 => Some("HLG"),
        _ => None,
    }
}

/// Signaled AV2 chroma sample positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PictureChromaPosition {
    /// Position code for the top field or progressive picture.
    pub top: u32,
    /// Position code for the bottom field.
    pub bottom: u32,
}

/// Geometry and signaled presentation metadata of a decoder output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DocumentPictureInfo {
    /// Number of bits per sample.
    pub bit_depth: u8,
    /// The picture's chroma layout.
    pub chroma: ChromaLayout,
    /// Coded luma width before output crop or scaling.
    pub coded_width: u32,
    /// Coded luma height before output crop or scaling.
    pub coded_height: u32,
    /// Visible luma rectangle.
    pub y: SampleRect,
    /// Visible U rectangle, if the picture has a U plane.
    pub u: Option<SampleRect>,
    /// Visible V rectangle, if the picture has a V plane.
    pub v: Option<SampleRect>,
    /// The signaled color description.
    pub color: Option<PictureColor>,
    /// The signaled AV2 chroma positions.
    pub chroma_position: Option<PictureChromaPosition>,
    /// Whether the bitstream signals film grain for the picture.
    pub film_grain: bool,
}

impl DocumentPictureInfo {
    /// Byte count for a complete packed 4:2:0 display frame with matching geometry.
    #[must_use]
    pub fn planar_len(&self, width: u32, height: u32) -> Option<u32> {
        let bytes = match self.bit_depth {
            8 => 1,
            10 => 2,
            _ => return None,
        };
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let edge = 1..=u32::from(MAX_PICTURE_EDGE);
        if !edge.contains(&width)
            || !edge.contains(&height)
            || self.chroma != ChromaLayout::Yuv420
            || (self.y.width, self.y.height) != (width, height)
            || [self.u?, self.v?]
                .iter()
                .any(|c| (c.width, c.height) != (cw, ch))
        {
            return None;
        }
        Some((width * height + 2 * cw * ch) * bytes)
    }
}

/// The source a picture is read from: the same identity a job carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRef {
    /// The file. It is never modified.
    pub path: WirePath,
    /// The file the user looked at; a file that no longer matches is refused.
    pub fingerprint: SourceFingerprint,
    /// The video stream.
    pub video_stream: u32,
}

/// What to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PictureTarget {
    /// A frame of the source exactly as the encoder would receive it.
    Source {
        /// The source.
        source: SourceRef,
    },
    /// Exact samples from an independently produced reference file.
    Reference {
        /// The local file and its explicit layout.
        reference: Box<crate::compare::ExternalReference>,
        /// The file metadata from the comparison pass.
        fingerprint: SourceFingerprint,
        /// The complete file digest from the comparison pass.
        digest: Box<SourceDigest>,
    },
    /// An AV2 stream opened in Analyze.
    Document {
        /// The ID of the open document.
        document: u64,
        /// The inspected file.
        path: WirePath,
        /// File metadata at inspection.
        fingerprint: SourceFingerprint,
        /// The bytes the inspection worker read from the start of the file.
        digest: Box<SourceDigest>,
        /// The decoder policy for this document generation.
        selection: crate::layers::LayerDecodeSelection,
    },
    /// A frame of a finished output file, decoded by the Splot decoder.
    Result {
        /// The output file.
        path: WirePath,
        /// The source it was made from. The output carries no colour
        /// description and, as `.obu`, no timing; both are taken from here so
        /// that the two sides are shown alike. `None` means neither is known.
        source: Option<SourceRef>,
    },
}

impl PictureTarget {
    /// The file that the picture is read from, to change.
    pub const fn path_mut(&mut self) -> &mut WirePath {
        match self {
            Self::Source { source } => &mut source.path,
            Self::Reference { reference, .. } => &mut reference.path,
            Self::Document { path, .. } | Self::Result { path, .. } => path,
        }
    }
}

/// A global layout at the selected OBU in a specific document and decoder policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CanvasKey {
    /// File offset of the selected OBU header.
    pub offset: u32,
    /// File offset of the effective layout header.
    pub layout: u32,
    /// Atlas identifier in the global scope.
    pub id: u8,
}

/// The decoded sample that the compositor read for a canvas coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasSource {
    /// Segment in layout order, from zero.
    pub segment: u32,
    /// Decoder output ordinal in this selection.
    pub output: u64,
    /// File offset of the display OBU.
    pub display: u64,
    /// File offset of the coded OBU.
    pub coded: u64,
    /// Stream and layer identity.
    pub layers: crate::identity::DecodeLayers,
    /// Sample relative to the visible input plane.
    pub point: SamplePoint,
}

/// Native inputs to a verified canvas sample, before display conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CanvasInputs {
    /// No texture covers the coordinate.
    Background,
    /// An opaque sample, or a single input selected from a blend.
    Single {
        /// The decoded location.
        source: CanvasSource,
    },
    /// One texture over the initial canvas, with a mask of the same bit depth.
    Blend {
        /// Texture on the selected plane.
        texture: CanvasSource,
        /// Native texture sample, even when its weight is zero.
        texture_value: u16,
        /// Mask on the Y plane.
        mask: CanvasSource,
        /// Numerator of the texture weight. The denominator is two to the bit depth.
        mask_value: u16,
        /// Initial canvas value on the selected plane.
        background: u16,
    },
}

/// Which frame to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PictureFrame {
    /// Compose the verified atlas without film grain.
    Canvas {
        /// The effective layout and selected temporal unit.
        key: CanvasKey,
    },
    /// The frame with this zero-based index in display order.
    Index {
        /// The index.
        index: u64,
    },
    /// A background thumbnail that must not replace the displayed native frame.
    Filmstrip {
        /// Zero-based index in display order.
        index: u64,
    },
    /// The thumbnail of an earlier read of the file. The engine never decodes
    /// for it, so the decoder stays at the picture of the user.
    SavedThumbnail {
        /// Zero-based index in display order.
        index: u64,
    },
    /// A representative frame for a thumbnail, chosen by the engine. The
    /// answer says which frame it is.
    Poster,
}

/// Where a picture came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureOrigin {
    /// A composed canvas. There is no decoder output ordinal for this view.
    Canvas(CanvasKey),
    /// The source, as the encoder receives it.
    Source,
    /// An output picture from an open Analyze document.
    Document,
    /// A finished output file, through the Splot decoder.
    Result,
    /// The output of the running job so far, through the Splot decoder.
    Live,
}

/// The YCbCr matrix a picture was converted with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMatrix {
    /// ITU-R BT.601.
    Bt601,
    /// ITU-R BT.709.
    Bt709,
    /// ITU-R BT.2020 non-constant luminance.
    Bt2020,
    /// Luma only; no matrix applies.
    Monochrome,
}

impl ColorMatrix {
    /// Luma weights for red and blue in the SDR display transform.
    #[must_use]
    pub const fn weights(self) -> (f32, f32) {
        match self {
            ColorMatrix::Bt601 => (0.299, 0.114),
            ColorMatrix::Bt709 => (0.2126, 0.0722),
            ColorMatrix::Bt2020 => (0.2627, 0.0593),
            ColorMatrix::Monochrome => (0.0, 0.0),
        }
    }
}

/// Limited-range SDR display conversion shared by engine and CPU image consumers.
pub fn rgb_transform(
    bit_depth: u8,
    matrix: ColorMatrix,
) -> impl Fn(f32, Option<(f32, f32)>) -> [u8; 3] {
    let scale = f32::from(1_u16 << bit_depth.saturating_sub(8).min(8));
    let black = 16.0 * scale;
    let luma_range = 219.0 * scale;
    let mid = 128.0 * scale;
    let chroma_range = 224.0 * scale;
    let (kr, kb) = matrix.weights();
    let kg = 1.0 - kr - kb;
    move |y, chroma| {
        let y = (y - black) / luma_range;
        let rgb = match chroma {
            Some((cb, cr)) if matrix != ColorMatrix::Monochrome => {
                let cb = (cb - mid) / chroma_range;
                let cr = (cr - mid) / chroma_range;
                // G from Cb and Cr directly, so neutral chroma gives
                // exactly R = G = B = Y.
                let r = y + 2.0 * (1.0 - kr) * cr;
                let b = y + 2.0 * (1.0 - kb) * cb;
                let g = y - (2.0 * kb * (1.0 - kb) / kg) * cb - (2.0 * kr * (1.0 - kr) / kg) * cr;
                [r, g, b]
            }
            _ => [y, y, y],
        };
        [to_byte(rgb[0]), to_byte(rgb[1]), to_byte(rgb[2])]
    }
}

/// Clamp a normalized display channel and round to the nearest byte.
#[must_use]
pub fn to_byte(value: f32) -> u8 {
    // In 0..=255 after the clamp, so the cast cannot truncate.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let byte = (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    byte
}

/// How a picture's colours were produced. Limited range is always assumed:
/// full-range sources are refused before any picture exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ColorBasis {
    /// The matrix used.
    pub matrix: ColorMatrix,
    /// The source did not state its matrix, so this one is an assumption the
    /// app must show as such.
    pub assumed: bool,
}

/// An exact time in seconds, as a ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MediaTime {
    /// The numerator.
    pub num: u64,
    /// The denominator; never zero.
    pub den: u64,
}

/// Source locations for one decoder output in the current document.
/// The offsets identify file bytes. OBU offsets point to the first header byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputEvent {
    /// Zero-based position in decoder output order.
    pub ordinal: u64,
    /// Start of the temporal unit that requested display.
    pub unit_offset: u64,
    /// Size of that unit, excluding container headers.
    pub unit_len: u64,
    /// Extended layer of the output picture.
    pub extended_layer: u8,
    /// Embedded layer of the output picture.
    pub embedded_layer: u8,
    /// Temporal layer of the output picture.
    pub temporal_layer: u8,
    /// OBU that coded the reconstructed samples, when known.
    pub coded_offset: Option<u64>,
    /// OBU that requested this display, when known.
    pub showing_offset: Option<u64>,
    /// Sequence header that applies to the coded frame, when known.
    pub sequence_offset: Option<u64>,
    /// Signaled interval between pictures from consecutive output temporal units.
    /// Pictures in the same unit can share a presentation time.
    pub interval: Option<MediaTime>,
}

/// Work that precedes a requested document picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureStage {
    /// Reading source bytes.
    Scan,
    /// Decoding preceding output pictures to restore decoder state.
    Replay,
}

/// Describes one picture. Packed rows follow immediately, top to bottom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureHeader {
    /// Y, U, V in plane order (8-bit or little-endian 10-bit in u16), otherwise RGB8.
    #[serde(default)]
    pub planar: bool,
    /// The generation of the request this answers; `0` for live pictures.
    /// The app drops any picture whose generation is not its newest.
    pub generation: u64,
    /// Where it came from.
    pub origin: PictureOrigin,
    /// Decoder evidence for a document output.
    pub output: Option<OutputEvent>,
    /// The display surface and film grain policy in use.
    pub options: PictureOptions,
    /// Geometry and color information for a document output.
    pub document_info: Option<Box<DocumentPictureInfo>>,
    /// The zero-based display index of the frame. Unused and zero for a canvas.
    pub frame: u64,
    /// The frame's presentation time; `None` when the stream has no timing.
    pub time: Option<MediaTime>,
    /// How many frames the stream has, when that is known.
    pub frame_count: Option<u64>,
    /// Picture width in pixels.
    pub width: u16,
    /// Picture height in pixels.
    pub height: u16,
    /// The full visible surface width in samples.
    pub frame_width: u32,
    /// The full visible surface height in samples.
    pub frame_height: u32,
    /// The view that was produced, with the origin actually used.
    pub view: PictureView,
    /// How the colours were produced.
    pub basis: ColorBasis,
}

impl PictureHeader {
    /// The payload length this header promises, or `None` when its
    /// dimensions are outside the supported range. Checked before anything is
    /// allocated or read.
    #[must_use]
    pub fn payload_len(&self) -> Option<u32> {
        let size = PictureBox {
            width: self.width,
            height: self.height,
        };
        if !size.is_valid() {
            return None;
        }
        let (w, h) = (u32::from(self.width), u32::from(self.height));
        if !self.planar {
            return Some(w * h * PICTURE_BYTES_PER_PIXEL);
        }
        if self.origin != PictureOrigin::Document
            || self.options.surface != PictureSurface::Rgb
            || !matches!(
                self.view,
                PictureView::Fit | PictureView::Native { x: 0, y: 0 }
            )
            || (self.frame_width, self.frame_height) != (w, h)
            || self.basis.matrix == ColorMatrix::Monochrome
        {
            return None;
        }
        self.document_info.as_ref()?.planar_len(w, h)
    }
}

/// Why a picture could not be produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureFailure {
    /// The file is missing, unreadable or damaged.
    Unreadable,
    /// The source no longer matches its fingerprint.
    SourceChanged,
    /// The source is not one this build can encode, so it is not shown.
    Unsupported,
    /// There is no such frame.
    OutOfRange,
    /// The request needs bytes beyond the verified prefix.
    PartialCoverage,
    /// Playback was asked for a stream whose frame timing is not known.
    NoTiming,
    /// Reading this file needs `FFmpeg` and none is available.
    MediaToolMissing,
    /// The request itself is invalid, for example an oversized box.
    InvalidRequest,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(width: u16, height: u16) -> PictureHeader {
        PictureHeader {
            planar: false,
            generation: 1,
            origin: PictureOrigin::Source,
            output: None,
            options: PictureOptions::default(),
            document_info: None,
            frame: 0,
            time: None,
            frame_count: None,
            width,
            height,
            frame_width: 1920,
            frame_height: 1080,
            view: PictureView::Fit,
            basis: ColorBasis {
                matrix: ColorMatrix::Bt709,
                assumed: true,
            },
        }
    }

    #[test]
    fn payload_length_is_bounded() {
        assert_eq!(header(4, 2).payload_len(), Some(24));
        assert_eq!(
            header(MAX_PICTURE_EDGE, MAX_PICTURE_EDGE).payload_len(),
            Some(MAX_PICTURE_BYTES)
        );
        assert_eq!(header(0, 2).payload_len(), None);
        assert_eq!(header(MAX_PICTURE_EDGE + 1, 2).payload_len(), None);
        assert_eq!(header(2, MAX_PICTURE_EDGE + 1).payload_len(), None);
    }

    #[test]
    fn planar_payload_requires_complete_matching_planes_before_allocation() {
        let mut h = header(5, 3);
        h.planar = true;
        h.origin = PictureOrigin::Document;
        h.frame_width = 5;
        h.frame_height = 3;
        assert_eq!(h.payload_len(), None);
        let rect = |width, height| SampleRect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let mut info = DocumentPictureInfo {
            bit_depth: 8,
            chroma: ChromaLayout::Yuv420,
            coded_width: 5,
            coded_height: 3,
            y: rect(5, 3),
            u: Some(rect(3, 2)),
            v: Some(rect(3, 2)),
            color: None,
            chroma_position: None,
            film_grain: false,
        };
        for (depth, expected) in [(8, Some(27)), (10, Some(54)), (12, None)] {
            info.bit_depth = depth;
            h.document_info = Some(Box::new(info));
            assert_eq!(h.payload_len(), expected);
        }
        info.bit_depth = 8;
        for v in [None, Some(rect(2, 2)), Some(rect(u32::MAX, 3))] {
            h.document_info = Some(Box::new(DocumentPictureInfo { v, ..info }));
            assert_eq!(h.payload_len(), None);
        }
        h.document_info = Some(Box::new(info));
        h.frame_width = 6;
        assert_eq!(h.payload_len(), None);
        h.frame_width = 5;
        h.options.surface = PictureSurface::Y;
        assert_eq!(h.payload_len(), None);
    }

    #[test]
    fn boxes_are_clamped() {
        let small = PictureBox::clamped(0, 0);
        assert_eq!((small.width, small.height), (1, 1));
        let big = PictureBox::clamped(u32::MAX, u32::MAX);
        assert_eq!(
            (big.width, big.height),
            (MAX_PICTURE_EDGE, MAX_PICTURE_EDGE)
        );
        assert!(small.is_valid() && big.is_valid());
    }
}
