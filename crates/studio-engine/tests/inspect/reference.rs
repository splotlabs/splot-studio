// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! An independent raw or Y4M reference paired with a real AV2 output.

use std::error::Error;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricRefusal, MetricRequest, MetricRow, Scope, StructuralMetric,
    StructuralScore, scope,
};
use studio_domain::compare::{
    AlignmentBasis, AlignmentRefusal, Clock, ComparisonSession, ComparisonSetup, Compatibility,
    DescribeInput, DifferenceDisplay, DomainMismatch, DomainProperty, ExternalReference,
    PairContent, PairedOutput, RawReferenceLayout, Reference, ReferenceEndianness, ReferenceFormat,
    Side, StreamInput,
};
use studio_domain::job::{ChromaLayout, Rational, SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{
    ColorMatrix, GrainPolicy, MediaTime, PictureBox, PictureFailure, PictureFrame, PictureOptions,
    PictureSurface, PictureTarget, PictureView, SamplePlane, SamplePoint,
};
use studio_domain::protocol::{Command, Event, EventFrame, read_event};

use super::super::{Inspect, TestResult, metrics::measure};
use super::session;

const RATE: Rational = Rational { num: 24, den: 1 };
const SIZE: PictureBox = PictureBox {
    width: 64,
    height: 48,
};
const GRAIN: GrainPolicy = GrainPolicy::Skip;
const LUMA: SamplePoint = SamplePoint {
    plane: SamplePlane::Y,
    x: 17,
    y: 9,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("c01-reference-layout")
        .join(name)
}

fn raw_layout(name: &str) -> Result<RawReferenceLayout, Box<dyn Error>> {
    let file = File::open(fixture(name))?;
    Ok(serde_json::from_reader(file)?)
}

fn external(path: &Path, format: ReferenceFormat) -> ExternalReference {
    ExternalReference {
        path: WirePath::from_path(path),
        format,
        grain: GRAIN,
    }
}

fn setup(reference: ExternalReference, depth: u8) -> ComparisonSetup {
    let mut setup = ComparisonSetup::new(
        Reference::External(reference),
        StreamInput {
            path: WirePath::from_path(&fixture(&format!("c01-reference-layout-{depth}bit.ivf"))),
            selection: LayerDecodeSelection::Default,
            encode: None,
        },
    );
    setup.grain = GRAIN;
    setup
}

fn outputs(pair: &ComparisonSession, ordinal: u64) -> Result<[PairedOutput; 2], Box<dyn Error>> {
    let Reference::External(reference) = &pair.setup.a else {
        return Err("Select an external reference.".into());
    };
    let partner = pair
        .alignment()?
        .partner(Side::A, ordinal)
        .ok_or("Align the output.")?;
    Ok([
        PairedOutput {
            target: PictureTarget::Reference {
                reference: Box::new(reference.clone()),
                fingerprint: pair.a.fingerprint,
                digest: Box::new(pair.a.digest.clone().ok_or("Read the reference digest.")?),
            },
            ordinal,
        },
        PairedOutput {
            target: PictureTarget::Document {
                document: 2,
                path: pair.setup.b.path.clone(),
                fingerprint: pair.b.fingerprint,
                digest: Box::new(pair.b.digest.clone().ok_or("Read the stream digest.")?),
                selection: pair.setup.b.selection,
            },
            ordinal: partner,
        },
    ])
}

fn preview_request(
    preview: &mut Inspect,
    command: impl FnOnce(u64) -> Command,
) -> Result<EventFrame, Box<dyn Error>> {
    let generation = preview.next_id;
    preview.send(vec![command(generation)])?;
    loop {
        let (answer, pixels) = read_event(&mut preview.stdout)?.ok_or("Read the preview reply.")?;
        assert_eq!(answer.request_id, generation);
        let reply_generation = match &answer.body {
            Event::Picture { picture } => picture.generation,
            Event::ComparePictures { pictures } => {
                for picture in [&pictures.a, &pictures.b].into_iter().flatten() {
                    assert_eq!(picture.generation, generation);
                }
                pictures.generation
            }
            Event::PictureProgress { generation, .. }
            | Event::PictureSample { generation, .. }
            | Event::CompareSample { generation, .. }
            | Event::PictureUnavailable { generation, .. }
            | Event::PlaybackEnded { generation, .. } => *generation,
            other => return Err(format!("Unexpected preview reply: {other:?}").into()),
        };
        assert_eq!(reply_generation, generation);
        if matches!(answer.body, Event::PictureProgress { .. }) {
            assert!(pixels.is_none());
        } else {
            return Ok((answer, pixels));
        }
    }
}

fn sample(
    preview: &mut Inspect,
    sides: &[PairedOutput; 2],
    point: SamplePoint,
) -> Result<Event, Box<dyn Error>> {
    sample_with_grain(preview, sides, point, GRAIN)
}

fn sample_with_grain(
    preview: &mut Inspect,
    sides: &[PairedOutput; 2],
    point: SamplePoint,
    grain: GrainPolicy,
) -> Result<Event, Box<dyn Error>> {
    let [a, b] = sides;
    let (event, pixels) = preview_request(preview, |generation| Command::CompareSample {
        generation,
        a: Some(a.clone()),
        b: Some(b.clone()),
        grain,
        point,
        difference: true,
    })?;
    assert!(pixels.is_none());
    if let Event::CompareSample {
        point: answered, ..
    } = &event.body
    {
        assert_eq!(*answered, point);
    }
    Ok(event.body)
}

fn reference_picture(
    preview: &mut Inspect,
    output: &PairedOutput,
    surface: PictureSurface,
) -> Result<EventFrame, Box<dyn Error>> {
    preview_request(preview, |generation| Command::Picture {
        generation,
        target: output.target.clone(),
        frame: PictureFrame::Index {
            index: output.ordinal,
        },
        view: PictureView::Native {
            x: LUMA.x,
            y: LUMA.y,
        },
        options: PictureOptions {
            surface,
            ..PictureOptions::default()
        },
        size: PictureBox {
            width: 1,
            height: 1,
        },
    })
}

fn limited_rgb(preview: &mut Inspect, output: &PairedOutput) -> TestResult {
    let (rgb, pixels) = reference_picture(preview, output, PictureSurface::Rgb)?;
    let Event::Picture { picture } = rgb.body else {
        return Err(format!("Expected limited-range RGB. Received {:?}.", rgb.body).into());
    };
    assert_eq!(picture.basis.matrix, ColorMatrix::Bt709);
    assert!(!picture.basis.assumed);
    assert_eq!(pixels.ok_or("Read the RGB pixel.")?.len(), 3);
    Ok(())
}

fn difference_picture(preview: &mut Inspect, sides: &[PairedOutput; 2], depth: u8) -> TestResult {
    let [a, b] = sides;
    let display = DifferenceDisplay {
        signed: false,
        gain: 1,
    };
    let view = PictureView::Native { x: 0, y: 0 };
    let (event, pixels) = preview_request(preview, |generation| Command::ComparePictures {
        generation,
        a: Some(a.clone()),
        b: Some(b.clone()),
        grain: GRAIN,
        surface: PictureSurface::Y,
        content: PairContent::Difference { display },
        view,
        size: SIZE,
    })?;
    let Event::ComparePictures { pictures } = event.body else {
        return Err(format!("Expected a difference picture. Received {:?}.", event.body).into());
    };
    assert!(pictures.a.is_none() && pictures.b.is_none());
    let header = pictures.difference.ok_or("Read the difference header.")?;
    assert_eq!((header.plane, header.bit_depth), (SamplePlane::Y, depth));
    assert_eq!((header.width, header.height), (64, 48));
    assert_eq!((header.frame_width, header.frame_height), (64, 48));
    assert_eq!((header.display, header.view), (display, view));
    assert_eq!(
        pixels.ok_or("Read the difference pixels.")?,
        vec![0; 64 * 48 * 3]
    );
    Ok(())
}

fn assert_sample(event: &Event, point: SamplePoint, expected: u16) {
    assert!(
        matches!(
            event,
            Event::CompareSample { point: answered, a: Some(a), b: Some(b), difference: Some(0), .. }
                if *answered == point && *a == expected && *b == expected
        ),
        "{event:?}"
    );
}

#[test]
fn external_raw_outputs_match_exact_av2_samples_and_timestamps_at_both_depths() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    for (depth, file, digest, expected) in [
        (
            8,
            "layout-8bit-a.yuv",
            "c83b5869659a1379a9482cd32aea2bb645bfc69773102d7b0be844f0a8111bb2",
            [16, 74, 41, 128],
        ),
        (
            10,
            "layout-10bit-le-a.yuv",
            "022a9a58be1ce1c5fc13b6ff301237b1b274f4362491f6435d584fa2254fdb42",
            [64, 296, 164, 512],
        ),
    ] {
        let reference = external(
            &fixture(file),
            ReferenceFormat::Raw(raw_layout(&format!("layout-{depth}bit.json"))?),
        );
        let pair = session(&mut inspect, setup(reference, depth))?;
        assert_eq!(pair.setup.basis, AlignmentBasis::Timestamps);
        assert!(pair.setup.common_source().is_none());
        assert_eq!(pair.a.clock, Clock::constant(RATE));
        assert_eq!(pair.timestamps_agree(), Some(true));
        assert_eq!(
            pair.compatibility(),
            Compatibility::Exact { undeclared: vec![] }
        );
        assert_eq!(
            pair.a.digest.as_ref().map(|hash| hash.sha256.as_str()),
            Some(digest)
        );
        assert_eq!((pair.outputs(Side::A), pair.outputs(Side::B)), (4, 4));
        let mapping = pair.alignment()?;
        assert_eq!(mapping.matched(), 4);
        for ordinal in 0..4 {
            assert_eq!(mapping.partner(Side::A, ordinal), Some(ordinal));
        }

        let request = MetricRequest::of(&pair, MetricRange::All)?;
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(end, MetricEnd::Complete);
        assert_eq!(
            scope(&request, u64::try_from(rows.len())?, Some(&end)),
            Scope::WholeStreams
        );
        for (row, ordinal) in rows.iter().zip(0..) {
            assert_eq!((row.a, row.b, row.sse), (ordinal, ordinal, [0; 3]));
            assert!(request.accepts_row(row));
        }

        let middle = outputs(&pair, 2)?;
        limited_rgb(&mut preview, &middle[0])?;
        difference_picture(&mut preview, &middle, depth)?;
        assert_sample(&sample(&mut preview, &middle, LUMA)?, LUMA, expected[1]);
        for (ordinal, point, expected) in [
            (
                3,
                SamplePoint {
                    plane: SamplePlane::Y,
                    x: 63,
                    y: 47,
                },
                expected[2],
            ),
            (
                0,
                SamplePoint {
                    plane: SamplePlane::Y,
                    x: 0,
                    y: 0,
                },
                expected[0],
            ),
            (
                1,
                SamplePoint {
                    plane: SamplePlane::U,
                    x: 31,
                    y: 23,
                },
                expected[3],
            ),
            (
                3,
                SamplePoint {
                    plane: SamplePlane::V,
                    x: 0,
                    y: 0,
                },
                expected[3],
            ),
        ] {
            let sides = outputs(&pair, ordinal)?;
            assert_sample(&sample(&mut preview, &sides, point)?, point, expected);
        }
    }
    Ok(())
}

#[test]
fn raw_reference_samples_distinguish_u_from_v_at_both_depths() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    for (depth, u, v, midpoint) in [(8, 63_u16, 197_u16, 128), (10, 301, 785, 512)] {
        let mut layout = raw_layout(&format!("layout-{depth}bit.json"))?;
        layout.frames = 1;
        let sample_bytes = usize::from(layout.storage_bits / 8);
        let mut frame = vec![0; usize::try_from(layout.frame_bytes)?];
        for (start, value) in [(64 * 48, u), (64 * 48 + 32 * 24, v)] {
            let offset = start * sample_bytes;
            frame[offset..offset + sample_bytes]
                .copy_from_slice(&value.to_le_bytes()[..sample_bytes]);
        }
        let path = dir.path().join(format!("distinct-chroma-{depth}.yuv"));
        fs::write(&path, frame)?;
        let pair = session(
            &mut inspect,
            setup(external(&path, ReferenceFormat::Raw(layout)), depth),
        )?;
        let sides = outputs(&pair, 0)?;
        for (plane, value) in [(SamplePlane::U, u), (SamplePlane::V, v)] {
            let point = SamplePoint { plane, x: 0, y: 0 };
            let event = sample(&mut preview, &sides, point)?;
            let Event::CompareSample {
                point: answered,
                a,
                b,
                difference,
                ..
            } = event
            else {
                return Err(format!("Expected a {plane:?} sample. Received {event:?}.").into());
            };
            assert_eq!(answered, point);
            assert_eq!((a, b), (Some(value), Some(midpoint)));
            assert_eq!(difference, Some(i32::from(midpoint) - i32::from(value)));
        }
    }
    Ok(())
}

#[test]
fn y4m_retains_unknown_color_and_exact_native_samples() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    for (depth, colorspace, file, expected, siting) in [
        (8, "420jpeg", "layout-8bit-a.yuv", 74, Some((1, 1))),
        (8, "420mpeg2", "layout-8bit-a.yuv", 74, Some((0, 0))),
        (10, "420p10", "layout-10bit-le-a.yuv", 296, None),
    ] {
        let raw = fs::read(fixture(file))?;
        let frame_bytes =
            usize::try_from(raw_layout(&format!("layout-{depth}bit.json"))?.frame_bytes)?;
        let mut y4m =
            format!("YUV4MPEG2 W64 H48 F24:1 Ip C{colorspace} XNOTE=source\n").into_bytes();
        for (ordinal, frame) in raw.chunks_exact(frame_bytes).enumerate() {
            let marker = match ordinal {
                1 => b"FRAME XNOTE=first-tag\n".as_slice(),
                2 => b"FRAME XNOTE=preview XTAKE=2\n",
                _ => b"FRAME\n",
            };
            y4m.extend_from_slice(marker);
            y4m.extend_from_slice(frame);
        }
        let path = dir.path().join(format!("reference-{colorspace}.y4m"));
        fs::write(&path, y4m)?;
        let pair = session(
            &mut inspect,
            setup(external(&path, ReferenceFormat::Y4m), depth),
        )?;
        let domain = pair.a.domain.ok_or("Read the sample domain.")?;
        assert_eq!(
            (domain.width, domain.height, domain.bit_depth, domain.chroma),
            (64, 48, depth, ChromaLayout::Yuv420)
        );
        assert_eq!(
            (
                domain.primaries,
                domain.transfer,
                domain.matrix,
                domain.full_range,
                domain.chroma_position
            ),
            (None, None, None, None, siting)
        );
        assert_eq!(pair.a.clock, Clock::constant(RATE));
        assert_eq!(pair.alignment()?.matched(), 4);
        let sides = outputs(&pair, 2)?;
        if colorspace == "420mpeg2" {
            assert_eq!(
                pair.compatibility(),
                Compatibility::Refused {
                    reasons: vec![DomainMismatch::Differs(DomainProperty::ChromaPosition)]
                }
            );
            assert_sample_refused(
                &sample(&mut preview, &sides, LUMA)?,
                PictureFailure::Unsupported,
            );
            continue;
        }
        let (rgb, pixels) = reference_picture(&mut preview, &sides[0], PictureSurface::Rgb)?;
        assert!(pixels.is_none());
        assert!(
            matches!(
                rgb.body,
                Event::PictureUnavailable { code: PictureFailure::Unsupported, ref message, .. }
                    if message.contains("declared color range") && message.contains("Select a native plane")
            ),
            "{:?}",
            rgb.body
        );
        for (surface, width, height, gray) in [
            (PictureSurface::Y, 64, 48, 74),
            (PictureSurface::U, 32, 24, 128),
            (PictureSurface::V, 32, 24, 128),
        ] {
            let (native, pixels) = reference_picture(&mut preview, &sides[0], surface)?;
            let Event::Picture { picture } = native.body else {
                return Err(format!("Expected a native plane. Received {:?}.", native.body).into());
            };
            assert_eq!(picture.options.surface, surface);
            assert_eq!((picture.frame_width, picture.frame_height), (width, height));
            assert_eq!(picture.basis.matrix, ColorMatrix::Monochrome);
            assert_eq!(pixels.ok_or("Read the native plane pixel.")?, [gray; 3]);
        }
        difference_picture(&mut preview, &sides, depth)?;
        assert_sample(&sample(&mut preview, &sides, LUMA)?, LUMA, expected);
    }
    Ok(())
}

#[test]
fn y4m_uses_only_declared_timing_for_reference_alignment() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    let raw = fs::read(fixture("layout-8bit-a.yuv"))?;
    let frame_bytes = usize::try_from(raw_layout("layout-8bit.json")?.frame_bytes)?;
    let write = |name, rate_tag| -> Result<PathBuf, Box<dyn Error>> {
        // This valid tag pair also exercises the secondary XYSCSS parse.
        let mut y4m = format!("YUV4MPEG2 W64 H48{rate_tag} Ip C420 XYSCSS=420P8\n").into_bytes();
        for frame in raw.chunks_exact(frame_bytes) {
            y4m.extend_from_slice(b"FRAME\n");
            y4m.extend_from_slice(frame);
        }
        let path = dir.path().join(name);
        fs::write(&path, y4m)?;
        Ok(path)
    };

    for (name, rate_tag, rate) in [
        ("positive.y4m", " F48:2", Some(Rational { num: 48, den: 2 })),
        ("absent.y4m", "", None),
        ("zero.y4m", " F0:0", None),
    ] {
        let path = write(name, rate_tag)?;
        let mut pair = session(
            &mut inspect,
            setup(external(&path, ReferenceFormat::Y4m), 8),
        )?;
        assert_eq!(pair.a.clock, rate.map_or(Clock::Absent, Clock::constant));
        let ordinal = if rate.is_some() {
            assert_eq!(pair.alignment()?.matched(), 4);
            2
        } else {
            assert_eq!(
                pair.alignment(),
                Err(AlignmentRefusal::NoTimestamps(Side::A))
            );
            assert_eq!(
                MetricRequest::of(&pair, MetricRange::All),
                Err(MetricRefusal::Unaligned(AlignmentRefusal::NoTimestamps(
                    Side::A
                )))
            );
            pair.edit_setup(|setup| setup.basis = AlignmentBasis::AssumedOffset { offset: 1 });
            assert_eq!(pair.alignment()?.matched(), 3);
            1
        };
        let sides = outputs(&pair, ordinal)?;
        let (reply, _) = reference_picture(&mut preview, &sides[0], PictureSurface::Y)?;
        let Event::Picture { picture } = reply.body else {
            return Err(format!("Expected a native plane. Received {:?}.", reply.body).into());
        };
        assert_eq!(picture.time, rate.map(|_| MediaTime { num: 4, den: 48 }));
        let event = sample(&mut preview, &sides, LUMA)?;
        if rate.is_some() {
            assert_sample(&event, LUMA, 74);
        } else {
            assert!(
                matches!(
                    event,
                    Event::CompareSample {
                        a: Some(67),
                        b: Some(74),
                        difference: Some(7),
                        ..
                    }
                ),
                "{event:?}"
            );
        }
    }

    for (name, rate_tag) in [("zero-num.y4m", " F0:24"), ("zero-den.y4m", " F24:0")] {
        let path = write(name, rate_tag)?;
        assert_describe_refused(
            &mut inspect,
            external(&path, ReferenceFormat::Y4m),
            "Y4M tag F has invalid value",
        )?;
    }
    Ok(())
}

/// Asserts that the engine refuses `reference` for the reason in `expected`.
fn assert_describe_refused(
    inspect: &mut Inspect,
    reference: ExternalReference,
    expected: &str,
) -> TestResult {
    let event = inspect.ask(Command::CompareDescribe {
        input: DescribeInput::Reference { reference },
    })?;
    assert!(
        matches!(
            event,
            Event::CompareFailed { code: AnalysisFailure::Unsupported, ref message, .. }
                if message.contains(expected)
        ),
        "{event:?}"
    );
    Ok(())
}

#[test]
fn raw_reference_accepts_assigned_and_unspecified_cicp_codes() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let file = fixture("layout-10bit-le-a.yuv");
    let base = raw_layout("layout-10bit.json")?;
    for (primaries, transfer, matrix, expected) in [
        (None, None, None, Ok((None, None, None))),
        (Some(2), Some(2), Some(2), Ok((None, None, None))),
        (
            Some(22),
            Some(18),
            Some(17),
            Ok((Some(22), Some(18), Some(17))),
        ),
        (Some(1), Some(1), Some(0), Ok((Some(1), Some(1), Some(0)))),
        (Some(255), Some(1), Some(1), Err("color primaries")),
        (Some(13), Some(1), Some(1), Err("color primaries")),
        (Some(1), Some(0), Some(1), Err("transfer characteristics")),
        (Some(1), Some(19), Some(1), Err("transfer characteristics")),
        (Some(1), Some(1), Some(3), Err("matrix coefficients")),
        (Some(1), Some(1), Some(18), Err("matrix coefficients")),
    ] {
        let layout = RawReferenceLayout {
            primaries,
            transfer,
            matrix,
            ..base.clone()
        };
        let reference = external(&file, ReferenceFormat::Raw(layout));
        match expected {
            Ok(expected) => {
                let Event::CompareDescribed { facts, .. } =
                    inspect.ask(Command::CompareDescribe {
                        input: DescribeInput::Reference { reference },
                    })?
                else {
                    return Err("Read the assigned reference color codes.".into());
                };
                let domain = facts.domain.ok_or("Read the reference sample domain.")?;
                assert_eq!((domain.primaries, domain.transfer, domain.matrix), expected);
            }
            Err(reason) => assert_describe_refused(&mut inspect, reference, reason)?,
        }
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn invalid_reference_bytes_or_layout_never_produce_facts() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let good = fixture("layout-10bit-le-a.yuv");
    let layout = raw_layout("layout-10bit.json")?;
    let planes = "List Y, U and V in order";
    let stride = "Set each reference stride";
    let length = "The file length does not match";
    for (invalid, reason) in [
        (
            RawReferenceLayout {
                endianness: ReferenceEndianness::Big,
                ..layout.clone()
            },
            "16-bit little-endian words",
        ),
        (
            RawReferenceLayout {
                width: u32::MAX,
                ..layout.clone()
            },
            planes,
        ),
        (
            RawReferenceLayout {
                frames: u64::MAX,
                ..layout.clone()
            },
            "Set a positive frame count",
        ),
        (
            RawReferenceLayout {
                chroma_position: Some((u32::MAX, u32::MAX)),
                ..layout.clone()
            },
            "progressive chroma position",
        ),
    ] {
        let reference = external(&good, ReferenceFormat::Raw(invalid));
        assert_describe_refused(&mut inspect, reference, reason)?;
    }
    // 129 holds the 128-byte 10-bit luma row but splits a 16-bit word. An even
    // stride near u64::MAX passes that check and overflows the plane size.
    for (row_bytes, reason) in [
        (127, stride),
        (129, stride),
        (u64::MAX, stride),
        (u64::MAX - 1, "A reference frame exceeds the 64 MiB limit"),
        // The wrapped product with the 48 rows is the true luma size.
        (
            (1 << 62) + 128,
            "A reference frame exceeds the 64 MiB limit",
        ),
    ] {
        let mut invalid = layout.clone();
        invalid.planes[0].row_bytes = row_bytes;
        let reference = external(&good, ReferenceFormat::Raw(invalid));
        assert_describe_refused(&mut inspect, reference, reason)?;
    }
    let mut invalid = layout.clone();
    invalid.planes.swap(1, 2);
    let reference = external(&good, ReferenceFormat::Raw(invalid));
    assert_describe_refused(&mut inspect, reference, planes)?;

    for (file, descriptor, reason) in [
        (
            "layout-10bit-be-payload.yuv",
            "layout-10bit.json",
            "above the declared bit depth",
        ),
        ("layout-8bit-truncated.yuv", "layout-8bit.json", length),
        ("layout-8bit-a.yuv", "layout-8bit-wrong-stride.json", length),
    ] {
        let reference = external(
            &fixture(file),
            ReferenceFormat::Raw(raw_layout(descriptor)?),
        );
        assert_describe_refused(&mut inspect, reference, reason)?;
    }

    let malformed = dir.path().join("malformed.y4m");
    let header = b"YUV4MPEG2 W64 H48 F24:1 Ip";
    for (declaration, marker, payload, reason) in [
        ("", "FRAME\n", 4608, "Declare the chroma layout"),
        (
            " C420 XYSCSS=444",
            "FRAME\n",
            4608,
            "C and XYSCSS tags disagree",
        ),
        (" C420", "FRAME TAG\n", 4608, "metadata tags"),
        (" C420", "FRAME\n", 4607, "incomplete frame record"),
    ] {
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(format!("{declaration}\n{marker}").as_bytes());
        bytes.resize(bytes.len() + payload, 0);
        fs::write(&malformed, bytes)?;
        let reference = external(&malformed, ReferenceFormat::Y4m);
        assert_describe_refused(&mut inspect, reference, reason)?;
    }
    let mut oversized = header.to_vec();
    oversized.extend_from_slice(b" C420 ");
    oversized.resize(16_384, b' ');
    oversized.extend_from_slice(b"\nFRAME\n");
    oversized.resize(oversized.len() + 4608, 0);
    fs::write(&malformed, oversized)?;
    let reference = external(&malformed, ReferenceFormat::Y4m);
    assert_describe_refused(&mut inspect, reference, "header line is longer")?;
    Ok(())
}

#[test]
fn explicit_offset_maps_untimed_references_without_claiming_provenance() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    let file = fixture("layout-8bit-a.yuv");
    let layout = raw_layout("layout-8bit.json")?;
    let timed = session(
        &mut inspect,
        setup(external(&file, ReferenceFormat::Raw(layout.clone())), 8),
    )?;
    let unknown = RawReferenceLayout {
        frame_rate: None,
        ..layout
    };
    let reference = external(&file, ReferenceFormat::Raw(unknown));
    let mut untimed = session(&mut inspect, setup(reference, 8))?;
    assert_eq!(timed.a.digest, untimed.a.digest);
    assert_ne!(
        timed.identity().ok_or("Read the timed identity.")?.a,
        untimed.identity().ok_or("Read the untimed identity.")?.a
    );
    assert_eq!(untimed.a.clock, Clock::Absent);
    assert_eq!(
        untimed.alignment(),
        Err(AlignmentRefusal::NoTimestamps(Side::A))
    );
    assert_eq!(
        MetricRequest::of(&untimed, MetricRange::All),
        Err(MetricRefusal::Unaligned(AlignmentRefusal::NoTimestamps(
            Side::A
        )))
    );
    untimed.edit_setup(|setup| setup.basis = AlignmentBasis::Provenance);
    assert_eq!(untimed.alignment(), Err(AlignmentRefusal::NoProvenance));

    untimed.edit_setup(|setup| setup.basis = AlignmentBasis::AssumedOffset { offset: 1 });
    let mapping = untimed.alignment()?;
    assert_eq!(mapping.matched(), 3);
    assert_eq!(
        (mapping.unmatched(Side::A), mapping.unmatched(Side::B)),
        (1, 1)
    );
    assert_eq!(untimed.timestamps_agree(), None);
    let event = sample(&mut preview, &outputs(&untimed, 1)?, LUMA)?;
    assert!(
        matches!(
            event,
            Event::CompareSample {
                a: Some(67),
                b: Some(74),
                difference: Some(7),
                ..
            }
        ),
        "{event:?}"
    );
    Ok(())
}

fn assert_sample_refused(event: &Event, expected: PictureFailure) {
    assert!(
        matches!(
            event,
            Event::PictureUnavailable { code, message, .. } if *code == expected && !message.is_empty()
        ),
        "{event:?}"
    );
}

#[test]
fn reference_requests_refuse_hostile_ordinals_coordinates_and_incompatible_domains() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    let file = fixture("layout-8bit-a.yuv");
    let layout = raw_layout("layout-8bit.json")?;
    let pair = session(
        &mut inspect,
        setup(external(&file, ReferenceFormat::Raw(layout.clone())), 8),
    )?;
    let mut request = MetricRequest::of(&pair, MetricRange::All)?;
    let sides = outputs(&pair, 2)?;
    assert_sample_refused(
        &sample(
            &mut preview,
            &sides,
            SamplePoint {
                x: u32::MAX,
                y: u32::MAX,
                ..LUMA
            },
        )?,
        PictureFailure::OutOfRange,
    );
    // The external reference is refused on side B, also in a row with one side.
    let reference = sides[0].clone();
    let (pictures, _) = preview_request(&mut preview, |generation| Command::ComparePictures {
        generation,
        a: None,
        b: Some(reference.clone()),
        grain: GRAIN,
        surface: PictureSurface::Y,
        content: PairContent::Sides,
        view: PictureView::Native { x: 0, y: 0 },
        size: SIZE,
    })?;
    assert_sample_refused(&pictures.body, PictureFailure::InvalidRequest);
    let (one_side, _) = preview_request(&mut preview, |generation| Command::CompareSample {
        generation,
        a: None,
        b: Some(reference.clone()),
        grain: GRAIN,
        point: LUMA,
        difference: false,
    })?;
    assert_sample_refused(&one_side.body, PictureFailure::InvalidRequest);
    let [mut a, b] = sides;
    a.ordinal = u64::MAX;
    assert_sample_refused(
        &sample(&mut preview, &[a, b], LUMA)?,
        PictureFailure::OutOfRange,
    );

    let different_range = RawReferenceLayout {
        full_range: Some(true),
        ..layout.clone()
    };
    let reference = external(&file, ReferenceFormat::Raw(different_range));
    let pair = session(&mut inspect, setup(reference, 8))?;
    assert_eq!(
        pair.compatibility(),
        Compatibility::Refused {
            reasons: vec![DomainMismatch::Differs(DomainProperty::Range)]
        }
    );
    assert_eq!(
        MetricRequest::of(&pair, MetricRange::All),
        Err(MetricRefusal::Incompatible)
    );
    assert_sample_refused(
        &sample(&mut preview, &outputs(&pair, 2)?, LUMA)?,
        PictureFailure::Unsupported,
    );

    // The worker must also refuse a request sent without the session check.
    request.identity = pair.identity().ok_or("Read the refused pair identity.")?;
    let (_, rows, end) = measure(&mut inspect, &request)?;
    assert_eq!(rows, [] as [MetricRow; 0]);
    assert!(matches!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::Unsupported,
            ..
        }
    ));
    assert_eq!(scope(&request, 0, Some(&end)), Scope::Partial);
    Ok(())
}

#[test]
fn measurement_refuses_mismatched_raw_geometry_before_opening_the_reference() -> TestResult {
    use super::super::metrics::{measure_emitted, measure_refused};

    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let layout = raw_layout("layout-8bit.json")?;
    let reference = external(
        &fixture("layout-8bit-a.yuv"),
        ReferenceFormat::Raw(layout.clone()),
    );
    let stream = dir.path().join("side-b.ivf");
    let mut setup = setup(reference, 8);
    fs::copy(setup.b.path.to_path_buf()?, &stream)?;
    setup.b.path = WirePath::from_path(&stream);
    let pair = session(&mut inspect, setup)?;
    let mut request = MetricRequest::of(&pair, MetricRange::All)?;
    let mut transposed = layout.clone();
    std::mem::swap(&mut transposed.width, &mut transposed.height);
    for plane in &mut transposed.planes {
        std::mem::swap(&mut plane.width, &mut plane.height);
        plane.row_bytes = u64::from(plane.width);
    }

    // Both layouts describe the same number of bytes. The missing file
    // distinguishes a geometry refusal from an attempt to open side A.
    let path = dir.path().join("missing.yuv");
    let DescribeInput::Reference { reference } = &mut request.identity.a.input else {
        return Err("Select an external reference.".into());
    };
    *reference = external(&path, ReferenceFormat::Raw(transposed));
    request.validate()?;
    let (_, rows, end) = measure(&mut inspect, &request)?;
    assert_eq!(rows, [] as [MetricRow; 0]);
    assert_eq!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::InvalidRequest,
            message: "The reference layout changed. Read the comparison again.".into(),
        }
    );

    let modified = fs::metadata(&stream)?.modified()?;
    let mut bytes = fs::read(&stream)?;
    *bytes.last_mut().ok_or("Expected an encoded stream.")? ^= 1;
    fs::write(&stream, bytes)?;
    File::options()
        .write(true)
        .open(&stream)?
        .set_modified(modified)?;
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&stream)?),
        request.identity.b.fingerprint
    );
    let end = measure_refused(&mut inspect, &request, None)?;
    assert_eq!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            message: "The file of side B changed after Studio read it. Read both files again."
                .into(),
        }
    );

    let DescribeInput::Reference { reference } = &mut request.identity.a.input else {
        return Err("Select an external reference.".into());
    };
    reference.format = ReferenceFormat::Raw(layout);
    let end = measure_refused(&mut inspect, &request, None)?;
    assert_eq!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            message: "The reference file changed. Read the comparison again.".into(),
        }
    );

    fs::remove_file(&stream)?;
    // A malformed request sends no page, before or after its end.
    let (_, pages, measured, end) = measure_emitted(&mut inspect, &request, Some([0; 32]))?;
    assert_eq!((pages, measured), (Vec::new(), 0));
    assert_eq!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::InvalidRequest,
            message: "Only an external Y4M reference can have a header proof.".into(),
        }
    );
    let DescribeInput::Reference { reference } = &mut request.identity.a.input else {
        return Err("Select an external reference.".into());
    };
    let ReferenceFormat::Raw(layout) = &mut reference.format else {
        return Err("Select a raw descriptor.".into());
    };
    layout.frame_bytes = 0;
    let (_, pages, measured, end) = measure_emitted(&mut inspect, &request, None)?;
    assert_eq!((pages, measured), (Vec::new(), 0));
    assert_eq!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::Unsupported,
            message: "Set frame_bytes to the sum of the stored plane sizes.".into(),
        }
    );
    // Every answer of the next request has its own id, so a late page of
    // the request above cannot come before it.
    let (_, pages, measured, _) = measure_emitted(&mut inspect, &request, None)?;
    assert_eq!((pages, measured), (Vec::new(), 0));
    Ok(())
}

#[test]
fn measurement_checks_y4m_geometry_before_indexing_frames() -> TestResult {
    use super::super::metrics::{measure_refused, measure_with_proof};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("single.y4m");
    let mut bytes = b"YUV4MPEG2 W64 H48 F24:1 Ip C420jpeg\nFRAME\n".to_vec();
    bytes.resize(bytes.len() + 64 * 48 * 3 / 2, 0);
    fs::write(&path, &bytes)?;
    let mut inspect = Inspect::spawn()?;
    let pair = session(
        &mut inspect,
        setup(external(&path, ReferenceFormat::Y4m), 8),
    )?;
    let mut request = MetricRequest::of(&pair, MetricRange::All)?;
    let original = request.clone();
    let proof = Some(
        pair.a
            .y4m_header_proof
            .ok_or("Expected a Y4M header proof.")?,
    );
    // A new description gives the same saved request as one without the proof.
    let mut legacy = pair.clone();
    legacy.a.y4m_header_proof = None;
    assert_eq!(MetricRequest::of(&legacy, MetricRange::All)?, original);
    assert!(!serde_json::to_string(&original)?.contains("y4m_header_proof"));
    std::mem::swap(&mut request.format.width, &mut request.format.height);
    // Indexing this single-frame file would reject ordinal 1.
    request.runs[0].a = 1;
    request.validate()?;
    let (_, rows, end) = measure_with_proof(&mut inspect, &original, proof)?;
    assert_eq!(end, MetricEnd::Complete);
    assert_eq!(rows.len(), 1);
    let mut refused = |input: &MetricRequest, evidence, expected| -> TestResult {
        let end = measure_refused(&mut inspect, input, evidence)?;
        assert!(
            matches!(end, MetricEnd::Failed { code, .. } if code == expected),
            "{end:?}"
        );
        if expected == AnalysisFailure::InvalidRequest {
            assert_eq!(
                end,
                MetricEnd::Failed {
                    code: expected,
                    message: "The reference layout changed. Read the comparison again.".into(),
                }
            );
        }
        Ok(())
    };
    for evidence in [proof, None] {
        refused(&request, evidence, AnalysisFailure::InvalidRequest)?;
    }
    // Even compatible geometry cannot authorize scores from inconsistent evidence.
    refused(&original, Some([0; 32]), AnalysisFailure::SourceChanged)?;
    let mut other = request.clone();
    other
        .identity
        .a
        .digest
        .as_mut()
        .ok_or("Expected a reference digest.")?
        .sha256 = "00".repeat(32);
    refused(&other, proof, AnalysisFailure::SourceChanged)?;

    let modified = fs::metadata(&path)?.modified()?;
    let last = bytes.last_mut().ok_or("Expected a plane.")?;
    *last ^= 1;
    fs::write(&path, &bytes)?;
    File::options()
        .write(true)
        .open(&path)?
        .set_modified(modified)?;
    // A header proof can refuse wrong geometry without scanning the planes.
    // Compatible geometry and legacy requests still require the whole-file digest.
    refused(&request, proof, AnalysisFailure::InvalidRequest)?;
    refused(&request, None, AnalysisFailure::SourceChanged)?;
    refused(&original, proof, AnalysisFailure::SourceChanged)?;
    *bytes.last_mut().ok_or("Expected a plane.")? ^= 1;
    // A producer can transpose the header without changing the fingerprint.
    bytes[10..17].copy_from_slice(b"W48 H64");
    fs::write(&path, &bytes)?;
    File::options()
        .write(true)
        .open(&path)?
        .set_modified(modified)?;
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&path)?),
        original.identity.a.fingerprint
    );
    for evidence in [proof, None] {
        refused(&original, evidence, AnalysisFailure::SourceChanged)?;
    }

    // A changed fingerprint takes precedence over the requested geometry.
    fs::write(&path, b"YUV4MPEG2 W64 H48 F24:1 Ip C420jpeg\n")?;
    refused(&request, proof, AnalysisFailure::SourceChanged)?;
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn changing_reference_bytes_at_the_same_path_invalidates_old_evidence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let path = dir.path().join("reference.yuv");
    fs::copy(fixture("replacement-before/reference.yuv"), &path)?;
    let setup = setup(
        external(&path, ReferenceFormat::Raw(raw_layout("layout-8bit.json")?)),
        8,
    );
    let old = session(&mut inspect, setup.clone())?;
    let old_row = outputs(&old, 0)?;
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 0,
        y: 0,
    };
    let pair = |preview: &mut Inspect, row: &[PairedOutput; 2]| {
        preview_request(preview, |generation| Command::ComparePictures {
            generation,
            a: Some(row[0].clone()),
            b: Some(row[1].clone()),
            grain: GRAIN,
            surface: PictureSurface::Y,
            content: PairContent::Sides,
            view: PictureView::Native { x: 0, y: 0 },
            size: PictureBox::clamped(1, 1),
        })
    };
    let frames = |event: &Event| match event {
        Event::ComparePictures { pictures } => Some((
            pictures.a.as_ref().map(|picture| picture.frame),
            pictures.b.as_ref().map(|picture| picture.frame),
        )),
        _ => None,
    };
    let mut warm = Inspect::spawn_mode("preview")?;
    // This worker gets no other request before its old row is asked again.
    let mut warm_pair = Inspect::spawn_mode("preview")?;
    let mut rendered = Inspect::spawn_mode("preview")?;
    // Repeat the requests to exercise rendered pictures and held samples from the caches.
    for _ in 0..2 {
        let (answer, pixels) = pair(&mut warm, &old_row)?;
        assert_eq!(
            frames(&answer.body),
            Some((Some(old_row[0].ordinal), Some(old_row[1].ordinal))),
            "{:?}",
            answer.body
        );
        assert_eq!(pixels.ok_or("Read the paired planes.")?, [16; 6]);
        assert_sample(&sample(&mut warm, &old_row, point)?, point, 16);
        limited_rgb(&mut rendered, &old_row[0])?;
        let (_, pixels) = pair(&mut warm_pair, &old_row)?;
        assert_eq!(pixels.ok_or("Read the paired planes.")?, [16; 6]);
    }

    // Both workers stay open while the producer overwrites the reference.
    let modified = fs::metadata(&path)?.modified()?;
    fs::copy(fixture("replacement-after/reference.yuv"), &path)?;
    File::options()
        .write(true)
        .open(&path)?
        .set_times(FileTimes::new().set_modified(modified))?;
    let new = session(&mut inspect, setup)?;
    assert_eq!(old.a.fingerprint, new.a.fingerprint);
    assert_ne!(old.a.digest, new.a.digest);
    assert_ne!(old.identity(), new.identity());

    let mut cold = Inspect::spawn_mode("preview")?;
    for preview in [&mut cold, &mut warm] {
        assert_sample_refused(
            &sample(preview, &old_row, point)?,
            PictureFailure::SourceChanged,
        );
        let event = sample(preview, &outputs(&new, 0)?, point)?;
        assert!(
            matches!(
                event,
                Event::CompareSample {
                    point: answered,
                    a: Some(17),
                    b: Some(16),
                    difference: Some(-1),
                    ..
                } if answered == point
            ),
            "{event:?}"
        );
    }
    let (answer, pixels) = reference_picture(&mut rendered, &old_row[0], PictureSurface::Rgb)?;
    assert_sample_refused(&answer.body, PictureFailure::SourceChanged);
    assert!(pixels.is_none());
    limited_rgb(&mut rendered, &outputs(&new, 0)?[0])?;

    // The warmed pair request ends as a whole, and the new pair renders.
    let (answer, pixels) = pair(&mut warm_pair, &old_row)?;
    assert_sample_refused(&answer.body, PictureFailure::SourceChanged);
    assert!(pixels.is_none());
    let new_row = outputs(&new, 0)?;
    let (answer, pixels) = pair(&mut warm_pair, &new_row)?;
    assert_eq!(
        frames(&answer.body),
        Some((Some(new_row[0].ordinal), Some(new_row[1].ordinal))),
        "{:?}",
        answer.body
    );
    // Side A shows the sample of the new reference, not the cached picture.
    assert_eq!(
        pixels.ok_or("Read the paired planes.")?,
        [17, 17, 17, 16, 16, 16]
    );
    Ok(())
}

fn play_reference(preview: &mut Inspect, output: &PairedOutput) -> Result<u64, Box<dyn Error>> {
    let generation = preview.next_id;
    let (first, pixels) = preview_request(preview, |generation| Command::Play {
        planar: false,
        generation,
        target: output.target.clone(),
        from: output.ordinal,
        view: PictureView::Fit,
        size: SIZE,
        options: PictureOptions::default(),
        thumbnails: false,
    })?;
    assert!(matches!(first.body, Event::Picture { picture } if picture.frame == output.ordinal));
    assert!(pixels.is_some());
    Ok(generation)
}

#[test]
fn reference_playback_releases_the_file_at_normal_end() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("reference.yuv");
    fs::copy(fixture("replacement-before/reference.yuv"), &path)?;
    let reference = external(&path, ReferenceFormat::Raw(raw_layout("layout-8bit.json")?));
    let pair = session(&mut Inspect::spawn()?, setup(reference, 8))?;
    let output = outputs(&pair, 3)?;
    let mut preview = Inspect::spawn_mode("preview")?;
    let generation = play_reference(&mut preview, &output[0])?;
    let ended = preview.next()?;
    assert_eq!(ended.request_id, generation);
    assert!(
        matches!(ended.body, Event::PlaybackEnded { generation: ended, frame: Some(3) } if ended == generation)
    );
    fs::copy(fixture("replacement-after/reference.yuv"), &path)?;
    Ok(())
}

#[test]
fn grain_free_streams_accept_both_opposite_reference_policies() -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    let file = fixture("layout-8bit-a.yuv");
    let layout = ReferenceFormat::Raw(raw_layout("layout-8bit.json")?);
    let metric = StructuralMetric::SsimWang2004Gaussian11V1;
    let identical = StructuralScore::try_from(1.0)?;
    for (producer, decoder) in [
        (GrainPolicy::Apply, GrainPolicy::Skip),
        (GrainPolicy::Skip, GrainPolicy::Apply),
    ] {
        let mut reference = external(&file, layout.clone());
        reference.grain = producer;
        let mut setup = setup(reference, 8);
        setup.grain = decoder;
        let pair = session(&mut inspect, setup)?;
        let request = MetricRequest::of_with_structural(&pair, MetricRange::All, Some(metric))?;
        let mut incompatible = request.clone();
        let [_, b] = incompatible
            .native_domains
            .as_mut()
            .ok_or("Read both native domains.")?;
        b.film_grain = true;
        assert_eq!(
            incompatible.validate(),
            Err("The native sample domains do not match the request.")
        );
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(end, MetricEnd::Complete);
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|row| request.accepts_row(row)));
        assert_eq!(
            rows.iter().map(|row| (row.a, row.b)).collect::<Vec<_>>(),
            request.pairs().collect::<Vec<_>>()
        );
        assert!(rows.iter().all(|row| row.sse == [0; 3]));
        assert!(
            rows.iter()
                .all(|row| row.structural.is_some_and(|score| score.all == identical))
        );
        let result = sample_with_grain(&mut preview, &outputs(&pair, 2)?, LUMA, decoder)?;
        assert_sample(&result, LUMA, 74);
    }
    Ok(())
}

#[test]
fn mixed_grain_outputs_require_matching_policies_only_on_signaled_pictures() -> TestResult {
    use splot_core::stream_reader::TemporalUnitReader;

    const FRAME_BYTES: usize = 64 * 64 * 3;
    let dir = tempfile::tempdir()?;
    let stream = dir.path().join("mixed-grain.obu");
    let file = dir.path().join("mixed-grain.y4m");
    let mut annexb = Vec::new();
    // Both fixtures and their decoded hashes are listed in preview/fixtures/README.md.
    // The first has four outputs without grain. The second applies grain to all three.
    for ivf in [
        include_bytes!("../preview/fixtures/syn-tlayer2-dependent-10bit.ivf").as_slice(),
        include_bytes!("../preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf").as_slice(),
    ] {
        let mut reader = TemporalUnitReader::new(ivf);
        while let Some(unit) = reader.next_temporal_unit()? {
            annexb.extend_from_slice(unit.bytes);
        }
    }
    fs::write(&stream, &annexb)?;
    let applied = super::super::common::decode(&stream)?;
    let skipped = super::super::common::decode_reference(&annexb)?;
    assert_eq!(applied.len(), 7 * FRAME_BYTES);
    assert_eq!(skipped.len(), applied.len());
    assert_eq!(applied[..4 * FRAME_BYTES], skipped[..4 * FRAME_BYTES]);
    assert_ne!(applied[4 * FRAME_BYTES..], skipped[4 * FRAME_BYTES..]);

    let mut inspect = Inspect::spawn()?;
    let mut preview = Inspect::spawn_mode("preview")?;
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 3,
        y: 5,
    };
    let sample_bytes = (5 * 64 + 3) * 2;
    let without_grain = u16::from_le_bytes([applied[sample_bytes], applied[sample_bytes + 1]]);
    for (policy, opposite, samples, signaled_sample) in [
        (GrainPolicy::Apply, GrainPolicy::Skip, &applied, 110),
        (GrainPolicy::Skip, GrainPolicy::Apply, &skipped, 120),
    ] {
        let mut y4m = b"YUV4MPEG2 W64 H64 F30:1 Ip C420p10\n".to_vec();
        let (frames, _) = samples.as_chunks::<FRAME_BYTES>();
        for frame in frames {
            y4m.extend_from_slice(b"FRAME\n");
            y4m.extend_from_slice(frame);
        }
        let file = file.with_extension(format!("{policy:?}.y4m"));
        fs::write(&file, y4m)?;
        let mut reference = external(&file, ReferenceFormat::Y4m);
        reference.grain = policy;
        let mut setup = setup(reference, 10);
        setup.b.path = WirePath::from_path(&stream);
        setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
        setup.grain = policy;
        let mut pair = session(&mut inspect, setup)?;
        let mut request = MetricRequest::of(&pair, MetricRange::All)?;
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(end, MetricEnd::Complete);
        assert_eq!(rows.len(), 7);
        assert!(rows.iter().all(|row| request.accepts_row(row)));
        assert_eq!(
            rows.iter().map(|row| (row.a, row.b)).collect::<Vec<_>>(),
            request.pairs().collect::<Vec<_>>()
        );
        assert!(rows.iter().all(|row| row.sse == [0; 3]));

        pair.setup.grain = opposite;
        assert_eq!(
            MetricRequest::of(&pair, MetricRange::All),
            Err(MetricRefusal::Incompatible)
        );
        let grain_free = outputs(&pair, 0)?;
        let signaled = outputs(&pair, 6)?;
        for grain in [policy, opposite] {
            let result = sample_with_grain(&mut preview, &grain_free, point, grain)?;
            assert_sample(&result, point, without_grain);
        }
        let result = sample_with_grain(&mut preview, &signaled, point, policy)?;
        assert_sample(&result, point, signaled_sample);
        let wrong_policy = sample_with_grain(&mut preview, &signaled, point, opposite)?;
        assert_sample_refused(&wrong_policy, PictureFailure::Unsupported);

        request.identity.grain = opposite;
        let (_, rows, end) = measure(&mut inspect, &request)?;
        // The four grain-free pairs before the signaled picture, in order.
        let ordinals: Vec<_> = rows.iter().map(|row| (row.a, row.b)).collect();
        assert_eq!(ordinals, [(0, 0), (1, 1), (2, 2), (3, 3)]);
        assert_eq!(ordinals, request.pairs().take(4).collect::<Vec<_>>());
        assert!(rows.iter().all(|row| request.accepts_row(row)));
        assert!(rows.iter().all(|row| row.sse == [0; 3]));
        assert!(matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::Unsupported,
                ..
            }
        ));
    }
    Ok(())
}
