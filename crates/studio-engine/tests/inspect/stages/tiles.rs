// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c09-stage-tiles. The oracle observes the entire native plane in a
//! separate decoder, without the Studio worker, tile grid or wire mapping.

use std::{error::Error, fmt::Write, fs};

use sha2::{Digest, Sha256};
use splot_core::stream_reader::TemporalUnitReader;
use splot_decode::block_evidence::{
    BlockEvidenceRequest, BlockEvidenceStatus, DecodeStage as NativeStage, StageEvidence,
    StageEvidenceStatus,
};
use splot_decode::{
    DataProps, Decoder, DecoderSettings, FrameDelay, PictureFrame, PlaneId, PlaneRect, SendStatus,
    ThreadCount,
};
use splot_recon::DecodedFrameHashInput;
use studio_domain::stages::{StageRegion, StageStream, StageTile, TileError};

use super::{
    AnalysisFailure, BlockCoverage, BlockEvidenceKind, Command, DecodeStage, Event, Inspect,
    MULTI_TILE, SamplePlane, SampleRect, StageStatus, TestResult, failure, query,
};

const TEN: &[u8] =
    include_bytes!("../../preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf");
const GDF: &[u8] = include_bytes!("../fixtures/syn-gdf-xtile-lr-512x256-q190.ivf");

fn rect(x: u32, y: u32, width: u32, height: u32) -> SampleRect {
    SampleRect {
        x,
        y,
        width,
        height,
    }
}

fn probe(
    engine: &mut Inspect,
    path: &std::path::Path,
    offset: u64,
    plane: SamplePlane,
) -> Result<StageRegion, Box<dyn Error>> {
    let summary = engine.open(1, path)?;
    let mut query = query(offset, rect(0, 0, 1, 1));
    let BlockEvidenceKind::Stages(ref mut scope) = query.kind else {
        unreachable!()
    };
    scope.plane = plane;
    scope.include_grain = false;
    let Event::AnalysisBlocksReady { evidence, .. } =
        engine.ask(Command::AnalysisBlocks { document: 1, query })?
    else {
        return Err("Missing stage probe.".into());
    };
    let reference = evidence
        .stages
        .iter()
        .find(|s| s.stage == DecodeStage::Reference)
        .ok_or("Missing reference")?;
    let extent = reference.plane_extent.ok_or("No visible plane")?;
    Ok(StageRegion {
        document: 1,
        digest: *summary.digest.ok_or("Missing source digest")?,
        codec_revision: env!("SPLOT_CODEC_REVISION").into(),
        frame: evidence.frame.ok_or("Missing coded frame")?,
        selection: query.selection,
        stage: DecodeStage::Reference,
        plane,
        include_grain: false,
        bit_depth: reference.bit_depth,
        extent,
        region: extent,
    })
}

fn decode(mut decoder: Decoder, bytes: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut reader = TemporalUnitReader::new(bytes);
    let mut output = Vec::new();
    while let Some(unit) = reader.next_temporal_unit()? {
        let props = DataProps::default().with_user_data(unit.offset.get());
        assert_eq!(decoder.send_data(unit.bytes, props)?, SendStatus::Accepted);
        while let Some(picture) = decoder.wait_picture()? {
            append(&picture, &mut output)?;
        }
    }
    decoder.drain();
    while let Some(picture) = decoder.get_picture()? {
        append(&picture, &mut output)?;
    }
    Ok(output)
}

fn append(picture: &splot_decode::Picture, output: &mut Vec<u8>) -> TestResult {
    match picture.decoded_frame().ok_or("Missing reconstruction")? {
        PictureFrame::Eight(frame) => DecodedFrameHashInput::new(frame).write_to(output)?,
        PictureFrame::Ten(frame) => DecodedFrameHashInput::new(frame).write_to(output)?,
    }
    Ok(())
}

fn oracle(bytes: &[u8], capture: &StageRegion) -> Result<Vec<StageEvidence>, Box<dyn Error>> {
    let settings = DecoderSettings::default()
        .with_threads(ThreadCount::from(1))
        .with_frame_delay(FrameDelay::from(1))
        .with_skip_film_grain(true);
    let plain = decode(Decoder::new(settings)?, bytes)?;
    let offset = capture.frame.coded_offset;
    let plane = match capture.plane {
        SamplePlane::Y => PlaneId::Y,
        SamplePlane::U => PlaneId::U,
        SamplePlane::V => PlaneId::V,
    };
    let extent = capture.extent;
    let full = PlaneRect::new(0, 0, extent.width as usize, extent.height as usize)?;
    let request = BlockEvidenceRequest::new(
        move |coded| coded.user_data + coded.offset.get() == offset,
        None,
        1,
        5 * 1024 * 1024,
    )
    .with_stage_samples(plane, full);
    let (decoder, observer) = Decoder::new_with_block_evidence(settings, request)?;
    let with_capture = decode(decoder, bytes)?;
    assert!(!plain.is_empty() && with_capture == plain);
    let report = observer.take().ok_or("No full-plane capture")?;
    assert_eq!(report.status, BlockEvidenceStatus::Complete);
    assert_eq!(report.stages.len(), 9);
    // Upstream decoder-oracle.toml, avm_raw_sha256 for each complete stream.
    let avm = match offset {
        60 => "92e2f47d153066e5efa4188d0b9dcd926c583f686a82f0fef9c706a43d0c29e3",
        7835 => "88ed1eec0b69461416d840c759eaf37570b283d3c02ed18c482aa1a75a4f1a9f",
        _ => return Err("Missing AVM digest".into()),
    };
    let mut digest = String::new();
    for byte in Sha256::digest(plain) {
        write!(digest, "{byte:02x}")?;
    }
    assert_eq!(digest, avm);
    for stage in &report.stages {
        assert_eq!(stage.plane_extent, full);
        assert_eq!(stage.region, Some(full), "{:?}", stage.stage);
        assert_eq!(stage.bit_depth.bits(), capture.bit_depth);
    }
    Ok(report.stages)
}

fn stitch(engine: &mut Inspect, capture: &StageRegion, expected: &StageEvidence) -> TestResult {
    let mut stream = StageStream::new(capture.clone()).ok_or("Invalid region")?;
    let area = capture.region;
    let mut stitched = vec![None; (area.width * area.height) as usize];
    let mut applied = false;
    while !stream.is_complete() {
        let id = engine.next_id;
        let command = stream.request(id).ok_or("No next tile")?;
        assert!(stream.request(id + 1).is_none());
        let Event::AnalysisBlocksReady { document, evidence } = engine.ask(command)? else {
            return Err("Missing tile reply".into());
        };
        let tile = stream.accept(id, document, &evidence)?;
        assert!(tile.samples.len() <= 1024);
        if expected.status == StageEvidenceStatus::Skipped {
            assert_eq!(tile.status, StageStatus::Skipped);
        }
        applied |= tile.status == StageStatus::Applied;
        let r = tile.region.ok_or("Missing tile samples")?;
        for y in r.y..r.y + r.height {
            for x in r.x..r.x + r.width {
                let index = ((y - area.y) * area.width + x - area.x) as usize;
                assert_eq!(
                    stitched[index].replace(tile.sample(x, y).ok_or("Hole")?),
                    None
                );
            }
        }
    }
    assert_eq!(Some(stream.completed()), capture.tile_count());
    assert_eq!(
        stream.completed(),
        u64::from(area.width.div_ceil(32) * area.height.div_ceil(32))
    );
    assert!(stream.request(engine.next_id).is_none());
    if area == capture.extent {
        assert_eq!(applied, expected.status == StageEvidenceStatus::Applied);
    }

    for y in 0..area.height {
        for x in 0..area.width {
            let at = ((area.y + y) * capture.extent.width + area.x + x) as usize;
            let sample = expected.samples[at];
            assert_eq!(
                stitched[(y * area.width + x) as usize],
                Some(sample),
                "{x},{y}"
            );
        }
    }
    Ok(())
}

#[test]
fn c09_stage_tiles_match_full_plane_observations_and_preserve_decoded_output() -> TestResult {
    let dir = tempfile::tempdir()?;
    for (bytes, offset, plane, depth, width, height, area) in [
        (
            MULTI_TILE,
            60,
            SamplePlane::Y,
            8,
            128,
            64,
            rect(33, 9, 95, 55),
        ),
        (TEN, 7835, SamplePlane::U, 10, 67, 69, rect(0, 0, 67, 69)),
        (TEN, 7835, SamplePlane::Y, 10, 134, 69, rect(63, 27, 71, 42)),
    ] {
        let path = dir.path().join(format!("{offset}-{plane:?}.ivf"));
        fs::write(&path, bytes)?;
        let mut engine = Inspect::spawn()?;
        let mut capture = probe(&mut engine, &path, offset, plane)?;
        assert_eq!(capture.extent, rect(0, 0, width, height));
        assert_eq!(capture.bit_depth, depth);
        capture.region = area;
        let key = capture.clone();
        let stages =
            studio_engine::job::spawn(move || oracle(bytes, &key).map_err(|e| e.to_string()))?
                .join()
                .map_err(|_| "Stage decoder failed")??;
        let boundaries = [
            NativeStage::Prediction,
            NativeStage::Residual,
            NativeStage::Reconstruction,
            NativeStage::Deblock,
            NativeStage::Cdef,
            NativeStage::Ccso,
            NativeStage::Restoration,
            NativeStage::Gdf,
            NativeStage::Reference,
        ];
        for (i, (stage, boundary)) in DecodeStage::ALL.into_iter().zip(boundaries).enumerate() {
            let expected = stages
                .iter()
                .find(|s| s.stage == boundary)
                .ok_or("Missing boundary")?;
            if offset == 7835 && plane == SamplePlane::Y {
                let values = [375, 622, 997, 935, 916, 895, 901, 901, 901];
                assert_eq!(expected.samples[50 * 134 + 127], values[i]);
            }
            capture.stage = stage;
            stitch(&mut engine, &capture, expected)?;
        }
    }
    Ok(())
}

fn command(capture: &StageRegion, index: u64) -> Command {
    Command::AnalysisStageTile {
        tile: Box::new(StageTile {
            capture: capture.clone(),
            index,
        }),
    }
}

#[test]
fn incomplete_duplicate_overlapping_and_stale_tiles_cannot_finish_a_region() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tiles.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let capture = probe(&mut engine, &path, 60, SamplePlane::Y)?;
    let Event::AnalysisBlocksReady { evidence, .. } = engine.ask(command(&capture, 0))? else {
        return Err("Missing tile".into());
    };
    let mut stream = StageStream::new(capture.clone()).ok_or("Invalid region")?;
    assert_eq!(stream.request(4), Some(command(&capture, 0)));
    assert_eq!(stream.accept(3, 1, &evidence), Err(TileError::Stale));
    assert_eq!(stream.accept(4, 2, &evidence), Err(TileError::Stale));
    stream.accept(4, 1, &evidence)?;
    assert_eq!(stream.completed(), 1);
    assert!(!stream.is_complete());
    assert_eq!(stream.accept(4, 1, &evidence), Err(TileError::Stale));
    assert!(stream.request(4).is_none());
    assert_eq!(stream.request(5), Some(command(&capture, 1)));
    assert_eq!(stream.accept(5, 1, &evidence), Err(TileError::Mismatch));
    assert_eq!(stream.completed(), 1);
    assert!(stream.request(6).is_none());

    let mut stream = StageStream::new(capture.clone()).ok_or("Invalid region")?;
    stream.request(6).ok_or("Missing first request")?;
    stream.accept(6, 1, &evidence)?;
    stream.request(7).ok_or("Missing second request")?;
    let mut overlap = evidence.clone();
    let BlockEvidenceKind::Stages(ref mut scope) = overlap.query.kind else {
        unreachable!()
    };
    scope.region.x = 31;
    overlap.stages[0].region = Some(scope.region);
    assert!(overlap.matches(overlap.query));
    assert_eq!(stream.accept(7, 1, &overlap), Err(TileError::Mismatch));
    assert!(!stream.is_complete());

    let first = StageTile { capture, index: 0 };
    let mut partial = evidence.clone();
    partial.stages[0].region = Some(rect(0, 0, 32, 31));
    partial.stages[0].samples.truncate(32 * 31);
    assert!(partial.matches(partial.query));
    assert_eq!(first.samples(&partial), Err(TileError::Mismatch));
    let mut truncated = evidence.clone();
    truncated.coverage = BlockCoverage::Truncated;
    assert_eq!(
        first.samples(&truncated),
        Err(TileError::Incomplete(BlockCoverage::Truncated))
    );
    let mut wrong_extent = evidence;
    wrong_extent.stages[0].plane_extent = Some(rect(0, 0, 129, 64));
    assert_eq!(first.samples(&wrong_extent), Err(TileError::Mismatch));
    Ok(())
}

#[test]
fn stage_tiles_reject_invalid_identity_bounds_and_source_mutation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stale.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let capture = probe(&mut engine, &path, 60, SamplePlane::Y)?;
    let mut huge = capture.clone();
    huge.extent = rect(0, 0, u32::MAX, u32::MAX);
    huge.region = huge.extent;
    let count = huge.tile_count().ok_or("Missing count")?;
    assert_eq!(count, 1_u64 << 54);
    assert_eq!(
        huge.tile(count - 1),
        Some(rect(u32::MAX - 31, u32::MAX - 31, 31, 31))
    );
    assert_eq!(huge.tile(count), None);
    assert!(StageStream::new(huge).is_some());
    let mut wrong = vec![capture.clone(); 9];
    wrong[0].digest.bytes -= 1;
    wrong[1].codec_revision.clear();
    wrong[2].frame.layers.embedded += 1;
    wrong[3].extent.width += 1;
    wrong[4].bit_depth = 10;
    wrong[5].region.width = u32::MAX;
    wrong[5].region.x = 1;
    wrong[6].region.height = 0;
    wrong[7].stage = DecodeStage::Grain;
    wrong[8].digest.sha256 = "0".repeat(64);
    for changed in wrong {
        assert_eq!(
            failure(&engine.ask(command(&changed, 0))?),
            Some(AnalysisFailure::InvalidRequest)
        );
    }
    assert_eq!(
        failure(&engine.ask(command(&capture, 8))?),
        Some(AnalysisFailure::InvalidRequest)
    );
    let mut stale = capture.clone();
    stale.document += 1;
    assert_eq!(
        failure(&engine.ask(command(&stale, 0))?),
        Some(AnalysisFailure::UnknownDocument)
    );
    let mut stream = StageStream::new(capture).ok_or("Invalid region")?;
    let id = engine.next_id;
    let Event::AnalysisBlocksReady { document, evidence } =
        engine.ask(stream.request(id).ok_or("Missing request")?)?
    else {
        return Err("Missing first tile".into());
    };
    stream.accept(id, document, &evidence)?;
    let mut changed = MULTI_TILE.to_vec();
    changed[60] ^= 1;
    match fs::write(&path, changed) {
        Err(error) if cfg!(windows) => assert_eq!(error.raw_os_error(), Some(32)),
        result => {
            result?;
            let next = stream.request(engine.next_id).ok_or("Missing request")?;
            assert_eq!(
                failure(&engine.ask(next)?),
                Some(AnalysisFailure::SourceChanged)
            );
        }
    }
    let _ = stream.stop();
    assert!(!stream.is_complete());
    assert_eq!(stream.completed(), 1);
    Ok(())
}

#[test]
fn a_stopped_stream_discards_racing_replies_and_worker_exit_keeps_partial_coverage() -> TestResult {
    use studio_domain::protocol::ErrorCode;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cancel.ivf");
    fs::write(&path, GDF)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 74, SamplePlane::Y)?;
    capture.stage = DecodeStage::Gdf;
    capture.region = rect(480, 32, 32, 64);
    let mut stream = StageStream::new(capture.clone()).ok_or("Invalid region")?;
    let id = engine.next_id;
    let Event::AnalysisBlocksReady { document, evidence } =
        engine.ask(stream.request(id).ok_or("Missing request")?)?
    else {
        return Err("Missing first tile".into());
    };
    let samples = stream.accept(id, document, &evidence)?;
    assert_eq!(samples.status, StageStatus::Applied);
    assert_eq!(samples.sample(503, 42), Some(249));
    let request = engine.next_id;
    let tile = stream.request(request).ok_or("Missing second tile")?;
    let cancel = stream.stop().ok_or("Missing cancellation")?;
    assert_eq!(
        cancel,
        Command::AnalysisCancelBlocks {
            document,
            blocks: request
        }
    );
    let ids = engine.send(vec![tile, cancel])?;
    let replies = [engine.next()?, engine.next()?];
    let ack = replies
        .iter()
        .find(|r| r.request_id == ids[1])
        .ok_or("No cancellation response")?;
    assert!(matches!(
        ack.body,
        Event::CancelRequested
            | Event::Error {
                code: ErrorCode::WrongState,
                ..
            }
    ));
    let answer = replies
        .iter()
        .find(|r| r.request_id == request)
        .ok_or("No tile response")?;
    match &answer.body {
        Event::AnalysisBlocksReady { document, evidence } => {
            assert_eq!(
                stream.accept(request, *document, evidence),
                Err(TileError::Stale)
            );
        }
        other => assert_eq!(failure(other), Some(AnalysisFailure::Cancelled)),
    }
    assert!(!stream.is_complete());
    assert!(stream.request(engine.next_id).is_none());
    assert_eq!(stream.completed(), 1);

    let mut interrupted = StageStream::new(capture).ok_or("Invalid region")?;
    let tile = interrupted.request(engine.next_id).ok_or("Missing tile")?;
    engine.child.kill()?;
    engine.child.wait()?;
    assert!(engine.send(vec![tile]).is_err());
    let _ = interrupted.stop();
    assert!(!interrupted.is_complete());
    Ok(())
}

#[test]
fn absent_grain_has_no_samples_and_never_completes_the_stream() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grain.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 60, SamplePlane::Y)?;
    capture.stage = DecodeStage::Grain;
    capture.include_grain = true;
    let mut stream = StageStream::new(capture).ok_or("Invalid region")?;
    let id = engine.next_id;
    let Event::AnalysisBlocksReady { document, evidence } =
        engine.ask(stream.request(id).ok_or("Missing request")?)?
    else {
        return Err("Missing grain status".into());
    };
    assert_eq!(
        stream.accept(id, document, &evidence),
        Err(TileError::Unavailable(StageStatus::Skipped))
    );
    assert_eq!(evidence.stages[0].samples, [] as [i32; 0]);
    assert!(!stream.is_complete());
    Ok(())
}

#[test]
fn grain_tiles_use_the_direct_display_without_changing_the_reference() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("presentation.ivf");
    fs::write(&path, super::GRAIN)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 2412, SamplePlane::Y)?;
    capture.include_grain = true;
    for (stage, expected) in [(DecodeStage::Grain, 110), (DecodeStage::Reference, 120)] {
        capture.stage = stage;
        let mut stream = StageStream::new(capture.clone()).ok_or("Invalid region")?;
        for index in 0..4 {
            let id = engine.next_id;
            let Event::AnalysisBlocksReady { document, evidence } =
                engine.ask(stream.request(id).ok_or("Missing request")?)?
            else {
                return Err("Missing stage tile".into());
            };
            let tile = stream.accept(id, document, &evidence)?;
            assert_eq!(tile.status, StageStatus::Applied);
            assert_eq!(tile.samples.len(), 1024);
            if index == 0 {
                assert_eq!(tile.sample(3, 5), Some(expected));
            }
        }
        assert!(stream.is_complete());
    }
    Ok(())
}
