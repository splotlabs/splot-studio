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
use studio_domain::protocol::{Command, ErrorCode, Event};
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

/// One scan case of the fixture manifest.
fn manifest_case(id: &str) -> Result<serde_json::Value, Box<dyn Error>> {
    let manifest: serde_json::Value = serde_json::from_slice(&fs::read(fixture("manifest.json"))?)?;
    manifest["scan_cases"]
        .as_array()
        .and_then(|cases| cases.iter().find(|case| case["id"] == id))
        .cloned()
        .ok_or_else(|| format!("The manifest has no scan case {id}.").into())
}

/// A mismatch as the manifest records it: side A is the case's `a` file.
fn recorded(event: &serde_json::Value) -> Result<Mismatch, Box<dyn Error>> {
    let number = |key: &str| {
        event[key]
            .as_i64()
            .ok_or_else(|| format!("The event has no {key}."))
    };
    let plane = match event["plane"].as_str() {
        Some("y") => SamplePlane::Y,
        Some("u") => SamplePlane::U,
        Some("v") => SamplePlane::V,
        other => return Err(format!("Unknown plane {other:?}.").into()),
    };
    let output = u64::try_from(number("output")?)?;
    Ok(Mismatch {
        output_a: output,
        output_b: output,
        point: SamplePoint {
            plane,
            x: u32::try_from(number("x")?)?,
            y: u32::try_from(number("y")?)?,
        },
        a: u16::try_from(number("a")?)?,
        b: u16::try_from(number("b")?)?,
        delta: i32::try_from(number("delta_b_minus_a")?)?,
    })
}

/// The same mismatch with the files of side A and side B exchanged.
const fn exchanged(mismatch: Mismatch) -> Mismatch {
    Mismatch {
        a: mismatch.b,
        b: mismatch.a,
        delta: -mismatch.delta,
        ..mismatch
    }
}

/// The samples of one frame and the samples in scan order up to and
/// including `at`, from the plane sizes of the fixture layout.
fn samples_through(depth: u8, at: &Mismatch) -> Result<(u64, u64), Box<dyn Error>> {
    let layout: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture(&format!("layout-{depth}bit.json")))?)?;
    let planes = layout["planes"]
        .as_array()
        .ok_or("The layout has no planes.")?;
    let size = |plane: &serde_json::Value, key: &str| {
        plane[key]
            .as_u64()
            .ok_or_else(|| format!("The plane has no {key}."))
    };
    let mut frame = 0;
    let mut before = None;
    let order = [
        (SamplePlane::Y, "y"),
        (SamplePlane::U, "u"),
        (SamplePlane::V, "v"),
    ];
    for (plane, (kind, name)) in planes.iter().zip(order) {
        assert_eq!(plane["name"], name);
        let width = size(plane, "width")?;
        if at.point.plane == kind {
            before = Some(frame + u64::from(at.point.y) * width + u64::from(at.point.x));
        }
        frame += width * size(plane, "height")?;
    }
    let before = before.ok_or("The layout has no plane of the mismatch.")?;
    Ok((frame, at.output_a * frame + before + 1))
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
            Event::CompareScanned { end, .. } => return Ok(end),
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

/// Side A of `setup` reads `path` with the layout of side A.
fn with_reference(
    mut setup: ComparisonSetup,
    path: &Path,
) -> Result<ComparisonSetup, Box<dyn Error>> {
    let Reference::External(reference) = &mut setup.a else {
        return Err("Expected an external reference.".into());
    };
    reference.path = WirePath::from_path(path);
    Ok(setup)
}

/// Asserts the first event that a manifest case records.
fn assert_first(
    inspect: &mut Inspect,
    setup: ComparisonSetup,
    depth: u8,
    expected: Mismatch,
) -> TestResult {
    let request = ScanRequest::of(&session(inspect, setup)?)?;
    let result = verified(inspect, &request)?;
    let (frame, samples) = samples_through(depth, &expected)?;
    assert_eq!(
        result.outcome,
        ScanOutcome::FirstMismatch { sample: expected }
    );
    assert_eq!(
        (result.scanned_pairs, result.scanned_samples),
        (samples / frame, samples)
    );
    Ok(())
}

/// The single-sample cases of the manifest compare its `b` file with
/// `layout-8bit-a.yuv`. Side B must be an AV2 stream, so the `b` file is the
/// reference on side A. Side B is the stream that decodes to
/// `layout-8bit-a.yuv`: the identity scan above finds no mismatch in it.
#[test]
fn the_recorded_single_sample_changes_give_their_first_event() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    for id in ["earliest-sample", "final-sample", "swapped-sign"] {
        let case = manifest_case(id)?;
        assert_eq!(case["a"], "layout-8bit-a.yuv", "{id}");
        let b = case["b"].as_str().ok_or("The case has no b file.")?;
        let expected = exchanged(recorded(&case["expected"]["first"])?);
        assert_first(
            &mut inspect,
            with_reference(setup(8, false)?, &fixture(b))?,
            8,
            expected,
        )?;
    }
    Ok(())
}

/// The canonical streams decode to the `b` files of the manifest, so the
/// scan gives the recorded first event. With that first sample made equal in
/// side A, the scan gives the recorded later chroma event.
#[test]
fn the_recorded_first_and_later_canonical_changes_give_their_events() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let dir = tempfile::tempdir()?;
    for depth in [8, 10] {
        let case = manifest_case(&format!("canonical-first-and-later-difference-{depth}bit"))?;
        let first = recorded(&case["expected"]["first"])?;
        let later = recorded(&case["expected"]["later"])?;
        assert_first(&mut inspect, setup(depth, true)?, depth, first)?;

        let a = case["a"].as_str().ok_or("The case has no a file.")?;
        let mut bytes = fs::read(fixture(a))?;
        let (_, samples) = samples_through(depth, &first)?;
        // Both layouts are packed. Ten-bit samples are little-endian.
        let width = usize::from(depth.div_ceil(8));
        let at = usize::try_from(samples - 1)? * width;
        let sample = &mut bytes[at..at + width];
        assert_eq!(sample, &first.a.to_le_bytes()[..width]);
        sample.copy_from_slice(&first.b.to_le_bytes()[..width]);
        let path = dir.path().join(format!("first-equal-{depth}.yuv"));
        fs::write(&path, bytes)?;
        assert_first(
            &mut inspect,
            with_reference(setup(depth, true)?, &path)?,
            depth,
            later,
        )?;
    }
    Ok(())
}

/// The output of side B shows a cropped picture: a different display size.
/// The engine refuses the scan before it reads a sample.
#[test]
fn a_cropped_output_is_refused_before_any_sample_is_scanned() -> TestResult {
    use studio_domain::compare::metrics::MetricRefusal;
    use studio_domain::compare::{Compatibility, DomainMismatch, DomainProperty, InputIdentity};

    let case = manifest_case("crop-mismatch")?;
    assert_eq!(case["expected"]["outcome"], "incompatible");
    let size = |side: &str, at: usize| {
        case[side]["display_size"][at]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or("The case has no display size.")
    };
    assert_eq!((size("a", 0)?, size("a", 1)?), (64, 48));
    let mut clip = Clip::new(size("b", 0)?, size("b", 1)?, "420", 4);
    clip.rate = "24:1";
    let dir = tempfile::tempdir()?;
    let (job, _) = encoded(dir.path(), &clip, "cropped", OutputKind::Ivf)?;
    let mut inspect = Inspect::spawn()?;
    let mut cropped = setup(8, false)?;
    cropped.b = stream(&job, None);
    let session = session(&mut inspect, cropped.clone())?;
    let Compatibility::Refused { reasons } = session.compatibility() else {
        return Err("Expected refused sample domains.".into());
    };
    assert!(reasons.contains(&DomainMismatch::Differs(DomainProperty::Width)));
    assert_eq!(
        ScanRequest::of(&session).err(),
        Some(MetricRefusal::Incompatible)
    );

    // A request made for the full-size stream, then pointed at the cropped
    // stream with its true identity, still reaches the engine's own check.
    let mut request = ScanRequest::of(&super::compare::session(&mut inspect, setup(8, false)?)?)?;
    request.metrics.identity.b = InputIdentity {
        input: cropped.describe(studio_domain::compare::Side::B)?,
        fingerprint: session.b.fingerprint,
        digest: session.b.digest.clone(),
    };
    request.setup = cropped;
    assert_eq!(request.validate(), Ok(()));
    assert_eq!(
        scan(&mut inspect, &request)?,
        ScanEnd::Failed {
            code: AnalysisFailure::Unsupported,
            message: MetricRefusal::Incompatible.to_string(),
        }
    );
    Ok(())
}

#[test]
fn unmatched_tails_and_unverified_mappings_cannot_report_equality() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    // The manifest case has the shorter file on side B. Side B must be an
    // AV2 stream, so the shorter file is the reference on side A here.
    let case = manifest_case("unequal-tail")?;
    assert_eq!(case["expected"]["outcome"], "unmatched-tail");
    let matched = case["expected"]["matched_outputs"]
        .as_u64()
        .ok_or("The case has no matched count.")?;
    let short = case["b"].as_str().ok_or("The case has no b file.")?;
    let mut setup = with_reference(setup(8, false)?, &fixture(short))?;
    let Reference::External(reference) = &mut setup.a else {
        return Err("Expected a reference.".into());
    };
    let ReferenceFormat::Raw(layout) = &mut reference.format else {
        return Err("Expected a raw layout.".into());
    };
    layout.frames = matched;

    let request = ScanRequest::of(&session(&mut inspect, setup.clone())?)?;
    let result = verified(&mut inspect, &request)?;
    assert_eq!((result.scanned_pairs, result.coverage.only_b), (matched, 1));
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
fn scan_and_cancel_replies_agree_on_which_finished_first() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let request = ScanRequest::of(&session(&mut inspect, setup(10, false)?)?)?;
    let [scan] = inspect.send(vec![start(&request)])?[..] else {
        return Err("Expected one scan request ID.".into());
    };
    let [cancel] = inspect.send(vec![Command::CompareScanCancel { scan }])?[..] else {
        return Err("Expected one cancellation request ID.".into());
    };
    let mut next_reply = || -> Result<_, Box<dyn Error>> {
        loop {
            let answer = inspect.next()?;
            if !matches!(answer.body, Event::CompareScanProgress { .. }) {
                return Ok((answer.request_id, answer.body));
            }
            assert_eq!(answer.request_id, scan);
        }
    };
    let (first_id, first) = next_reply()?;
    let (second_id, second) = next_reply()?;
    match (first, second) {
        (
            Event::CancelRequested,
            Event::CompareScanned {
                end: ScanEnd::Cancelled,
                ..
            },
        ) => {
            assert_eq!((first_id, second_id), (cancel, scan));
        }
        (
            Event::CompareScanned {
                end: ScanEnd::Verified { result },
                ..
            },
            Event::Error {
                code: ErrorCode::WrongState,
                ..
            },
        ) => {
            assert_eq!((first_id, second_id), (scan, cancel));
            assert!(result.applies(&request));
            assert_eq!(result.outcome, ScanOutcome::NoMismatch);
        }
        other => return Err(format!("{other:?}").into()),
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

#[test]
fn reduction_maps_the_verified_native_sample_and_rejects_a_changed_comparison() -> TestResult {
    use studio_domain::compare::Side;
    use studio_domain::export::ExportSource;
    use studio_domain::reduction::{Predicate, ReductionRequest};
    for (depth, offset, a, b, hash) in [
        (
            8,
            220,
            136,
            128,
            "8336df3aea80e037c36c3122dea4eee5fb08ed320e859996898d010db0401d72",
        ),
        (
            10,
            568,
            497,
            411,
            "01e586e49586ff522cce0cd4fc034eec8a4f199cef6d2035265fc6a6fae5237e",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/inspect/fixtures/c16-closure-{depth}.ivf"));
        let reference = dir.path().join("reference.ivf");
        fs::copy(&source, &reference)?;
        let input = |path: &Path| StreamInput {
            path: WirePath::from_path(path),
            selection: LayerDecodeSelection::Default,
            encode: None,
        };
        let mut setup = ComparisonSetup::new(Reference::Stream(input(&reference)), input(&source));
        setup.grain = GrainPolicy::Skip;
        setup.basis = AlignmentBasis::AssumedOffset { offset: 1 };
        let mut inspect = Inspect::spawn()?;
        let scan = ScanRequest::of(&session(&mut inspect, setup)?)?;
        let verified = verified(&mut inspect, &scan)?;
        let sample = Mismatch {
            output_a: 0,
            output_b: 1,
            point: SamplePoint {
                plane: SamplePlane::Y,
                x: 0,
                y: 0,
            },
            a,
            b,
            delta: i32::from(b) - i32::from(a),
        };
        assert_eq!(verified.outcome, ScanOutcome::FirstMismatch { sample });
        let summary = inspect.open(1, &source)?;
        let request = ReductionRequest {
            source: ExportSource {
                path: WirePath::from_path(&source),
                fingerprint: summary.fingerprint,
                digest: *summary.digest.ok_or("digest")?,
                framing: summary.framing,
            },
            codec_revision: verified.identity.codec_revision,
            predicate: Predicate::Difference {
                scan: Box::new(scan),
                side: Side::B,
                sample,
                coded_offset: offset,
            },
        };
        let search = |inspect: &mut Inspect, r: &ReductionRequest| {
            inspect.ask(Command::PreviewReduction {
                request: Box::new(r.clone()),
            })
        };
        let reply = search(&mut inspect, &request)?;
        let Event::ReductionReady { preview } = reply else {
            return Err(format!("{reply:?}").into());
        };
        assert_eq!((preview.first, preview.last, preview.target), (0, 1, 1));
        assert_eq!(preview.digest.sha256, hash);
        check_malformed_source(&mut inspect, &source, dir.path(), request.clone())?;
        let mut wrong = request.clone();
        if let Predicate::Difference { sample, .. } = &mut wrong.predicate {
            sample.point.x = 1;
        }
        assert!(matches!(
            search(&mut inspect, &wrong)?,
            Event::Failed { .. }
        ));
        fs::write(&reference, b"changed")?;
        assert!(matches!(
            search(&mut inspect, &request)?,
            Event::Failed { .. }
        ));
    }
    Ok(())
}

fn check_malformed_source(
    inspect: &mut Inspect,
    source: &Path,
    dir: &Path,
    mut request: studio_domain::reduction::ReductionRequest,
) -> TestResult {
    // Keep the mismatch and append an invalid fourth packet.
    let bad = dir.join("bad.ivf");
    let mut bytes = fs::read(source)?;
    bytes[24] = 4;
    bytes.extend_from_slice(&[3, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 2, 8, 0]);
    fs::write(&bad, bytes)?;
    let summary = inspect.open(2, &bad)?;
    request.source.path = WirePath::from_path(&bad);
    request.source.fingerprint = summary.fingerprint;
    request.source.digest = *summary.digest.ok_or("digest")?;
    if let studio_domain::reduction::Predicate::Difference { scan, .. } = &mut request.predicate {
        scan.setup.b.path.clone_from(&request.source.path);
        let b = &mut scan.metrics.identity.b;
        b.input.path_mut().clone_from(&request.source.path);
        b.fingerprint = request.source.fingerprint;
        b.digest = Some(request.source.digest.clone());
    }
    let reply = inspect.ask(Command::PreviewReduction {
        request: Box::new(request),
    })?;
    assert!(
        matches!(
            &reply,
            Event::Failed { failure, .. } if failure.message.contains("Validation found errors")
        ),
        "{reply:?}"
    );
    Ok(())
}
