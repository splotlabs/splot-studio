// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One encode job, from source to published file.
//!
//! [`run`] is synchronous and owns the encoder for its whole life. It reports
//! through a callback, also from a ticker thread while a codec call runs, so
//! the counters move inside a frame. It checks its [`Control`]'s cancel flag before every
//! frame read, between packets, and inside the scan and verification; it
//! hands the encoder's [`CancelToken`] to the [`Control`], which stops a
//! codec call already running. Publication must be
//! claimed from the [`Control`]; once claimed, a cancel is too late and the
//! job completes, and once a cancel is accepted, the claim is refused.

use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use studio_domain::number;

use splot_encode::trace::DecisionTrace;
use splot_encode::{
    CancelToken, Config, ContentDescription, Encoder, Packet, PixelFormat, SourceFrame,
};
use studio_domain::analysis::SourceDigest;
use studio_domain::job::{
    Check, CheckOutcome, Failure, FailureCode, JobPurpose, JobReport, JobSpec, JobTiming, Progress,
    PublishedFile, SourceFingerprint, SourceReader, Stage, WirePath,
};
use studio_domain::options::{EffectiveOption, FieldError, OPTIONS_SCHEMA_VERSION};
use studio_domain::protocol::{Event, OptionsIdentity};
use studio_domain::settings::{EncoderSettings, OutputKind};
use studio_domain::trace::{FileDigest, TraceIdentity, TraceRequest};
use thiserror::Error;

use crate::output::{self, FileId, PacketSink};
use crate::source::{self, Selection, Source};
use crate::{live, options, picture, trace, verify};
use splot_encode::y4m::Y4mHeader;

mod pass;

/// The stack of a job thread. The decode driver used by verification
/// recurses through the partition walk; upstream sizes its own worker and
/// CLI threads the same way (`splot-parallel`, `WORKER_STACK_SIZE_BYTES`).
pub const JOB_STACK_BYTES: usize = 16 * 1024 * 1024;

/// How often the encoder's own frame count is read while a codec call runs.
/// A frame can take seconds, and a bar that moves four times a second reads
/// as alive.
const CODED_INTERVAL: Duration = Duration::from_millis(250);

/// Why a job or probe stopped early.
#[derive(Debug, Error)]
pub enum Stop {
    /// The job was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// The job or probe failed.
    #[error("{}", .0.message)]
    Failed(Failure),
}

impl Stop {
    /// A failure with `code`.
    pub fn failed(code: FailureCode, message: impl Into<String>) -> Self {
        Self::Failed(Failure {
            code,
            message: message.into(),
        })
    }
}

/// How a job is stopped, and what someone stopping it from outside must know.
///
/// A plain [`AtomicBool`] is a `Control` that nobody can force: the job
/// stops only by itself, and a flag set during a codec call is seen when
/// that call returns.
pub trait Control: Sync {
    /// Set once the job should stop.
    fn cancel_flag(&self) -> &AtomicBool;

    /// The encoder exists, before its first call; `token` stops a call in
    /// progress. A `Control` that sets its flag from another thread cancels
    /// the token with it, and at once if the flag is already set.
    fn hold_encoder(&self, token: CancelToken) {
        drop(token);
    }

    /// Waits for the client to confirm the policy, when necessary.
    /// Returns false if the job stops before confirmation.
    fn await_policy_confirmation(&self) -> bool {
        true
    }

    /// Runs `create`, which makes a temporary file of the job and returns
    /// its path, so the file can be removed if the job is abandoned. A job
    /// with a decision trace holds a second file.
    fn hold_temp(&self, create: &mut dyn FnMut() -> Option<PathBuf>) {
        create();
    }

    /// The temporary files are gone: removed, or published.
    fn release_temp(&self) {}

    /// Waits until the client has recorded the temporary file of the last
    /// [`Event::Working`]. The job writes nothing to the file before.
    ///
    /// # Errors
    /// [`Stop::Cancelled`] when the job stops first, or the failure that
    /// the client reports.
    fn await_recorded(&self) -> Result<(), Stop> {
        Ok(())
    }

    /// Claims publication. `false` means a cancel was accepted first.
    fn claim_publish(&self) -> bool {
        !self.cancel_flag().load(Ordering::Relaxed)
    }

    /// Encoding starts: what live pictures need to know of the stream.
    fn stream_started(&self, stream: live::Stream) {
        let _ = stream;
    }

    /// A packet was written to the output. Must return at once.
    fn packet_written(&self, packet: &Packet) {
        let _ = packet;
    }
}

impl Control for AtomicBool {
    fn cancel_flag(&self) -> &AtomicBool {
        self
    }
}

/// Runs `job` to its terminal event: [`Event::Completed`],
/// [`Event::Cancelled`] or [`Event::Failed`]. Every other event goes to
/// `report` as it happens.
pub fn run(job: &JobSpec, control: &dyn Control, report: &mut (dyn FnMut(Event) + Send)) -> Event {
    let mut file = None;
    let end = execute(job, &mut file, control, report);
    // `execute` has dropped or published the temporary file by now.
    control.release_temp();
    match end {
        Ok(report) => Event::Completed { report },
        Err(Stop::Cancelled) => Event::Cancelled,
        Err(Stop::Failed(mut failure)) => {
            // A failure can be about a file that the path no longer names:
            // then the path names another file, and the failure names it.
            if let Err(now) = source::still_names(&job.source, file.as_ref()) {
                failure = Failure {
                    code: FailureCode::SourceChanged,
                    message: source::RETARGETED.into(),
                };
                file = now;
            }
            Event::Failed { failure, file }
        }
    }
}

/// Claims publication, after a check that the source path still names the
/// file that the job read.
///
/// # Errors
/// [`FailureCode::SourceChanged`], or [`Stop::Cancelled`] when a cancel
/// was accepted first.
fn claim_publication(job: &JobSpec, source: &Source, control: &dyn Control) -> Result<(), Stop> {
    source.named_by(&job.source)?;
    if control.claim_publish() {
        Ok(())
    } else {
        Err(Stop::Cancelled)
    }
}

/// The exit status of a process whose work thread panicked.
const PANICKED: i32 = 70;

/// Runs the work thread of a preview or inspect process. A panic ends the
/// process. Its input loop would otherwise accept requests that no thread
/// answers. The app sees the end and starts the process again.
pub(crate) fn run_or_exit(work: impl FnOnce()) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err() {
        std::process::exit(PANICKED);
    }
}

/// Starts `body` on a thread with [`JOB_STACK_BYTES`] of stack.
///
/// # Errors
/// When the thread cannot start.
pub fn spawn<T: Send + 'static>(
    body: impl FnOnce() -> T + Send + 'static,
) -> io::Result<JoinHandle<T>> {
    thread::Builder::new()
        .name("studio-job".to_owned())
        .stack_size(JOB_STACK_BYTES)
        .spawn(body)
}

/// Runs `job` on the file that its source path names. Sets `file` to the
/// canonical path of that file when the job resolves the path to open it,
/// so a failure before the open names no file.
fn execute(
    job: &JobSpec,
    file: &mut Option<WirePath>,
    control: &dyn Control,
    report: &mut (dyn FnMut(Event) + Send),
) -> Result<JobReport, Stop> {
    validate_policy_request(job)?;
    let destination = job
        .destination
        .to_path_buf()
        .map_err(|e| output::output(e.to_string()))?;
    let mut source = job.source.clone();
    *file = source::resolve(&mut source);
    let source_path = source
        .to_path_buf()
        .map_err(|e| Stop::failed(FailureCode::InvalidSource, e.to_string()))?;
    let mut sharing_conflict = false;
    let mut source = if job.trace.is_some() {
        source::open_compared(&source_path, job.fingerprint, job.video_stream, |path| {
            match source::open_verified(path) {
                // ERROR_SHARING_VIOLATION. A writer may allow a normal
                // encode but prevent the read-only hold a trace needs.
                Err(error) if cfg!(windows) && error.raw_os_error() == Some(32) => {
                    sharing_conflict = true;
                    source::read_options().open(path)
                }
                result => result,
            }
        })?
    } else {
        source::open(
            &source_path,
            Selection {
                fingerprint: Some(job.fingerprint),
                video_stream: Some(job.video_stream),
            },
        )?
    };
    if job.purpose == JobPurpose::Encode
        && source.facts.omissions.any()
        && !job.omissions_acknowledged
    {
        return Err(Stop::failed(
            FailureCode::OmissionsNotAcknowledged,
            "the output is video only, and the job does not acknowledge the streams and \
             chapters it leaves out",
        ));
    }
    let (mut config, policy) = prepare_job(job, &source)?;
    output::check_destination(&destination, &source.id)?;
    match job.purpose {
        JobPurpose::FirstPass => pass::generate(
            job,
            &mut source,
            &destination,
            &mut config,
            policy,
            control,
            report,
        ),
        JobPurpose::Encode => {
            let mut plain;
            let job = if sharing_conflict {
                plain = job.clone();
                plain.trace = None;
                &plain
            } else {
                job
            };
            let mut result =
                execute_encode(job, source, &destination, config, policy, control, report)?;
            if sharing_conflict {
                result.trace = Some(studio_domain::trace::TraceOutcome::NotWritten {
                    reason: "Another application held the source for writing or deletion. Close it before you capture a trace.".into(),
                });
            }
            Ok(result)
        }
    }
}

fn execute_encode(
    job: &JobSpec,
    mut source: Source,
    destination: &Path,
    mut config: Config,
    mut policy: Vec<Event>,
    control: &dyn Control,
    report: &mut (dyn FnMut(Event) + Send),
) -> Result<JobReport, Stop> {
    let cancel = control.cancel_flag();
    let output_kind = job.settings.base.output;
    if source.facts.reader == SourceReader::Ffmpeg || job.pass_artifact.is_some() {
        report(Event::Stage {
            stage: Stage::Checking,
        });
    }
    source.start(cancel)?;
    // The scan of a decoded source counts the frames.
    refresh_frame_count_hint(&source, job, &mut config, &mut policy)?;
    let verified = pass::load(job, &mut source, &config, &policy, cancel)?;
    let verified_identity = verified.map(|artifact| {
        config.first_pass = artifact.bits;
        (artifact.sha256, artifact.header.source)
    });
    stop_if(cancel)?;
    let mut encoder = Encoder::new(config.clone()).map_err(|error| match error {
        // The codec checks a requested level against the stream setup.
        splot_encode::Error::LevelExceeded { .. } | splot_encode::Error::InvalidLevel { .. } => {
            invalid_policy(options::config::error(&config, &error))
        }
        error => encoder_error(error),
    })?;
    control.hold_encoder(encoder.cancel_token());
    let capture = start_trace(job, &mut encoder, &policy)?;
    report_policy(policy, control, report)?;
    control.stream_started(live::Stream {
        basis: picture::basis(
            source.matrix,
            source.header.format == PixelFormat::Monochrome,
            source.header.width,
            source.header.height,
        ),
        frame_rate: source.header.frame_rate,
        frame_count: source.frame_count(),
    });
    report(Event::Stage {
        stage: Stage::Encoding,
    });
    let temp = open_output(destination, &source, control, report)?;
    let trace_temp = capture
        .as_ref()
        .map(|_| open_trace(destination, control, report));
    stop_if(cancel)?;
    let mut timing = JobTiming::default();
    let frames = encode(
        &mut source,
        (&config, &mut encoder),
        output_kind,
        temp.as_file(),
        control,
        report,
        &mut timing,
    )?;
    report(Event::Stage {
        stage: Stage::Verifying,
    });
    let expected = verify::Expected {
        config: &config,
        kind: output_kind,
        frames,
    };
    let (mut checks, digest) = timed(&mut timing.verifying_us, || {
        let checks = checked(temp.as_file(), expected, cancel)?;
        Ok::<_, Stop>((checks, output_digest(temp.as_file(), cancel)?))
    })?;
    let pass_digest = verified_identity
        .as_ref()
        .map(|verified| final_pass(&source, verified, &mut checks, cancel))
        .transpose()?;
    let pending = capture
        .zip(trace_temp)
        .map(|(capture, trace_temp)| {
            timed(&mut timing.trace_us, || {
                write_trace(
                    job,
                    (capture, encoder.take_decision_trace(), trace_temp),
                    &source,
                    verified_identity.as_ref().map(|(_, identity)| identity),
                    (digest.clone(), frames),
                    destination,
                    control,
                )
            })
        })
        .transpose()?;
    claim_publication(job, &source, control)?;
    report(Event::Stage {
        stage: Stage::Publishing,
    });
    let (bytes, file) = output::publish_file(temp, destination)?;
    Ok(JobReport {
        destination: job.destination.clone(),
        frames,
        bytes,
        published: published_file(&file, destination, digest).map(Box::new),
        checks,
        disclosures: source.facts.disclosures,
        pass_digest,
        trace: pending.map(|pending| trace::publish(pending, destination)),
        timing: Some(timing),
    })
}

/// Checks that the source of a final pass is the source of its first pass,
/// and adds that check. Returns the digest of the first-pass artifact.
fn final_pass(
    source: &Source,
    (digest, identity): &(String, crate::artifact::SourceIdentity),
    checks: &mut Vec<Check>,
    cancel: &AtomicBool,
) -> Result<String, Stop> {
    if &source.pass_identity(cancel)? != identity {
        return Err(Stop::failed(
            FailureCode::SourceChanged,
            "The source changed during the final pass.",
        ));
    }
    checks.push(pass::check());
    Ok(digest.clone())
}

/// The microseconds since `start`.
fn micros(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

/// Adds the time that `work` takes to `total`.
fn timed<T>(total: &mut u64, work: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = work();
    *total = total.saturating_add(micros(start));
    result
}

/// The capture request of a job and its effective options.
type TraceCapture = (TraceRequest, Vec<EffectiveOption>);

/// Starts the decision trace that `job` asks for. The encoder has no frame
/// yet: a capture that starts later can miss selected frames.
fn start_trace(
    job: &JobSpec,
    encoder: &mut Encoder,
    policy: &[Event],
) -> Result<Option<TraceCapture>, Stop> {
    let Some(request) = job.trace.as_deref() else {
        return Ok(None);
    };
    trace::start(encoder, request)
        .map_err(|message| Stop::failed(FailureCode::InvalidSettings, message))?;
    Ok(Some((*request, trace::effective(policy))))
}

/// Writes the trace file of the verified output, with its `output` digest
/// and `frames` frames, to its temporary file. The inner error says why the
/// job has no trace file. It does not stop the job.
fn write_trace(
    job: &JobSpec,
    ((request, effective), taken, temp): (
        TraceCapture,
        Option<DecisionTrace>,
        Result<tempfile::NamedTempFile, String>,
    ),
    source: &Source,
    verified: Option<&crate::artifact::SourceIdentity>,
    (output, frames): (FileDigest, u64),
    destination: &Path,
    control: &dyn Control,
) -> Result<Result<trace::Pending, String>, Stop> {
    stop_if(control.cancel_flag())?;
    let temp = match temp {
        Ok(temp) => temp,
        Err(reason) => return Ok(Err(reason)),
    };
    // A final pass already verified its source digest after encoding.
    let digest = if let Some(identity) = verified {
        source.check_verified()?;
        FileDigest {
            sha256: identity.sha256.clone(),
            bytes: identity.facts.fingerprint.len,
        }
    } else {
        let cancelled = || control.cancel_flag().load(Ordering::Relaxed);
        match source.read_verified(|file| trace::digest(file, &cancelled)) {
            Ok(digest) => digest,
            Err(
                error @ Stop::Failed(Failure {
                    code: FailureCode::SourceChanged,
                    ..
                }),
            ) => return Err(error),
            Err(_) if cancelled() => return Err(Stop::Cancelled),
            Err(error) => return Ok(Err(error.to_string())),
        }
    };
    let capture = trace::Capture {
        pairing: trace::binding(&source.facts, digest),
        request,
        identity: TraceIdentity {
            output,
            output_frames: frames,
            source: job.fingerprint,
            video_stream: job.video_stream,
            settings: job.settings.clone(),
            options: options_identity(),
        },
        effective,
    };
    Ok(trace::prepare(taken, capture, temp, destination))
}

/// The digest of all bytes of the verified temporary file.
fn output_digest(file: &File, cancel: &AtomicBool) -> Result<FileDigest, Stop> {
    trace::digest(file, &|| cancel.load(Ordering::Relaxed)).map_err(|error| {
        if cancel.load(Ordering::Relaxed) {
            Stop::Cancelled
        } else {
            output::output(format!("cannot read the output again: {error}"))
        }
    })
}

/// The published `file` at `path` as an analysis open reads it, with the
/// `digest` of its verified bytes. `None` when its metadata cannot be read:
/// the file is published, so the job does not fail.
fn published_file(file: &File, path: &Path, digest: FileDigest) -> Option<PublishedFile> {
    let metadata = file.metadata().ok()?;
    Some(PublishedFile {
        fingerprint: SourceFingerprint::of(&metadata),
        file_id: FileId::of_file(file, path)
            .ok()
            .and_then(|id| id.export_identity(metadata.created().ok())),
        digest: SourceDigest {
            sha256: digest.sha256,
            bytes: digest.bytes,
        },
    })
}

fn open_output(
    destination: &Path,
    source: &Source,
    control: &dyn Control,
    report: &mut dyn FnMut(Event),
) -> Result<tempfile::NamedTempFile, Stop> {
    stop_if(control.cancel_flag())?;
    let mut prepared = None;
    control.hold_temp(&mut || {
        let made = output::prepare(destination, &source.id);
        let path = made.as_ref().ok().map(|temp| temp.path().to_path_buf());
        prepared = Some(made);
        path
    });
    stop_if(control.cancel_flag())?;
    let temp =
        prepared.unwrap_or_else(|| Err(output::output("The temporary file was not created.")))?;
    report(Event::Working {
        partial: WirePath::from_path(temp.path()),
    });
    control.await_recorded()?;
    Ok(temp)
}

/// Creates and announces the temporary file of the trace sidecar. The error
/// says why the job has no trace file. It does not stop the job: the job
/// sees a cancel at its next check.
fn open_trace(
    destination: &Path,
    control: &dyn Control,
    report: &mut dyn FnMut(Event),
) -> Result<tempfile::NamedTempFile, String> {
    let temp = trace::create(destination, control)?;
    report(Event::Working {
        partial: WirePath::from_path(temp.path()),
    });
    control.await_recorded().map_err(|stop| stop.to_string())?;
    Ok(temp)
}

fn report_policy(
    policy: Vec<Event>,
    control: &dyn Control,
    report: &mut (dyn FnMut(Event) + Send),
) -> Result<(), Stop> {
    for event in policy {
        stop_if(control.cancel_flag())?;
        report(event);
    }
    if control.await_policy_confirmation() {
        Ok(())
    } else {
        Err(Stop::Cancelled)
    }
}

fn refresh_frame_count_hint(
    source: &Source,
    job: &JobSpec,
    config: &mut Config,
    policy: &mut Vec<Event>,
) -> Result<(), Stop> {
    let scanned = source.frame_count();
    if scanned != config.frame_count_hint {
        config.frame_count_hint = scanned;
        *policy =
            options::policy_events(config, &source.facts, &job.settings).map_err(invalid_policy)?;
    }
    Ok(())
}

fn prepare_job(job: &JobSpec, source: &Source) -> Result<(Config, Vec<Event>), Stop> {
    let mut config = source_config(&source.header, source.content, job.settings.base)?;
    config.frame_count_hint = source.facts.frame_count;
    let (config, policy) =
        options::job_policy(config, &source.facts, &job.settings).map_err(invalid_policy)?;
    let coded = config.coded();
    options::check_output_geometry(job.settings.base.output, coded.width, coded.height)
        .map_err(|message| Stop::failed(FailureCode::TooLarge, message))?;
    Ok((config, policy))
}

/// Identifies the encoder option schema and codec used by this engine.
#[must_use]
pub fn options_identity() -> OptionsIdentity {
    OptionsIdentity {
        schema: OPTIONS_SCHEMA_VERSION,
        codec_revision: env!("SPLOT_CODEC_REVISION").into(),
    }
}

fn validate_policy_request(job: &JobSpec) -> Result<(), Stop> {
    match &job.identity {
        Some(identity) if *identity == options_identity() => {}
        None if job.purpose == JobPurpose::Encode
            && job.settings.values.is_empty()
            && job.pass_artifact.is_none()
            && job.pass_digest.is_none() => {}
        _ => {
            return Err(invalid_policy(FieldError::new(
                "identity",
                "Use the option schema and codec revision reported by this engine.",
            )));
        }
    }
    if job.purpose == JobPurpose::FirstPass && job.trace.is_some() {
        return Err(invalid_policy(FieldError::new(
            "trace",
            "A first-pass job writes no stream and captures no decision trace.",
        )));
    }
    if job.purpose == JobPurpose::FirstPass
        && (job.pass_artifact.is_some() || job.pass_digest.is_some())
    {
        return Err(pass::invalid(
            "A first-pass job cannot consume another artifact.",
        ));
    }
    if job.pass_artifact.is_some() != job.pass_digest.is_some() {
        return Err(pass::invalid(
            "Select a verified first-pass artifact with its digest.",
        ));
    }
    Ok(())
}

fn invalid_policy(error: FieldError) -> Stop {
    let mut message = error.field;
    message.push_str(": ");
    message.push_str(&error.message);
    Stop::failed(FailureCode::InvalidSettings, message)
}

/// Runs the verification checks on the finished file.
///
/// # Errors
/// [`Stop::Cancelled`] when cancelled meanwhile, or
/// [`FailureCode::VerificationFailed`] naming every check that failed.
fn checked(
    file: &File,
    expected: verify::Expected<'_>,
    cancel: &AtomicBool,
) -> Result<Vec<Check>, Stop> {
    let checks = verify::run(file, expected, cancel)?;
    let failures: Vec<String> = checks
        .iter()
        .filter_map(|check| match &check.outcome {
            CheckOutcome::Failed { detail } => Some(format!("{:?}: {detail}", check.kind)),
            CheckOutcome::Passed => None,
        })
        .collect();
    if failures.is_empty() {
        Ok(checks)
    } else {
        Err(Stop::failed(
            FailureCode::VerificationFailed,
            failures.join("; "),
        ))
    }
}

/// The encoder configuration of a job on a source with `header`: the
/// source's geometry, depth, chroma, rational frame rate and `content`
/// (the colour description the output carries), constant
/// quality at `settings.crf`, and codec defaults for everything else.
/// Built once per job and validated by the codec.
///
/// # Errors
/// [`FailureCode::InvalidSettings`] when the codec rejects it, or
/// [`FailureCode::UnsupportedSource`] for a depth other than 8 or 10.
pub fn config(
    header: &Y4mHeader,
    content: ContentDescription,
    settings: EncoderSettings,
) -> Result<Config, Stop> {
    let config = source_config(header, content, settings)?;
    config
        .validate()
        .map_err(|error| Stop::failed(FailureCode::InvalidSettings, error.to_string()))?;
    Ok(config)
}

fn source_config(
    header: &Y4mHeader,
    content: ContentDescription,
    settings: EncoderSettings,
) -> Result<Config, Stop> {
    options::config::from_header(header, content, settings).map_err(|error| {
        if error.field == "bit_depth" {
            Stop::failed(FailureCode::UnsupportedSource, error.message)
        } else {
            invalid_policy(error)
        }
    })
}

/// The counters of an encode and where they go. The encode loop and the
/// ticker that reads the encoder's frame count share one.
struct Reporter<'a> {
    progress: Progress,
    coded: splot_encode::Progress,
    report: &'a mut (dyn FnMut(Event) + Send),
}

impl Reporter<'_> {
    /// The encoder's frame count in thousandths. The codec steps back by a
    /// frame when it codes one again; the reported count does not.
    fn coded_milli(&self) -> u64 {
        // A frame count times 1000 is far inside `u64`, and never negative.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let milli = (self.coded.frames() * 1000.0) as u64;
        milli.max(self.progress.frames_coded_milli)
    }

    fn emit(&mut self) {
        self.progress.frames_coded_milli = self.coded_milli();
        (self.report)(Event::Progress {
            progress: self.progress,
        });
    }
}

fn lock<'a, 'b>(reporter: &'a Mutex<Reporter<'b>>) -> MutexGuard<'a, Reporter<'b>> {
    reporter.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reports the encoder's frame count whenever it has moved, until `stopped`
/// closes. Sleeps between readings.
fn tick(reporter: &Mutex<Reporter<'_>>, stopped: &mpsc::Receiver<()>) {
    while stopped.recv_timeout(CODED_INTERVAL) == Err(RecvTimeoutError::Timeout) {
        let mut reporter = lock(reporter);
        if reporter.coded_milli() > reporter.progress.frames_coded_milli {
            reporter.emit();
        }
    }
}

/// Streams every source frame through the encoder into `file` and returns
/// the frame count. Frames get consecutive zero-based PTS in the source
/// frame rate's time base.
fn encode(
    source: &mut Source,
    (config, encoder): (&Config, &mut Encoder),
    kind: OutputKind,
    file: &File,
    control: &dyn Control,
    report: &mut (dyn FnMut(Event) + Send),
    timing: &mut JobTiming,
) -> Result<u64, Stop> {
    let output_error = |e: io::Error| output::output(format!("cannot write the output: {e}"));
    let mut sink = PacketSink::new(kind, BufWriter::new(file), config).map_err(output_error)?;
    let reporter = Mutex::new(Reporter {
        progress: Progress::default(),
        coded: encoder.progress(),
        report,
    });
    let (stop, stopped) = mpsc::channel();
    let frames = thread::scope(|scope| {
        let reporter = &reporter;
        // Without the ticker the counters still move with every frame and packet.
        let _ = thread::Builder::new()
            .name("studio-progress".to_owned())
            .spawn_scoped(scope, move || tick(reporter, &stopped));
        let frames = encode_frames(
            source,
            (config, encoder),
            &mut sink,
            control,
            reporter,
            timing,
        );
        drop(stop);
        frames
    })?;
    timed(&mut timing.encoder_us, || {
        sink.finish()
            .and_then(|writer| writer.into_inner().map_err(io::IntoInnerError::into_error))
            .and_then(File::sync_all)
    })
    .map_err(output_error)?;
    Ok(frames)
}

/// The encode loop: reads every frame, drains the encoder, and returns the
/// frame count once the encoder has returned a packet for each.
fn encode_frames(
    source: &mut Source,
    (config, encoder): (&Config, &mut Encoder),
    sink: &mut PacketSink<BufWriter<&File>>,
    control: &dyn Control,
    reporter: &Mutex<Reporter<'_>>,
    timing: &mut JobTiming,
) -> Result<u64, Stop> {
    let cancel = control.cancel_flag();
    let mut frames_read = 0;
    loop {
        stop_if(cancel)?;
        let Some(planes) = timed(&mut timing.source_us, || source.read_frame())? else {
            break;
        };
        if !config.first_pass.is_empty() && frames_read >= config.first_pass.len() as u64 {
            return Err(pass::invalid(
                "The source has more frames than the first-pass artifact.",
            ));
        }
        let frame = timed(&mut timing.source_us, || {
            SourceFrame::new(config, frames_read, planes)
        })
        .map_err(|e| {
            Stop::failed(
                FailureCode::InvalidSource,
                format!("frame {}: {e}", number(frames_read)),
            )
        })?;
        timed(&mut timing.encoder_us, || encoder.send_frame(frame)).map_err(encoder_error)?;
        frames_read += 1;
        {
            let mut reporter = lock(reporter);
            reporter.progress.frames_read = frames_read;
            reporter.emit();
        }
        timed(&mut timing.encoder_us, || {
            drain(encoder, sink, control, reporter)
        })?;
    }
    if frames_read == 0 {
        return Err(Stop::failed(
            FailureCode::InvalidSource,
            "the source has no frames",
        ));
    }
    if !config.first_pass.is_empty() && frames_read != config.first_pass.len() as u64 {
        return Err(pass::invalid(
            "The source has fewer frames than the first-pass artifact.",
        ));
    }
    (lock(reporter).report)(Event::Stage {
        stage: Stage::Finalizing,
    });
    timed(&mut timing.encoder_us, || {
        encoder.flush().map_err(encoder_error)?;
        drain(encoder, sink, control, reporter)
    })?;
    let frames_encoded = lock(reporter).progress.frames_encoded;
    if frames_encoded != frames_read {
        return Err(Stop::failed(
            FailureCode::Encoder,
            format!("the encoder returned {frames_encoded} packets for {frames_read} frames"),
        ));
    }
    Ok(frames_read)
}

/// Writes every packet the encoder has ready.
fn drain(
    encoder: &mut Encoder,
    sink: &mut PacketSink<BufWriter<&File>>,
    control: &dyn Control,
    reporter: &Mutex<Reporter<'_>>,
) -> Result<(), Stop> {
    let cancel = control.cancel_flag();
    while let Some(packet) = encoder.receive_packet().map_err(encoder_error)? {
        sink.write(&packet)
            .map_err(|e| output::output(format!("cannot write the output: {e}")))?;
        control.packet_written(&packet);
        {
            let mut reporter = lock(reporter);
            reporter.progress.frames_encoded += 1;
            reporter.progress.bytes_written = sink.bytes();
            reporter.emit();
        }
        stop_if(cancel)?;
    }
    Ok(())
}

fn stop_if(cancel: &AtomicBool) -> Result<(), Stop> {
    if cancel.load(Ordering::Relaxed) {
        Err(Stop::Cancelled)
    } else {
        Ok(())
    }
}

#[allow(clippy::needless_pass_by_value)]
fn encoder_error(error: splot_encode::Error) -> Stop {
    match error {
        // Only the job's `Control` cancels the token, after setting its flag.
        splot_encode::Error::Cancelled => Stop::Cancelled,
        error => Stop::failed(FailureCode::Encoder, error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;

    use studio_domain::options::{OptionRequest, OptionValue};

    use super::*;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// Runs itself again as a child, because a panic must end the process.
    #[test]
    fn a_work_thread_that_panics_ends_the_process() -> TestResult {
        const CHILD: &str = "SPLOT_STUDIO_TEST_PANICKED_WORK";
        if std::env::var_os(CHILD).is_some() {
            std::thread::spawn(|| run_or_exit(|| unreachable!("the work failed")));
            std::thread::sleep(Duration::from_secs(60));
        }
        let status = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "job::tests::a_work_thread_that_panics_ends_the_process",
            ])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
        assert_eq!(status.code(), Some(PANICKED));
        Ok(())
    }

    fn job() -> TestResult<(tempfile::TempDir, JobSpec)> {
        job_with(30, 1)
    }

    fn job_with(rate: u32, frames: usize) -> TestResult<(tempfile::TempDir, JobSpec)> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("input.y4m");
        let mut bytes = format!("YUV4MPEG2 W64 H48 F{rate}:1 Ip C420\n").into_bytes();
        for _ in 0..frames {
            bytes.extend_from_slice(b"FRAME\n");
            bytes.resize(bytes.len() + 64 * 48 * 3 / 2, 128);
        }
        fs::write(&source, bytes)?;
        let facts = source::probe(&source, None)?;
        let spec = JobSpec {
            trace: None,
            source: WirePath::from_path(&source),
            fingerprint: facts.fingerprint,
            video_stream: facts.video_stream,
            omissions_acknowledged: false,
            destination: WirePath::from_path(&dir.path().join("output.ivf")),
            settings: OptionRequest {
                base: EncoderSettings {
                    output: OutputKind::Ivf,
                    preset: studio_domain::settings::SpeedPreset::new(10)?,
                    crf: crate::cli::DEFAULT_CRF,
                },
                values: BTreeMap::new(),
            },
            identity: Some(options_identity()),
            purpose: studio_domain::job::JobPurpose::Encode,
            pass_digest: None,
            pass_artifact: None,
        };
        Ok((dir, spec))
    }

    #[test]
    fn emits_actual_policy_before_working() -> TestResult {
        let (_dir, mut spec) = job()?;
        let rate = OptionValue::Record(BTreeMap::from([
            ("mode".into(), OptionValue::Choice("constant_qp".into())),
            ("qp".into(), OptionValue::Integer(0)),
        ]));
        spec.settings
            .values
            .insert("rate_control".into(), rate.clone());
        let mut events = Vec::new();
        let end = run(&spec, &AtomicBool::new(false), &mut |event| {
            events.push(event);
        });
        assert!(matches!(end, Event::Completed { .. }), "{end:?}");

        let mut next = 0;
        let mut total = None;
        let mut found_rate = false;
        for event in events {
            match event {
                Event::JobPolicy {
                    first,
                    total: count,
                    values,
                } => {
                    assert_eq!(first, next);
                    assert_eq!(*total.get_or_insert(count), count);
                    next += u32::try_from(values.len())?;
                    found_rate |= values
                        .iter()
                        .any(|option| option.key == "rate_control" && option.value == rate);
                }
                Event::Working { .. } => {
                    assert!(found_rate);
                    assert_eq!(total, Some(next));
                    return Ok(());
                }
                _ => {}
            }
        }
        Err("The job produced no Working event.".into())
    }

    #[test]
    fn cancellation_at_encoder_setup_leaves_no_output() -> TestResult {
        struct CancelOnSetup(AtomicBool);

        impl Control for CancelOnSetup {
            fn cancel_flag(&self) -> &AtomicBool {
                &self.0
            }

            fn hold_encoder(&self, token: CancelToken) {
                self.0.store(true, Ordering::Relaxed);
                token.cancel();
            }
        }

        let (dir, spec) = job()?;
        let mut events = Vec::new();
        let end = run(
            &spec,
            &CancelOnSetup(AtomicBool::new(false)),
            &mut |event| {
                events.push(event);
            },
        );
        assert!(matches!(end, Event::Cancelled));
        assert_eq!(events, [] as [Event; 0]);
        assert_eq!(dir.path().read_dir()?.count(), 1);
        Ok(())
    }

    #[test]
    fn a_level_or_single_picture_that_the_stream_breaks_fails_without_output() -> TestResult {
        // Level 2.0 allows fewer frame headers each second than 1000. The
        // codec refuses the second frame of a single picture.
        let level = (
            "level",
            OptionValue::Integer(0),
            FailureCode::InvalidSettings,
            "level: seq_level_idx 0",
        );
        let still = (
            "single_picture",
            OptionValue::Bool(true),
            FailureCode::Encoder,
            "a single-picture stream",
        );
        for (key, value, code, message) in [level, still] {
            let (dir, mut spec) = job_with(1000, 2)?;
            spec.settings.values.insert(key.into(), value);
            let end = run(&spec, &AtomicBool::new(false), &mut |_| {});
            assert!(
                matches!(&end, Event::Failed { failure, .. } if failure.code == code
                    && failure.message.starts_with(message)),
                "{key}: {end:?}"
            );
            assert_eq!(dir.path().read_dir()?.count(), 1, "{key}");
        }
        Ok(())
    }

    #[test]
    fn rejects_stale_identity_pass_artifact_and_invalid_option_before_output() -> TestResult {
        let (dir, spec) = job()?;
        for field in ["identity", "pass_artifact", "rate_control.qp"] {
            let mut spec = spec.clone();
            match field {
                "identity" => {
                    let mut stale = options_identity();
                    stale.codec_revision.push_str("-old");
                    spec.identity = Some(stale);
                }
                "pass_artifact" => spec.pass_artifact = Some(spec.source.clone()),
                _ => {
                    spec.settings.values.insert(
                        "rate_control".into(),
                        OptionValue::Record(BTreeMap::from([
                            ("mode".into(), OptionValue::Choice("constant_qp".into())),
                            ("qp".into(), OptionValue::Integer(256)),
                        ])),
                    );
                }
            }
            let mut events = Vec::new();
            let end = run(&spec, &AtomicBool::new(false), &mut |event| {
                events.push(event);
            });
            assert!(
                matches!(
                    &end,
                    Event::Failed { failure, .. } if failure.code == FailureCode::InvalidSettings
                        && failure.message.starts_with(field)
                ),
                "{end:?}"
            );
            assert_eq!(events, [] as [Event; 0]);
            assert_eq!(dir.path().read_dir()?.count(), 1);
        }
        Ok(())
    }

    /// #387: a failure names the file of the source only when the job
    /// opened it. A refusal before the open names no file.
    #[test]
    fn a_failure_names_the_source_file_only_after_the_open() -> TestResult {
        let (_dir, spec) = job()?;
        let failed_file = |spec: &JobSpec| match run(spec, &AtomicBool::new(false), &mut |_| {}) {
            Event::Failed { failure, file } => Ok((failure.code, file)),
            other => Err(format!("{other:?}")),
        };
        let mut stale = spec.clone();
        stale.identity = Some(OptionsIdentity {
            codec_revision: "old".into(),
            ..options_identity()
        });
        assert_eq!(failed_file(&stale)?, (FailureCode::InvalidSettings, None));
        let mut changed = spec.clone();
        changed.fingerprint.len += 1;
        let source = spec.source.to_path_buf()?;
        let key = studio_domain::file_key::file_key(&source, fs::canonicalize(&source), || true)?;
        assert_eq!(
            failed_file(&changed)?,
            (FailureCode::SourceChanged, Some(WirePath::from_path(&key)))
        );
        Ok(())
    }

    /// Moves a link to another file when the encode starts.
    #[cfg(unix)]
    struct MoveLink {
        flag: AtomicBool,
        link: std::path::PathBuf,
        target: std::path::PathBuf,
    }

    #[cfg(unix)]
    impl Control for MoveLink {
        fn cancel_flag(&self) -> &AtomicBool {
            &self.flag
        }

        fn stream_started(&self, _stream: live::Stream) {
            assert!(fs::remove_file(&self.link).is_ok());
            assert!(std::os::unix::fs::symlink(&self.target, &self.link).is_ok());
        }
    }

    /// #387: a link that moves to another file during an encode fails the
    /// job before it publishes. The failure names the file that the path
    /// names now.
    #[cfg(unix)]
    #[test]
    fn a_link_moved_during_an_encode_fails_the_job() -> TestResult {
        let (dir, mut spec) = job()?;
        let first = spec.source.to_path_buf()?;
        let second = dir.path().join("second.y4m");
        fs::copy(&first, &second)?;
        let link = dir.path().join("link.y4m");
        std::os::unix::fs::symlink(&first, &link)?;
        spec.source = WirePath::from_path(&link);
        let control = MoveLink {
            flag: AtomicBool::new(false),
            link,
            target: second.clone(),
        };
        let end = run(&spec, &control, &mut |_| {});
        let Event::Failed { failure, file } = end else {
            return Err(format!("{end:?}").into());
        };
        assert_eq!(
            failure.code,
            FailureCode::SourceChanged,
            "{}",
            failure.message
        );
        assert_eq!(file, Some(WirePath::from_path(&fs::canonicalize(&second)?)));
        assert!(
            !dir.path().join("output.ivf").exists(),
            "nothing is published"
        );
        Ok(())
    }
}
