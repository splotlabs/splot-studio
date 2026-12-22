// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::cell::Cell;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use studio_domain::compare::metrics::{
    MAX_METRIC_ROWS_PER_MESSAGE, MetricRange, PairRun, Psnr, Scope, Scores, scope,
};
use studio_domain::compare::{
    AlignmentBasis, ComparisonSession, ComparisonSetup, Reference, SideFacts, StreamInput,
};

use super::report::{REPORT_SCHEMA, Report, csv_text, export};
use super::*;
use crate::inspect::compare::describe;
use crate::picture::{Plane, Samples};

type TestResult = Result<(), Box<dyn Error>>;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/preview/fixtures");

/// A copy of a fixture in its own directory.
struct Copy {
    _directory: tempfile::TempDir,
    path: PathBuf,
}

fn copy(fixture: &str) -> Result<Copy, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join(fixture);
    fs::copy(Path::new(FIXTURES).join(fixture), &path)?;
    Ok(Copy {
        _directory: directory,
        path,
    })
}

fn facts(path: &Path) -> Result<(String, SideFacts), Box<dyn Error>> {
    described(&DescribeInput::Stream {
        path: WirePath::from_path(path),
        selection: LayerDecodeSelection::Default,
    })
}

fn described(input: &DescribeInput) -> Result<(String, SideFacts), Box<dyn Error>> {
    match describe(input, &|| false, &mut |_, _| {}) {
        Event::CompareDescribed {
            codec_revision,
            facts,
        } => Ok((codec_revision, *facts)),
        other => Err(format!("{other:?}").into()),
    }
}

/// The session of two streams, picture `n` of side A with picture `n` of side B.
fn session(a: &Path, b: &Path) -> Result<ComparisonSession, Box<dyn Error>> {
    let stream = |path: &Path| StreamInput {
        path: WirePath::from_path(path),
        selection: LayerDecodeSelection::Default,
        encode: None,
    };
    let mut setup = ComparisonSetup::new(Reference::Stream(stream(a)), stream(b));
    setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
    // The fixtures show pictures before film grain.
    setup.grain = GrainPolicy::Skip;
    let (revision, facts_a) = facts(a)?;
    let (_, facts_b) = facts(b)?;
    Ok(ComparisonSession::resolve(
        setup, revision, facts_a, facts_b,
    )?)
}

fn request(a: &Path, b: &Path) -> Result<MetricRequest, Box<dyn Error>> {
    Ok(MetricRequest::of(&session(a, b)?, MetricRange::All)?)
}

pub(super) fn scan_request() -> Result<ScanRequest, Box<dyn Error>> {
    let path = Path::new(FIXTURES).join("syn-4frame-dct-adst-tools-off-200x104.ivf");
    Ok(ScanRequest::of(&session(&path, &path)?)?)
}

#[test]
fn a_queued_scan_acknowledges_cancel_before_its_cancelled_reply() -> TestResult {
    use crate::inspect::{Request as InspectRequest, route};
    use studio_domain::compare::scan::ScanEnd;
    use studio_domain::protocol::read_event;

    let shared = Shared::new(Vec::new());
    let (sender, queue) = std::sync::mpsc::sync_channel(1);
    let scan = Command::CompareScan {
        request: Box::new(scan_request()?),
    };
    route(&shared, &sender, 1, scan);
    route(&shared, &sender, 2, Command::CompareScanCancel { scan: 1 });
    let (id, _, InspectRequest::Metrics(request)) = queue.try_recv()? else {
        return Err("Expected a queued scan.".into());
    };
    Archive::default().work(&shared, id, request);

    let out = shared.out();
    let mut bytes = out.writer.as_slice();
    let (ack, _) = read_event(&mut bytes)?.ok_or("Missing cancel reply.")?;
    assert_eq!((ack.request_id, ack.body), (2, Event::CancelRequested));
    let (terminal, _) = read_event(&mut bytes)?.ok_or("Missing scan reply.")?;
    assert_eq!(terminal.request_id, 1);
    assert!(matches!(
        terminal.body,
        Event::CompareScanned {
            end: ScanEnd::Cancelled,
            ..
        }
    ));
    assert!(read_event(&mut bytes)?.is_none());
    Ok(())
}

/// Runs a measurement to its end and checks that the pages hold exactly its rows.
fn measured(request: &MetricRequest) -> (Vec<MetricRow>, MetricEnd) {
    measured_with(request, false)
}

/// As [`measured`]. When `fails_after_pages` is true, a measurement whose input
/// check fails may have sent pages of rows that its end then discards.
fn measured_with(request: &MetricRequest, fails_after_pages: bool) -> (Vec<MetricRow>, MetricEnd) {
    let mut pages = Vec::new();
    let (rows, end, verified, _) = measure(
        request,
        None,
        &|| false,
        &|| false,
        &AtomicBool::new(false),
        &mut |first, page| {
            assert_eq!(usize::try_from(first).ok(), Some(pages.len()));
            assert!(page.len() <= MAX_METRIC_ROWS_PER_MESSAGE && !page.is_empty());
            // Each emitted row is the next pair that the request names.
            let pairs: Vec<_> = request.pairs_from(first).take(page.len()).collect();
            assert_eq!(
                page.iter().map(|row| (row.a, row.b)).collect::<Vec<_>>(),
                pairs
            );
            pages.extend_from_slice(page);
        },
    )
    .unwrap_or_else(|| unreachable!("the process does not end"));
    if verified || !fails_after_pages {
        assert_eq!(pages, rows);
    } else {
        assert_eq!(rows, []);
    }
    (rows, end)
}

#[cfg(unix)]
#[test]
fn verified_source_reader_refuses_a_replacement_with_the_same_fingerprint() -> TestResult {
    use std::fs::FileTimes;
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir()?;
    let original = dir.path().join("original.y4m");
    let other = dir.path().join("replacement.y4m");
    let chosen = dir.path().join("input.y4m");
    let header = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n";
    fs::write(&original, [&header[..], &[11; 4]].concat())?;
    fs::write(&other, [&header[..], &[22; 4]].concat())?;
    File::options()
        .write(true)
        .open(&other)?
        .set_times(FileTimes::new().set_modified(fs::metadata(&original)?.modified()?))?;
    symlink(&original, &chosen)?;
    let fingerprint = SourceFingerprint::of(&fs::metadata(&original)?);
    assert_eq!(fingerprint, SourceFingerprint::of(&fs::metadata(&other)?));
    let source = SourceRef {
        path: WirePath::from_path(&chosen),
        fingerprint,
        video_stream: 0,
    };
    let input = DescribeInput::Source {
        source: source.clone(),
    };
    let (_, facts) = described(&input)?;
    let identity = InputIdentity {
        input,
        fingerprint,
        digest: facts.digest,
    };
    let mut verified = VerifiedFile::open(Side::A, &identity)
        .map_err(|error| error.message)?
        .ok_or("Open the native source for verification.")?;
    let format = PictureFormat::of(&facts.domain.ok_or("Read the native sample format.")?);
    let stop = AtomicBool::new(false);
    let mut reader = SourceSide::open(
        &source,
        &format,
        None,
        &stop,
        Some((&verified.file, verified.stamp)),
    )
    .map_err(|error| error.message)?;
    let Some((0, Held::Planes([y, _, _]))) = reader.next().map_err(|error| error.message)? else {
        return Err("Read the first native source frame.".into());
    };
    assert_eq!(y, [11; 4]);
    drop(reader);
    let digest = verified
        .digest_from_start(&|| false)
        .map_err(|error| error.message)?;
    verified.verify(&digest).map_err(|error| error.message)?;

    fs::remove_file(&chosen)?;
    symlink(&other, &chosen)?;
    let mut ordinary =
        SourceSide::open(&source, &format, None, &stop, None).map_err(|error| error.message)?;
    let Some((0, Held::Planes([y, _, _]))) = ordinary.next().map_err(|error| error.message)? else {
        return Err("Read the replacement frame through the ordinary source reader.".into());
    };
    assert_eq!(y, [22; 4]);
    let refusal = SourceSide::open(
        &source,
        &format,
        None,
        &stop,
        Some((&verified.file, verified.stamp)),
    )
    .err()
    .ok_or("Refuse to pair the verified file with the replacement.")?;
    assert_eq!(refusal.code, AnalysisFailure::SourceChanged);
    Ok(())
}

fn decibels(error: &studio_domain::compare::metrics::SampleError, peak: u32) -> f64 {
    error.psnr(peak).decibels().unwrap_or(f64::NAN)
}

/// Sums by hand: padding and other strides do not enter, and 8-bit bytes
/// compare with 16-bit words.
#[test]
fn the_kernel_sums_exact_squared_differences() -> Result<(), &'static str> {
    // 3 x 2 visible samples at offset 1 of rows of 5.
    let wide = [9_u16, 10, 20, 30, 9, 9, 40, 50, 60, 9];
    let a = Plane::new(Samples::Wide(&wide), 1, 5, 3, 2).ok_or("plane a")?;
    let narrow = [11_u8, 18, 30, 40, 53, 56];
    let b = Plane::new(Samples::Narrow(&narrow), 0, 3, 3, 2).ok_or("plane b")?;
    // Differences 1, 2, 0, 0, 3, 4: 1 + 4 + 9 + 16.
    assert_eq!(a.squared_error(&b), Some(30));
    assert_eq!(b.squared_error(&a), Some(30));
    assert_eq!(a.squared_error(&a), Some(0));
    assert_eq!(b.squared_error(&b), Some(0));

    // 10-bit extremes: two samples that differ by the peak.
    let low = [0_u16, 1023];
    let high = [1023_u16, 0];
    let (low, high) = (
        Plane::packed(&low, 2, 1).ok_or("low")?,
        Plane::packed(&high, 2, 1).ok_or("high")?,
    );
    assert_eq!(low.squared_error(&high), Some(2 * 1023 * 1023));
    // The largest difference of 16-bit storage does not overflow.
    let (zero, full) = ([0_u16; 4], [u16::MAX; 4]);
    let (zero, full) = (
        Plane::packed(&zero, 2, 2).ok_or("zero")?,
        Plane::packed(&full, 2, 2).ok_or("full")?,
    );
    assert_eq!(zero.squared_error(&full), Some(4 * 65_535 * 65_535));
    // Planes of other sizes are not compared.
    assert_eq!(low.squared_error(&zero), None);
    Ok(())
}

/// What `FFmpeg` 9.1 reports for one pair of `splot-decode` raw outputs: the
/// `psnr` filter with `shortest=1` on the decoded fixtures, read as 64 x 64
/// `yuv420p` or `yuv420p10le`. The log has two decimals for each picture. The
/// summary has six decimals for the whole run.
struct Expected {
    a: &'static str,
    b: &'static str,
    peak: u32,
    /// For each picture: the MSE of all samples, of Y, of U and of V, then
    /// the PSNR of all samples.
    frames: [[f64; 5]; 4],
    /// The PSNR of Y, of U, of V and of all samples.
    summary: [f64; 4],
}

const REFERENCES: [Expected; 2] = [
    Expected {
        a: "syn-frame-sef-families-64x64.ivf",
        b: "syn-mlayer2-derived-sef-8bit.obu",
        peak: 255,
        frames: [
            [4253.92, 6224.42, 308.44, 317.39, 11.84],
            [4033.99, 5898.85, 299.75, 308.82, 12.07],
            [4096.67, 5988.54, 308.44, 317.39, 12.01],
            [3839.91, 5598.15, 324.65, 322.24, 12.29],
        ],
        summary: [10.402_094, 23.212_705, 23.127_636, 12.049_691],
    },
    Expected {
        // Six pictures. The other side has four, so two have no match.
        a: "syn-mlayer2-crossref-10bit.obu",
        b: "syn-tlayer2-dependent-10bit.ivf",
        peak: 1023,
        frames: [
            [102_865.03, 138_189.22, 40_010.80, 24_422.46, 10.07],
            [94_605.38, 126_991.04, 37_435.82, 22_232.27, 10.44],
            [108_518.11, 147_538.85, 34_017.82, 26_935.44, 9.84],
            [106_092.28, 144_847.63, 26_430.90, 30_732.25, 9.94],
        ],
        summary: [8.755_144, 14.822_617, 16.034_336, 10.068_289],
    },
];

/// An independent metric on reference-decoded outputs: `FFmpeg` measured the
/// decoded pictures, and Studio decodes with Splot and measures with its own
/// arithmetic.
#[test]
fn values_match_ffmpeg_on_decoded_outputs_at_both_depths() -> TestResult {
    for reference in &REFERENCES {
        let (a, b) = (copy(reference.a)?, copy(reference.b)?);
        let request = request(&a.path, &b.path)?;
        assert_eq!(request.format.peak(), reference.peak, "{}", reference.a);
        let (rows, end) = measured(&request);
        assert_eq!(end, MetricEnd::Complete, "{}", reference.a);
        assert_eq!(rows.len(), 4);
        for (row, expected) in rows.iter().zip(&reference.frames) {
            let scores = Scores::of(std::slice::from_ref(row), &request.format);
            let mse = [
                &scores.all,
                &scores.planes[0],
                &scores.planes[1],
                &scores.planes[2],
            ]
            .map(|error| error.mse().unwrap_or(f64::NAN));
            for (value, expected) in mse.iter().zip(expected) {
                assert!(
                    (value - expected).abs() <= 0.005,
                    "{row:?} {value} {expected}"
                );
            }
            let psnr = decibels(&scores.all, reference.peak);
            assert!((psnr - expected[4]).abs() <= 0.005, "{row:?} {psnr}");
        }
        let total = Scores::of(&rows, &request.format);
        let psnr = [
            &total.planes[0],
            &total.planes[1],
            &total.planes[2],
            &total.all,
        ]
        .map(|error| decibels(error, reference.peak));
        for (value, expected) in psnr.iter().zip(&reference.summary) {
            assert!(
                (value - expected).abs() <= 5e-7,
                "{} {value} {expected}",
                reference.a
            );
        }
        // The unmatched pictures of the longer side keep the result from
        // being a score of the whole streams.
        let expected = if request.coverage.only_a == 0 {
            Scope::WholeStreams
        } else {
            assert_eq!(request.coverage.only_a, 2);
            Scope::MatchedPairs
        };
        assert_eq!(scope(&request, 4, Some(&end)), expected);
    }
    Ok(())
}

#[test]
fn a_stream_against_itself_has_no_error_at_both_depths() -> TestResult {
    for fixture in [
        "syn-frame-sef-families-64x64.ivf",
        "syn-tlayer2-dependent-10bit.ivf",
    ] {
        let (a, b) = (copy(fixture)?, copy(fixture)?);
        let request = request(&a.path, &b.path)?;
        let (rows, end) = measured(&request);
        assert_eq!(end, MetricEnd::Complete);
        assert_eq!(rows.len(), 4);
        assert!(rows.iter().all(|row| row.sse == [0; 3] && row.a == row.b));
        let scores = Scores::of(&rows, &request.format);
        assert_eq!(scores.all.psnr(request.format.peak()), Psnr::Infinite);
        assert_eq!(scope(&request, 4, Some(&end)), Scope::WholeStreams);

        // An offset pairs other pictures: the error is then not zero.
        let mut shifted = session(&a.path, &b.path)?;
        shifted.edit_setup(|setup| setup.basis = AlignmentBasis::AssumedOffset { offset: 1 });
        let request = MetricRequest::of(&shifted, MetricRange::All)?;
        assert_eq!((request.coverage.pairs, request.coverage.only_a), (3, 1));
        let (rows, _) = measured(&request);
        assert_eq!(
            rows.iter().map(|row| (row.a, row.b)).collect::<Vec<_>>(),
            [(0, 1), (1, 2), (2, 3)]
        );
        assert!(rows.iter().any(|row| row.sse != [0; 3]));
    }
    Ok(())
}

/// An encode of `frames` small moving pictures by the job path, in its own
/// directory.
fn encoded(frames: usize) -> Result<Copy, Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.y4m");
    moving_y4m(&source, frames)?;
    let (_, path, _) = encode_job(&source)?;
    Ok(Copy {
        _directory: directory,
        path,
    })
}

/// `frames` small moving pictures in a Y4M file.
fn moving_y4m(path: &Path, frames: usize) -> TestResult {
    let mut bytes = b"YUV4MPEG2 W16 H16 F30:1 Ip C420\n".to_vec();
    for frame in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        for at in 0..16 * 16 * 3 / 2 {
            bytes.push(u8::try_from((at + 3 * frame) % 200 + 16)?);
        }
    }
    Ok(fs::write(path, bytes)?)
}

/// Encodes `source` by the job path to `output.ivf` next to it.
fn encode_job(
    source: &Path,
) -> Result<
    (
        studio_domain::job::JobSpec,
        PathBuf,
        studio_domain::job::JobReport,
    ),
    Box<dyn Error>,
> {
    use std::collections::BTreeMap;

    use studio_domain::job::{JobPurpose, JobSpec};
    use studio_domain::options::OptionRequest;
    use studio_domain::settings::{Crf, EncoderSettings, OutputKind, SpeedPreset};

    let facts = crate::source::probe(source, None)?;
    let path = source.with_file_name("output.ivf");
    let job = JobSpec {
        purpose: JobPurpose::Encode,
        source: WirePath::from_path(source),
        fingerprint: facts.fingerprint,
        video_stream: facts.video_stream,
        omissions_acknowledged: false,
        destination: WirePath::from_path(&path),
        settings: OptionRequest {
            base: EncoderSettings {
                output: OutputKind::Ivf,
                preset: SpeedPreset::new(10)?,
                crf: Crf::new(40)?,
            },
            values: BTreeMap::new(),
        },
        identity: Some(crate::job::options_identity()),
        pass_artifact: None,
        pass_digest: None,
        trace: None,
    };
    match crate::job::run(&job, &AtomicBool::new(false), &mut |_| {}) {
        Event::Completed { report } => Ok((job, path, report)),
        end => Err(format!("{end:?}").into()),
    }
}

/// The end of the process skips the check of the inputs. Then no end is
/// sent, so rows that were not checked never end as a stopped measurement.
#[test]
fn the_end_of_the_process_sends_no_end() -> TestResult {
    // More pairs than one page: pages go out before the end of the process.
    let pairs = MAX_METRIC_ROWS_PER_MESSAGE + 44;
    let a = encoded(pairs)?;
    let b = a.path.with_file_name("copy.ivf");
    fs::copy(&a.path, &b)?;
    let request = request(&a.path, &b)?;
    let stop = AtomicBool::new(false);
    // The polls of a whole measurement: the decode, then the hash of the rest.
    let polls = Cell::new(0_u32);
    let poll = || {
        polls.set(polls.get() + 1);
        false
    };
    let mut sent = 0;
    let full = measure(&request, None, &poll, &poll, &stop, &mut |_, rows| {
        sent += rows.len();
    });
    assert_eq!(
        full.map(|(rows, end, verified, _)| (rows.len(), end, verified)),
        Some((pairs, MetricEnd::Complete, true))
    );
    assert_eq!(sent, pairs);
    let total = polls.get();
    // The process ends before the first picture, during the decode and
    // after the last pair.
    for limit in [0, total / 2, total - 1] {
        let polls = Cell::new(0_u32);
        let ended = || {
            polls.set(polls.get() + 1);
            polls.get() > limit
        };
        // The rows of each page, and whether a poll had reported the end before the page.
        let mut pages = Vec::new();
        let measured = measure(&request, None, &ended, &ended, &stop, &mut |_, rows| {
            pages.push((rows.len(), polls.get() > limit));
        });
        assert_eq!(measured, None, "{limit} of {total}");
        assert!(
            pages.iter().all(|(_, after_end)| !after_end),
            "{limit} of {total}: {pages:?}"
        );
        // After the last pair, at least one page went out before the end. A
        // page goes out at a time interval, or at the latest when one page of
        // rows waits.
        if limit == total - 1 {
            assert!(!pages.is_empty(), "{limit} of {total}");
        }
    }
    Ok(())
}

/// A stop keeps the rows before it. They are a part, not a score.
#[test]
fn a_stopped_measurement_keeps_only_its_rows() -> TestResult {
    let (a, b) = (
        copy("syn-frame-sef-families-64x64.ivf")?,
        copy("syn-mlayer2-derived-sef-8bit.obu")?,
    );
    let request = request(&a.path, &b.path)?;
    let stop = AtomicBool::new(false);

    // A stop after the second row: the third pair is not measured.
    let rows = Cell::new(0);
    let outcome = run(
        &request,
        None,
        &|| rows.get() >= 2,
        &|| false,
        &stop,
        &mut |_| {
            rows.set(rows.get() + 1);
        },
    );
    assert_eq!(
        outcome
            .and_then(std::convert::identity)
            .err()
            .map(|refusal| refusal.code),
        Some(AnalysisFailure::Cancelled)
    );
    assert_eq!(rows.get(), 2);

    // A stop at any poll ends as cancelled, and the pages hold the kept rows.
    let polls = Cell::new(0_u32);
    let full = measure(
        &request,
        None,
        &|| {
            polls.set(polls.get() + 1);
            false
        },
        &|| false,
        &stop,
        &mut |_, _| {},
    )
    .ok_or("the process does not end")?;
    assert_eq!(
        (full.0.len(), full.1, full.2),
        (4, MetricEnd::Complete, true)
    );
    for limit in [0, polls.get() / 2] {
        let polls = Cell::new(0_u32);
        let mut pages = Vec::new();
        let (rows, end, verified, _) = measure(
            &request,
            None,
            &|| {
                polls.set(polls.get() + 1);
                polls.get() > limit
            },
            &|| false,
            &stop,
            &mut |first, page| {
                assert_eq!(usize::try_from(first).ok(), Some(pages.len()));
                pages.extend_from_slice(page);
            },
        )
        .ok_or("the process does not end")?;
        assert_eq!(end, MetricEnd::Cancelled, "{limit}");
        assert!(verified);
        assert_eq!(pages, rows);
        if limit == 0 {
            assert_eq!(rows, []);
        }
        assert_eq!(
            scope(&request, rows.len() as u64, Some(&end)),
            Scope::Partial
        );
    }
    Ok(())
}

#[test]
fn changed_inputs_and_other_formats_are_refused() -> TestResult {
    let (a, b) = (
        copy("syn-frame-sef-families-64x64.ivf")?,
        copy("syn-mlayer2-derived-sef-8bit.obu")?,
    );
    let request = request(&a.path, &b.path)?;
    let failure_after_pages = |request: &MetricRequest, fails_after_pages| match measured_with(
        request,
        fails_after_pages,
    ) {
        (rows, MetricEnd::Failed { code, .. }) => Some((rows.len(), code)),
        _ => None,
    };
    let failure = |request: &MetricRequest| failure_after_pages(request, false);

    // Another picture size than the pictures have: nothing is measured.
    let mut wide = request.clone();
    wide.format.width = 80;
    assert_eq!(failure(&wide), Some((0, AnalysisFailure::Unsupported)));
    let mut deep = request.clone();
    deep.format.bit_depth = 10;
    assert_eq!(failure(&deep), Some((0, AnalysisFailure::Unsupported)));
    // A request that another codec revision made, and a malformed one.
    let mut other = request.clone();
    other.identity.codec_revision.push('0');
    assert_eq!(failure(&other), Some((0, AnalysisFailure::InvalidRequest)));
    let mut empty = request.clone();
    empty.runs.clear();
    assert_eq!(failure(&empty), Some((0, AnalysisFailure::InvalidRequest)));
    // A pair after the last picture of the stream.
    let mut long = request.clone();
    long.runs[0].count = 5;
    long.coverage.pairs = 5;
    // The measured pairs can be sent before Studio finds the missing picture.
    assert_eq!(
        failure_after_pages(&long, true),
        Some((0, AnalysisFailure::SourceChanged))
    );

    // Other content with the size and the modification time of the comparison:
    // only the digest finds it. All rows are dropped.
    let modified = fs::metadata(&b.path)?.modified()?;
    let mut bytes = fs::read(&b.path)?;
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    fs::write(&b.path, &bytes)?;
    fs::File::options()
        .write(true)
        .open(&b.path)?
        .set_modified(modified)?;
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&b.path)?),
        request.identity.b.fingerprint
    );
    // The rows can be sent before the digest check at the end discards them.
    assert_eq!(
        failure_after_pages(&request, true),
        Some((0, AnalysisFailure::SourceChanged))
    );

    // Another size is refused before a picture is decoded.
    fs::write(&a.path, b"replaced")?;
    assert_eq!(failure(&request), Some((0, AnalysisFailure::SourceChanged)));
    // A stop does not hide a changed input.
    let (rows, end, verified, _) = measure(
        &request,
        None,
        &|| true,
        &|| false,
        &AtomicBool::new(true),
        &mut |_, _| {},
    )
    .ok_or("the process does not end")?;
    assert_eq!(rows, []);
    assert!(!verified);
    assert!(
        matches!(&end, MetricEnd::Failed { code, .. } if *code == AnalysisFailure::SourceChanged),
        "{end:?}"
    );
    fs::remove_file(&a.path)?;
    assert_eq!(failure(&request), Some((0, AnalysisFailure::SourceChanged)));
    Ok(())
}

/// A file that changes while the measurement runs, then a stop: the rows
/// before the stop come from a file that is not the file of the comparison.
/// Windows does not let another handle write while the engine reads.
#[cfg(unix)]
#[test]
fn a_stop_after_an_input_changed_keeps_no_row() -> TestResult {
    let (a, b) = (
        copy("syn-frame-sef-families-64x64.ivf")?,
        copy("syn-mlayer2-derived-sef-8bit.obu")?,
    );
    let request = request(&a.path, &b.path)?;
    let rows = Cell::new(0);
    let later = fs::metadata(&b.path)?.modified()? + std::time::Duration::from_secs(5);
    let outcome = run(
        &request,
        None,
        &|| {
            if rows.get() < 2 {
                return false;
            }
            let touched = fs::File::options()
                .write(true)
                .open(&b.path)
                .and_then(|file| file.set_modified(later));
            assert!(touched.is_ok());
            true
        },
        &|| false,
        &AtomicBool::new(false),
        &mut |_| rows.set(rows.get() + 1),
    );
    assert_eq!(rows.get(), 2);
    assert_eq!(
        outcome.err().map(|refusal| refusal.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

/// Other content with the size and the modification time of the comparison,
/// then a stop after two rows: only the digest finds the change. A stop
/// still hashes the rest of each stream, so the rows before the stop,
/// which come from the other content, are not kept.
#[test]
fn a_stop_after_a_same_size_same_time_change_keeps_no_row() -> TestResult {
    let (a, b) = (
        copy("syn-frame-sef-families-64x64.ivf")?,
        copy("syn-mlayer2-derived-sef-8bit.obu")?,
    );
    let request = request(&a.path, &b.path)?;
    let modified = fs::metadata(&b.path)?.modified()?;
    let mut bytes = fs::read(&b.path)?;
    let last = bytes.len() - 1;
    bytes[last] ^= 0x01;
    fs::write(&b.path, &bytes)?;
    fs::File::options()
        .write(true)
        .open(&b.path)?
        .set_modified(modified)?;
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&b.path)?),
        request.identity.b.fingerprint
    );
    let rows = Cell::new(0);
    let outcome = run(
        &request,
        None,
        &|| rows.get() >= 2,
        &|| false,
        &AtomicBool::new(false),
        &mut |_| rows.set(rows.get() + 1),
    );
    assert_eq!(rows.get(), 2);
    assert_eq!(
        outcome.err().map(|refusal| refusal.code),
        Some(AnalysisFailure::SourceChanged)
    );
    // The whole measurement ends the same way and keeps no row.
    let (kept, end, verified, _) = measure(
        &request,
        None,
        &|| true,
        &|| false,
        &AtomicBool::new(false),
        &mut |_, _| {},
    )
    .ok_or("the process does not end")?;
    assert_eq!(kept, []);
    assert!(!verified);
    assert!(
        matches!(&end, MetricEnd::Failed { code, .. } if *code == AnalysisFailure::SourceChanged),
        "{end:?}"
    );
    Ok(())
}

fn reference_session(a: &Path, b: &Path) -> Result<ComparisonSession, Box<dyn Error>> {
    use studio_domain::compare::{ExternalReference, ReferenceFormat};

    let (revision, facts_b) = facts(b)?;
    let frames = usize::try_from(facts_b.outputs.ok_or("Count the stream outputs.")?)?;
    let mut y4m = b"YUV4MPEG2 W200 H104 F24:1 Ip C420\n".to_vec();
    for _ in 0..frames {
        y4m.extend_from_slice(b"FRAME\n");
        y4m.resize(y4m.len() + 200 * 104 * 3 / 2, 128);
    }
    fs::write(a, y4m)?;
    let mut setup = ComparisonSetup::new(
        Reference::External(ExternalReference {
            path: WirePath::from_path(a),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        }),
        StreamInput {
            path: WirePath::from_path(b),
            selection: LayerDecodeSelection::Default,
            encode: None,
        },
    );
    setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
    setup.grain = GrainPolicy::Skip;
    let (_, facts_a) = described(&setup.describe(Side::A)?)?;
    Ok(ComparisonSession::resolve(
        setup, revision, facts_a, facts_b,
    )?)
}

#[test]
fn structural_measurements_check_both_reference_sample_domains() -> TestResult {
    use studio_domain::compare::{ExternalReference, RawReferenceLayout, ReferenceFormat};

    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/c01-reference-layout");
    let a = fixtures.join("layout-8bit-a.yuv");
    let b = fixtures.join("c01-reference-layout-8bit.ivf");
    let layout: RawReferenceLayout =
        serde_json::from_slice(&fs::read(fixtures.join("layout-8bit.json"))?)?;
    let (revision, facts_b) = facts(&b)?;
    let mut setup = ComparisonSetup::new(
        Reference::External(ExternalReference {
            path: WirePath::from_path(&a),
            grain: GrainPolicy::Apply,
            format: ReferenceFormat::Raw(layout),
        }),
        StreamInput {
            path: WirePath::from_path(&b),
            selection: LayerDecodeSelection::Default,
            encode: None,
        },
    );
    setup.grain = GrainPolicy::Skip;
    let (_, facts_a) = described(&setup.describe(Side::A)?)?;
    let session = ComparisonSession::resolve(setup, revision, facts_a, facts_b)?;
    let request = MetricRequest::of_with_structural(
        &session,
        MetricRange::All,
        Some(StructuralMetric::SsimWang2004Gaussian11V1),
    )?;
    let (rows, end) = measured(&request);
    assert_eq!(end, MetricEnd::Complete);
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter()
            .all(|row| row.sse == [0; 3] && row.structural.is_some())
    );

    for (side, expected, verified) in [
        (0, AnalysisFailure::InvalidRequest, false),
        (1, AnalysisFailure::Unsupported, true),
    ] {
        let mut altered = request.clone();
        let mut domains = altered.native_domains.ok_or("Expected native domains.")?;
        domains[side].primaries = None;
        altered.native_domains = Some(domains);
        let (rows, end, inputs_verified, _) = measure(
            &altered,
            None,
            &|| false,
            &|| false,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .ok_or("The process ended early.")?;
        assert_eq!(rows, []);
        assert_eq!(inputs_verified, verified);
        assert!(matches!(end, MetricEnd::Failed { code, .. } if code == expected));
    }
    Ok(())
}

/// A request for reference ordinal 4 of a four-frame reference passes the
/// shape checks. The reference refuses it, then side B still gets its digest check.
fn out_of_range_reference_request(b: &Path) -> Result<MetricRequest, Box<dyn Error>> {
    let session = reference_session(&b.with_file_name("reference.y4m"), b)?;
    let mut request = MetricRequest::of(&session, MetricRange::All)?;
    request.runs = vec![PairRun {
        a: 4,
        b: 0,
        count: 1,
    }];
    request.coverage.pairs = 1;
    request.validate()?;
    Ok(request)
}

/// Writes other content with the size and the modification time of the comparison.
fn change_side_b(request: &MetricRequest, b: &Path) -> TestResult {
    let modified = fs::metadata(b)?.modified()?;
    let mut bytes = fs::read(b)?;
    *bytes.last_mut().ok_or("Expected a stream.")? ^= 1;
    fs::write(b, bytes)?;
    File::options()
        .write(true)
        .open(b)?
        .set_modified(modified)?;
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(b)?),
        request.identity.b.fingerprint
    );
    Ok(())
}

#[test]
fn an_out_of_range_reference_ordinal_still_checks_side_b() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let request = out_of_range_reference_request(&b.path)?;
    let measure_once = || {
        measure(
            &request,
            None,
            &|| false,
            &|| false,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .ok_or("The process ended early.")
    };
    let (rows, end, verified, _) = measure_once()?;
    assert_eq!(rows, []);
    assert!(!verified);
    assert!(
        matches!(&end, MetricEnd::Failed { code, .. } if *code == AnalysisFailure::InvalidRequest),
        "{end:?}"
    );

    change_side_b(&request, &b.path)?;
    let (rows, end, verified, _) = measure_once()?;
    assert_eq!(rows, []);
    assert!(!verified);
    assert!(
        matches!(&end, MetricEnd::Failed { code, .. } if *code == AnalysisFailure::SourceChanged),
        "{end:?}"
    );
    Ok(())
}

/// A stop after the reference refusal, while side B gets its digest check,
/// ends the measurement as a stop. A changed side B still comes first.
/// The reference refuses the request and is read no more. A replacement
/// during the hash of side B still ends the measurement as a change.
/// Windows denies the replacement while the reference handle is open.
#[cfg(unix)]
#[test]
fn a_refused_reference_that_is_replaced_during_the_hash_of_side_b_changed() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let request = out_of_range_reference_request(&b.path)?;
    let a = b.path.with_file_name("reference.y4m");
    let replacement = b.path.with_file_name("replacement.y4m");
    fs::copy(&a, &replacement)?;
    File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(fs::metadata(&a)?.modified()?)?;
    let outcome = run(
        &request,
        None,
        &|| false,
        // The refused request reads no pair. Only the hash of side B polls this.
        &|| {
            if replacement.exists() {
                assert!(fs::rename(&replacement, &a).is_ok());
            }
            false
        },
        &AtomicBool::new(false),
        &mut |_| unreachable!("A refused reference measures no row."),
    );
    assert!(!replacement.exists());
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&a)?),
        request.identity.a.fingerprint
    );
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

#[test]
fn a_stop_after_a_setup_refusal_ends_as_a_stop() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let request = out_of_range_reference_request(&b.path)?;
    let measure_stopped = || {
        // The reference preflight does not poll `ended`. The side B hash does.
        let stopped = Cell::new(false);
        let measured = measure(
            &request,
            None,
            &|| stopped.get(),
            &|| {
                stopped.set(true);
                false
            },
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        assert!(stopped.get());
        measured.ok_or("The process ended early.")
    };
    assert_eq!(
        measure_stopped()?,
        (Vec::new(), MetricEnd::Cancelled, false, None)
    );

    change_side_b(&request, &b.path)?;
    let (rows, end, verified, _) = measure_stopped()?;
    assert_eq!(rows, []);
    assert!(!verified);
    assert!(
        matches!(&end, MetricEnd::Failed { code, .. } if *code == AnalysisFailure::SourceChanged),
        "{end:?}"
    );
    Ok(())
}

/// Windows denies replacement while the verified stream handle is open.
#[cfg(unix)]
#[test]
fn replacing_side_b_during_reference_preflight_discards_the_rows() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let reference = b.path.with_file_name("reference.y4m");
    let session = reference_session(&reference, &b.path)?;
    let request = MetricRequest::of(&session, MetricRange::All)?;
    let replacement = b.path.with_file_name("replacement.ivf");
    fs::copy(&b.path, &replacement)?;
    File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(fs::metadata(&b.path)?.modified()?)?;

    let replaced = Cell::new(false);
    let (rows, end, verified, _) = measure(
        &request,
        None,
        &|| {
            if !replaced.replace(true) {
                assert!(fs::rename(&replacement, &b.path).is_ok());
            }
            false
        },
        &|| false,
        &AtomicBool::new(false),
        &mut |_, _| {},
    )
    .ok_or("The process ended early.")?;
    assert!(replaced.get());
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&b.path)?),
        request.identity.b.fingerprint
    );
    assert_eq!(rows, []);
    assert!(!verified);
    assert!(matches!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            ..
        }
    ));
    Ok(())
}

/// A stop before the reference preflight starts does not hide a side B
/// that was replaced at the same time.
#[cfg(unix)]
#[test]
fn a_stop_with_a_replaced_side_b_ends_as_a_change() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let session = reference_session(&b.path.with_file_name("reference.y4m"), &b.path)?;
    let request = MetricRequest::of(&session, MetricRange::All)?;
    let replacement = b.path.with_file_name("replacement.ivf");
    fs::copy(&b.path, &replacement)?;
    File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(fs::metadata(&b.path)?.modified()?)?;
    let replaced = Cell::new(false);
    let outcome = run(
        &request,
        None,
        &|| {
            if !replaced.replace(true) {
                assert!(fs::rename(&replacement, &b.path).is_ok());
            }
            true
        },
        &|| false,
        &AtomicBool::new(false),
        &mut |_| unreachable!("A stopped preflight measures no row."),
    );
    assert!(replaced.get());
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

/// The end of the process during the side B tail read does not hide a
/// reference that was replaced at the same time.
#[cfg(unix)]
#[test]
fn an_interrupted_tail_read_does_not_hide_a_replaced_reference() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let a = b.path.with_file_name("reference.y4m");
    let replacement = b.path.with_file_name("replacement.y4m");
    let session = reference_session(&a, &b.path)?;
    let request = MetricRequest::of(&session, MetricRange::Rows { first: 0, last: 0 })?;
    fs::copy(&a, &replacement)?;
    let rows = Cell::new(0);
    let tail_checks = Cell::new(0);
    let outcome = run(
        &request,
        None,
        &|| false,
        &|| {
            if rows.get() == 1 {
                tail_checks.set(tail_checks.get() + 1);
                // The second check occurs inside the first read of the stream tail.
                if tail_checks.get() == 2 {
                    assert!(fs::rename(&replacement, &a).is_ok());
                }
            }
            tail_checks.get() >= 2
        },
        &AtomicBool::new(false),
        &mut |_| rows.set(rows.get() + 1),
    );
    assert_eq!(rows.get(), 1);
    assert!(!replacement.exists());
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

#[test]
fn input_verification_can_pass_when_the_measurement_fails() -> TestResult {
    let a = copy("syn-frame-sef-families-64x64.ivf")?;
    let b = copy("syn-mlayer2-derived-sef-8bit.obu")?;
    let mut request = request(&a.path, &b.path)?;
    request.format.width -= 1;
    let (rows, end, inputs_verified, _) = measure(
        &request,
        None,
        &|| false,
        &|| false,
        &AtomicBool::new(false),
        &mut |_, _| {},
    )
    .ok_or("The process ended early.")?;
    assert_eq!(rows, []);
    assert!(inputs_verified);
    assert!(matches!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::Unsupported,
            ..
        }
    ));

    let report = Report {
        request: &request,
        rows: &rows,
        end: &end,
        inputs_verified,
        vmaf_runtime: None,
    };
    let directory = tempfile::tempdir()?;
    let json_file = directory.path().join("metrics.json");
    export(
        &json_file,
        &report,
        MetricReportFormat::Json,
        &|_| Ok(()),
        &|| false,
    )?;
    let data: Value = serde_json::from_slice(&fs::read(json_file)?)?;
    assert_eq!(data["metadata"]["coverage"]["inputs_verified"], true);
    assert_eq!(data["metadata"]["coverage"]["completion"], "failed");
    Ok(())
}

/// Windows denies writes and replacement while the verified reference handle is open.
#[cfg(unix)]
#[test]
fn a_reference_replaced_during_the_stream_tail_read_invalidates_measured_rows() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let a = b.path.with_file_name("reference.y4m");
    let replacement = b.path.with_file_name("replacement.y4m");
    let session = reference_session(&a, &b.path)?;
    for (range, stop_after_row) in [
        (MetricRange::Rows { first: 0, last: 0 }, false),
        (MetricRange::All, true),
    ] {
        let request = MetricRequest::of(&session, range)?;
        fs::copy(&a, &replacement)?;
        File::options()
            .write(true)
            .open(&replacement)?
            .set_modified(fs::metadata(&a)?.modified()?)?;
        let rows = Cell::new(0);
        let tail_checks = Cell::new(0);
        let outcome = run(
            &request,
            None,
            &|| stop_after_row && rows.get() == 1,
            &|| {
                if rows.get() == 1 {
                    tail_checks.set(tail_checks.get() + 1);
                    // The second check occurs inside the first read of the stream tail.
                    if tail_checks.get() == 2 {
                        assert!(fs::rename(&replacement, &a).is_ok());
                    }
                }
                false
            },
            &AtomicBool::new(false),
            &mut |_| rows.set(rows.get() + 1),
        );
        assert_eq!(rows.get(), 1);
        assert!(!replacement.exists());
        assert_eq!(
            SourceFingerprint::of(&fs::metadata(&a)?),
            request.identity.a.fingerprint
        );
        assert_eq!(
            outcome.err().map(|error| error.code),
            Some(AnalysisFailure::SourceChanged)
        );
    }
    Ok(())
}

#[test]
fn a_stop_during_reference_verification_keeps_no_rows() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let a = b.path.with_file_name("reference.y4m");
    let session = reference_session(&a, &b.path)?;
    let request = MetricRequest::of(&session, MetricRange::All)?;
    let modified = fs::metadata(&a)?.modified()?;
    let mut bytes = fs::read(&a)?;
    if let Some(last) = bytes.last_mut() {
        *last ^= 1;
    }
    fs::write(&a, bytes)?;
    File::options()
        .write(true)
        .open(&a)?
        .set_modified(modified)?;
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&a)?),
        request.identity.a.fingerprint
    );

    let checks = Cell::new(0);
    let (rows, end, verified, _) = measure(
        &request,
        None,
        &|| {
            checks.set(checks.get() + 1);
            // Let the reader open the file, read its header and start the planes.
            checks.get() >= 8
        },
        &|| false,
        &AtomicBool::new(false),
        &mut |_, _| unreachable!("Cancelled reference preflight emits no rows."),
    )
    .ok_or("The process ended early.")?;
    assert!(checks.get() >= 8);
    assert_eq!(
        (rows, end, verified),
        (Vec::new(), MetricEnd::Cancelled, false)
    );

    // Without a stop, the full read detects the changed tail at the same path,
    // even though the file still has its original length and modification time.
    let (rows, end) = measured(&request);
    assert_eq!(rows, []);
    assert!(
        matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ),
        "{end:?}"
    );
    Ok(())
}

/// A stream whose picture size changes has no single format. The session
/// refuses the request, so no picture reaches the measurement.
#[test]
fn nonuniform_picture_sizes_are_not_measured() -> TestResult {
    let (a, b) = (
        copy("syn-2seq-crop-intra-64x64.obu")?,
        copy("syn-2seq-crop-intra-64x64.obu")?,
    );
    let session = session(&a.path, &b.path)?;
    assert_eq!((session.a.domain, session.b.domain), (None, None));
    assert_eq!(
        MetricRequest::of(&session, MetricRange::All).err(),
        Some(studio_domain::compare::metrics::MetricRefusal::Incompatible)
    );
    Ok(())
}

/// A request and rows that no file backs: the report reads nothing.
fn reported(name_a: &str, name_b: &str) -> Result<(MetricRequest, Vec<MetricRow>), Box<dyn Error>> {
    let (a, b) = (
        copy("syn-frame-sef-families-64x64.ivf")?,
        copy("syn-mlayer2-derived-sef-8bit.obu")?,
    );
    let mut request = request(&a.path, &b.path)?;
    let private = Path::new("/private/owner/secret project");
    for (identity, name) in [
        (&mut request.identity.a, name_a),
        (&mut request.identity.b, name_b),
    ] {
        if let DescribeInput::Stream { path, .. } = &mut identity.input {
            *path = WirePath::from_path(&private.join(name));
        }
    }
    let rows = vec![
        MetricRow {
            a: 0,
            b: 0,
            sse: [4096, 2048, 0],
            structural: None,
            vmaf: None,
        },
        MetricRow {
            a: 1,
            b: 1,
            sse: [0, 0, 0],
            structural: None,
            vmaf: None,
        },
    ];
    Ok((request, rows))
}

#[test]
#[allow(clippy::too_many_lines)]
fn json_and_csv_reports_agree_and_state_policy_and_coverage() -> TestResult {
    let (request, rows) = reported("a.ivf", "b.obu")?;
    let end = MetricEnd::Cancelled;
    let report = Report {
        request: &request,
        rows: &rows,
        end: &end,
        inputs_verified: true,
        vmaf_runtime: None,
    };
    let directory = tempfile::tempdir()?;
    let (json_file, csv_file) = (
        directory.path().join("metrics.json"),
        directory.path().join("metrics.csv"),
    );
    let prepared = Cell::new(0);
    for (path, format) in [
        (&json_file, MetricReportFormat::Json),
        (&csv_file, MetricReportFormat::Csv),
    ] {
        let bytes = export(
            path,
            &report,
            format,
            &|partial| {
                // The temporary file is beside the destination.
                assert_eq!(partial.parent(), path.parent());
                prepared.set(prepared.get() + 1);
                Ok(())
            },
            &|| false,
        )?;
        assert_eq!(fs::metadata(path)?.len(), bytes);
    }
    assert_eq!(prepared.get(), 2);
    // Only the two reports are in the directory.
    assert_eq!(fs::read_dir(directory.path())?.count(), 2);

    let json_text = fs::read_to_string(&json_file)?;
    let data: Value = serde_json::from_str(&json_text)?;
    let metadata = &data["metadata"];
    assert_eq!(metadata["report"], "splot-studio-quality-metrics");
    assert_eq!(metadata["schema"], REPORT_SCHEMA);
    assert_eq!(metadata["metric"]["schema"], 1);
    assert_eq!(metadata["metric"]["policy"]["peak"], 255);
    assert_eq!(
        metadata["comparison"]["codec_revision"],
        env!("SPLOT_CODEC_REVISION")
    );
    assert_eq!(metadata["comparison"]["film_grain"], "skip");
    assert_eq!(
        metadata["comparison"]["alignment"]["kind"],
        "assumed_offset"
    );
    assert_eq!(metadata["comparison"]["side_a"]["name"], "a.ivf");
    assert_eq!(
        metadata["comparison"]["side_b"]["sha256"],
        request.identity.b.digest.as_ref().map_or("", |d| &d.sha256)
    );
    assert_eq!(metadata["format"]["samples_per_picture"]["all"], 6144);
    // Two of four pairs after a stop: not a score of the streams.
    let coverage = &metadata["coverage"];
    assert_eq!(
        (&coverage["pairs"], &coverage["measured"]),
        (&4.into(), &2.into())
    );
    assert_eq!(coverage["completion"], "cancelled");
    assert_eq!(coverage["scope"], "partial");
    // A stop checks both inputs too.
    assert_eq!(coverage["inputs_verified"], true);
    // SSE 4096 over two pictures of 4096 luma samples.
    let aggregate = &metadata["aggregate"];
    assert_eq!(aggregate["pairs"], 2);
    assert_eq!(aggregate["y"]["sse"], 4096);
    assert_eq!(aggregate["y"]["mse"], 0.5);
    assert_eq!(aggregate["v"]["identical"], true);
    assert!(aggregate["v"]["psnr_db"].is_null());
    let frames = data["frames"].as_array().ok_or("frames")?;
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["y"]["mse"], 1.0);
    assert_eq!(frames[0]["u"]["mse"], 2.0);
    let psnr = frames[0]["y"]["psnr_db"].as_f64().ok_or("psnr")?;
    assert!((psnr - 48.130_803_608_679_1).abs() < 1e-9);
    // The identical picture: no finite PSNR, and it says why.
    assert!(frames[1]["all"]["psnr_db"].is_null());
    assert_eq!(frames[1]["all"]["identical"], true);
    assert_eq!(frames[1]["all"]["mse"], 0.0);

    let csv_text = fs::read_to_string(&csv_file)?;
    let (meta, table) = csv_text.split_once("\n\n").ok_or("two parts")?;
    assert!(meta.starts_with("key,value\n"));
    for line in [
        "coverage.completion,cancelled",
        "coverage.scope,partial",
        "coverage.measured,2",
        "metric.policy.peak,255",
        "comparison.alignment.offset,0",
        "comparison.side_a.name,a.ivf",
        "aggregate.y.mse,0.5",
        "aggregate.v.identical,true",
        "aggregate.v.psnr_db,",
    ] {
        assert!(meta.lines().any(|found| found == line), "{line}\n{meta}");
    }
    let mut lines = table.lines();
    assert_eq!(
        lines.next(),
        Some(
            "a_output,b_output,sse_y,sse_u,sse_v,sse_all,mse_y,mse_u,mse_v,mse_all,\
             psnr_db_y,psnr_db_u,psnr_db_v,psnr_db_all"
        )
    );
    let first: Vec<&str> = lines.next().ok_or("row")?.split(',').collect();
    assert_eq!(
        first[..10],
        ["0", "0", "4096", "2048", "0", "6144", "1", "2", "0", "1"]
    );
    // The same numbers as the JSON report.
    assert_eq!(first[10].parse::<f64>()?, psnr);
    assert_eq!(first[12], "inf");
    assert_eq!(lines.next(), Some("1,1,0,0,0,0,0,0,0,0,inf,inf,inf,inf"));
    assert_eq!(lines.next(), None);

    // No directory of an input is in a report.
    for text in [&json_text, &csv_text] {
        assert!(!text.contains("private") && !text.contains("secret project"));
        assert!(!text.contains("NaN") && !text.contains("Infinity"));
    }
    Ok(())
}

#[test]
fn hostile_names_cannot_become_formulas_or_break_records() -> TestResult {
    assert_eq!(csv_text("plain.ivf"), "plain.ivf");
    assert_eq!(csv_text("=1+1"), "'=1+1");
    assert_eq!(csv_text("+1"), "'+1");
    assert_eq!(csv_text("-1"), "'-1");
    assert_eq!(csv_text("@SUM(A1)"), "'@SUM(A1)");
    assert_eq!(csv_text("\tx"), "'\tx");
    assert_eq!(csv_text("a,b"), "\"a,b\"");
    assert_eq!(csv_text("say \"hi\""), "\"say \"\"hi\"\"\"");
    assert_eq!(csv_text("=a\nb"), "\"'=a\nb\"");

    let hostile = "=HYPERLINK(\"x\",\"y\"),z\n.ivf";
    let (request, rows) = reported(hostile, "@b.obu")?;
    let end = MetricEnd::Failed {
        code: AnalysisFailure::Io,
        message: "Cannot read /private/owner/secret project/a.ivf".into(),
    };
    let report = Report {
        request: &request,
        rows: &rows,
        end: &end,
        inputs_verified: false,
        vmaf_runtime: None,
    };
    let directory = tempfile::tempdir()?;
    let (json_file, csv_file) = (
        directory.path().join("metrics.json"),
        directory.path().join("metrics.csv"),
    );
    export(
        &json_file,
        &report,
        MetricReportFormat::Json,
        &|_| Ok(()),
        &|| false,
    )?;
    export(
        &csv_file,
        &report,
        MetricReportFormat::Csv,
        &|_| Ok(()),
        &|| false,
    )?;

    let json_text = fs::read_to_string(&json_file)?;
    let data: Value = serde_json::from_str(&json_text)?;
    assert_eq!(data["metadata"]["comparison"]["side_a"]["name"], hostile);
    assert_eq!(data["metadata"]["coverage"]["failure"]["code"], "io");
    let csv = fs::read_to_string(&csv_file)?;
    assert!(csv.contains("comparison.side_a.name,\"'=HYPERLINK(\"\"x\"\",\"\"y\"\"),z\n.ivf\"\n"));
    assert!(csv.contains("comparison.side_b.name,'@b.obu\n"));
    // The message of the failure can hold a path. The reports hold the code only.
    for text in [&json_text, &csv] {
        assert!(!text.contains("secret project"), "{text}");
    }
    Ok(())
}

#[test]
fn a_report_is_published_once_and_never_over_a_file() -> TestResult {
    let (a, b) = (
        copy("syn-frame-sef-families-64x64.ivf")?,
        copy("syn-mlayer2-derived-sef-8bit.obu")?,
    );
    let request = request(&a.path, &b.path)?;
    let report = Report {
        request: &request,
        rows: &[],
        end: &MetricEnd::Cancelled,
        inputs_verified: false,
        vmaf_runtime: None,
    };
    let directory = tempfile::tempdir()?;
    let entries = |directory: &Path| fs::read_dir(directory).map(Iterator::count);
    let write = |path: &Path, cancelled: &dyn Fn() -> bool| {
        export(
            path,
            &report,
            MetricReportFormat::Json,
            &|_| Ok(()),
            cancelled,
        )
        .map_err(|stop| stop.to_string())
    };

    // A measurement with no row still reports its coverage.
    let empty = directory.path().join("empty.json");
    write(&empty, &|| false)?;
    let data: Value = serde_json::from_str(&fs::read_to_string(&empty)?)?;
    assert_eq!(data["metadata"]["coverage"]["measured"], 0);
    assert_eq!(data["metadata"]["coverage"]["inputs_verified"], false);
    assert!(data["metadata"]["aggregate"]["all"]["mse"].is_null());
    assert!(data["metadata"]["aggregate"]["all"]["psnr_db"].is_null());
    assert_eq!(data["metadata"]["aggregate"]["all"]["identical"], false);

    // An existing file stays as it is, and no temporary file stays.
    let before = fs::read(&empty)?;
    assert!(write(&empty, &|| false).is_err());
    assert_eq!(fs::read(&empty)?, before);
    assert_eq!(entries(directory.path())?, 1);
    // An input is never the destination.
    assert!(write(&a.path, &|| false).is_err());
    assert!(write(&b.path, &|| false).is_err());
    // A directory that does not exist, and a stop before publication.
    assert!(write(&directory.path().join("missing/report.json"), &|| false).is_err());
    let calls = Cell::new(0);
    let late = directory.path().join("late.json");
    let stopped = write(&late, &|| {
        calls.set(calls.get() + 1);
        calls.get() > 1
    });
    assert!(stopped.is_err() && !late.exists());
    assert_eq!(entries(directory.path())?, 1);

    // The destination appears while the report is written.
    let raced = directory.path().join("raced.json");
    let result = export(
        &raced,
        &report,
        MetricReportFormat::Json,
        &|_| fs::write(&raced, b"mine").map_err(|e| crate::output::output(e.to_string())),
        &|| false,
    );
    assert!(result.is_err());
    assert_eq!(fs::read(&raced)?, b"mine");
    assert_eq!(entries(directory.path())?, 2);
    Ok(())
}

/// A scan still verifies the reference after an early mismatch.
#[cfg(unix)]
#[test]
fn an_early_hit_refuses_a_replaced_reference_after_the_pair_read() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let a = b.path.with_file_name("reference.y4m");
    let replacement = b.path.with_file_name("replacement.y4m");
    let session = reference_session(&a, &b.path)?;
    let request = ScanRequest::of(&session)?;
    let mut bytes = fs::read(&a)?;
    let tail = bytes.last_mut().ok_or("Read the last reference sample.")?;
    *tail ^= 1;
    fs::write(&replacement, bytes)?;
    File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(fs::metadata(&a)?.modified()?)?;
    let compared = Cell::new(false);
    let tail_checks = Cell::new(0);
    let ended = || {
        if compared.get() {
            tail_checks.set(tail_checks.get() + 1);
            // The first stream-tail read is after the sample pass has stopped.
            if tail_checks.get() == 2 {
                assert!(fs::rename(&replacement, &a).is_ok());
            }
        }
        false
    };
    let outcome = read_pairs(
        &request.metrics,
        session.a.y4m_header_proof,
        &|| false,
        &ended,
        &AtomicBool::new(false),
        &mut |_, _, _| {
            assert!(!compared.replace(true));
            Ok(false)
        },
    );
    assert!(compared.get());
    assert!(!replacement.exists());
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&a)?),
        request.metrics.identity.a.fingerprint
    );
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

/// Replace a path when an early scan hit stops sample reads. The original
/// handle still reads the expected bytes, but the result must be refused.
#[cfg(unix)]
#[test]
fn an_early_hit_checks_the_current_input_paths() -> TestResult {
    let a = copy("syn-frame-sef-families-64x64.ivf")?;
    let b = copy("syn-mlayer2-derived-sef-8bit.obu")?;
    let request = request(&a.path, &b.path)?;
    let replacement = b.path.with_extension("replacement");
    fs::copy(&b.path, &replacement)?;
    let stamp = fs::metadata(&b.path)?.modified()?;
    fs::File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(stamp)?;
    let mut pairs = 0;
    let outcome = read_pairs(
        &request,
        None,
        &|| false,
        &|| false,
        &AtomicBool::new(false),
        &mut |_, _, _| {
            pairs += 1;
            fs::rename(&replacement, &b.path)
                .map_err(|error| Refusal::new(AnalysisFailure::Io, error.to_string()))?;
            Ok(false)
        },
    );
    assert_eq!(pairs, 1);
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

/// A stop before a source on side A opens does not hide a side B that was
/// replaced at the same time.
#[cfg(unix)]
#[test]
fn a_stop_before_the_source_opens_does_not_hide_a_replaced_side_b() -> TestResult {
    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let mut request = request(&b.path, &b.path)?;
    let source_path = b.path.with_file_name("source.y4m");
    fs::write(
        &source_path,
        b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x10\x10\x10\x10",
    )?;
    let fingerprint = SourceFingerprint::of(&fs::metadata(&source_path)?);
    let input = DescribeInput::Source {
        source: SourceRef {
            path: WirePath::from_path(&source_path),
            fingerprint,
            video_stream: 0,
        },
    };
    let (_, facts) = described(&input)?;
    request.identity.a = InputIdentity {
        input,
        fingerprint,
        digest: facts.digest,
    };
    let replacement = b.path.with_file_name("replacement.ivf");
    fs::copy(&b.path, &replacement)?;
    let replaced = Cell::new(false);
    let outcome = run(
        &request,
        None,
        &|| {
            if !replaced.replace(true) {
                assert!(fs::rename(&replacement, &b.path).is_ok());
            }
            true
        },
        &|| false,
        &AtomicBool::new(false),
        &mut |_| unreachable!("A stop before the source opens measures no row."),
    );
    assert!(replaced.get());
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

/// A file in a folder that cannot be searched is unreadable, not changed.
#[cfg(unix)]
#[test]
fn a_refused_folder_search_is_not_a_change() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let b = copy("syn-4frame-dct-adst-tools-off-200x104.ivf")?;
    let request = request(&b.path, &b.path)?;
    let file = VerifiedFile::open(Side::B, &request.identity.b)
        .map_err(|error| error.message)?
        .ok_or("Open side B.")?;
    let folder = b.path.parent().ok_or("Find the folder of side B.")?;
    let search = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode));
    search(0o000)?;
    // A privileged user searches the folder anyway.
    let refused = fs::metadata(&b.path).is_err();
    let checked = file.unchanged().map_err(|error| error.code);
    search(0o700)?;
    if refused {
        assert_eq!(checked, Err(AnalysisFailure::Io));
    }
    assert!(file.unchanged().is_ok());
    Ok(())
}

/// At the end of a measurement, a file that cannot be inspected does not
/// hide a replaced file of the other side, and it does not hide a stop.
#[cfg(unix)]
#[test]
fn an_unreadable_side_hides_neither_a_change_nor_a_stop() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    const FIXTURE: &str = "syn-4frame-dct-adst-tools-off-200x104.ivf";
    for stop in [false, true] {
        let (a, b) = (copy(FIXTURE)?, copy(FIXTURE)?);
        let request = request(&a.path, &b.path)?;
        let folder = a.path.parent().ok_or("Find the folder of side A.")?;
        let search = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode));
        let replacement = b.path.with_file_name("replacement.ivf");
        fs::copy(&b.path, &replacement)?;
        let first = Cell::new(true);
        let poll = || {
            if first.replace(false) {
                assert!(search(0o000).is_ok());
                if !stop {
                    assert!(fs::rename(&replacement, &b.path).is_ok());
                }
            }
            stop
        };
        let measured = measure(
            &request,
            None,
            &poll,
            &|| false,
            &AtomicBool::new(false),
            &mut |_, _| {},
        );
        // A privileged user searches the folder anyway.
        let refused = fs::metadata(&a.path).is_err();
        search(0o700)?;
        let Some((rows, end, _, _)) = measured else {
            return Err("The measurement must end.".into());
        };
        if refused {
            assert_eq!(rows, []);
            let expected = if stop {
                MetricEnd::Cancelled
            } else {
                MetricEnd::Failed {
                    code: AnalysisFailure::SourceChanged,
                    message: changed(Side::B).message,
                }
            };
            assert_eq!(end, expected);
        }
    }
    Ok(())
}

/// A source without a digest has no verified file. Its reader checks it
/// again after the read of the bytes that follow the last picture of side B.
#[test]
fn a_source_that_changes_during_the_tail_read_of_side_b_keeps_no_row() -> TestResult {
    use studio_domain::compare::EncodeProvenance;

    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.y4m");
    moving_y4m(&source, 3)?;
    let (job, b, report) = encode_job(&source)?;
    let encode = EncodeProvenance::of(&job, &report, &[]).ok_or("Record the encode.")?;
    let mut setup = ComparisonSetup::new(
        Reference::EncodeSource,
        StreamInput {
            path: WirePath::from_path(&b),
            selection: LayerDecodeSelection::Default,
            encode: Some(Box::new(encode)),
        },
    );
    setup.grain = GrainPolicy::Skip;
    let (revision, facts_a) = described(&setup.describe(Side::A)?)?;
    let (_, facts_b) = described(&setup.describe(Side::B)?)?;
    let session = ComparisonSession::resolve(setup, revision, facts_a, facts_b)?;
    let mut request = MetricRequest::of(&session, MetricRange::All)?;
    request.identity.a.digest = None;

    let rows = Cell::new(0);
    let changed = Cell::new(false);
    let outcome = run(
        &request,
        None,
        &|| false,
        &|| {
            // After the last row, only the tail read of side B polls this.
            if rows.get() == 3 && !changed.replace(true) {
                let appended = File::options()
                    .append(true)
                    .open(&source)
                    .and_then(|mut file| io::Write::write_all(&mut file, b"more"));
                assert!(appended.is_ok());
            }
            false
        },
        &AtomicBool::new(false),
        &mut |_| rows.set(rows.get() + 1),
    );
    assert!(changed.get());
    assert_eq!(
        outcome.err().map(|error| error.code),
        Some(AnalysisFailure::SourceChanged)
    );
    Ok(())
}

/// A stop during the scan of an encode source does not hide side B bytes
/// that changed while the size and the modification time stayed.
#[test]
fn a_stop_in_a_source_scan_still_checks_the_digest_of_side_b() -> TestResult {
    use studio_domain::compare::{EncodeProvenance, Side};

    let directory = tempfile::tempdir()?;
    let y4m = directory.path().join("source.y4m");
    moving_y4m(&y4m, 3)?;
    // A source that is not Y4M is scanned before its frames are read.
    let source = directory.path().join("source.mkv");
    let converted = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&y4m)
        .args(["-c:v", "ffv1"])
        .arg(&source)
        .status()?;
    assert!(converted.success());
    let (job, b, report) = encode_job(&source)?;
    let encode = EncodeProvenance::of(&job, &report, &[]).ok_or("Record the encode.")?;
    let mut setup = ComparisonSetup::new(
        Reference::EncodeSource,
        StreamInput {
            path: WirePath::from_path(&b),
            selection: LayerDecodeSelection::Default,
            encode: Some(Box::new(encode)),
        },
    );
    setup.grain = GrainPolicy::Skip;
    let (revision, facts_a) = described(&setup.describe(Side::A)?)?;
    let (_, facts_b) = described(&setup.describe(Side::B)?)?;
    let session = ComparisonSession::resolve(setup, revision, facts_a, facts_b)?;
    let request = MetricRequest::of(&session, MetricRange::All)?;

    let modified = fs::metadata(&b)?.modified()?;
    let mut bytes = fs::read(&b)?;
    *bytes.last_mut().ok_or("Expected an encoded stream.")? ^= 1;
    fs::write(&b, bytes)?;
    fs::File::options()
        .write(true)
        .open(&b)?
        .set_modified(modified)?;
    assert_eq!(
        SourceFingerprint::of(&fs::metadata(&b)?),
        request.identity.b.fingerprint
    );

    // Only the scan sees the stop: the request itself is not cancelled, so
    // the source opens and the stop cannot come from an earlier check.
    let outcome = run(
        &request,
        None,
        &|| false,
        &|| false,
        &AtomicBool::new(true),
        &mut |_| unreachable!("The stop ends the scan before the first pair."),
    );
    assert_eq!(outcome.err(), Some(changed(Side::B)));
    Ok(())
}

/// Moves a link to another file at the first answer that the engine writes.
#[cfg(unix)]
struct MoveOnWrite {
    written: Vec<u8>,
    link: PathBuf,
    target: PathBuf,
    moved: bool,
}

#[cfg(unix)]
impl std::io::Write for MoveOnWrite {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if !self.moved {
            self.moved = true;
            fs::remove_file(&self.link)?;
            std::os::unix::fs::symlink(&self.target, &self.link)?;
        }
        self.written.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// #387: a link that moves to another file during a measurement ends it as
/// a change, with no row. The end names the file that the path names now.
#[cfg(unix)]
#[test]
fn a_link_moved_during_a_measurement_ends_it_as_a_change() -> TestResult {
    use studio_domain::compare::metrics::MetricEnd;
    use studio_domain::protocol::read_event;

    let fixture = "syn-4frame-dct-adst-tools-off-200x104.ivf";
    let first = copy(fixture)?;
    let second = copy(fixture)?;
    let link = first.path.with_file_name("link.ivf");
    std::os::unix::fs::symlink(&first.path, &link)?;
    let measured = request(&first.path, &link)?;
    let shared = Shared::new(MoveOnWrite {
        written: Vec::new(),
        link: link.clone(),
        target: second.path.clone(),
        moved: false,
    });
    Archive::default().work(&shared, 1, Request::Measure(Box::new(measured), None));
    let out = shared.out();
    let mut bytes = out.writer.written.as_slice();
    let mut end = None;
    while let Some((envelope, _)) = read_event(&mut bytes)? {
        if let Event::CompareMeasured {
            measured,
            end: ended,
            files,
            ..
        } = envelope.body
        {
            end = Some((measured, ended, files));
        }
    }
    let (measured, ended, files) = end.ok_or("no end")?;
    assert_eq!(measured, 0);
    assert!(
        matches!(
            ended,
            MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ),
        "{ended:?}"
    );
    assert_eq!(
        files[1],
        Some(WirePath::from_path(&fs::canonicalize(&second.path)?))
    );
    Ok(())
}
