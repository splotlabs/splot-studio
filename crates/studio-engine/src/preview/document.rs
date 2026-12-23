// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Document output metadata, recent native outputs and the displayed sample source.

use std::collections::VecDeque;
use std::sync::Arc;

use splot_core::headers::ContentInterpretation;
use splot_decode::{BitDepth, Picture, PictureFrame, PictureSamples, PixelFormat, PlaneId};
use studio_domain::job::ChromaLayout;
use studio_domain::preview::{
    ColorMatrix, DocumentPictureInfo, GrainPolicy, MediaTime, OutputEvent, PictureChromaPosition,
    PictureColor, PictureFailure, PictureTarget, SamplePoint, SampleRect,
};

use super::{Decoded, Outcome, Stopped};
use crate::stream;

/// A decoded output and its links to source evidence.
pub(super) struct DocumentPicture {
    pub picture: Picture,
    pub output: OutputEvent,
    pub time: Option<MediaTime>,
}

/// Geometry and signaled presentation metadata of one decoder output.
pub(crate) fn picture_info(picture: &Picture) -> Option<DocumentPictureInfo> {
    let coded = match picture.decoded_frame()? {
        PictureFrame::Eight(frame) => frame.coded_luma_size(),
        PictureFrame::Ten(frame) => frame.coded_luma_size(),
    };
    let bit_depth = match picture.bit_depth() {
        BitDepth::Eight => 8,
        BitDepth::Ten => 10,
    };
    let chroma = match picture.pixel_format() {
        PixelFormat::Monochrome => ChromaLayout::Monochrome,
        PixelFormat::Yuv420 => ChromaLayout::Yuv420,
        PixelFormat::Yuv422 => ChromaLayout::Yuv422,
        PixelFormat::Yuv444 => ChromaLayout::Yuv444,
    };
    let content = picture.content_interpretation();
    let color = content
        .and_then(|content| content.color_description)
        .map(|color| {
            let color = color.derived();
            PictureColor {
                primaries: color.code_points.color_primaries,
                transfer: color.code_points.transfer_characteristics,
                matrix: color.code_points.matrix_coefficients,
                full_range: color.full_range,
            }
        });
    let chroma_position = content
        .and_then(|content| content.chroma_sample_position)
        .map(|p| PictureChromaPosition {
            top: p.top,
            bottom: p.bottom,
        });
    let y = rect(picture, PlaneId::Y)?;
    let (u, v) = if chroma == ChromaLayout::Monochrome {
        (None, None)
    } else {
        (
            Some(rect(picture, PlaneId::U)?),
            Some(rect(picture, PlaneId::V)?),
        )
    };
    Some(DocumentPictureInfo {
        bit_depth,
        chroma,
        coded_width: u32::try_from(coded.width()).ok()?,
        coded_height: u32::try_from(coded.height()).ok()?,
        y,
        u,
        v,
        color,
        chroma_position,
        film_grain: picture.has_film_grain(),
    })
}

fn rect(picture: &Picture, plane: PlaneId) -> Option<SampleRect> {
    let rect = match picture.plane(plane)? {
        PictureSamples::Eight(plane) => plane.visible_rect(),
        PictureSamples::Ten(plane) => plane.visible_rect(),
    };
    Some(SampleRect {
        x: u32::try_from(rect.x()).ok()?,
        y: u32::try_from(rect.y()).ok()?,
        width: u32::try_from(rect.width()).ok()?,
        height: u32::try_from(rect.height()).ok()?,
    })
}

pub(super) fn display_matrix(
    full_range: bool,
    transfer: u8,
    matrix: u8,
    monochrome: bool,
) -> Outcome<Option<ColorMatrix>> {
    let unsupported = |message| Stopped::unavailable(PictureFailure::Unsupported, message);
    if let Some(name) = studio_domain::preview::hdr_transfer_name(transfer) {
        return Err(Stopped::unavailable(
            PictureFailure::Unsupported,
            format!(
                "RGB preview is unavailable for {name}. Select Y luma to inspect native samples."
            ),
        ));
    }
    if full_range {
        return Err(unsupported(
            "RGB preview supports limited-range SDR only. Select a native plane to inspect samples.",
        ));
    }
    if monochrome {
        return Ok(None);
    }
    match matrix {
        1 => Ok(Some(ColorMatrix::Bt709)),
        2 => Ok(None),
        5 | 6 => Ok(Some(ColorMatrix::Bt601)),
        9 => Ok(Some(ColorMatrix::Bt2020)),
        _ => Err(unsupported(
            "RGB preview does not support this matrix. Select a native plane to inspect samples.",
        )),
    }
}

impl DocumentPicture {
    pub fn matrix(&self) -> Outcome<Option<ColorMatrix>> {
        let Some(color) = self
            .picture
            .content_interpretation()
            .map(ContentInterpretation::derived_color)
        else {
            return Ok(None);
        };
        display_matrix(
            color.full_range,
            color.code_points.transfer_characteristics,
            color.code_points.matrix_coefficients,
            self.picture.pixel_format() == PixelFormat::Monochrome,
        )
    }

    pub fn info(&self) -> Option<DocumentPictureInfo> {
        picture_info(&self.picture)
    }

    pub fn sample(&self, point: SamplePoint) -> Outcome<u16> {
        let frame = stream::frame(&self.picture).ok_or_else(|| {
            Stopped::unavailable(
                PictureFailure::Unreadable,
                "The decoder returned invalid planes.",
            )
        })?;
        let plane = frame.plane(point.plane).ok_or_else(|| {
            Stopped::unavailable(
                PictureFailure::Unsupported,
                "The picture has no selected plane.",
            )
        })?;
        plane.sample(point.x, point.y).ok_or_else(|| {
            Stopped::unavailable(
                PictureFailure::OutOfRange,
                "The sample coordinate is outside the visible plane.",
            )
        })
    }
}

struct Retained {
    target: PictureTarget,
    grain: GrainPolicy,
    picture: Arc<DocumentPicture>,
}

/// The latest exact picture across all open previews.
#[derive(Default)]
pub(super) struct Recent(Option<Retained>);

impl Recent {
    pub fn prepare(&mut self, target: &PictureTarget, grain: GrainPolicy) {
        if self
            .0
            .as_ref()
            .is_some_and(|retained| retained.target != *target || retained.grain != grain)
        {
            self.0 = None;
        }
    }

    pub fn forget_matching(&mut self, matches: impl Fn(&PictureTarget) -> bool) {
        if self
            .0
            .as_ref()
            .is_some_and(|retained| matches(&retained.target))
        {
            self.0 = None;
        }
    }

    pub fn get(&self, target: &PictureTarget, ordinal: u64, grain: GrainPolicy) -> Option<Decoded> {
        let retained = self.0.as_ref()?;
        (retained.target == *target
            && retained.grain == grain
            && retained.picture.output.ordinal == ordinal)
            .then(|| Decoded::Document(Arc::clone(&retained.picture)))
    }

    pub fn keep(&mut self, target: &PictureTarget, grain: GrainPolicy, decoded: &Decoded) {
        let Decoded::Document(picture) = decoded else {
            return;
        };
        if let Some(retained) = self.0.as_mut()
            && retained.target == *target
            && retained.grain == grain
        {
            retained.picture = Arc::clone(picture);
            return;
        }
        self.0 = Some(Retained {
            target: target.clone(),
            grain,
            picture: Arc::clone(picture),
        });
    }
}

// Keep a contiguous suffix of this decoder session. Replaying a suffix leaves
// the decoder at its high-water mark, ready to continue with the next output.
#[derive(Default)]
pub(super) struct History {
    frames: VecDeque<(Arc<DocumentPicture>, usize)>,
    bytes: usize,
    replay: Option<usize>,
}

impl History {
    pub fn keep(&mut self, frame: &Arc<DocumentPicture>) {
        const MAX_BYTES: usize = 192 << 20;
        const MAX_FRAMES: usize = 256;
        let bytes = [PlaneId::Y, PlaneId::U, PlaneId::V]
            .into_iter()
            .filter_map(|id| frame.picture.plane(id))
            .map(|plane| match plane {
                PictureSamples::Eight(p) => std::mem::size_of_val(p.samples()),
                PictureSamples::Ten(p) => std::mem::size_of_val(p.samples()),
            })
            .sum::<usize>();
        self.frames.push_back((Arc::clone(frame), bytes));
        self.bytes += bytes;
        while self.bytes > MAX_BYTES || self.frames.len() > MAX_FRAMES {
            let Some((_, size)) = self.frames.pop_front() else {
                break;
            };
            self.bytes -= size;
        }
    }

    pub fn seek(&mut self, ordinal: u64) -> bool {
        self.replay = self
            .frames
            .iter()
            .position(|(p, _)| p.output.ordinal == ordinal);
        self.replay.is_some()
    }

    pub fn stop_replay(&mut self) {
        self.replay = None;
    }

    pub fn next(&mut self) -> Option<Arc<DocumentPicture>> {
        let at = self.replay.take()?;
        let (picture, _) = self.frames.get(at)?;
        self.replay = Some(at + 1);
        Some(Arc::clone(picture))
    }
}
