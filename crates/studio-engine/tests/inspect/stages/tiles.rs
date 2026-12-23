// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c09-stage-tiles. The oracle observes the entire native plane in a
//! separate decoder, without the Studio worker, tile grid or wire mapping.

use std::{error::Error, fmt::Write, fs};

#[path = "tiles/export.rs"]
mod export;
#[path = "tiles/filtering.rs"]
mod filtering;
#[path = "tiles/prediction.rs"]
mod prediction;
#[path = "tiles/residual.rs"]
mod residual;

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

fn observed(
    bytes: &[u8],
    offset: u64,
    plane: SamplePlane,
    (x, y): (u32, u32),
    stage: DecodeStage,
    expected: i32,
) -> Result<studio_domain::blocks::BlockEvidence, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.ivf");
    fs::write(&path, bytes)?;
    let mut engine = Inspect::spawn()?;
    let capture = probe(&mut engine, &path, offset, plane)?;
    let mut tile = StageTile {
        capture: StageRegion {
            stage,
            region: rect(x, y, 1, 1),
            ..capture
        },
        index: 0,
        explain: false,
    };
    for explain in [false, true] {
        tile.explain = explain;
        let Event::AnalysisBlocksReady { evidence, .. } =
            engine.ask(Command::AnalysisStageTile {
                tile: Box::new(tile.clone()),
            })?
        else {
            return Err("Missing stage sample".into());
        };
        let stage = tile.samples(&evidence)?;
        assert_eq!(stage.sample(x, y), Some(expected));
        assert_eq!(evidence.operation.is_some(), explain);
        if explain {
            tile.capture.frame.layers.temporal ^= 1;
            assert_eq!(tile.samples(&evidence), Err(TileError::Mismatch));
            return Ok(*evidence);
        }
    }
    Err("No explanation".into())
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
    let simd = picture.simd_backend();
    match picture.decoded_frame().ok_or("Missing reconstruction")? {
        PictureFrame::Eight(frame) => frame.write_raw(simd, output)?,
        PictureFrame::Ten(frame) => frame.write_raw(simd, output)?,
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
    let observe = |region, budget| -> Result<_, Box<dyn Error>> {
        let request = BlockEvidenceRequest::new(
            move |coded| coded.user_data + coded.offset.get() == offset,
            None,
            1,
            budget,
        )
        .with_stage_samples(plane, region);
        let (decoder, observer) = Decoder::new_with_block_evidence(settings, request)?;
        let with_capture = decode(decoder, bytes)?;
        assert!(!plain.is_empty() && with_capture == plain);
        let report = observer.take().ok_or("Missing capture")?;
        assert_eq!(report.status, BlockEvidenceStatus::Complete);
        Ok(report)
    };
    let last = capture.tile_count().ok_or("No tiles")? - 1;
    for index in [0, last] {
        let r = capture.tile(index).ok_or("Missing edge tile")?;
        let tile = PlaneRect::new(
            r.x as usize,
            r.y as usize,
            r.width as usize,
            r.height as usize,
        )?;
        let report = observe(tile, super::MAX_STAGE_BYTES as usize)?;
        assert_eq!(report.stages.len(), 9);
        for stage in &report.stages {
            let missing = match (offset, index, stage.stage) {
                (74, 0, NativeStage::Prediction) => Some(StageEvidenceStatus::Uncaptured),
                (74, 127, NativeStage::Prediction | NativeStage::Residual) => {
                    Some(StageEvidenceStatus::Unsupported)
                }
                _ => None,
            };
            if let Some(reason) = missing {
                assert_eq!(stage.status, reason);
                assert_eq!(stage.region, None);
                assert_eq!(stage.samples.len(), 0);
            } else {
                assert_eq!(stage.region, Some(tile));
            }
        }
    }
    let report = observe(full, 5 * 1024 * 1024)?;
    assert_eq!(report.stages.len(), 9);
    // Upstream decoder-oracle.toml, avm_raw_sha256 for each complete stream.
    let avm = match offset {
        60 => "92e2f47d153066e5efa4188d0b9dcd926c583f686a82f0fef9c706a43d0c29e3",
        74 => "04c960d34206732f75c761f8981109d281e15ae008b64fd203ee56b210a04d63",
        7835 => "88ed1eec0b69461416d840c759eaf37570b283d3c02ed18c482aa1a75a4f1a9f",
        _ => return Err("Missing AVM digest".into()),
    };
    assert_eq!(hex(Sha256::digest(plain))?, avm);
    for stage in &report.stages {
        assert_eq!(stage.plane_extent, full);
        if offset == 74 && matches!(stage.stage, NativeStage::Prediction | NativeStage::Residual) {
            assert_eq!(stage.status, StageEvidenceStatus::Uncaptured);
            assert_eq!(stage.region, None);
            assert_eq!(stage.samples.len(), 0);
        } else {
            assert_eq!(stage.region, Some(full), "{:?}", stage.stage);
        }
        assert_eq!(stage.bit_depth.bits(), capture.bit_depth);
    }
    Ok(report.stages)
}

fn hex(bytes: impl IntoIterator<Item = u8>) -> Result<String, std::fmt::Error> {
    let mut digest = String::new();
    for byte in bytes {
        write!(digest, "{byte:02x}")?;
    }
    Ok(digest)
}

fn stitch(
    engine: &mut Inspect,
    path: &std::path::Path,
    capture: &StageRegion,
    expected: &StageEvidence,
) -> TestResult {
    let (exported, status) = export::reopen(path, capture)?;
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
        assert_eq!(
            status[usize::try_from(stream.completed() - 1)?],
            u8::from(tile.status == StageStatus::Applied)
        );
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

    let mut hash = Sha256::new();
    for y in 0..area.height {
        for x in 0..area.width {
            let at = ((area.y + y) * capture.extent.width + area.x + x) as usize;
            let sample = stitched[(y * area.width + x) as usize].ok_or("Missing sample")?;
            assert_eq!(sample, expected.samples[at], "{x},{y}");
            assert_eq!(exported[(y * area.width + x) as usize], sample, "{x},{y}");
            hash.update(sample.to_le_bytes());
        }
    }
    assert_eq!(hex(hash.finalize())?, golden(capture)?);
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
        (GDF, 74, SamplePlane::Y, 8, 512, 256, rect(0, 0, 512, 256)),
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
            if offset == 74 {
                if matches!(stage, DecodeStage::Prediction | DecodeStage::Residual) {
                    export::incomplete(&path, &capture)?;
                    continue;
                }
                if stage == DecodeStage::Gdf {
                    assert_eq!(expected.samples[512 * 42 + 503], 249);
                }
            }
            stitch(&mut engine, &path, &capture, expected)?;
        }
        assert_eq!(fs::read(path)?, bytes);
    }
    Ok(())
}

fn command(capture: &StageRegion, index: u64) -> Command {
    Command::AnalysisStageTile {
        tile: Box::new(StageTile {
            explain: false,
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

    let first = StageTile {
        capture,
        index: 0,
        explain: false,
    };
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
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // The verified reader denies data writes and deletion. An attribute-only
        // handle can still change the modification time in the source fingerprint.
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        fs::File::options()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .open(&path)?
            .set_modified(std::time::UNIX_EPOCH)?;
    }
    #[cfg(not(windows))]
    {
        let mut changed = MULTI_TILE.to_vec();
        changed[60] ^= 1;
        fs::write(&path, changed)?;
    }
    let next = stream.request(engine.next_id).ok_or("Missing request")?;
    assert_eq!(
        failure(&engine.ask(next)?),
        Some(AnalysisFailure::SourceChanged)
    );
    let _ = stream.stop();
    assert!(!stream.is_complete());
    assert_eq!(stream.completed(), 1);
    Ok(())
}

#[test]
fn a_stopped_stream_discards_racing_replies() -> TestResult {
    use studio_domain::protocol::ErrorCode;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cancel.ivf");
    fs::write(&path, GDF)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 74, SamplePlane::Y)?;
    capture.stage = DecodeStage::Gdf;
    capture.region = rect(480, 32, 32, 64);
    let mut stream = StageStream::new(capture).ok_or("Invalid region")?;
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
    let mut stream = StageStream::new(capture.clone()).ok_or("Invalid region")?;
    let id = engine.next_id;
    let Event::AnalysisBlocksReady {
        document,
        mut evidence,
    } = engine.ask(stream.request(id).ok_or("Missing request")?)?
    else {
        return Err("Missing grain status".into());
    };
    assert_eq!(
        stream.accept(id, document, &evidence),
        Err(TileError::Unavailable(StageStatus::Skipped))
    );
    assert_eq!(evidence.stages[0].samples, [] as [i32; 0]);
    evidence.stages[0].region = capture.tile(0);
    evidence.stages[0].samples = vec![100; 1024];
    assert_eq!(
        StageTile {
            capture,
            index: 0,
            explain: false
        }
        .samples(&evidence),
        Err(TileError::Mismatch)
    );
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

// Full-plane Splot v0.4.0 observations cropped to the documented
// rectangles. Hash the signed little-endian i32 samples in raster order.
fn golden(capture: &StageRegion) -> Result<&'static str, Box<dyn Error>> {
    use DecodeStage::{
        Ccso, Cdef, Deblock, Gdf, Prediction, Reconstruction, Reference, Residual, Restoration,
    };
    use SamplePlane::{U, Y};
    if capture.frame.coded_offset == 74 {
        return Ok(match capture.stage {
            Reconstruction => "3324e00597177234d9a702b806271e9ede62045c89683aaee0f3469fc518886d",
            Deblock => "a534ce226dacf98416be831874408c2184b5bf7879e3336ae1dea888f6b43182",
            Cdef | Ccso | Restoration => {
                "f62a5bdb2066ef2a7929c28769ce3cda8554661bef58c8f38e488283415f15b6"
            }
            Gdf | Reference => "e2d684f9cb06270b0c54ee7371e46464927a75733212402b02effda22dced4e9",
            _ => return Err("Missing full-plane samples".into()),
        });
    }
    Ok(match (capture.bit_depth, capture.plane, capture.stage) {
        (8, Y, Prediction) => "3d292d972d969314ba30c0cd722fb190293f35f5595a9decbef6dd08926967d9",
        (8, Y, Residual) => "1946fe9ea5ede4f440eaa00624d15eecb666eb679685b518a378b27848d1c9f2",
        (8, Y, Reconstruction | Deblock | Cdef | Ccso | Restoration | Gdf | Reference) => {
            "94b82d749580804451cd6c345cc6553c6892b7057f3d8186edc8b05ffab60519"
        }
        (10, U, Prediction) => "4b1fe3b3c315311577262a07d8b5b98a82a42e22aa3202d55b471f10126c0304",
        (10, U, Residual) => "20c02c6fd621d97db6fdc01627960fe5b1b693dce0d60119f64dc81fe2452503",
        (10, U, Reconstruction) => {
            "b4030c94186ed4dd0c9efe8f0da20f883460a244fb51e4e7492f206c70a24170"
        }
        (10, U, Deblock) => "2a82dd16bdbfdab949c608e07121a9110f29aa4d9aa7c8d23369f5366b5d7d1b",
        (10, U, Cdef) => "c4cbd2c1c51a704f122090fb207a706ce4b76f5e5f15f340c33d49fba663c9a2",
        (10, U, Ccso) => "b2c814adb7544d9faf2c0099786f1cceefe4bca37de1b5fedda53b4ff2d2cf90",
        (10, U, Restoration | Gdf | Reference) => {
            "046dad4a0e50868da29745f4bda9853c95e32fbb940a38dc766b689c443d5555"
        }
        (10, Y, Prediction) => "03b152784d0a485f01f3686d503eb97f4f0181840cec213ce0eac42cbadb98a1",
        (10, Y, Residual) => "ff6f2fb94daac41c881cabc906e2ba2aa537b979f3fcaee4e6bab474357a64b5",
        (10, Y, Reconstruction) => {
            "5feb31af3fe02463257cb9b3bac07ea6487aa238cbe93c2217a36fdeb5402202"
        }
        (10, Y, Deblock) => "288c5dfae49cab268e4b2ca7f5b7c11ceab0d863e5f71d6241a09a90afe282d8",
        (10, Y, Cdef) => "3bc4dd38a3272b90a434b39ab8048c5337f64a59d7bcb862d34ca7e6bd02fffb",
        (10, Y, Ccso) => "65e321498d41840440d7713e6f2db683c6c5d027a64ccb4eefb6b597020f7690",
        (10, Y, Restoration | Gdf | Reference) => {
            "68aefa8afabe52229a7eab683d79b9efd31f3fbc5a0fd5e684915a96a300f333"
        }
        _ => return Err("Missing c09-stage-tiles digest".into()),
    })
}

#[test]
fn losing_the_worker_during_the_second_tile_preserves_one_verified_tile() -> TestResult {
    use std::io::{self, Write};
    use studio_domain::job::WirePath;
    use studio_domain::protocol::{Envelope, ProtocolError, read_event, write_message};
    use studio_engine::worker::SessionError;

    // Close the engine's output after the second tile header reaches the
    // reader. No scheduling assumptions about the decoder or pipe capacity.
    struct Disconnect {
        pipe: Option<io::PipeWriter>,
        tiles: usize,
    }
    impl Write for Disconnect {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() == 32 * 32 * size_of::<i32>() {
                self.tiles += 1;
                if self.tiles == 2 {
                    self.pipe.take();
                }
            }
            self.pipe
                .as_mut()
                .ok_or(io::ErrorKind::BrokenPipe)?
                .write(data)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.pipe.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.flush()
        }
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("interrupted.ivf");
    fs::write(&path, MULTI_TILE)?;
    let capture = probe(&mut Inspect::spawn()?, &path, 60, SamplePlane::Y)?;
    let mut stream = StageStream::new(capture).ok_or("Invalid region")?;
    let (mut input, mut requests) = io::pipe()?;
    let (mut replies, output) = io::pipe()?;
    let worker = std::thread::spawn(move || {
        studio_engine::inspect::run(
            &mut input,
            Disconnect {
                pipe: Some(output),
                tiles: 0,
            },
        )
    });
    write_message(
        &mut requests,
        &Envelope::new(
            1,
            Command::AnalysisOpen {
                document: 1,
                source: WirePath::from_path(&path),
                expected: None,
            },
        ),
    )?;
    let (open, _) = read_event(&mut replies)?.ok_or("No document")?;
    assert!(matches!(
        open.body,
        Event::AnalysisOpened { document: 1, .. }
    ));
    write_message(
        &mut requests,
        &Envelope::new(2, stream.request(2).ok_or("No first tile")?),
    )?;
    let (reply, _) = read_event(&mut replies)?.ok_or("No first reply")?;
    let Event::AnalysisBlocksReady { document, evidence } = reply.body else {
        return Err("Missing first tile".into());
    };
    stream.accept(reply.request_id, document, &evidence)?;
    write_message(
        &mut requests,
        &Envelope::new(3, stream.request(3).ok_or("No second tile")?),
    )?;
    assert!(matches!(
        read_event(&mut replies),
        Err(ProtocolError::Truncated)
    ));
    drop(requests);
    let result = worker.join().map_err(|_| "Worker panicked")?;
    assert!(matches!(
        result, Err(SessionError::Write(ProtocolError::Io(error))) if error.kind() == io::ErrorKind::BrokenPipe
    ));
    assert_eq!(
        stream.stop(),
        Some(Command::AnalysisCancelBlocks {
            document: 1,
            blocks: 3
        })
    );
    assert_eq!(stream.completed(), 1);
    assert!(!stream.is_complete());
    assert!(stream.request(4).is_none());
    Ok(())
}

#[test]
fn process_exit_after_the_second_header_cannot_commit_the_tile() -> TestResult {
    use studio_domain::protocol::read_message;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("exit.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let capture = probe(&mut engine, &path, 60, SamplePlane::Y)?;
    let mut stream = StageStream::new(capture).ok_or("Invalid region")?;
    let id = engine.next_id;
    let Event::AnalysisBlocksReady { document, evidence } =
        engine.ask(stream.request(id).ok_or("Missing request")?)?
    else {
        return Err("Missing first tile".into());
    };
    stream.accept(id, document, &evidence)?;
    let second = engine.next_id;
    engine.send(vec![stream.request(second).ok_or("Missing request")?])?;
    let header = read_message::<Event>(&mut engine.stdout)?.ok_or("Missing second header")?;
    assert_eq!(header.request_id, second);
    let Event::AnalysisBlocksReady { document, evidence } = header.body else {
        return Err("Missing second tile header".into());
    };
    engine.child.kill()?;
    assert!(!engine.child.wait()?.success());
    // The OS may already have buffered some or all of the payload.
    // Discard it when this worker generation exits.
    std::io::copy(&mut engine.stdout, &mut std::io::sink())?;
    assert!(engine.next().is_err());
    assert!(stream.stop().is_some());
    assert_eq!(
        stream.accept(second, document, &evidence),
        Err(TileError::Stale)
    );
    assert_eq!(stream.completed(), 1);
    assert!(!stream.is_complete());
    Ok(())
}
