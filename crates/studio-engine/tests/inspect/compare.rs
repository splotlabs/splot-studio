// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Comparison sides read by the real inspect process from encodes the job
//! path made here: a result pairs with the source its job recorded, results
//! of other sources pair explicitly, a replaced source is refused, and the
//! read of a long stream reports progress and stops when the input closes.

#[path = "reference.rs"]
mod reference;

use std::error::Error;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::{Duration, Instant};

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::{
    AlignmentBasis, AlignmentRefusal, Clock, ComparisonSession, ComparisonSetup, Compatibility,
    ConfigComparison, DescribeInput, DomainMismatch, DomainProperty, EncodeProvenance, Reference,
    Side, SideFacts, StreamInput,
};
use studio_domain::job::{JobSpec, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::protocol::{Command, ErrorCode, Event, read_event};
use studio_domain::settings::OutputKind;

use super::common::{run_job, spec};
use super::{Child, ChildStdin, ChildStdout, Clip, Inspect, Receiver, TestResult};

/// Encodes `clip` and returns the job and what it recorded.
pub(super) fn encoded(
    dir: &Path,
    clip: &Clip,
    name: &str,
    kind: OutputKind,
) -> Result<(JobSpec, EncodeProvenance), Box<dyn Error>> {
    let source = dir.join(format!("{name}.y4m"));
    clip.write(&source)?;
    let job = spec(
        &source,
        &dir.join(format!("{name}.{}", kind.extension())),
        kind,
    );
    let (_, end) = run_job(job.clone(), |_, _| {});
    let Event::Completed { report } = end else {
        return Err(format!("{end:?}").into());
    };
    let provenance = EncodeProvenance::of(&job, &report, &[]).ok_or("an encode")?;
    Ok((job, provenance))
}

pub(super) fn stream(job: &JobSpec, encode: Option<EncodeProvenance>) -> StreamInput {
    StreamInput {
        path: job.destination.clone(),
        selection: LayerDecodeSelection::Default,
        encode: encode.map(Box::new),
    }
}

fn described(inspect: &mut Inspect, input: DescribeInput) -> Result<(String, SideFacts), String> {
    let ids = inspect
        .send(vec![Command::CompareDescribe { input }])
        .map_err(|error| error.to_string())?;
    loop {
        let answer = inspect.next().map_err(|error| error.to_string())?;
        assert_eq!(ids, [answer.request_id]);
        match answer.body {
            Event::CompareProgress { .. } => {}
            Event::CompareDescribed {
                codec_revision,
                facts,
            } => return Ok((codec_revision, *facts)),
            other => return Err(format!("{other:?}")),
        }
    }
}

/// Describes both sides of `setup` and resolves the session.
pub(super) fn session(
    inspect: &mut Inspect,
    setup: ComparisonSetup,
) -> Result<ComparisonSession, String> {
    let side = |inspect: &mut Inspect, side| {
        described(inspect, setup.describe(side).map_err(|e| e.to_string())?)
    };
    let (revision, a) = side(inspect, Side::A)?;
    let (_, b) = side(inspect, Side::B)?;
    ComparisonSession::resolve(setup, revision, a, b).map_err(|e| e.to_string())
}

fn assert_source_ssim(
    inspect: &mut Inspect,
    session: &ComparisonSession,
    outputs: usize,
) -> TestResult {
    use studio_domain::compare::metrics::{
        MetricEnd, MetricRange, MetricRequest, StructuralMetric,
    };

    let request = MetricRequest::of_with_structural(
        session,
        MetricRange::All,
        Some(StructuralMetric::SsimWang2004Gaussian11V1),
    )?;
    let (_, rows, end) = super::metrics::measure(inspect, &request)?;
    assert_eq!(end, MetricEnd::Complete);
    assert_eq!(rows.len(), outputs);
    assert!(rows.iter().all(|row| row.structural.is_some()));
    Ok(())
}

#[test]
fn container_encode_source_keeps_measurement_without_a_verified_scan() -> TestResult {
    use studio_domain::analysis::SourceDigest;
    use studio_domain::compare::metrics::{MetricEnd, MetricRange, MetricRefusal, MetricRequest};
    use studio_domain::compare::scan::{ScanEnd, ScanRequest};

    let dir = tempfile::tempdir()?;
    let source = dir.path().join("source.mkv");
    let output = dir.path().join("encode.ivf");
    let clip = Clip::new(64, 48, "420", 3);
    super::common::make(&clip, dir.path(), &["-c:v", "ffv1"], &source)?;
    let job = spec(&source, &output, OutputKind::Ivf);
    let (_, end) = run_job(job.clone(), |_, _| {});
    let Event::Completed { report } = end else {
        return Err(format!("{end:?}").into());
    };
    let provenance =
        EncodeProvenance::of(&job, &report, &[]).ok_or("Read the encode provenance.")?;
    let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
    let mut inspect = Inspect::spawn()?;
    let pair = session(&mut inspect, setup)?;
    assert_eq!(pair.a.fingerprint, job.fingerprint);
    assert_eq!(pair.a.digest, None);
    assert_eq!(pair.alignment()?.matched(), 3);
    assert_eq!(ScanRequest::of(&pair), Err(MetricRefusal::UnverifiedSource));

    let mut request = MetricRequest::of(&pair, MetricRange::All)?;
    let (_, rows, end) = super::metrics::measure(&mut inspect, &request)?;
    assert_eq!(end, MetricEnd::Complete);
    assert_eq!(rows.len(), 3);
    assert_source_ssim(&mut inspect, &pair, 3)?;

    request.identity.a.digest = Some(SourceDigest {
        sha256: "00".repeat(32),
        bytes: job.fingerprint.len,
    });
    let event = inspect.ask(Command::CompareScan {
        request: Box::new(ScanRequest {
            setup: pair.setup,
            metrics: request,
        }),
    })?;
    assert!(
        matches!(
            event,
            Event::CompareScanned {
                end: ScanEnd::Failed { code: AnalysisFailure::Unsupported, ref message },
                ..
            } if message.contains("native Y4M encode source")
        ),
        "{event:?}"
    );
    Ok(())
}

#[test]
fn an_encode_pairs_with_its_verified_source_in_both_framings() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    for (name, colorspace, kind) in [
        ("eight", "420", OutputKind::Ivf),
        ("ten", "420p10", OutputKind::Av2AnnexB),
    ] {
        let clip = Clip::new(64, 48, colorspace, 5);
        let (job, provenance) = encoded(dir.path(), &clip, name, kind)?;
        let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
        assert_eq!(setup.basis, AlignmentBasis::Provenance);
        let session = session(&mut inspect, setup)?;

        // The source is the file the job read, and the result the file it published.
        assert_eq!(session.a.fingerprint, job.fingerprint);
        assert_eq!(
            session.a.digest.as_ref().map(|digest| digest.bytes),
            Some(fs::metadata(job.source.to_path_buf()?)?.len())
        );
        assert_eq!(
            session.b.digest.as_ref().map(|digest| digest.bytes),
            Some(fs::metadata(job.destination.to_path_buf()?)?.len())
        );
        assert_eq!((session.outputs(Side::A), session.outputs(Side::B)), (5, 5));
        let (a, b) = (
            session.a.domain.ok_or("source format")?,
            session.b.domain.ok_or("result format")?,
        );
        assert_eq!(
            (a.width, a.height, a.bit_depth, a.chroma),
            (b.width, b.height, b.bit_depth, b.chroma)
        );
        assert_eq!(u32::from(a.bit_depth), clip.depth());
        assert!(
            matches!(session.compatibility(), Compatibility::Exact { .. }),
            "{:?}",
            session.compatibility()
        );
        let mapping = session.alignment().map_err(|e| e.to_string())?;
        assert_eq!(
            (mapping.matched(), mapping.partner(Side::A, 4)),
            (5, Some(4))
        );
        // IVF carries one exact timestamp per picture. Annex B carries none.
        match kind {
            OutputKind::Ivf => assert_eq!(session.timestamps_agree(), Some(true)),
            OutputKind::Av2AnnexB => {
                assert_eq!(session.b.clock, Clock::Absent);
                assert_eq!(session.timestamps_agree(), None);
            }
        }
        assert_eq!(
            session.configuration(),
            ConfigComparison::Unknown { a: false, b: true }
        );
        assert!(session.identity().is_some());
        assert_source_ssim(&mut inspect, &session, 5)?;
    }
    Ok(())
}

#[test]
fn results_pair_explicitly_and_incompatible_domains_are_refused() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let (small, small_job) = encoded(
        dir.path(),
        &Clip::new(64, 48, "420", 3),
        "small",
        OutputKind::Ivf,
    )?;
    let (deep, _) = encoded(
        dir.path(),
        &Clip::new(64, 48, "420p10", 4),
        "deep",
        OutputKind::Ivf,
    )?;
    let (wide, _) = encoded(
        dir.path(),
        &Clip::new(80, 48, "420", 3),
        "wide",
        OutputKind::Av2AnnexB,
    )?;

    // Two results of different sources, paired with no job named.
    let setup = ComparisonSetup::new(Reference::Stream(stream(&small, None)), stream(&deep, None));
    assert_eq!(setup.basis, AlignmentBasis::Timestamps);
    let pair = session(&mut inspect, setup)?;
    assert_eq!(
        pair.configuration(),
        ConfigComparison::Unknown { a: false, b: false }
    );
    assert_eq!(
        pair.compatibility(),
        Compatibility::Refused {
            reasons: vec![DomainMismatch::Differs(DomainProperty::BitDepth)]
        }
    );
    // Unequal lengths at one rate: the longer side keeps an explicit tail.
    let mapping = pair.alignment().map_err(|e| e.to_string())?;
    assert_eq!(
        (
            mapping.matched(),
            mapping.unmatched(Side::A),
            mapping.unmatched(Side::B)
        ),
        (3, 0, 1)
    );

    // Another geometry and no container timestamps on one side.
    let pair = session(
        &mut inspect,
        ComparisonSetup::new(Reference::Stream(stream(&small, None)), stream(&wide, None)),
    )?;
    assert_eq!(
        pair.compatibility(),
        Compatibility::Refused {
            reasons: vec![DomainMismatch::Differs(DomainProperty::Width)]
        }
    );
    assert_eq!(
        pair.alignment(),
        Err(AlignmentRefusal::NoTimestamps(Side::B))
    );

    // The settings of one job are not attached to another file.
    let wrong = ComparisonSetup::new(
        Reference::Stream(stream(&small, None)),
        stream(&deep, Some(small_job)),
    );
    assert_eq!(
        session(&mut inspect, wrong).err().as_deref(),
        Some("The file of side B is not the file its encode job published.")
    );
    Ok(())
}

#[test]
fn a_replaced_source_is_refused_and_other_processes_do_not_describe() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clip = Clip::new(64, 48, "420", 3);
    let (job, provenance) = encoded(dir.path(), &clip, "replaced", OutputKind::Ivf)?;
    let source = DescribeInput::Source {
        source: provenance.source.clone(),
    };
    let mut inspect = Inspect::spawn()?;
    assert!(described(&mut inspect, source.clone()).is_ok());

    // One more frame: another length, so another fingerprint.
    Clip::new(64, 48, "420", 4).write(&job.source.to_path_buf()?)?;
    assert!(matches!(
        inspect.ask(Command::CompareDescribe {
            input: source.clone()
        })?,
        Event::CompareFailed {
            code: AnalysisFailure::SourceChanged,
            ..
        }
    ));
    // The result is still readable, but it no longer has a verified source.
    let result = DescribeInput::Stream {
        path: job.destination.clone(),
        selection: LayerDecodeSelection::Default,
    };
    assert!(described(&mut inspect, result).is_ok());

    for mode in ["worker", "preview"] {
        let mut other = Inspect::spawn_mode(mode)?;
        assert!(
            matches!(
                other.ask(Command::CompareDescribe {
                    input: source.clone()
                })?,
                Event::Error {
                    code: ErrorCode::WrongState,
                    ..
                }
            ),
            "{mode}"
        );
    }
    Ok(())
}

/// The copies of one encode in the long stream. Annex B has no file
/// header: each copy starts with its sequence header and key frame, so the
/// copies are one valid stream.
const COPIES: usize = 8_000;

/// How long the process can take to close stdout after its input closes.
const STOP_LIMIT: Duration = Duration::from_secs(10);
/// How long the process can take to exit after it closes stdout.
const EXIT_LIMIT: Duration = Duration::from_secs(10);
const PROGRESS_LIMIT: Duration = Duration::from_secs(30);

/// The read of a long stream sends progress as it reads. Studio closes the
/// input at the first event of the read. The process must then close stdout
/// in [`STOP_LIMIT`] and exit in [`EXIT_LIMIT`].
///
/// This test does not depend on the read rate. The read can end as cancelled,
/// or with facts that it sent before the close took effect. No event can follow
/// either end. `inspect::cancellation_tests` holds a stream read at its first
/// progress and proves that the end of the input cancels it.
#[test]
fn closing_the_input_stops_the_read_of_a_long_stream() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (job, _) = encoded(
        dir.path(),
        &Clip::new(64, 48, "420", 5),
        "copy",
        OutputKind::Av2AnnexB,
    )?;
    let long = dir.path().join("long.obu");
    fs::write(
        &long,
        fs::read(job.destination.to_path_buf()?)?.repeat(COPIES),
    )?;
    let size = fs::metadata(&long)?.len();

    assert_stops_after_progress(
        DescribeInput::Stream {
            path: WirePath::from_path(&long),
            selection: LayerDecodeSelection::Default,
        },
        size,
    )
}

fn assert_stops_after_progress(input: DescribeInput, size: u64) -> TestResult {
    let mut inspect = Inspect::spawn()?;
    let [id] = inspect.send(vec![Command::CompareDescribe { input }])?[..] else {
        return Err("Send one request.".into());
    };
    let stdin = inspect.stdin.take().ok_or("inspect stdin is closed")?;
    let (sender, received) = mpsc::channel();
    thread::scope(|scope| {
        let stdout = &mut inspect.stdout;
        let reader = scope.spawn(move || {
            let result = read_until_the_input_closes(stdout, stdin, &sender, id, size);
            let _ = sender.send(result);
        });
        let result = (|| -> TestResult {
            received.recv_timeout(PROGRESS_LIMIT)??;
            received.recv_timeout(STOP_LIMIT)??;
            let status = wait_for_exit(&mut inspect.child, EXIT_LIMIT)?;
            if !status.success() {
                return Err("The process failed after its input closed.".into());
            }
            Ok(())
        })();

        if result.is_err() {
            if inspect.child.try_wait().ok().flatten().is_none() {
                let _ = inspect.child.kill();
            }
            let _ = inspect.child.wait();
        }
        let reader_result = reader.join();
        match (result, reader_result) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(_)) => Err("The inspect output reader stopped unexpectedly.".into()),
            (Ok(()), Ok(())) => Ok(()),
        }
    })
}

fn read_until_the_input_closes(
    stdout: &mut Receiver<ChildStdout>,
    stdin: ChildStdin,
    sender: &Sender<Result<(), io::Error>>,
    request_id: u64,
    size: u64,
) -> Result<(), io::Error> {
    let mut stdin = Some(stdin);
    let mut ended = false;
    while let Some((envelope, _)) =
        read_event(stdout).map_err(|error| io::Error::other(error.to_string()))?
    {
        assert_eq!(envelope.request_id, request_id);
        assert!(!ended, "an event followed the end of the read");
        // The input closes during the read, so progress must come first.
        if stdin.is_some() && !matches!(envelope.body, Event::CompareProgress { .. }) {
            return Err(io::Error::other(format!(
                "the first event is not progress: {:?}",
                envelope.body
            )));
        }
        match envelope.body {
            Event::CompareProgress { read, total } => {
                assert_eq!(total, size);
                // The read that reaches the end can report progress before the facts.
                assert!(read > 0 && read <= total);
            }
            Event::CompareFailed {
                code: AnalysisFailure::Cancelled,
                ..
            } => {
                assert!(stdin.is_none(), "the read stopped before the input closed");
                ended = true;
            }
            // The read completed before the close took effect.
            Event::CompareDescribed { facts, .. } => {
                assert_eq!(facts.fingerprint.len, size);
                assert_eq!(facts.digest.map(|digest| digest.bytes), Some(size));
                ended = true;
            }
            other => return Err(io::Error::other(format!("unexpected event: {other:?}"))),
        }
        if let Some(input) = stdin.take() {
            sender
                .send(Ok(()))
                .map_err(|_| io::Error::other("controller stopped reading progress"))?;
            drop(input);
        }
    }
    if stdin.is_some() {
        return Err(io::Error::other("stdout closed before the first event"));
    }
    if !ended {
        return Err(io::Error::other("stdout closed before the end of the read"));
    }
    Ok(())
}

fn wait_for_exit(
    child: &mut Child,
    limit: Duration,
) -> Result<std::process::ExitStatus, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("The process did not exit before the deadline.".into());
        }
        thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}
