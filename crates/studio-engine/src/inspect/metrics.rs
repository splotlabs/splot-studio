// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The quality metrics of the matched pictures of a comparison.
//!
//! Both sides are read once, in display order, each through the reader that
//! made its facts: a source through the reader of an encode job, a stream
//! through the Splot decoder. One picture of each side is held at a time.
//! The sum of squared differences is exact integer arithmetic on the native
//! planes. It is not a codec algorithm. `splot_encode::stats::psnr` gives a
//! floating-point PSNR of packed planes only, which cannot be aggregated.
//!
//! Each input must still have the fingerprint and the digest from the
//! comparison. An older encode source can have only a fingerprint. When
//! the user stops during reference preflight, the worker keeps no rows.
//! The worker still checks the inputs for rows already measured. When the
//! process ends, the worker sends no terminal event.
//!
//! The process keeps the rows of its newest measurement for the report.

mod report;
mod scan;
mod structural;
pub(super) mod vmaf;

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::Instant;

use splot_core::stream_reader::TemporalUnitReader;
use splot_decode::{DataProps, Decoder, FilmGrainState, Picture, SendStatus};
use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::metrics::{
    MetricEnd, MetricReportFormat, MetricRequest, MetricRow, PictureFormat, StructuralMetric,
    StructuralScore, StructuralScores, VmafPooledScores, VmafRuntimeIdentity,
};
use studio_domain::compare::scan::ScanRequest;
use studio_domain::compare::{
    DescribeInput, ExternalReference, InputIdentity, ReferenceFormat, SampleDomain, Side, SideFiles,
};
use studio_domain::job::{FailureCode, SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, SourceRef};
use studio_domain::protocol::{Command, ErrorCode, Event};

use super::compare::{picture_domain, reference_refusal, source_domain};
use super::document::{Checked, HashReader, Refusal};
use super::{PROGRESS_INTERVAL, Pending, Queued, Shared, refusal};
use crate::job::Stop;
use crate::output::FileId;
use crate::picture::{Frame, Plane};
use crate::reference;
use crate::source::{self, FileChangeStamp, Source};
use crate::stream::{self, MAX_UNIT_BYTES, PREVIEW_DECODE_THREADS, document_decoder};

#[derive(Debug)]
pub(super) enum Request {
    Measure(Box<MetricRequest>, Option<[u8; 32]>),
    Scan(Box<ScanRequest>),
    Export {
        measurement: u64,
        destination: WirePath,
        format: MetricReportFormat,
    },
}

impl Request {
    pub(super) fn from_command(command: &Command) -> Option<Self> {
        Some(match command {
            Command::CompareScan { request } => Self::Scan(request.clone()),
            Command::CompareMeasure {
                request,
                y4m_header_proof,
            } => Self::Measure(request.clone(), *y4m_header_proof),
            Command::CompareMetricsExport {
                measurement,
                destination,
                format,
            } => Self::Export {
                measurement: *measurement,
                destination: destination.clone(),
                format: *format,
            },
            _ => return None,
        })
    }
}

pub(super) fn queue<W: Write>(
    shared: &Shared<W>,
    requests: &SyncSender<Queued>,
    id: u64,
    request: Request,
) {
    let busy = || refusal(ErrorCode::Busy, "The inspect request queue is full.");
    let operation = match &request {
        Request::Measure(..) => Some(Pending::Metrics(id)),
        Request::Scan(_) => Some(Pending::CompareScan(id)),
        Request::Export { .. } => None,
    };
    let queued = (id, 0, super::Request::Metrics(request));
    if let Some(operation) = operation {
        let mut ledger = shared.ledger();
        if ledger.contains(operation) {
            drop(ledger);
            shared.send(
                id,
                refusal(
                    ErrorCode::WrongState,
                    "This comparison operation is already pending.",
                ),
            );
        } else if requests.try_send(queued).is_ok() {
            ledger.queue(operation);
        } else {
            drop(ledger);
            shared.send(id, busy());
        }
    } else if requests.try_send(queued).is_err() {
        shared.send(id, busy());
    }
}

/// The newest measurement. An older one is dropped before the next starts,
/// so the process holds the rows of one measurement.
#[derive(Default)]
pub(super) struct Archive {
    newest: Option<(u64, Measured)>,
}

struct Measured {
    request: MetricRequest,
    rows: Vec<MetricRow>,
    end: MetricEnd,
    inputs_verified: bool,
    vmaf_runtime: Option<VmafRuntimeIdentity>,
}

impl Archive {
    pub(super) fn work<W: Write>(&mut self, shared: &Shared<W>, id: u64, request: Request) {
        match request {
            Request::Scan(request) => scan::work(shared, id, &request),
            Request::Measure(request, y4m_header_proof) => {
                let operation = Pending::Metrics(id);
                self.newest = None;
                let stop = shared.ledger().flag(operation).cloned().unwrap_or_default();
                // Keep `request` for the report. Read the files it names now.
                let (read, files) = resolved(&request);
                let measured = measure(
                    &read,
                    y4m_header_proof,
                    &|| shared.stopped() || stop.load(Ordering::Relaxed),
                    &|| shared.stopped(),
                    &stop,
                    &mut |first, rows| {
                        shared.send(
                            id,
                            Event::CompareMetricRows {
                                first,
                                rows: rows.to_vec(),
                            },
                        );
                    },
                );
                let Some((mut rows, mut end, mut inputs_verified, mut vmaf_runtime)) = measured
                else {
                    // The process ends. The inputs were not checked, so no end is sent.
                    shared.ledger().settle(operation);
                    return;
                };
                let mut files = files;
                if let Some(now) = retargeted(&request, &files) {
                    // The rows are of files that the paths no longer name.
                    rows.clear();
                    inputs_verified = false;
                    vmaf_runtime = None;
                    end = MetricEnd::Failed {
                        code: AnalysisFailure::SourceChanged,
                        message: source::RETARGETED.into(),
                    };
                    files = now;
                }
                // A cancellation that precedes the terminal answer prevents a complete result.
                let mut ledger = shared.ledger();
                if end == MetricEnd::Complete && ledger.is_cancelled(operation) {
                    end = MetricEnd::Cancelled;
                    if request.vmaf.is_some() {
                        rows.clear();
                        vmaf_runtime = None;
                    }
                }
                ledger.settle(operation);
                let measured = rows.len() as u64;
                // A report is made from a request that passed the checks only.
                if request.validate().is_ok() {
                    self.newest = Some((
                        id,
                        Measured {
                            request: *request,
                            rows,
                            end: end.clone(),
                            inputs_verified,
                            vmaf_runtime: vmaf_runtime.clone(),
                        },
                    ));
                }
                shared.send(
                    id,
                    Event::CompareMeasured {
                        measured,
                        end,
                        files,
                        vmaf_runtime: vmaf_runtime.map(Box::new),
                    },
                );
                drop(ledger);
            }
            Request::Export {
                measurement,
                destination,
                format,
            } => {
                let event = self.export(shared, id, measurement, &destination, format);
                shared.send(id, event);
            }
        }
    }

    fn export<W: Write>(
        &self,
        shared: &Shared<W>,
        request: u64,
        measurement: u64,
        destination: &WirePath,
        format: MetricReportFormat,
    ) -> Event {
        let Some((_, measured)) = self.newest.as_ref().filter(|(id, _)| *id == measurement) else {
            return refusal(ErrorCode::WrongState, "The measurement is unavailable.");
        };
        let destination = match destination.to_path_buf() {
            Ok(path) => path,
            Err(error) => return refusal(ErrorCode::Malformed, error.to_string()),
        };
        let report = report::Report {
            request: &measured.request,
            rows: &measured.rows,
            end: &measured.end,
            inputs_verified: measured.inputs_verified,
            vmaf_runtime: measured.vmaf_runtime.as_ref(),
        };
        let prepared = |partial: &std::path::Path| {
            let event = Event::CompareMetricsExportPrepared {
                measurement,
                partial: WirePath::from_path(partial),
            };
            shared.announce(request, event, partial)
        };
        match report::export(&destination, &report, format, &prepared, &|| {
            shared.stopped()
        }) {
            Ok(bytes) => Event::CompareMetricsExported { measurement, bytes },
            Err(error) => refusal(ErrorCode::WrongState, error.to_string()),
        }
    }
}

/// A copy of `request` that reads the files that its paths name now, and
/// the canonical paths of those files. See [`source::resolve`].
pub(super) fn resolved(request: &MetricRequest) -> (MetricRequest, SideFiles) {
    let mut read = request.clone();
    let identity = &mut read.identity;
    let files = [
        source::resolve(identity.a.input.path_mut()),
        source::resolve(identity.b.input.path_mut()),
    ];
    (read, files)
}

/// The keys that the paths of `request` name now, when a path no longer
/// names its key in `files`, as [`resolved`] gave them at the start of the
/// read. `None` when every path still names its file.
pub(super) fn retargeted(request: &MetricRequest, files: &SideFiles) -> Option<SideFiles> {
    let identity = &request.identity;
    let now = [&identity.a, &identity.b]
        .into_iter()
        .zip(files)
        .map(|(side, file)| source::still_names(side.input.path(), file.as_ref()));
    let mut changed = false;
    let mut keys = files.clone();
    for (key, now) in keys.iter_mut().zip(now) {
        if let Err(now) = now {
            *key = now;
            changed = true;
        }
    }
    changed.then_some(keys)
}

/// Measures the pairs of `request` in order. `emit` receives the index of
/// the first row and at most [`MetricRequest::rows_per_message`] rows.
///
/// The verified rows are returned with the end and input verification status: all of them for a
/// complete measurement, those before the stop or the failure otherwise,
/// and none when an input changed. `cancelled` is a stop of this
/// measurement or the end of the process. `ended` is the end of the process
/// only. It skips the check of the inputs, so it gives no end and no
/// further rows: `None`.
pub(super) fn measure(
    request: &MetricRequest,
    y4m_header_proof: Option<[u8; 32]>,
    cancelled: &dyn Fn() -> bool,
    ended: &dyn Fn() -> bool,
    stop: &AtomicBool,
    emit: &mut dyn FnMut(u64, &[MetricRow]),
) -> Option<(Vec<MetricRow>, MetricEnd, bool, Option<VmafRuntimeIdentity>)> {
    let mut rows: Vec<MetricRow> = Vec::new();
    let mut sent = 0;
    let rows_per_message = request.rows_per_message();
    let mut reported = Instant::now();
    let outcome = run(
        request,
        y4m_header_proof,
        cancelled,
        ended,
        stop,
        &mut |row| {
            rows.push(row);
            let waiting = rows.len() - sent;
            if waiting >= rows_per_message
                || (waiting > 0 && reported.elapsed() >= PROGRESS_INTERVAL)
            {
                emit(sent as u64, &rows[sent..]);
                sent = rows.len();
                reported = Instant::now();
            }
        },
    );
    // The end of the process does not go back, so it also covers the checks in `run`.
    if ended() {
        return None;
    }
    let inputs_verified = outcome.is_ok();
    if !inputs_verified {
        rows.clear();
    }
    let mut vmaf_runtime = None;
    let end = match outcome.and_then(std::convert::identity) {
        Ok(runtime) => {
            vmaf_runtime = runtime;
            MetricEnd::Complete
        }
        // A stop during reference preflight has no rows. Later stops retain only verified rows.
        Err(Refusal {
            code: AnalysisFailure::Cancelled,
            ..
        }) => MetricEnd::Cancelled,
        Err(Refusal { code, message, .. }) => MetricEnd::Failed { code, message },
    };
    if request.vmaf.is_some() && end != MetricEnd::Complete {
        rows.clear();
        vmaf_runtime = None;
    }
    for page in rows
        .get(sent..)
        .unwrap_or_default()
        .chunks(rows_per_message)
    {
        emit(sent as u64, page);
        sent += page.len();
    }
    Some((rows, end, inputs_verified, vmaf_runtime))
}

/// Returns the measurement outcome only after both inputs pass verification.
fn run(
    request: &MetricRequest,
    y4m_header_proof: Option<[u8; 32]>,
    cancelled: &dyn Fn() -> bool,
    ended: &dyn Fn() -> bool,
    stop: &AtomicBool,
    on_row: &mut dyn FnMut(MetricRow),
) -> Result<Result<Option<VmafRuntimeIdentity>, Refusal>, Refusal> {
    let invalid = |message: &str| Refusal::new(AnalysisFailure::InvalidRequest, message);
    request.validate().map_err(invalid)?;
    let mut ms_ssim = structural::MsSsim::default();
    let mut vmaf_runner: Option<vmaf::Runner> = None;
    let mut pending_vmaf_rows: Vec<MetricRow> = Vec::new();
    let read_outcome = read_pairs_with_setup(
        request,
        y4m_header_proof,
        cancelled,
        ended,
        stop,
        || {
            if let Some(vmaf_req) = request.vmaf {
                if cancelled() {
                    return Err(cancelled_read());
                }
                return vmaf::Runner::start(
                    vmaf_req,
                    request.format.width,
                    request.format.height,
                    request.format.bit_depth,
                )
                .map(Some)
                .map_err(|error| if cancelled() { cancelled_read() } else { error });
            }
            Ok(None)
        },
        &mut |runner_slot: &mut Option<vmaf::Runner>, (a, b), frame_a, frame_b| {
            let sse = pair_error(frame_a, frame_b)?;
            let structural = request
                .structural
                .map(|metric| {
                    pair_structural(
                        metric,
                        &request.format,
                        frame_a,
                        frame_b,
                        &mut ms_ssim,
                        cancelled,
                    )
                })
                .transpose()?;
            if let Some(runner) = runner_slot.as_mut() {
                runner.push_pair(&frame_a.luma, &frame_b.luma)?;
                pending_vmaf_rows.push(MetricRow {
                    a,
                    b,
                    sse,
                    structural,
                    vmaf: None,
                });
            } else {
                on_row(MetricRow {
                    a,
                    b,
                    sse,
                    structural,
                    vmaf: None,
                });
            }
            Ok(true)
        },
        &mut vmaf_runner,
    )?;

    match (read_outcome, vmaf_runner) {
        (Err(error), _) => Ok(Err(error)),
        (Ok(()), None) => Ok(Ok(None)),
        (Ok(()), Some(runner)) => Ok(finish_vmaf(runner, pending_vmaf_rows, cancelled, on_row)),
    }
}

fn finish_vmaf(
    runner: vmaf::Runner,
    mut pending: Vec<MetricRow>,
    cancelled: &dyn Fn() -> bool,
    on_row: &mut dyn FnMut(MetricRow),
) -> Result<Option<VmafRuntimeIdentity>, Refusal> {
    if cancelled() {
        drop(runner);
        return Err(cancelled_read());
    }
    let (scores, pooled, runtime) = runner.finish(cancelled)?;
    if scores.len() != pending.len() {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "VMAF score count did not match the measured pairs.",
        ));
    }
    for (row, score) in pending.iter_mut().zip(scores) {
        row.vmaf = Some(score);
    }
    let computed = VmafPooledScores::of(&pending).ok_or_else(|| {
        Refusal::new(
            AnalysisFailure::Unsupported,
            "Cannot aggregate VMAF scores.",
        )
    })?;
    let agrees = (computed.min.value() - pooled.min.value()).abs() <= 1e-6
        && (computed.max.value() - pooled.max.value()).abs() <= 1e-6
        && (computed.mean.value() - pooled.mean.value()).abs() <= 1e-6
        && (computed.harmonic_mean.value() - pooled.harmonic_mean.value()).abs() <= 1e-6;
    if !agrees {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "Pooled VMAF scores disagreed with per-frame values.",
        ));
    }
    for row in pending {
        if cancelled() {
            return Err(cancelled_read());
        }
        on_row(row);
    }
    if cancelled() {
        return Err(cancelled_read());
    }
    Ok(Some(runtime))
}

type ReadPair<'a> = dyn FnMut((u64, u64), &Frame<'_>, &Frame<'_>) -> Result<bool, Refusal> + 'a;
type ReadPairWith<'a, S> =
    dyn FnMut(&mut Option<S>, (u64, u64), &Frame<'_>, &Frame<'_>) -> Result<bool, Refusal> + 'a;

/// Reads the matched pictures and checks the full identities of the inputs.
/// Returning false from `on_pair` stops sample work, but still verifies both inputs.
fn read_pairs(
    request: &MetricRequest,
    y4m_header_proof: Option<[u8; 32]>,
    cancelled: &dyn Fn() -> bool,
    ended: &dyn Fn() -> bool,
    stop: &AtomicBool,
    on_pair: &mut ReadPair<'_>,
) -> Result<Result<(), Refusal>, Refusal> {
    let mut state = None;
    read_pairs_with_setup(
        request,
        y4m_header_proof,
        cancelled,
        ended,
        stop,
        || Ok(None),
        &mut |_: &mut Option<()>, pair, a, b| on_pair(pair, a, b),
        &mut state,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn read_pairs_with_setup<S>(
    request: &MetricRequest,
    y4m_header_proof: Option<[u8; 32]>,
    cancelled: &dyn Fn() -> bool,
    ended: &dyn Fn() -> bool,
    stop: &AtomicBool,
    before_pairs: impl FnOnce() -> Result<Option<S>, Refusal>,
    on_pair: &mut ReadPairWith<'_, S>,
    state_out: &mut Option<S>,
) -> Result<Result<(), Refusal>, Refusal> {
    let invalid = |message: &str| Refusal::new(AnalysisFailure::InvalidRequest, message);
    let identity = &request.identity;
    if identity.codec_revision != env!("SPLOT_CODEC_REVISION") {
        return Err(invalid(
            "Another codec revision read this comparison. Read both files again.",
        ));
    }
    let reference = reference_input(&identity.a, y4m_header_proof)?;
    let mut file_a = VerifiedFile::open(Side::A, &identity.a)?;
    let mut file_b = VerifiedFile::open(Side::B, &identity.b)?
        .ok_or_else(|| invalid("Side B must be an AV2 stream."))?;
    // Reference preflight holds no rows to verify after a stop.
    let mut reference_a = open_reference(request, reference, y4m_header_proof, cancelled);
    let mut source_a = open_source(request, file_a.as_ref(), cancelled, stop);
    let has_source = matches!(identity.a.input, DescribeInput::Source { .. });
    let mut hashed_a = if has_source {
        None
    } else {
        file_a.as_mut().map(|file| file.hashed(ended))
    };
    let mut hashed_b = file_b.hashed(ended);
    let outcome = match (&mut reference_a, &mut source_a) {
        (Ok(reader), Ok(source_a)) => match before_pairs() {
            Ok(state) => {
                *state_out = state;
                let mut pair_fn =
                    |pair, a: &Frame<'_>, b: &Frame<'_>| on_pair(state_out, pair, a, b);
                pairs(
                    request,
                    hashed_a.as_mut(),
                    &mut hashed_b,
                    reader.as_mut(),
                    cancelled,
                    source_a.as_mut(),
                    &mut pair_fn,
                )
            }
            Err(error) => Err(error),
        },
        (Ok(_), Err(error)) => Err(error.clone()),
        (Err((error, _)), _) => Err(reference_refusal(error)),
    };
    // A setup failure can hide a changed stream. Keep the failure until the
    // digest check. Only a change, or a stop of the reference preflight, ends
    // before it: that preflight reads no stream and holds no rows. Another
    // stop, such as one during a source scan, must not hide a changed stream.
    let stopped_early = outcome.as_ref().is_err_and(|error| match error.code {
        AnalysisFailure::SourceChanged => true,
        AnalysisFailure::Cancelled => reference_a.is_err(),
        _ => false,
    });
    // The bytes after the last measured picture are part of the identity.
    // Before publication, verify the bytes after the last compared picture.
    // The end of the process ends the read of those bytes. A stop or a
    // failure does not: the rows before it must come from the compared files.
    let digests = if stopped_early || ended() {
        drop((hashed_a, hashed_b));
        None
    } else {
        let mut digest_a = hashed_a.map(|hashed| rest(hashed, ended)).transpose();
        if has_source {
            // The native reader shared the cursor of this handle. It reads no more.
            digest_a = file_a
                .as_mut()
                .map(|file| file.digest_from_start(ended))
                .transpose();
        }
        Some(digest_a.and_then(|a| Ok((a, rest(hashed_b, ended)?))))
    };
    // A changed input comes before every other end: its rows are dropped.
    // Then a stop, then a file that cannot be inspected.
    let unchanged = match first_end([
        file_a.as_ref().map_or(Ok(()), VerifiedFile::unchanged),
        file_b.unchanged(),
        match &reference_a {
            Ok(Some(reader)) => reader.unchanged(),
            // A refused reference that opened is not read again. A change
            // of it still comes before the refusal.
            Err((_, Some(opened))) => opened.unchanged(),
            _ => Ok(()),
        }
        .map_err(|error| reference_refusal(&error)),
        // A source without a digest has no verified file. Its reader makes
        // the check after the last read of side B.
        match &source_a {
            Ok(Some(source)) => source.unchanged(),
            _ => Ok(()),
        },
    ]) {
        Err(error) if is_change(&error) => return Err(error),
        unchanged => unchanged,
    };
    if stopped_early {
        return outcome;
    }
    let (digest_a, digest_b) = digests.ok_or_else(cancelled_read)??;
    let verified = first_end([
        match (&file_a, digest_a) {
            (Some(file), Some(digest)) => file.verify(&digest),
            _ => Ok(()),
        },
        file_b.verify(&digest_b),
        match &mut reference_a {
            Ok(Some(reader)) => reader
                .verify_contents(ended)
                .map_err(|error| reference_refusal(&error)),
            _ => Ok(()),
        },
        // Side B must still name the verified stream after the reference hash.
        file_b.unchanged(),
        unchanged,
    ]);
    // A stop wins over a file that cannot be inspected. The rows are dropped.
    if verified.as_ref().is_err_and(|error| !is_change(error)) && cancelled() {
        return Err(cancelled_read());
    }
    verified?;
    // A setup failure did not complete the pair reader's own input checks.
    // A stop that came during the digest checks still ends it as a stop.
    let outcome = outcome.map_err(|error| if cancelled() { cancelled_read() } else { error })?;
    // A stop can end a read or a decode with another code.
    Ok(if outcome.is_err() && cancelled() {
        Err(cancelled_read())
    } else {
        outcome
    })
}

/// Verifies the reference before reading the first pair. Keep the reader
/// open until the stream's unread bytes have been checked too.
fn open_reference(
    request: &MetricRequest,
    reference: Option<(reference::Input, &SourceDigest)>,
    y4m_header_proof: Option<[u8; 32]>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<reference::Reader>, (reference::Error, Option<Box<reference::Opened>>)> {
    reference
        .map(|(input, digest)| {
            reference::Reader::open_for_measurement(
                input,
                (request.identity.a.fingerprint, digest),
                y4m_header_proof,
                cancelled,
                &mut request.pairs().map(|(a, _)| a),
                |domain| {
                    PictureFormat::of(&domain) == request.format
                        && request
                            .native_domains
                            .is_none_or(|[expected, _]| domain == expected)
                },
            )
        })
        .transpose()
}

/// Opens a source side A on the verified handle, if there is one. A stop
/// goes through the input checks of [`read_pairs`], like every other end.
fn open_source(
    request: &MetricRequest,
    file_a: Option<&VerifiedFile>,
    cancelled: &dyn Fn() -> bool,
    stop: &AtomicBool,
) -> Result<Option<SourceSide>, Refusal> {
    let DescribeInput::Source { source } = &request.identity.a.input else {
        return Ok(None);
    };
    if cancelled() {
        return Err(cancelled_read());
    }
    SourceSide::open(
        source,
        &request.format,
        request.native_domains.map(|[a, _]| a),
        stop,
        file_a.map(|file| (&file.file, file.stamp)),
    )
    .map(Some)
}

/// Reject malformed reference requests before opening either file.
fn reference_input(
    input: &InputIdentity,
    y4m_header_proof: Option<[u8; 32]>,
) -> Result<Option<(reference::Input, &SourceDigest)>, Refusal> {
    if y4m_header_proof.is_some()
        && !matches!(
            &input.input,
            DescribeInput::Reference {
                reference: ExternalReference {
                    format: ReferenceFormat::Y4m,
                    ..
                }
            }
        )
    {
        return Err(Refusal::new(
            AnalysisFailure::InvalidRequest,
            "Only an external Y4M reference can have a header proof.",
        ));
    }
    let DescribeInput::Reference { reference } = &input.input else {
        return Ok(None);
    };
    let digest = input.digest.as_ref().ok_or_else(|| {
        Refusal::new(
            AnalysisFailure::InvalidRequest,
            "The comparison has no reference digest.",
        )
    })?;
    let reference = reference::Input::new(reference).map_err(|error| reference_refusal(&error))?;
    Ok(Some((reference, digest)))
}

/// Measures every pair of the request from the two open inputs.
fn pairs(
    request: &MetricRequest,
    stream_a: Option<&mut Hashed<'_>>,
    stream_b: &mut Hashed<'_>,
    reference_a: Option<&mut reference::Reader>,
    cancelled: &dyn Fn() -> bool,
    source_a: Option<&mut SourceSide>,
    on_pair: &mut ReadPair<'_>,
) -> Result<Result<(), Refusal>, Refusal> {
    let invalid = |message: &str| Refusal::new(AnalysisFailure::InvalidRequest, message);
    let identity = &request.identity;
    let [domain_a, domain_b] = request
        .native_domains
        .map_or([None; 2], |domains| domains.map(Some));
    let mut a = match (stream_a, &identity.a.input) {
        (Some(hashed), DescribeInput::Stream { selection, .. }) => Pictures::Stream(Box::new(
            StreamSide::new(hashed, identity.grain, *selection)?,
        )),
        (_, DescribeInput::Source { .. }) => {
            Pictures::Source(source_a.ok_or_else(|| invalid("Side A has no source."))?)
        }
        (_, DescribeInput::Reference { .. }) => {
            Pictures::Reference(reference_a.ok_or_else(|| invalid("Side A has no reference."))?)
        }
        (None, DescribeInput::Stream { .. }) => return Err(invalid("Side A has no file.")),
    };
    let DescribeInput::Stream { selection, .. } = &identity.b.input else {
        return Err(invalid("Side B must be an AV2 stream."));
    };
    let mut b = Pictures::Stream(Box::new(StreamSide::new(
        stream_b,
        identity.grain,
        *selection,
    )?));
    let measured = (|| {
        for (ordinal_a, ordinal_b) in request.pairs() {
            let held_a = a.picture(Side::A, ordinal_a, cancelled)?;
            let held_b = b.picture(Side::B, ordinal_b, cancelled)?;
            if let (Pictures::Reference(reader), Held::Picture(picture)) = (&a, &held_b) {
                reference::check_pair(reader.domain(), picture)
                    .map_err(|message| Refusal::new(AnalysisFailure::Unsupported, message))?;
            }
            if (request.structural.is_some() || request.vmaf.is_some())
                && identity.grain == GrainPolicy::Apply
                && let (Held::Picture(a), Held::Picture(b)) = (&held_a, &held_b)
            {
                let states = (a.film_grain_state(), b.film_grain_state());
                if !matches!(
                    states,
                    (FilmGrainState::None, FilmGrainState::None)
                        | (FilmGrainState::Applied, FilmGrainState::Applied)
                ) {
                    return Err(Refusal::new(
                        AnalysisFailure::Unsupported,
                        "Film grain must be applied on both outputs or signaled on neither.",
                    ));
                }
            }
            if !on_pair(
                (ordinal_a, ordinal_b),
                &held_a.frame(Side::A, &request.format, domain_a)?,
                &held_b.frame(Side::B, &request.format, domain_b)?,
            )? {
                break;
            }
        }
        Ok(())
    })();
    // The source is checked after a stop or a failure too. A change of
    // either side wins over a source that cannot be inspected.
    let unchanged = match a.unchanged() {
        Err(error) if is_change(&error) => return Err(error),
        unchanged => unchanged,
    };
    match measured {
        Err(error) if is_change(&error) => Err(error),
        outcome => unchanged.map(|()| outcome),
    }
}

const fn is_change(refusal: &Refusal) -> bool {
    matches!(refusal.code, AnalysisFailure::SourceChanged)
}

/// The refusal that ends the request: the first change, then the first
/// stop, then the first other refusal. Every check runs before the call, so
/// a refusal of one check cannot hide a change that another check shows.
fn first_end<const N: usize>(checks: [Result<(), Refusal>; N]) -> Result<(), Refusal> {
    let rank = |refusal: &Refusal| match refusal.code {
        AnalysisFailure::SourceChanged => 0,
        AnalysisFailure::Cancelled => 1,
        _ => 2,
    };
    // `min_by_key` keeps the first of equal ranks.
    checks
        .into_iter()
        .filter_map(Result::err)
        .min_by_key(rank)
        .map_or(Ok(()), Err)
}

fn cancelled_read() -> Refusal {
    Refusal::new(AnalysisFailure::Cancelled, "The measurement was stopped.")
}

fn accepted(side: Side, action: &str, error: source::Accepted) -> Refusal {
    match error {
        source::Accepted::Changed => changed(side),
        source::Accepted::Unreadable(error) => Refusal::new(
            AnalysisFailure::Io,
            format!("Cannot {action} the file of side {side}. {error}"),
        ),
    }
}

fn changed(side: Side) -> Refusal {
    Refusal::new(
        AnalysisFailure::SourceChanged,
        format!("The file of side {side} changed after Studio read it. Read both files again."),
    )
}

type Hashed<'a> = HashReader<Checked<'a, io::Take<&'a mut File>>>;

/// Reads the bytes that the decoder did not need and returns the digest of the file.
fn rest(mut hashed: Hashed<'_>, cancelled: &dyn Fn() -> bool) -> Result<SourceDigest, Refusal> {
    io::copy(&mut hashed, &mut io::sink()).map_err(|error| {
        if cancelled() {
            cancelled_read()
        } else {
            Refusal::new(
                AnalysisFailure::Io,
                format!("Cannot read the file. {error}"),
            )
        }
    })?;
    Ok(hashed.finish())
}

/// A file that still has the fingerprint of the comparison.
struct VerifiedFile {
    side: Side,
    file: File,
    path: PathBuf,
    id: FileId,
    stamp: FileChangeStamp,
    fingerprint: SourceFingerprint,
    digest: SourceDigest,
}

impl VerifiedFile {
    fn open(side: Side, identity: &InputIdentity) -> Result<Option<Self>, Refusal> {
        let path = match &identity.input {
            DescribeInput::Stream { path, .. } => path,
            DescribeInput::Source { source } if identity.digest.is_some() => &source.path,
            DescribeInput::Source { .. } | DescribeInput::Reference { .. } => return Ok(None),
        };
        let digest = identity.digest.clone().ok_or_else(|| {
            Refusal::new(
                AnalysisFailure::InvalidRequest,
                "The comparison has no digest of a stream.",
            )
        })?;
        let path: PathBuf = path
            .to_path_buf()
            .map_err(|error| Refusal::new(AnalysisFailure::InvalidRequest, error.to_string()))?;
        let (file, metadata) =
            source::open_accepted(&path, identity.fingerprint, source::open_verified)
                .map_err(|error| accepted(side, "open", error))?;
        let id = FileId::of_file(&file, &path)
            .map_err(|error| accepted(side, "identify", source::accepted_error(error)))?;
        let verified = Self {
            side,
            file,
            path,
            id,
            stamp: FileChangeStamp::of(&metadata),
            fingerprint: identity.fingerprint,
            digest,
        };
        verified.unchanged()?;
        Ok(Some(verified))
    }

    fn hashed<'a>(&'a mut self, cancelled: &'a dyn Fn() -> bool) -> Hashed<'a> {
        let len = self.fingerprint.len;
        HashReader::new(Checked::new((&mut self.file).take(len), cancelled))
    }

    fn digest_from_start(&mut self, cancelled: &dyn Fn() -> bool) -> Result<SourceDigest, Refusal> {
        self.file.rewind().map_err(|error| {
            Refusal::new(
                AnalysisFailure::Io,
                format!("Cannot read the file. {error}"),
            )
        })?;
        rest(self.hashed(cancelled), cancelled)
    }

    /// The current path and the open handle still identify the same file.
    fn unchanged(&self) -> Result<(), Refusal> {
        source::verified_file(
            &self.path,
            &self.id,
            self.fingerprint,
            &self.file,
            self.stamp,
        )
        .map_err(|error| accepted(self.side, "inspect", error))
    }

    /// The bytes read have the digest of the comparison.
    fn verify(&self, read: &SourceDigest) -> Result<(), Refusal> {
        if *read == self.digest {
            self.unchanged()
        } else {
            Err(changed(self.side))
        }
    }
}

/// The pictures of one side in display order.
enum Pictures<'a, R: Read> {
    Reference(&'a mut reference::Reader),
    Source(&'a mut SourceSide),
    Stream(Box<StreamSide<R>>),
}

/// One picture. A source frame is packed. A decoded picture keeps its own planes.
enum Held {
    Planes([Vec<u16>; 3]),
    Picture(Box<Picture>),
}

impl<R: Read> Pictures<'_, R> {
    /// The picture at `ordinal`. Ordinals must increase from call to call.
    fn picture(
        &mut self,
        side: Side,
        ordinal: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Held, Refusal> {
        loop {
            if cancelled() {
                return Err(cancelled_read());
            }
            let (at, held) = match self {
                Self::Reference(reader) => {
                    return reader
                        .read_measurement_at(ordinal, cancelled)
                        .map(Held::Planes)
                        .map_err(|error| reference_refusal(&error));
                }
                Self::Source(source) => source.next()?,
                Self::Stream(stream) => stream.next(cancelled)?,
            }
            .ok_or_else(|| {
                Refusal::new(
                    AnalysisFailure::SourceChanged,
                    format!("Side {side} ends before picture {ordinal}. Read both files again."),
                )
            })?;
            if at == ordinal {
                return Ok(held);
            }
        }
    }

    fn unchanged(&self) -> Result<(), Refusal> {
        match self {
            Self::Source(source) => source.unchanged(),
            Self::Stream(_) | Self::Reference(_) => Ok(()),
        }
    }
}

impl Held {
    /// The planes, when the picture has the format of the comparison.
    fn frame(
        &self,
        side: Side,
        format: &PictureFormat,
        domain: Option<SampleDomain>,
    ) -> Result<Frame<'_>, Refusal> {
        let sizes = format
            .plane_sizes()
            .map(|(width, height)| (width as usize, height as usize));
        let frame = match self {
            Self::Planes(planes) => Frame::packed(planes, sizes, format.bit_depth),
            Self::Picture(picture) => {
                if let Some(expected) = domain {
                    let matches = picture_domain(picture).is_some_and(|actual| {
                        // The comparison records whether any output signals film grain.
                        SampleDomain {
                            film_grain: expected.film_grain,
                            ..actual
                        } == expected
                            && (!actual.film_grain || expected.film_grain)
                    });
                    if !matches {
                        return Err(Refusal::new(
                            AnalysisFailure::Unsupported,
                            format!(
                                "A picture of side {side} has a different native sample domain."
                            ),
                        ));
                    }
                }
                stream::frame(picture)
            }
        };
        frame
            .filter(|frame| {
                frame.bit_depth == format.bit_depth
                    && frame.luma.size() == sizes[0]
                    && match &frame.chroma {
                        None => format.planes() == 1,
                        Some(chroma) => {
                            format.planes() == 3 && chroma.iter().all(|p| p.size() == sizes[1])
                        }
                    }
            })
            .ok_or_else(|| {
                Refusal::new(
                    AnalysisFailure::Unsupported,
                    format!(
                        "A picture of side {side} does not have the sample format of the comparison."
                    ),
                )
            })
    }
}

/// The sum of squared differences of each plane of two frames of one format.
fn pair_error(a: &Frame<'_>, b: &Frame<'_>) -> Result<[u64; 3], Refusal> {
    let too_large = || {
        Refusal::new(
            AnalysisFailure::LimitReached,
            "The error sum of one picture does not fit 64 bits.",
        )
    };
    let mut sse = [a.luma.squared_error(&b.luma).ok_or_else(too_large)?, 0, 0];
    if let (Some(a), Some(b)) = (&a.chroma, &b.chroma) {
        for plane in 0..2 {
            sse[plane + 1] = a[plane].squared_error(&b[plane]).ok_or_else(too_large)?;
        }
    }
    Ok(sse)
}

fn pair_structural(
    metric: StructuralMetric,
    format: &PictureFormat,
    a: &Frame<'_>,
    b: &Frame<'_>,
    ms_ssim: &mut structural::MsSsim,
    cancelled: &dyn Fn() -> bool,
) -> Result<StructuralScores, Refusal> {
    let mut score = |a: &Plane<'_>, b: &Plane<'_>| {
        let value = match metric {
            StructuralMetric::SsimWang2004Gaussian11V1 => {
                structural::ssim(a, b, format.bit_depth, cancelled)?
            }
            StructuralMetric::MsSsimWang2003Gaussian11V1 => {
                ms_ssim.compute(a, b, format.bit_depth, cancelled)?
            }
        };
        StructuralScore::try_from(value)
            .map(Some)
            .map_err(|error| Refusal::new(AnalysisFailure::Unsupported, error.to_string()))
    };
    let planes = match (&a.chroma, &b.chroma) {
        (Some(a_uv), Some(b_uv)) => [
            score(&a.luma, &b.luma)?,
            score(&a_uv[0], &b_uv[0])?,
            score(&a_uv[1], &b_uv[1])?,
        ],
        _ => [score(&a.luma, &b.luma)?, None, None],
    };
    StructuralScores::from_planes(metric, planes, format).ok_or_else(|| {
        Refusal::new(
            AnalysisFailure::Unsupported,
            "The structural scores do not fit the picture format.",
        )
    })
}

fn stopped(stop: Stop) -> Refusal {
    match stop {
        Stop::Cancelled => cancelled_read(),
        Stop::Failed(failure) => Refusal::new(
            match failure.code {
                FailureCode::SourceChanged => AnalysisFailure::SourceChanged,
                FailureCode::InvalidSource => AnalysisFailure::Io,
                _ => AnalysisFailure::Unsupported,
            },
            failure.message,
        ),
    }
}

/// The frames of a source, as an encode job reads them.
struct SourceSide {
    source: Source,
}

impl SourceSide {
    fn open(
        reference: &SourceRef,
        format: &PictureFormat,
        domain: Option<SampleDomain>,
        stop: &AtomicBool,
        verified: Option<(&File, FileChangeStamp)>,
    ) -> Result<Self, Refusal> {
        let path = reference
            .path
            .to_path_buf()
            .map_err(|error| Refusal::new(AnalysisFailure::InvalidRequest, error.to_string()))?;
        let (fingerprint, stream) = (reference.fingerprint, reference.video_stream);
        let mut source = match verified {
            Some((file, stamp)) => source::open_held(&path, fingerprint, stream, file, stamp),
            None => source::open_compared(&path, fingerprint, stream, |path| {
                source::read_options().open(path)
            }),
        }
        .map_err(stopped)?;
        let facts = &source.facts;
        if (facts.width, facts.height, facts.bit_depth, facts.chroma)
            != (format.width, format.height, format.bit_depth, format.chroma)
        {
            return Err(Refusal::new(
                AnalysisFailure::Unsupported,
                "The source does not have the sample format of the comparison.",
            ));
        }
        if domain.is_some_and(|expected| source_domain(facts) != expected) {
            return Err(Refusal::new(
                AnalysisFailure::Unsupported,
                "The source has a different native sample domain.",
            ));
        }
        source.start(stop).map_err(stopped)?;
        Ok(Self { source })
    }

    fn unchanged(&self) -> Result<(), Refusal> {
        self.source.unchanged().map_err(|stop| match stop {
            Stop::Failed(failure) if failure.code == FailureCode::InvalidSource => {
                Refusal::new(AnalysisFailure::Io, failure.message)
            }
            _ => changed(Side::A),
        })
    }

    fn next(&mut self) -> Result<Option<(u64, Held)>, Refusal> {
        let at = self.source.position();
        let frame = self.source.read_frame().map_err(stopped)?;
        Ok(frame.map(|planes| (at, Held::Planes(planes))))
    }
}

/// The pictures of a stream in display order, decoded as they are needed.
struct StreamSide<R: Read> {
    reader: TemporalUnitReader<BufReader<R>>,
    decoder: Decoder,
    next: u64,
    /// The decoder holds units whose pictures are not all taken.
    sent: bool,
    ended: bool,
}

impl<R: Read> StreamSide<R> {
    fn new(
        reader: R,
        grain: GrainPolicy,
        selection: LayerDecodeSelection,
    ) -> Result<Self, Refusal> {
        let decoder = document_decoder(PREVIEW_DECODE_THREADS, grain, selection)
            .map_err(|error| decode_failed(&error))?;
        Ok(Self {
            reader: TemporalUnitReader::with_max_unit_bytes(BufReader::new(reader), MAX_UNIT_BYTES),
            decoder,
            next: 0,
            sent: false,
            ended: false,
        })
    }

    fn next(&mut self, cancelled: &dyn Fn() -> bool) -> Result<Option<(u64, Held)>, Refusal> {
        let unsupported = |message: String| Refusal::new(AnalysisFailure::Unsupported, message);
        loop {
            if cancelled() {
                return Err(cancelled_read());
            }
            // Every picture of the units sent so far, before another unit is read.
            if self.sent {
                if let Some(picture) = self
                    .decoder
                    .wait_picture()
                    .map_err(|error| decode_failed(&error))?
                {
                    let at = self.next;
                    self.next += 1;
                    return Ok(Some((at, Held::Picture(Box::new(picture)))));
                }
                self.sent = false;
            }
            if self.ended {
                return Ok(None);
            }
            self.sent = true;
            let Some(unit) = self.reader.next_temporal_unit().map_err(|error| {
                if cancelled() {
                    cancelled_read()
                } else {
                    unsupported(format!("Cannot read the stream. {error}"))
                }
            })?
            else {
                if let Some(warning) = self.reader.ivf_warning() {
                    return Err(unsupported(format!(
                        "The IVF file ends inside a record. ({})",
                        warning.rule_id()
                    )));
                }
                self.decoder.drain();
                self.ended = true;
                continue;
            };
            let sent = self
                .decoder
                .send_data(unit.bytes, DataProps::default())
                .map_err(|error| decode_failed(&error))?;
            if sent != SendStatus::Accepted {
                return Err(unsupported(
                    "The decoder refused a temporal unit.".to_owned(),
                ));
            }
        }
    }
}

fn decode_failed(error: &splot_decode::DecodeError) -> Refusal {
    Refusal::new(
        AnalysisFailure::Unsupported,
        format!("Cannot decode the stream. {error}"),
    )
}

#[cfg(test)]
mod tests;
