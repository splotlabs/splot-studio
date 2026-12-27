// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The preview decoder and decoded pictures as [`Frame`]s.
//!
//! Random access: a decoder can start at a temporal unit whose first frame is
//! a closed-loop key frame when the unit contains all the headers that the
//! frame uses. The pinned encoder codes such a unit at the first frame, every
//! `keyint` frames after the last one (120 by default; Studio does not change
//! it) and at scene cuts, and nothing after it refers to anything before it. Every temporal unit of this encoder outputs exactly
//! one frame, in one picture for each embedded layer, so a unit's index is its frame's display index.

use splot_core::span::ByteOffset;
use splot_core::types::ObuType;
use splot_decode::{
    BitDepth, DecodeError, DecodeLimitThreshold, DecodeLimits, Decoder, DecoderSettings,
    EmbeddedLayerId, EmbeddedLayerSelection, ExtendedLayerId, FrameDelay, OperatingPointSelection,
    Picture, PictureSamples, PlaneId, PlaneRef, ReconSample, ThreadCount,
};
use splot_parser::Obus;

use studio_domain::layers::{LayerDecodeSelection, LayerScope};
use studio_domain::preview::GrainPolicy;

use crate::picture::{Frame, Plane, Samples};

/// Worker budget for previewing an encoder result alongside an active job.
pub const PREVIEW_DECODE_THREADS: usize = 2;

/// The largest temporal unit used for document decoding.
pub(crate) const MAX_UNIT_BYTES: usize = 64 << 20;

/// The maximum number of temporal units or pictures for document decoding.
pub(crate) const MAX_DOCUMENT_UNITS: usize = 1 << 20;

pub(crate) fn document_decoder(
    threads: usize,
    grain: GrainPolicy,
    selection: LayerDecodeSelection,
) -> splot_decode::Result<Decoder> {
    preview_decoder_for_selection(threads, document_limits(), grain, selection)
}

pub(crate) const fn document_limits() -> DecodeLimits {
    let limit = DecodeLimitThreshold::max(MAX_DOCUMENT_UNITS as u64);
    DecodeLimits::DEFAULT
        .with_max_frames_to_decode(limit)
        .with_max_output_frames(limit)
}

/// The most bytes of decoded frames a preview decoder may keep alive:
/// references, frames in flight and pictures being shown.
pub const DECODE_STORE_BYTES: u64 = 1 << 30;

/// Keep the original luma limit (8 GiB / 224 planes / 2 bytes per sample).
/// Encoder lookahead does not affect the streams that Studio can decode.
pub(crate) const MAX_DECODE_LUMA_SAMPLES: u64 =
    studio_domain::blocks::MAX_FRAME_LUMA_SAMPLES as u64;

/// The IVF record or raw unit that holds the bytes of one decoder submission.
/// The decoder returns it with each picture, in the duration property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Enclosing {
    /// The bytes of the record before the submission.
    pub(crate) before: u64,
    /// The length of the whole record.
    pub(crate) len: u64,
    /// The record holds more than one temporal unit, so its timestamp is not
    /// the time of each picture.
    pub(crate) shared: bool,
}

impl Enclosing {
    const SHARED: u64 = 1 << 31;
    const LEN: u64 = Self::SHARED - 1;

    /// `None` when the submission does not start inside a record of a
    /// supported length. An IVF record can be empty.
    pub(crate) fn to_duration(self) -> Option<i64> {
        if self.before >= self.len.max(1) || self.len > MAX_UNIT_BYTES as u64 {
            return None;
        }
        let shared = if self.shared { Self::SHARED } else { 0 };
        i64::try_from((self.before << 32) | shared | self.len).ok()
    }

    pub(crate) const fn from_duration(duration: i64) -> Self {
        let bits = duration.unsigned_abs();
        Self {
            before: bits >> 32,
            len: bits & Self::LEN,
            shared: bits & Self::SHARED != 0,
        }
    }
}

const _: () = assert!(MAX_UNIT_BYTES as u64 <= Enclosing::LEN);

/// Whether these length-delimited OBUs hold more than one temporal unit.
pub(crate) fn holds_more_units(bytes: &[u8], offset: ByteOffset) -> bool {
    Obus::new(bytes, offset)
        .filter(|obu| {
            obu.as_ref()
                .is_ok_and(|obu| obu.header.obu_type == ObuType::TemporalDelimiter)
        })
        .nth(1)
        .is_some()
}

/// A streaming decoder for pictures: `threads` workers, one frame in
/// flight, and limits on picture size and reference storage.
///
/// # Errors
/// When the decoder's threads cannot start.
pub fn decoder(threads: usize) -> splot_decode::Result<Decoder> {
    preview_decoder(threads, DecodeLimits::DEFAULT, GrainPolicy::Apply)
}

pub(crate) fn preview_decoder(
    threads: usize,
    limits: DecodeLimits,
    grain: GrainPolicy,
) -> splot_decode::Result<Decoder> {
    Decoder::new(preview_decoder_settings(threads, limits, grain))
}

/// The operating point of `selection`, if it names one.
pub(crate) fn operating_point_selection(
    selection: LayerDecodeSelection,
) -> splot_decode::Result<OperatingPointSelection> {
    Ok(match selection {
        LayerDecodeSelection::Default | LayerDecodeSelection::EmbeddedLayer { .. } => {
            OperatingPointSelection::None
        }
        LayerDecodeSelection::OperatingPoint { scope, set, point } => match scope {
            LayerScope::Global => OperatingPointSelection::Global {
                ops_id: set,
                op_index: point,
            },
            LayerScope::Extended { id } => OperatingPointSelection::Local {
                xlayer_id: ExtendedLayerId::try_new(id).ok_or(
                    DecodeError::InvalidOperatingPointSelection {
                        reason: "extended layer ID is out of range",
                    },
                )?,
                ops_id: set,
                op_index: point,
            },
        },
    })
}

pub(crate) fn preview_decoder_for_selection(
    threads: usize,
    limits: DecodeLimits,
    grain: GrainPolicy,
    selection: LayerDecodeSelection,
) -> splot_decode::Result<Decoder> {
    Decoder::new(selected_settings(threads, limits, grain, selection)?)
}

pub(crate) fn selected_settings(
    threads: usize,
    limits: DecodeLimits,
    grain: GrainPolicy,
    selection: LayerDecodeSelection,
) -> splot_decode::Result<DecoderSettings> {
    let embedded = match selection {
        LayerDecodeSelection::EmbeddedLayer { id } => EmbeddedLayerSelection::Target(
            EmbeddedLayerId::try_new(id).ok_or(DecodeError::InvalidOperatingPointSelection {
                reason: "embedded layer ID is out of range",
            })?,
        ),
        _ => EmbeddedLayerSelection::All,
    };
    Ok(preview_decoder_settings(threads, limits, grain)
        .with_operating_point_selection(operating_point_selection(selection)?)
        .with_embedded_layer_selection(embedded))
}

/// The settings of a replay up to one coded frame that the reader waits for:
/// all processors, and some frames at the same time.
pub(crate) fn replay_settings(
    selection: LayerDecodeSelection,
) -> splot_decode::Result<DecoderSettings> {
    // Four frames at a time limit the memory of 5K streams. More give at most 10%.
    Ok(
        selected_settings(0, DecodeLimits::DEFAULT, GrainPolicy::Skip, selection)?
            .with_frame_delay(FrameDelay::from(4)),
    )
}

pub(crate) fn preview_decoder_settings(
    threads: usize,
    limits: DecodeLimits,
    grain: GrainPolicy,
) -> DecoderSettings {
    let limits = limits
        .with_max_luma_samples_per_frame(DecodeLimitThreshold::max(MAX_DECODE_LUMA_SAMPLES))
        .with_max_reference_store_bytes(DecodeLimitThreshold::max(DECODE_STORE_BYTES));
    let threads =
        std::num::NonZeroUsize::new(threads).map_or(ThreadCount::Auto, ThreadCount::Fixed);
    DecoderSettings::default()
        .with_threads(threads)
        .with_frame_delay(FrameDelay::Fixed(std::num::NonZeroUsize::MIN))
        .with_limits(limits)
        .with_skip_film_grain(grain == GrainPolicy::Skip)
}

/// The planes of a decoded picture, without a copy.
#[must_use]
pub fn frame(picture: &Picture) -> Option<Frame<'_>> {
    let plane = |id: PlaneId| match picture.plane(id)? {
        PictureSamples::Eight(plane) => view(plane, Samples::Narrow(plane.samples())),
        PictureSamples::Ten(plane) => view(plane, Samples::Wide(plane.samples())),
    };
    let chroma = match (plane(PlaneId::U), plane(PlaneId::V)) {
        (Some(u), Some(v)) => Some([u, v]),
        _ => None,
    };
    Some(Frame {
        luma: plane(PlaneId::Y)?,
        chroma,
        bit_depth: match picture.bit_depth() {
            BitDepth::Eight => 8,
            BitDepth::Ten => 10,
        },
    })
}

fn view<'a, T: ReconSample>(plane: PlaneRef<'a, T>, samples: Samples<'a>) -> Option<Plane<'a>> {
    let rect = plane.visible_rect();
    let stride = plane.stride_samples();
    let offset = rect.y().checked_mul(stride)?.checked_add(rect.x())?;
    Plane::new(samples, offset, stride, rect.width(), rect.height())
}

#[test]
fn preview_keeps_5k_within_the_decode_limit() {
    let settings = preview_decoder_settings(1, DecodeLimits::DEFAULT, GrainPolicy::Skip);
    let limit = settings.limits.max_luma_samples_per_frame();
    assert!(limit.allows(5120 * 2880));
    assert!(!limit.allows(7680 * 4320));
}
