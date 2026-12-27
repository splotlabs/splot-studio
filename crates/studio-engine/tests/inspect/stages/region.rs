// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c09-stage-region. The oracle observes the entire native plane in a
//! separate decoder, without the Studio worker or wire mapping.

use std::{error::Error, fmt::Write, fs};

#[path = "region/export.rs"]
mod export;
#[path = "region/filtering.rs"]
mod filtering;
#[path = "region/prediction.rs"]
mod prediction;
#[path = "region/residual.rs"]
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
use studio_domain::blocks::BlockEvidence;
use studio_domain::stages::{StageError, StageRegion, StageRequest};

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
) -> Result<BlockEvidence, Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.ivf");
    fs::write(&path, bytes)?;
    let mut engine = Inspect::spawn()?;
    let capture = probe(&mut engine, &path, offset, plane)?;
    let mut request = StageRequest {
        capture: StageRegion {
            stage,
            region: rect(x, y, 1, 1),
            ..capture
        },
        explain: false,
    };
    for explain in [false, true] {
        request.explain = explain;
        let evidence = read(&mut engine, &request)?;
        let stage = request.samples(&evidence)?;
        assert_eq!(stage.sample(x, y), Some(expected));
        assert_eq!(evidence.operation.is_some(), explain);
        if explain {
            request.capture.frame.layers.temporal ^= 1;
            assert_eq!(request.samples(&evidence), Err(StageError::Mismatch));
            return Ok(evidence);
        }
    }
    Err("No explanation".into())
}

fn command(request: &StageRequest) -> Command {
    Command::AnalysisStage {
        request: Box::new(request.clone()),
    }
}

fn read(engine: &mut Inspect, request: &StageRequest) -> Result<BlockEvidence, Box<dyn Error>> {
    match engine.ask(command(request))? {
        Event::AnalysisBlocksReady { evidence, .. } => Ok(*evidence),
        other => Err(format!("Missing stage samples: {other:?}").into()),
    }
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
    // Nine stages of `i32` samples are the exact budget of the full plane.
    let request = BlockEvidenceRequest::new(
        move |coded| coded.user_data + coded.offset.get() == offset,
        None,
        1,
        36 * full.width() * full.height(),
    )
    .with_stage_samples(plane, full);
    let (decoder, observer) = Decoder::new_with_block_evidence(settings, request)?;
    let with_capture = decode(decoder, bytes)?;
    assert!(!plain.is_empty() && with_capture == plain);
    let report = observer.take().ok_or("Missing capture")?;
    assert_eq!(report.status, BlockEvidenceStatus::Complete);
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
        assert_eq!(stage.region, Some(full), "{:?}", stage.stage);
        assert_eq!(stage.bit_depth.bits(), capture.bit_depth);
    }
    let [prediction, residual, reconstruction, ..] = report.stages.as_slice() else {
        return Err("Missing stages".into());
    };
    let largest = (1 << capture.bit_depth) - 1;
    for ((p, r), sum) in prediction
        .samples
        .iter()
        .zip(&residual.samples)
        .zip(&reconstruction.samples)
    {
        assert_eq!((p + r).clamp(0, largest), *sum);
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

fn compare(
    engine: &mut Inspect,
    path: &std::path::Path,
    capture: &StageRegion,
    expected: &StageEvidence,
) -> TestResult {
    let (exported, status) = export::reopen(path, capture)?;
    let request = StageRequest {
        explain: false,
        capture: capture.clone(),
    };
    let evidence = read(engine, &request)?;
    let samples = request.samples(&evidence)?;
    assert_eq!(samples.status, status);
    let area = capture.region;
    if area == capture.extent || expected.status == StageEvidenceStatus::Skipped {
        assert_eq!(
            status == StageStatus::Applied,
            expected.status == StageEvidenceStatus::Applied
        );
    }
    let row = |y: u32| {
        let at = (y * capture.extent.width + area.x) as usize;
        &expected.samples[at..at + area.width as usize]
    };
    let wanted: Vec<_> = (area.y..area.y + area.height)
        .flat_map(row)
        .copied()
        .collect();
    assert_eq!(samples.samples, wanted);
    assert_eq!(exported, wanted);
    let bytes: Vec<_> = wanted.iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(hex(Sha256::digest(bytes))?, golden(capture)?);
    Ok(())
}

#[test]
fn c09_stage_regions_match_full_plane_observations_and_preserve_decoded_output() -> TestResult {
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
            if offset == 74 && stage == DecodeStage::Gdf {
                assert_eq!(expected.samples[512 * 42 + 503], 249);
            }
            compare(&mut engine, &path, &capture, expected)?;
        }
        assert_eq!(fs::read(path)?, bytes);
    }
    Ok(())
}

#[test]
fn samples_of_another_geometry_cannot_complete_a_capture() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("region.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 60, SamplePlane::Y)?;
    capture.region = rect(32, 0, 32, 32);
    let request = StageRequest {
        capture,
        explain: false,
    };
    let evidence = read(&mut engine, &request)?;
    assert_eq!(request.samples(&evidence)?.samples.len(), 1024);

    let mut overlap = evidence.clone();
    let BlockEvidenceKind::Stages(ref mut scope) = overlap.query.kind else {
        unreachable!()
    };
    scope.region.x = 31;
    overlap.stages[0].region = Some(scope.region);
    assert!(overlap.matches(overlap.query));
    assert_eq!(request.samples(&overlap), Err(StageError::Mismatch));

    let mut partial = evidence.clone();
    partial.stages[0].region = Some(rect(32, 0, 32, 31));
    partial.stages[0].samples.truncate(32 * 31);
    assert!(partial.matches(partial.query));
    assert_eq!(request.samples(&partial), Err(StageError::Mismatch));

    let mut truncated = evidence.clone();
    truncated.coverage = BlockCoverage::Truncated;
    assert_eq!(
        request.samples(&truncated),
        Err(StageError::Incomplete(BlockCoverage::Truncated))
    );
    let mut wrong_extent = evidence;
    wrong_extent.stages[0].plane_extent = Some(rect(0, 0, 129, 64));
    assert_eq!(request.samples(&wrong_extent), Err(StageError::Mismatch));
    Ok(())
}

#[test]
fn stage_requests_reject_invalid_identity_bounds_and_source_mutation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("stale.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let capture = probe(&mut engine, &path, 60, SamplePlane::Y)?;
    let request = |capture: &StageRegion| StageRequest {
        capture: capture.clone(),
        explain: false,
    };
    // The largest plane of a frame, and one more row.
    let mut huge = capture.clone();
    huge.extent = rect(0, 0, 4096, 4681);
    huge.region = huge.extent;
    assert!(huge.is_valid());
    huge.extent.height += 1;
    huge.region = huge.extent;
    assert!(!huge.is_valid());
    let mut wrong = vec![capture.clone(); 11];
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
    wrong[9].extent = rect(0, 0, u32::MAX, u32::MAX);
    wrong[9].region = wrong[9].extent;
    wrong[10].frame.coded_offset = capture.digest.bytes;
    for changed in wrong {
        assert_eq!(
            failure(&engine.ask(command(&request(&changed)))?),
            Some(AnalysisFailure::InvalidRequest)
        );
    }
    let mut stale = capture.clone();
    stale.document += 1;
    assert_eq!(
        failure(&engine.ask(command(&request(&stale)))?),
        Some(AnalysisFailure::UnknownDocument)
    );
    let request = request(&capture);
    request.samples(&read(&mut engine, &request)?)?;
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
    assert_eq!(
        failure(&engine.ask(command(&request))?),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

#[test]
fn a_cancelled_stage_request_has_one_answer() -> TestResult {
    use studio_domain::protocol::ErrorCode;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("cancel.ivf");
    fs::write(&path, GDF)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 74, SamplePlane::Y)?;
    capture.stage = DecodeStage::Gdf;
    let request = StageRequest {
        capture,
        explain: false,
    };
    let id = engine.next_id;
    let cancel = Command::AnalysisCancelBlocks {
        document: 1,
        blocks: id,
    };
    let ids = engine.send(vec![command(&request), cancel])?;
    assert_eq!(ids[0], id);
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
        .find(|r| r.request_id == id)
        .ok_or("No stage response")?;
    match &answer.body {
        // The request ended before the engine read the cancellation.
        Event::AnalysisBlocksReady { evidence, .. } => match request.samples(evidence) {
            Ok(samples) => assert_eq!(samples.sample(503, 42), Some(249)),
            Err(error) => assert_eq!(error, StageError::Incomplete(BlockCoverage::Cancelled)),
        },
        other => assert_eq!(failure(other), Some(AnalysisFailure::Cancelled)),
    }
    Ok(())
}

#[test]
fn absent_grain_has_no_samples() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grain.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 60, SamplePlane::Y)?;
    capture.stage = DecodeStage::Grain;
    capture.include_grain = true;
    let request = StageRequest {
        capture,
        explain: false,
    };
    let mut evidence = read(&mut engine, &request)?;
    assert_eq!(
        request.samples(&evidence),
        Err(StageError::Unavailable(StageStatus::Skipped))
    );
    assert_eq!(evidence.stages[0].samples, [] as [i32; 0]);
    evidence.stages[0].region = Some(request.capture.region);
    evidence.stages[0].samples = vec![100; 128 * 64];
    assert_eq!(request.samples(&evidence), Err(StageError::Mismatch));
    Ok(())
}

#[test]
fn grain_uses_the_direct_display_without_changing_the_reference() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("presentation.ivf");
    fs::write(&path, super::GRAIN)?;
    let mut engine = Inspect::spawn()?;
    let mut capture = probe(&mut engine, &path, 2412, SamplePlane::Y)?;
    capture.include_grain = true;
    for (stage, expected) in [(DecodeStage::Grain, 110), (DecodeStage::Reference, 120)] {
        capture.stage = stage;
        let request = StageRequest {
            capture: capture.clone(),
            explain: false,
        };
        let evidence = read(&mut engine, &request)?;
        let samples = request.samples(&evidence)?;
        assert_eq!(samples.status, StageStatus::Applied);
        assert_eq!(samples.samples.len(), 64 * 64);
        assert_eq!(samples.sample(3, 5), Some(expected));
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
            Prediction => "6e12c26e641ca1b9f12c6421eccb996727c3310091f840f5d467b526cee69f94",
            Residual => "b051297a563ed7f17d3f831c7654bbe103eb71e687734880fc9910edb63898dc",
            DecodeStage::Grain => return Err("Missing full-plane samples".into()),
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
fn an_engine_that_stops_in_the_payload_supplies_no_samples() -> TestResult {
    use std::io::{self, Write};
    use studio_domain::job::WirePath;
    use studio_domain::protocol::{Envelope, ProtocolError, read_event, write_message};
    use studio_engine::worker::SessionError;

    // Close the engine's output after the header reaches the reader. No
    // scheduling assumptions about the decoder or pipe capacity.
    struct Disconnect(Option<io::PipeWriter>);
    impl Write for Disconnect {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data.len() == 32 * 32 * size_of::<i32>() {
                self.0.take();
            }
            self.0
                .as_mut()
                .ok_or(io::ErrorKind::BrokenPipe)?
                .write(data)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.flush()
        }
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("interrupted.ivf");
    fs::write(&path, MULTI_TILE)?;
    let mut capture = probe(&mut Inspect::spawn()?, &path, 60, SamplePlane::Y)?;
    capture.region = rect(0, 0, 32, 32);
    let (mut input, mut requests) = io::pipe()?;
    let (mut replies, output) = io::pipe()?;
    let worker = std::thread::spawn(move || {
        studio_engine::inspect::run(&mut input, Disconnect(Some(output)))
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
    let request = StageRequest {
        capture,
        explain: false,
    };
    write_message(&mut requests, &Envelope::new(2, command(&request)))?;
    assert!(matches!(
        read_event(&mut replies),
        Err(ProtocolError::Truncated)
    ));
    drop(requests);
    let result = worker.join().map_err(|_| "Worker panicked")?;
    assert!(matches!(
        result, Err(SessionError::Write(ProtocolError::Io(error))) if error.kind() == io::ErrorKind::BrokenPipe
    ));
    Ok(())
}
