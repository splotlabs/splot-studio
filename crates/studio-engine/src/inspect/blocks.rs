// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Replays source units through the native decoder for a single coded frame.

use std::io::{BufReader, Read};

use splot_core::stream_reader::{ReaderError, TemporalUnitReader};
use splot_decode::block_evidence::{
    BlockCoefficientDomain as NativeDomain, BlockEvidenceCapture, BlockEvidenceData,
    BlockEvidenceId, BlockEvidenceKind as NativeKind, BlockEvidenceRecord, BlockEvidenceReport,
    BlockEvidenceRequest, BlockEvidenceStatus, BlockEvidenceTree, BlockPartition,
    BlockTransformCoefficients, BlockTransformId as NativeTransformId,
};
use splot_decode::{
    DataProps, DecodeError, Decoder, ObuLocation, Picture, PlaneId, PlaneRect, SendStatus,
};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::{
    BlockCoefficientDomain, BlockCoefficientMatrix, BlockCoefficientQuantization,
    BlockCoefficients, BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockFrame,
    BlockId, BlockQuery, BlockRecord, BlockRect, BlockSecondaryTransform, BlockTransform,
    BlockTransformDetails, BlockTransformId, BlockTree, MAX_BLOCK_RECORD_BYTES,
};
use studio_domain::identity::DecodeLayers;
use studio_domain::preview::SamplePlane;
use studio_domain::stages::{DecodeStage, StageError, StageRequest, StageScope};

mod entropy;
mod prediction;
mod range;
pub(super) use range::{CapturedBlock, walk};
mod stages;

use super::Cancellation;
use super::document::{Checked, MAX_UNIT_BYTES, Refusal};
use crate::stream::replay_settings;

// The byte budget of a query must hold all records of the largest frame.
const _: () = assert!(size_of::<BlockEvidenceRecord>() <= MAX_BLOCK_RECORD_BYTES as usize);

pub(crate) fn replay_stage(
    input: impl Read,
    start: u64,
    partial: bool,
    request: &StageRequest,
    cancellation: Cancellation,
) -> Result<BlockEvidence, Refusal> {
    let invalid = || {
        Refusal::new(
            AnalysisFailure::InvalidRequest,
            "Select the current frame and native stage geometry.",
        )
    };
    let query = request.query().ok_or_else(invalid)?;
    let capture = &request.capture;
    let sequence =
        (request.explain && capture.stage == DecodeStage::Ccso && capture.plane != SamplePlane::Y)
            .then_some(capture.frame.sequence_offset);
    let mut evidence = replay_frame(
        input,
        start,
        capture.digest.bytes,
        partial,
        query,
        cancellation,
        sequence,
    )?;
    evidence.stages.retain(|stage| stage.stage == capture.stage);
    if request.samples(&evidence) == Err(StageError::Mismatch) {
        return Err(invalid());
    }
    Ok(evidence)
}

pub(super) fn replay(
    input: impl Read,
    start: u64,
    limit: u64,
    partial: bool,
    query: BlockQuery,
    cancellation: Cancellation,
) -> Result<BlockEvidence, Refusal> {
    replay_frame(input, start, limit, partial, query, cancellation, None)
}

fn replay_frame(
    input: impl Read,
    start: u64,
    limit: u64,
    partial: bool,
    query: BlockQuery,
    cancellation: Cancellation,
    chroma_sequence: Option<u64>,
) -> Result<BlockEvidence, Refusal> {
    let settings = replay_settings(query.selection).map_err(|error| decode_failed(&error))?;
    let stage_scope = match query.kind {
        BlockEvidenceKind::Stages(scope) | BlockEvidenceKind::Explain(scope, _) => Some(scope),
        _ => None,
    };
    let reader_cancellation = cancellation.clone();
    let request = capture_request(query, stage_scope, cancellation)?;
    let (mut decoder, capture) = Decoder::new_with_block_evidence(settings, request)
        .map_err(|error| decode_failed(&error))?;
    let mut progress = ReplayProgress {
        start,
        first: query.coded_offset,
        target: query.coded_offset,
        chroma_sequence,
        subsampling: None,
        limit,
        partial,
        replayed_through: 0,
        presentation: None,
        capture_presentation: stage_scope.is_some_and(|scope| scope.include_grain),
    };
    let outcome = feed(
        &mut decoder,
        &capture,
        input,
        &reader_cancellation,
        &mut progress,
        || Ok(()),
    );
    drop(decoder);
    let report = take(&capture).ok_or_else(|| {
        Refusal::new(
            AnalysisFailure::Io,
            "The decoder did not finish the capture.",
        )
    })?;
    if report.frame.is_none()
        && matches!(
            report.status,
            BlockEvidenceStatus::FrameNotFound | BlockEvidenceStatus::DecodeFailed
        )
    {
        outcome?;
    }
    assemble(query, report, progress, stage_scope, &reader_cancellation)
}

fn capture_request(
    query: BlockQuery,
    stage_scope: Option<StageScope>,
    cancellation: Cancellation,
) -> Result<BlockEvidenceRequest, Refusal> {
    let region = query.region.map(native_rect).transpose()?;
    let request = BlockEvidenceRequest::new(
        move |location| absolute(location) == Some(query.coded_offset),
        region,
        query.max_events as usize,
        query.max_bytes as usize,
    )
    .with_kind(match query.kind {
        BlockEvidenceKind::Structure | BlockEvidenceKind::Entropy { .. } => {
            NativeKind::PartitionsAndBlocks
        }
        BlockEvidenceKind::Partitions => NativeKind::Partitions,
        BlockEvidenceKind::Coding => NativeKind::Blocks,
        BlockEvidenceKind::Transforms | BlockEvidenceKind::Coefficients => NativeKind::Transforms,
        BlockEvidenceKind::Stages(_) | BlockEvidenceKind::Explain(..) => NativeKind::Stages,
    })
    .with_cancellation(move || cancellation.is_set());
    let request = match query.detail {
        Some(id) if query.kind == BlockEvidenceKind::Coefficients => {
            request.with_transform_coefficients(native_transform(id)?)
        }
        Some(id) => request.with_transform_details(native_transform(id)?),
        None => request,
    };
    Ok(
        if let BlockEvidenceKind::Entropy { scope, start } = query.kind {
            request
                .with_entropy(entropy::native_scope(scope)?)
                .with_entropy_start(start)
        } else if let BlockEvidenceKind::Explain(scope, stage) = query.kind {
            let plane = stages::plane(scope.plane);
            let (x, y) = (scope.region.x as usize, scope.region.y as usize);
            match stage {
                DecodeStage::Prediction => request.with_prediction_sample(plane, x, y),
                DecodeStage::Residual => request.with_residual_sample(plane, x, y),
                DecodeStage::Reconstruction => request.with_reconstruction_sample(plane, x, y),
                DecodeStage::Ccso => request.with_ccso_sample(plane, x, y),
                _ => return Err(unsupported("Select a supported stage.")),
            }
            .map_err(|error| unsupported(error.to_string()))?
        } else if let Some(scope) = stage_scope {
            request.with_stage_samples(stages::plane(scope.plane), stages::region(scope.region)?)
        } else {
            request
        },
    )
}

/// The next finished capture in one fixed order: the tiles, the coding order in
/// each tile, and then its motion in raster order. The decoder reads tiles and
/// rebuilds rows at the same time, so the records arrive mixed.
fn take(capture: &BlockEvidenceCapture) -> Option<BlockEvidenceReport> {
    let mut report = capture.take()?;
    report.records.sort_by_key(|record| {
        let motion = matches!(record.data, BlockEvidenceData::Motion(_));
        let place = motion.then(|| (record.id.coded.y(), record.id.coded.x()));
        (record.id.tile, place)
    });
    Some(report)
}

fn metadata(report: &BlockEvidenceReport) -> Result<(Option<BlockFrame>, BlockCoverage), Refusal> {
    let coverage = match report.status {
        BlockEvidenceStatus::Complete => BlockCoverage::Complete,
        BlockEvidenceStatus::Truncated => BlockCoverage::Truncated,
        BlockEvidenceStatus::Cancelled => BlockCoverage::Cancelled,
        BlockEvidenceStatus::FrameNotFound => BlockCoverage::FrameNotFound,
        BlockEvidenceStatus::Unavailable => BlockCoverage::Unavailable,
        BlockEvidenceStatus::DecodeFailed => BlockCoverage::DecodeFailed,
        BlockEvidenceStatus::AllocationFailed => BlockCoverage::AllocationFailed,
        _ => {
            return Err(unsupported(
                "The decoder returned an unknown capture status.",
            ));
        }
    };
    let frame = report
        .frame
        .map(|frame| {
            Ok(BlockFrame {
                coded_offset: offset(frame.provenance.coded)?,
                sequence_offset: offset(frame.provenance.sequence_header)?,
                layers: DecodeLayers {
                    extended: frame.extended_layer_id.get(),
                    embedded: frame.embedded_layer_id.get(),
                    temporal: frame.temporal_layer_id.get(),
                },
            })
        })
        .transpose()?;
    Ok((frame, coverage))
}

fn assemble(
    query: BlockQuery,
    report: BlockEvidenceReport,
    progress: ReplayProgress,
    stage_scope: Option<StageScope>,
    cancellation: &Cancellation,
) -> Result<BlockEvidence, Refusal> {
    let (frame, mut coverage) = metadata(&report)?;
    let records = report
        .records
        .iter()
        .map(record)
        .collect::<Result<Vec<_>, _>>()?;
    let mut stages = if let Some(scope) = stage_scope {
        report
            .stages
            .into_iter()
            .map(|stage| stages::evidence(scope, stage))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        Vec::new()
    };
    if let (Some(scope), Some(picture), Some(_)) = (stage_scope, progress.presentation, frame)
        && !cancellation.is_set()
        && coverage == BlockCoverage::Complete
    {
        let captured_bytes = stages
            .iter()
            .map(|stage| stage.samples.len() * size_of::<i32>())
            .sum::<usize>();
        let remaining = (query.max_bytes as usize).saturating_sub(captured_bytes);
        stages.push(stages::grain(scope, &picture, remaining)?);
    }
    if stage_scope.is_some() && cancellation.is_set() {
        stages.clear();
        coverage = BlockCoverage::Cancelled;
    }
    let mut operation = None;
    if let BlockEvidenceKind::Explain(_, requested) = query.kind {
        if coverage == BlockCoverage::Complete {
            stages.retain(|stage| stage.stage == requested);
            operation = Some(Box::new(stages::operation(
                requested,
                report.prediction,
                report.residual,
                report.calculation,
                &stages,
                if stage_scope.is_some_and(|s| s.plane == SamplePlane::Y) {
                    Some([false, false])
                } else {
                    progress.subsampling
                },
            )?));
        } else {
            stages.clear();
        }
    }
    let evidence = BlockEvidence {
        operation,
        query,
        frame,
        coverage,
        replayed_through: progress.replayed_through,
        records,
        coefficients: if coverage == BlockCoverage::Complete {
            report
                .coefficients
                .map(coefficients)
                .transpose()?
                .map(Box::new)
        } else {
            None
        },
        stages,
        entropy: report
            .entropy
            .as_ref()
            .map(|native| entropy::wire_evidence(native, query.kind))
            .transpose()?,
    };
    if !evidence.matches(query) {
        return Err(unsupported("The decoder returned invalid block evidence."));
    }
    Ok(evidence)
}

struct ReplayProgress {
    /// An offset in the unit of the key frame where the decoder starts, or 0.
    start: u64,
    /// The first and the last coded frame of the capture.
    first: u64,
    target: u64,
    chroma_sequence: Option<u64>,
    subsampling: Option<[bool; 2]>,
    limit: u64,
    partial: bool,
    replayed_through: u64,
    presentation: Option<Picture>,
    capture_presentation: bool,
}

impl ReplayProgress {
    // Capture can finish before the decoder publishes a failure. Settle accepted
    // input even when we already have the report and need no more pictures.
    fn receive(
        &mut self,
        cancelled: &dyn Fn() -> bool,
        mut next: impl FnMut() -> Result<Option<Picture>, DecodeError>,
    ) -> Result<(), Refusal> {
        while !cancelled() {
            let Some(picture) = next().map_err(|error| decode_failed(&error))? else {
                break;
            };
            self.keep(picture);
        }
        Ok(())
    }

    fn keep(&mut self, picture: Picture) {
        let provenance = picture.provenance();
        if self.capture_presentation
            && provenance.display == provenance.coded
            && absolute(provenance.coded) == Some(self.target)
        {
            self.presentation = Some(picture);
        }
    }
}

fn feed(
    decoder: &mut Decoder,
    capture: &BlockEvidenceCapture,
    input: impl Read,
    cancellation: &Cancellation,
    progress: &mut ReplayProgress,
    mut collect: impl FnMut() -> Result<(), Refusal>,
) -> Result<(), Refusal> {
    let cancelled = || cancellation.is_set();
    let mut reader = TemporalUnitReader::with_max_unit_bytes(
        BufReader::new(Checked::new(input.take(progress.limit), &cancelled)),
        MAX_UNIT_BYTES,
    );
    while !capture.is_finished() && !cancelled() {
        cancellation.give_way();
        let unit = match reader.next_temporal_unit() {
            Ok(unit) => unit,
            Err(_) if cancelled() => break,
            Err(error) => return Err(read_failed(&error)),
        };
        if cancelled() {
            break;
        }
        let Some(unit) = unit else {
            break;
        };
        let base = unit.offset.get();
        if base > progress.target {
            break;
        }
        let end = base
            .checked_add(unit.bytes.len() as u64)
            .ok_or_else(|| unsupported("The decoder input offset exceeds the source range."))?;
        if progress.partial && unit.pts.is_none() && end == progress.limit {
            return Err(unsupported(
                "The index does not verify the last raw temporal unit in this prefix.",
            ));
        }
        if let Some(offset) = progress.chroma_sequence
            && (base..end).contains(&offset)
        {
            progress.subsampling = stages::subsampling(&unit, offset, &cancelled);
            if cancelled() {
                break;
            }
        }
        if end <= progress.start {
            continue;
        }
        // The units before the first target decode at the same time. Wait for
        // them here, so that a failure always stops the replay before the
        // target. The capture takes one frame at a time, so wait for each unit
        // from there.
        let waits = progress.first < end;
        if waits {
            progress.receive(&cancelled, || decoder.wait_picture())?;
        }
        while decoder
            .send_data(unit.bytes, DataProps::default().with_user_data(base))
            .map_err(|error| decode_failed(&error))?
            != SendStatus::Accepted
        {
            if let Some(picture) = decoder.wait_picture().map_err(|e| decode_failed(&e))? {
                progress.keep(picture);
            }
        }
        progress.replayed_through = end;
        if waits {
            progress.receive(&cancelled, || decoder.wait_picture())?;
        } else {
            progress.receive(&cancelled, || decoder.get_picture())?;
        }
        collect()?;
        if progress.target < end {
            break;
        }
    }
    if !capture.is_finished() && !cancelled() {
        decoder.drain();
        progress.receive(&cancelled, || decoder.get_picture())?;
    }
    collect()
}

fn native_rect(rect: BlockRect) -> Result<PlaneRect, Refusal> {
    PlaneRect::new(
        rect.x as usize,
        rect.y as usize,
        rect.width as usize,
        rect.height as usize,
    )
    .map_err(|error| Refusal::new(AnalysisFailure::InvalidRequest, error.to_string()))
}

fn wire_rect(rect: PlaneRect) -> Result<BlockRect, Refusal> {
    let component = |value| {
        u32::try_from(value)
            .map_err(|_| unsupported("A block coordinate exceeds the protocol range."))
    };
    Ok(BlockRect {
        x: component(rect.x())?,
        y: component(rect.y())?,
        width: component(rect.width())?,
        height: component(rect.height())?,
    })
}

/// The protocol identity of a native node. The decision trace names its
/// blocks with the same mapping.
pub(crate) fn block_id(id: BlockEvidenceId) -> Result<BlockId, Refusal> {
    let tree = match id.tree {
        BlockEvidenceTree::Shared => BlockTree::Shared,
        BlockEvidenceTree::Luma => BlockTree::Luma,
        BlockEvidenceTree::Chroma => BlockTree::Chroma,
        _ => {
            return Err(unsupported(
                "The decoder returned an unknown partition tree.",
            ));
        }
    };
    Ok(BlockId {
        tree,
        tile: u32::try_from(id.tile)
            .map_err(|_| unsupported("A tile index exceeds the protocol range."))?,
        coded: wire_rect(id.coded)?,
    })
}

fn native_block(block: BlockId) -> Result<BlockEvidenceId, Refusal> {
    let tree = match block.tree {
        BlockTree::Shared => BlockEvidenceTree::Shared,
        BlockTree::Luma => BlockEvidenceTree::Luma,
        BlockTree::Chroma => BlockEvidenceTree::Chroma,
    };
    Ok(BlockEvidenceId::new(
        block.tile as usize,
        tree,
        native_rect(block.coded)?,
    ))
}

fn native_transform(id: BlockTransformId) -> Result<NativeTransformId, Refusal> {
    let block = native_block(id.block)?;
    let plane = match id.plane {
        SamplePlane::Y => PlaneId::Y,
        SamplePlane::U => PlaneId::U,
        SamplePlane::V => PlaneId::V,
    };
    Ok(NativeTransformId::new(block, plane, native_rect(id.coded)?))
}

fn transform_id(id: NativeTransformId) -> Result<BlockTransformId, Refusal> {
    Ok(BlockTransformId {
        block: block_id(id.block)?,
        plane: match id.plane {
            PlaneId::Y => SamplePlane::Y,
            PlaneId::U => SamplePlane::U,
            PlaneId::V => SamplePlane::V,
        },
        coded: wire_rect(id.coded)?,
    })
}

fn quantization(
    q: splot_decode::block_evidence::BlockCoefficientQuantization,
) -> Result<BlockCoefficientQuantization, Refusal> {
    Ok(BlockCoefficientQuantization {
        qindex: q.qindex,
        dc_quant: q.dc_quant,
        ac_quant: q.ac_quant,
        denominator: q.denominator,
        bit_depth: q.bit_depth.bits(),
        matrix: q
            .matrix
            .map(|m| {
                Ok::<_, Refusal>(BlockCoefficientMatrix {
                    level: u8::try_from(m.level)
                        .map_err(|_| unsupported("The matrix level exceeds the protocol range."))?,
                    user_defined: m.user_defined,
                })
            })
            .transpose()?,
    })
}

fn coefficients(values: BlockTransformCoefficients) -> Result<BlockCoefficients, Refusal> {
    let domain = match values.domain {
        NativeDomain::Plane => BlockCoefficientDomain::Plane,
        NativeDomain::CrossComponent { mode, .. } => {
            BlockCoefficientDomain::CrossComponent { mode }
        }
        _ => {
            return Err(unsupported(
                "The decoder returned an unknown coefficient domain.",
            ));
        }
    };
    let quantization = values.quantization.map(quantization).transpose()?;
    let size = |value| {
        u8::try_from(value)
            .map_err(|_| unsupported("The coefficient grid exceeds the protocol range."))
    };
    Ok(BlockCoefficients {
        id: transform_id(values.id)?,
        codec_revision: env!("SPLOT_CODEC_REVISION").into(),
        width: size(values.width)?,
        height: size(values.height)?,
        domain,
        quantized: values.quantized,
        dequantized: values.dequantized,
        scan: values.scan.map(<[u16]>::to_vec),
        eob: u16::try_from(values.eob)
            .map_err(|_| unsupported("The coefficient scan exceeds the protocol range."))?,
        use_tcq: values.use_tcq,
        forward_scan: values.forward_scan,
        dc_parity_hidden: values.dc_parity_hidden,
        quantization,
        secondary: values.secondary.map(|secondary| BlockSecondaryTransform {
            sec_tx_type: secondary.sec_tx_type,
            most_probable_stx_set: secondary.most_probable_stx_set,
        }),
    })
}

fn record(record: &BlockEvidenceRecord) -> Result<BlockRecord, Refusal> {
    let data = match record.data {
        BlockEvidenceData::Partition(split) => BlockData::Partition {
            split: partition_name(split).to_owned(),
        },
        BlockEvidenceData::Block(facts) => BlockData::Coding {
            has_chroma: facts.has_chroma,
            prediction: prediction::prediction(facts.prediction),
            qindex: facts.qindex,
            segment: facts.segment_id,
        },
        BlockEvidenceData::Motion(motion) => BlockData::Motion {
            motion: prediction::motion(motion)?,
        },
        BlockEvidenceData::Transform(transform) => BlockData::Transform {
            transform: BlockTransform {
                id: transform_id(transform.id)?,
                luma_coded: wire_rect(transform.luma_coded)?,
                details: transform.details.map(|details| BlockTransformDetails {
                    has_coefficients: details.has_coefficients,
                    plane_tx_type: details.plane_tx_type.map(|kind| kind.av2_name().to_owned()),
                    lossless: details.lossless,
                }),
            },
        },
        _ => return Err(unsupported("The decoder returned an unknown record kind.")),
    };
    Ok(BlockRecord {
        id: block_id(record.id)?,
        parent: record.parent.map(block_id).transpose()?,
        visible: record.visible.map(wire_rect).transpose()?,
        data,
    })
}

const fn partition_name(split: BlockPartition) -> &'static str {
    match split {
        BlockPartition::None => "PARTITION_NONE",
        BlockPartition::Horz => "PARTITION_HORZ",
        BlockPartition::Vert => "PARTITION_VERT",
        BlockPartition::Horz3 => "PARTITION_HORZ_3",
        BlockPartition::Vert3 => "PARTITION_VERT_3",
        BlockPartition::Horz4A => "PARTITION_HORZ_4A",
        BlockPartition::Horz4B => "PARTITION_HORZ_4B",
        BlockPartition::Vert4A => "PARTITION_VERT_4A",
        BlockPartition::Vert4B => "PARTITION_VERT_4B",
        BlockPartition::Split => "PARTITION_SPLIT",
    }
}

fn absolute(location: ObuLocation) -> Option<u64> {
    location.user_data.checked_add(location.offset.get())
}

fn offset(location: ObuLocation) -> Result<u64, Refusal> {
    absolute(location).ok_or_else(|| unsupported("The decoder returned an invalid source offset."))
}

fn unsupported(message: impl Into<String>) -> Refusal {
    Refusal::new(AnalysisFailure::Unsupported, message)
}

fn read_failed(error: &ReaderError) -> Refusal {
    let code = match error {
        ReaderError::Io(_) => AnalysisFailure::Io,
        ReaderError::UnitTooLarge { .. } => AnalysisFailure::LimitReached,
        ReaderError::Ivf(_) => AnalysisFailure::Unsupported,
    };
    Refusal::new(code, format!("Cannot read the replay unit. {error}"))
}

fn decode_failed(error: &DecodeError) -> Refusal {
    let code = match error {
        DecodeError::Limit { .. } => AnalysisFailure::LimitReached,
        DecodeError::Pool { .. } | DecodeError::Input { .. } | DecodeError::State { .. } => {
            AnalysisFailure::Io
        }
        _ => AnalysisFailure::Unsupported,
    };
    Refusal::new(code, format!("Cannot decode the replay unit. {error}"))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use studio_domain::blocks::{MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS};
    use studio_domain::layers::LayerDecodeSelection;

    use super::*;

    #[test]
    fn a_finished_capture_still_has_a_pending_decoder_error() -> Result<(), String> {
        use std::time::{Duration, Instant};

        // Keep only the delimiter, sequence header and dependent inter frame.
        let ivf = include_bytes!("../../tests/inspect/fixtures/syn-2frame-subpel-inter-64x64.ivf");
        let unit = [&ivf[44..69], &ivf[100..]].concat();
        let settings =
            replay_settings(LayerDecodeSelection::Default).map_err(|error| error.to_string())?;
        let request = BlockEvidenceRequest::new(|_| true, None, 1, 2048);
        let (mut decoder, capture) = Decoder::new_with_block_evidence(settings, request)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            decoder
                .send_data(&unit, DataProps::default())
                .map_err(|error| error.to_string())?,
            SendStatus::Accepted
        );
        decoder.drain();
        let start = Instant::now();
        while !capture.is_finished() {
            if start.elapsed() > Duration::from_secs(10) {
                return Err("The capture did not finish.".into());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut progress = ReplayProgress {
            start: 0,
            first: 26,
            target: 26,
            limit: unit.len() as u64,
            partial: false,
            replayed_through: unit.len() as u64,
            presentation: None,
            capture_presentation: false,
            chroma_sequence: None,
            subsampling: None,
        };
        let Err(failure) = progress.receive(&|| false, || decoder.wait_picture()) else {
            return Err("The missing access frame must stop replay.".into());
        };
        assert_eq!(failure.code, AnalysisFailure::Unsupported);
        let report = capture.take().ok_or("Missing failure report.")?;
        assert_eq!(report.status, BlockEvidenceStatus::DecodeFailed);
        assert!(report.frame.is_none());
        Ok(())
    }

    #[test]
    fn a_replay_from_the_last_key_frame_gives_the_same_evidence() -> Result<(), Refusal> {
        const PAIR: &[u8] =
            include_bytes!("../../tests/inspect/fixtures/syn-2frame-subpel-inter-64x64.ivf");
        // A key frame and an inter frame, two times.
        let mut stream = [PAIR, &PAIR[32..]].concat();
        let repeat = PAIR.len() as u64 - 32;
        let (key, inter) = (70 + repeat, 101 + repeat);
        let scope = StageScope {
            plane: SamplePlane::Y,
            include_grain: false,
            region: studio_domain::preview::SampleRect {
                x: 0,
                y: 0,
                width: 32,
                height: 32,
            },
        };
        let evidence = |stream: &[u8], start| {
            [
                (
                    BlockEvidenceKind::Structure,
                    MAX_BLOCK_RECORDS,
                    MAX_BLOCK_BYTES,
                ),
                (
                    BlockEvidenceKind::Stages(scope),
                    1,
                    studio_domain::stages::MAX_STAGE_BYTES,
                ),
            ]
            .into_iter()
            .map(|(kind, max_events, max_bytes)| {
                let query = BlockQuery {
                    coded_offset: inter,
                    selection: LayerDecodeSelection::Default,
                    kind,
                    region: None,
                    detail: None,
                    max_events,
                    max_bytes,
                };
                let len = stream.len() as u64;
                replay(stream, start, len, false, query, Cancellation::default())
            })
            .collect::<Result<Vec<_>, _>>()
        };
        let expected = evidence(&stream, 0)?;
        assert!(
            expected
                .iter()
                .all(|e| e.coverage == BlockCoverage::Complete)
        );
        assert!(!expected[0].records.is_empty() && !expected[1].stages.is_empty());
        // The decoder never gets the units before the key frame.
        stream[75..86].fill(0xff);
        for _ in 0..50 {
            assert!(evidence(&stream, 0).is_err());
        }
        assert_eq!(evidence(&stream, key)?, expected);
        Ok(())
    }

    struct Interrupt<'a> {
        source: &'a [u8],
        flag: &'a AtomicBool,
    }

    impl Read for Interrupt<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.source.read(buffer)?;
            self.flag.store(true, Ordering::SeqCst);
            Ok(count)
        }
    }

    #[test]
    fn tile_cancellation_during_read_stops_before_decoder_submission() -> Result<(), String> {
        let scope = StageScope {
            plane: SamplePlane::Y,
            include_grain: true,
            region: studio_domain::preview::SampleRect {
                x: 32,
                y: 0,
                width: 32,
                height: 32,
            },
        };
        let evidence = interrupt(
            BlockEvidenceKind::Stages(scope),
            studio_domain::stages::MAX_STAGE_BYTES,
        )?;
        assert_eq!(evidence.stages, []);
        Ok(())
    }

    #[test]
    fn interrupted_capture_cannot_retain_an_operation() -> Result<(), String> {
        let scope = StageScope {
            plane: SamplePlane::Y,
            include_grain: false,
            region: studio_domain::preview::SampleRect {
                x: 1,
                y: 2,
                width: 1,
                height: 1,
            },
        };
        for stage in [
            DecodeStage::Residual,
            DecodeStage::Reconstruction,
            DecodeStage::Ccso,
        ] {
            let evidence = interrupt(
                BlockEvidenceKind::Explain(scope, stage),
                studio_domain::blocks::operation_budget(stage, scope.plane),
            )?;
            assert!(evidence.operation.is_none() && evidence.stages.is_empty());
        }
        Ok(())
    }

    #[test]
    fn cancellation_during_read_stops_before_decoder_submission() -> Result<(), String> {
        interrupt(BlockEvidenceKind::Structure, MAX_BLOCK_BYTES)?;
        Ok(())
    }

    fn interrupt(kind: BlockEvidenceKind, max_bytes: u32) -> Result<BlockEvidence, String> {
        let source =
            include_bytes!("../../tests/inspect/fixtures/syn-2tile-zone1-edge-128x64-q192.ivf");
        let requested = Arc::new(AtomicBool::new(false));
        let input = Interrupt {
            source,
            flag: &requested,
        };
        let query = BlockQuery {
            coded_offset: 60,
            selection: LayerDecodeSelection::Default,
            kind,
            region: None,
            detail: None,
            max_events: if matches!(kind, BlockEvidenceKind::Explain(..)) {
                1
            } else {
                MAX_BLOCK_RECORDS
            },
            max_bytes,
        };
        let evidence = replay(
            input,
            0,
            source.len() as u64,
            false,
            query,
            Cancellation {
                requested: Arc::clone(&requested),
                ..Cancellation::default()
            },
        )
        .map_err(|error| error.message)?;
        assert_eq!(evidence.coverage, BlockCoverage::Cancelled);
        assert_eq!(evidence.replayed_through, 0);
        assert_eq!(evidence.records, []);
        Ok(evidence)
    }

    #[test]
    fn exhausted_operation_budget_discards_the_stage_and_operands() -> Result<(), Refusal> {
        use studio_domain::preview::SampleRect;

        let ten = &include_bytes!(
            "../../tests/preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf"
        )[..];
        for (bytes, coded_offset, x, y, stage, limit) in [
            (ten, 7835, 65, 56, DecodeStage::Reconstruction, 36),
            (ten, 7835, 127, 50, DecodeStage::Ccso, 36),
            (
                &include_bytes!("../../tests/inspect/fixtures/syn-2frame-subpel-inter-64x64.ivf")[..],
                101,
                1,
                1,
                DecodeStage::Prediction,
                2048,
            ),
            (
                &include_bytes!(
                    "../../tests/preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf"
                )[..],
                62,
                65,
                58,
                DecodeStage::Residual,
                8612,
            ),
        ] {
            let mut query = BlockQuery {
                coded_offset,
                selection: LayerDecodeSelection::Default,
                kind: BlockEvidenceKind::Explain(
                    StageScope {
                        plane: SamplePlane::Y,
                        region: SampleRect {
                            x,
                            y,
                            width: 1,
                            height: 1,
                        },
                        include_grain: false,
                    },
                    stage,
                ),
                region: None,
                detail: None,
                max_events: 1,
                max_bytes: limit + 1,
            };
            assert!(!query.is_valid());
            query.max_bytes = 100.min(limit / 2);
            assert!(query.is_valid());
            let evidence = replay(
                bytes,
                0,
                bytes.len() as u64,
                false,
                query,
                Cancellation::for_export(Arc::default()),
            )?;
            assert_eq!(evidence.coverage, BlockCoverage::Truncated);
            assert!(evidence.operation.is_none() && evidence.stages.is_empty());
        }
        Ok(())
    }
}
