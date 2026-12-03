// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Native scan results from the inspect process and the C01 fixtures.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::scan::{Mismatch, ScanEnd, ScanOutcome, ScanRequest, ScanResult};
use studio_domain::compare::{
    AlignmentBasis, ComparisonSetup, ExternalReference, RawReferenceLayout, Reference,
    ReferenceFormat, StreamInput,
};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, SamplePlane, SamplePoint};
use studio_domain::protocol::{Command, Event};
use studio_domain::settings::OutputKind;

use super::compare::{encoded, session, stream};
use super::{Clip, Inspect, TestResult};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/c01-reference-layout")
        .join(name)
}

fn bitstream(name: &str) -> StreamInput {
    StreamInput {
        path: WirePath::from_path(&fixture(name)),
        selection: LayerDecodeSelection::Default,
        encode: None,
    }
}

fn setup(depth: u8, changed: bool) -> Result<ComparisonSetup, Box<dyn Error>> {
    let layout: RawReferenceLayout =
        serde_json::from_slice(&fs::read(fixture(&format!("layout-{depth}bit.json")))?)?;
    let file = if depth == 8 {
        "layout-8bit-a.yuv"
    } else {
        "layout-10bit-le-a.yuv"
    };
    let variant = if changed { "changed-" } else { "" };
    let mut setup = ComparisonSetup::new(
        Reference::External(ExternalReference {
            path: WirePath::from_path(&fixture(file)),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(layout),
        }),
        bitstream(&format!("c01-reference-layout-{variant}{depth}bit.ivf")),
    );
    setup.grain = GrainPolicy::Skip;
    Ok(setup)
}

fn extended_setup(dir: &Path, frames: u32) -> Result<ComparisonSetup, Box<dyn Error>> {
    let mut setup = setup(10, false)?;
    let Reference::External(reference) = &mut setup.a else {
        return Err("Expected an external reference.".into());
    };
    let ReferenceFormat::Raw(layout) = &mut reference.format else {
        return Err("Expected a raw reference layout.".into());
    };

    let raw = fs::read(reference.path.to_path_buf()?)?;
    let source_frames = usize::try_from(layout.frames)?;
    let frame_bytes = usize::try_from(layout.frame_bytes)?;
    let checked = raw.chunks_exact(frame_bytes);
    if checked.len() != source_frames || !checked.remainder().is_empty() {
        return Err("The reference fixture does not match its layout.".into());
    }
    let frames_usize = usize::try_from(frames)?;
    let mut repeated_raw = Vec::with_capacity(frame_bytes * frames_usize);
    for frame in checked.cycle().take(frames_usize) {
        repeated_raw.extend_from_slice(frame);
    }
    let raw_path = dir.join("extended.yuv");
    fs::write(&raw_path, repeated_raw)?;
    reference.path = WirePath::from_path(&raw_path);
    layout.frames = u64::from(frames);

    let source_path = fixture("c01-reference-layout-10bit.ivf");
    let source = fs::read(source_path)?;
    let mut packets = Vec::new();
    let mut offset = 32;
    while offset < source.len() {
        let size = usize::try_from(u32::from_le_bytes(source[offset..offset + 4].try_into()?))?;
        let record_len = 12 + size;
        packets.push(source[offset..offset + record_len].to_vec());
        offset += record_len;
    }
    if packets.len() != 4 || !frames.is_multiple_of(4) {
        return Err("Expected a frame count that repeats the four-frame fixture.".into());
    }
    let mut ivf = source[..32].to_vec();
    ivf[24..28].copy_from_slice(&frames.to_le_bytes());
    for (timestamp, packet) in (0..u64::from(frames)).zip(packets.iter().cycle()) {
        let mut record = packet.clone();
        record[4..12].copy_from_slice(&timestamp.to_le_bytes());
        ivf.extend_from_slice(&record);
    }
    let stream_path = dir.join("extended.ivf");
    fs::write(&stream_path, ivf)?;
    setup.b.path = WirePath::from_path(&stream_path);
    Ok(setup)
}

fn start(request: &ScanRequest) -> Command {
    Command::CompareScan {
        request: Box::new(request.clone()),
    }
}

fn scan(inspect: &mut Inspect, request: &ScanRequest) -> Result<ScanEnd, Box<dyn Error>> {
    let [id] = inspect.send(vec![start(request)])?[..] else {
        return Err("Expected one request ID.".into());
    };
    let mut previous = 0;
    loop {
        let answer = inspect.next()?;
        assert_eq!(answer.request_id, id);
        match answer.body {
            Event::CompareScanProgress {
                scanned_pairs,
                scanned_samples,
            } => {
                let per_pair = request.metrics.format.plane_samples().iter().sum::<u64>();
                assert!(scanned_samples >= previous);
                assert!(scanned_pairs <= request.metrics.coverage.pairs);
                assert_eq!(scanned_pairs, scanned_samples / per_pair);
                previous = scanned_samples;
            }
            Event::CompareScanned { end } => return Ok(end),
            other => return Err(format!("{other:?}").into()),
        }
    }
}

fn verified(inspect: &mut Inspect, request: &ScanRequest) -> Result<ScanResult, Box<dyn Error>> {
    let ScanEnd::Verified { result } = scan(inspect, request)? else {
        return Err("Expected a verified scan.".into());
    };
    assert!(result.applies(request));
    Ok(*result)
}

#[test]
fn the_first_mismatch_and_equality_use_native_values_at_both_depths() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    for (depth, a) in [(8, 74), (10, 296)] {
        let request = ScanRequest::of(&session(&mut inspect, setup(depth, true)?)?)?;
        let result = verified(&mut inspect, &request)?;
        assert_eq!((result.scanned_pairs, result.scanned_samples), (2, 9810));
        assert_eq!(result.coverage.pairs, 4);
        assert_eq!(
            result.causal_note(),
            Some(
                "The first differing output sample is not necessarily the first causal decoder error."
            )
        );
        assert_eq!(
            result.outcome,
            ScanOutcome::FirstMismatch {
                sample: Mismatch {
                    output_a: 2,
                    output_b: 2,
                    point: SamplePoint {
                        plane: SamplePlane::Y,
                        x: 17,
                        y: 9
                    },
                    a,
                    b: a + 1,
                    delta: 1,
                },
            }
        );
        let mut stale = request.clone();
        stale.metrics.identity.grain = GrainPolicy::Apply;
        assert!(!result.applies(&stale));

        let request = ScanRequest::of(&session(&mut inspect, setup(depth, false)?)?)?;
        let result = verified(&mut inspect, &request)?;
        assert_eq!((result.scanned_pairs, result.scanned_samples), (4, 18_432));
        assert_eq!(result.outcome, ScanOutcome::NoMismatch);
    }
    Ok(())
}

#[test]
fn the_first_mismatch_uses_native_samples_after_variable_y4m_frame_tags() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tagged.y4m");
    let mut setup = setup(8, true)?;
    let Reference::External(reference) = &mut setup.a else {
        return Err("Expected an external reference.".into());
    };
    let ReferenceFormat::Raw(layout) = &reference.format else {
        return Err("Expected a raw reference layout.".into());
    };
    let raw = fs::read(reference.path.to_path_buf()?)?;
    let mut y4m = b"YUV4MPEG2 W64 H48 F24:1 Ip C420jpeg XCOLORRANGE=LIMITED\n".to_vec();
    for (ordinal, frame) in raw
        .chunks_exact(usize::try_from(layout.frame_bytes)?)
        .enumerate()
    {
        let marker = match ordinal {
            1 => b"FRAME XNOTE=second\n".as_slice(),
            2 => b"FRAME XNOTE=first-mismatch XTAKE=2\n",
            _ => b"FRAME\n",
        };
        y4m.extend_from_slice(marker);
        y4m.extend_from_slice(frame);
    }
    fs::write(&path, y4m)?;
    reference.path = WirePath::from_path(&path);
    reference.format = ReferenceFormat::Y4m;

    let mut inspect = Inspect::spawn()?;
    let request = ScanRequest::of(&session(&mut inspect, setup)?)?;
    let result = verified(&mut inspect, &request)?;
    assert_eq!((result.scanned_pairs, result.scanned_samples), (2, 9810));
    assert_eq!(
        result.outcome,
        ScanOutcome::FirstMismatch {
            sample: Mismatch {
                output_a: 2,
                output_b: 2,
                point: SamplePoint {
                    plane: SamplePlane::Y,
                    x: 17,
                    y: 9,
                },
                a: 74,
                b: 75,
                delta: 1,
            },
        }
    );
    Ok(())
}

#[test]
fn swapped_sides_reverse_the_delta() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let setup = ComparisonSetup::new(
        Reference::Stream(bitstream("c01-reference-layout-changed-8bit.ivf")),
        bitstream("c01-reference-layout-8bit.ivf"),
    );
    let request = ScanRequest::of(&session(&mut inspect, setup)?)?;
    let result = verified(&mut inspect, &request)?;
    let ScanOutcome::FirstMismatch { sample } = result.outcome else {
        return Err("Expected a first mismatch.".into());
    };
    assert_eq!((sample.a, sample.b, sample.delta), (75, 74, -1));
    Ok(())
}

#[test]
fn unmatched_tails_and_unverified_mappings_cannot_report_equality() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let dir = tempfile::tempdir()?;
    let mut setup = setup(8, false)?;
    let Reference::External(reference) = &mut setup.a else {
        return Err("Expected a reference.".into());
    };
    let ReferenceFormat::Raw(layout) = &mut reference.format else {
        return Err("Expected a raw layout.".into());
    };
    let file = dir.path().join("short.yuv");
    let bytes = fs::read(reference.path.to_path_buf()?)?;
    fs::write(&file, &bytes[..13_824])?;
    reference.path = WirePath::from_path(&file);
    layout.frames = 3;

    let request = ScanRequest::of(&session(&mut inspect, setup.clone())?)?;
    let result = verified(&mut inspect, &request)?;
    assert_eq!((result.scanned_pairs, result.coverage.only_b), (3, 1));
    assert_eq!(result.outcome, ScanOutcome::Unmatched);
    let mut beyond_coverage = request.clone();
    beyond_coverage.metrics.runs[0].a = 1;
    assert_eq!(
        beyond_coverage.validate(),
        Err("A pair run exceeds the scan coverage.")
    );
    let mut altered = request;
    altered.metrics.format.width -= 1;
    assert!(matches!(
        scan(&mut inspect, &altered)?,
        ScanEnd::Failed {
            code: AnalysisFailure::InvalidRequest,
            ..
        }
    ));

    setup.basis = AlignmentBasis::AssumedOffset { offset: 4 };
    let request = ScanRequest::of(&session(&mut inspect, setup)?)?;
    let result = verified(&mut inspect, &request)?;
    assert_eq!((result.scanned_pairs, result.scanned_samples), (0, 0));
    assert_eq!((result.coverage.only_a, result.coverage.only_b), (3, 4));
    assert_eq!(result.outcome, ScanOutcome::Unmatched);
    Ok(())
}

#[test]
fn accepted_cancellation_has_no_verified_result() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let dir = tempfile::tempdir()?;
    let request = ScanRequest::of(&session(&mut inspect, extended_setup(dir.path(), 512)?)?)?;
    let [scan] = inspect.send(vec![start(&request)])?[..] else {
        return Err("Expected one scan request ID.".into());
    };
    loop {
        let answer = inspect.next()?;
        assert_eq!(answer.request_id, scan);
        match answer.body {
            Event::CompareScanProgress {
                scanned_samples, ..
            } if scanned_samples > 0 => break,
            Event::CompareScanProgress { .. } => {}
            other => return Err(format!("{other:?}").into()),
        }
    }

    let [cancel] = inspect.send(vec![Command::CompareScanCancel { scan }])?[..] else {
        return Err("Expected one cancellation request ID.".into());
    };
    let mut acknowledged = false;
    loop {
        let answer = inspect.next()?;
        match (answer.request_id, answer.body) {
            (id, Event::CancelRequested) if id == cancel => acknowledged = true,
            (id, Event::CompareScanProgress { .. }) if id == scan => {}
            (id, Event::CompareScanned { end }) if id == scan => {
                assert!(acknowledged);
                assert_eq!(end, ScanEnd::Cancelled);
                break;
            }
            other => return Err(format!("{other:?}").into()),
        }
    }
    Ok(())
}

#[test]
fn a_same_size_encode_source_replacement_with_the_same_time_is_refused() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let dir = tempfile::tempdir()?;
    let (job, provenance) = encoded(
        dir.path(),
        &Clip::new(64, 48, "420", 4),
        "clip",
        OutputKind::Ivf,
    )?;
    let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
    let request = ScanRequest::of(&session(&mut inspect, setup)?)?;
    let path = job.source.to_path_buf()?;
    let stamp = fs::metadata(&path)?.modified()?;
    let mut bytes = fs::read(&path)?;
    *bytes.last_mut().ok_or("Expected source bytes.")? ^= 1;
    let replacement = dir.path().join("replacement.y4m");
    fs::write(&replacement, bytes)?;
    fs::File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(stamp)?;
    fs::remove_file(&path)?;
    fs::rename(replacement, &path)?;
    assert!(matches!(
        scan(&mut inspect, &request)?,
        ScanEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            ..
        }
    ));
    Ok(())
}
