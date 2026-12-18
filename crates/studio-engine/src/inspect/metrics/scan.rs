// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Scans the native samples of a verified comparison in mapping order.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::MetricRequest;
use studio_domain::compare::scan::{
    Mismatch, SCAN_SCHEMA, ScanEnd, ScanOutcome, ScanRequest, ScanResult,
};
use studio_domain::compare::{ComparisonSession, Side, SideFiles};
use studio_domain::preview::{SamplePlane, SamplePoint};
use studio_domain::protocol::Event;

use super::super::{PROGRESS_INTERVAL, Pending, Shared, compare::read_facts};
use super::{Refusal, changed, read_pairs, resolved, retargeted};
use crate::picture::Frame;
use crate::source;
use crate::stream::document_limits;

pub(super) fn work<W: Write>(shared: &Shared<W>, id: u64, request: &ScanRequest) {
    let operation = Pending::CompareScan(id);
    let stop = shared.ledger().flag(operation).cloned().unwrap_or_default();
    let cancelled = || shared.stopped() || stop.load(Ordering::Relaxed);
    let (result, files) = replay(
        request,
        &cancelled,
        &stop,
        &mut |scanned_pairs, scanned_samples| {
            shared.send(
                id,
                Event::CompareScanProgress {
                    scanned_pairs,
                    scanned_samples,
                },
            );
        },
    );
    let mut ledger = shared.ledger();
    let end = if ledger.is_cancelled(operation) {
        ScanEnd::Cancelled
    } else {
        match result {
            Ok(result) => ScanEnd::Verified {
                result: Box::new(result),
            },
            Err(Refusal { code, message, .. }) => ScanEnd::Failed { code, message },
        }
    };
    ledger.settle(operation);
    if !shared.stopped() {
        shared.send(id, Event::CompareScanned { end, files });
    }
}

pub(crate) fn replay(
    request: &ScanRequest,
    cancelled: &dyn Fn() -> bool,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> (Result<ScanResult, Refusal>, SideFiles) {
    let (read, files) = resolved(&request.metrics);
    let result = scan(request, &read, cancelled, stop, progress);
    let now = retargeted(&request.metrics, &files);
    at_end(result, files, now)
}

/// The end of a scan that read `files`, when its paths name `now` at its
/// end (see [`retargeted`]). A result or a failure is then of files that
/// the paths no longer name: the scan ends as a change that names the files
/// at the paths now. A stop stays a stop.
fn at_end(
    result: Result<ScanResult, Refusal>,
    files: SideFiles,
    now: Option<SideFiles>,
) -> (Result<ScanResult, Refusal>, SideFiles) {
    let stopped = result
        .as_ref()
        .is_err_and(|refusal| refusal.code == AnalysisFailure::Cancelled);
    match now {
        Some(now) if !stopped => (
            Err(Refusal::new(
                AnalysisFailure::SourceChanged,
                source::RETARGETED,
            )),
            now,
        ),
        _ => (result, files),
    }
}

/// Scans `request`. `read` is the measurement of `request` with the paths
/// resolved, as [`resolved`] gives it: read the files through it only.
fn scan(
    request: &ScanRequest,
    read: &MetricRequest,
    cancelled: &dyn Fn() -> bool,
    stop: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<ScanResult, Refusal> {
    let invalid = |message: &str| Refusal::new(AnalysisFailure::InvalidRequest, message);
    let refused = |error: studio_domain::compare::metrics::MetricRefusal| {
        Refusal::new(AnalysisFailure::Unsupported, error.to_string())
    };
    request.validate().map_err(invalid)?;
    let metrics = &request.metrics;
    let identity = &metrics.identity;
    let codec_revision = env!("SPLOT_CODEC_REVISION");
    if codec_revision != identity.codec_revision {
        return Err(invalid(
            "Another codec revision read this comparison. Read both files again.",
        ));
    }
    if cancelled() {
        return Err(stopped());
    }

    // Rebuild the mapping from the files. A structurally valid mapping from
    // the caller could still omit outputs or select the wrong pairs.
    let mut verifying = |_, _| progress(0, 0);
    let a = read_facts(
        &read.identity.a.input,
        document_limits(),
        cancelled,
        &mut verifying,
    )?;
    if matches!(
        identity.a.input,
        studio_domain::compare::DescribeInput::Source { .. }
    ) && a.digest.is_none()
    {
        return Err(refused(
            studio_domain::compare::metrics::MetricRefusal::UnverifiedSource,
        ));
    }
    let b = if read.identity.b.input == read.identity.a.input {
        a.clone()
    } else {
        read_facts(
            &read.identity.b.input,
            document_limits(),
            cancelled,
            &mut verifying,
        )?
    };
    for (side, expected, found) in [(Side::A, &identity.a, &a), (Side::B, &identity.b, &b)] {
        if expected.fingerprint != found.fingerprint || expected.digest != found.digest {
            return Err(changed(side));
        }
    }
    let session = ComparisonSession::resolve(request.setup.clone(), codec_revision.into(), a, b)
        .map_err(|error| Refusal::new(AnalysisFailure::Unsupported, error.to_string()))?;
    if ScanRequest::of(&session).map_err(refused)?.metrics != *metrics {
        return Err(invalid(
            "The current comparison does not match the scan request.",
        ));
    }

    let mut scanned_samples = 0;
    let per_pair = metrics.format.plane_samples().iter().sum::<u64>();
    let mut first = None;
    let mut reported = Instant::now();
    // A cancelled scan never publishes evidence. It can stop hashing too.
    read_pairs(
        read,
        session.a.y4m_header_proof,
        cancelled,
        cancelled,
        stop,
        &mut |ordinals, a, b| {
            first = first_sample(a, b, ordinals, cancelled, &mut scanned_samples)?;
            if reported.elapsed() >= PROGRESS_INTERVAL {
                progress(scanned_samples / per_pair, scanned_samples);
                reported = Instant::now();
            }
            Ok(first.is_none())
        },
    )??;
    let outcome = match first {
        Some(sample) => ScanOutcome::FirstMismatch { sample },
        None if metrics.coverage.only_a != 0 || metrics.coverage.only_b != 0 => {
            ScanOutcome::Unmatched
        }
        None => ScanOutcome::NoMismatch,
    };
    let result = ScanResult {
        schema: SCAN_SCHEMA,
        identity: identity.clone(),
        format: metrics.format,
        coverage: metrics.coverage,
        scanned_pairs: scanned_samples / per_pair,
        scanned_samples,
        outcome,
    };
    if !result.applies(request) {
        return Err(invalid("The scan result does not match the request."));
    }
    Ok(result)
}

fn stopped() -> Refusal {
    Refusal::new(AnalysisFailure::Cancelled, "The scan stopped.")
}

fn first_sample(
    a: &Frame<'_>,
    b: &Frame<'_>,
    (output_a, output_b): (u64, u64),
    cancelled: &dyn Fn() -> bool,
    scanned: &mut u64,
) -> Result<Option<Mismatch>, Refusal> {
    let invalid = || {
        Refusal::new(
            AnalysisFailure::Unsupported,
            "The picture sample planes do not match.",
        )
    };
    for plane in [SamplePlane::Y, SamplePlane::U, SamplePlane::V] {
        let (a, b) = match (a.plane(plane), b.plane(plane)) {
            (Some(a), Some(b)) if a.size() == b.size() => (a, b),
            (None, None) => continue,
            _ => return Err(invalid()),
        };
        let (w, h) = a.size();
        let (w, h) = (
            u32::try_from(w).map_err(|_| invalid())?,
            u32::try_from(h).map_err(|_| invalid())?,
        );
        for y in 0..h {
            if cancelled() {
                return Err(stopped());
            }
            for x in 0..w {
                let left = a.sample(x, y).ok_or_else(invalid)?;
                let right = b.sample(x, y).ok_or_else(invalid)?;
                *scanned += 1;
                if left != right {
                    return Ok(Some(Mismatch {
                        output_a,
                        output_b,
                        point: SamplePoint { plane, x, y },
                        a: left,
                        b: right,
                        delta: i32::from(right) - i32::from(left),
                    }));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #387: a scan that fails while a path moves to another file ends as a
    /// change that names the file at the path now. A stop stays a stop.
    #[test]
    fn a_failed_scan_of_a_moved_path_names_the_file_at_the_path_now() {
        let path = |name: &str| Some(studio_domain::job::WirePath::Utf8(name.into()));
        let read = [path("/media/a"), path("/media/b")];
        let now = [path("/media/a"), path("/media/c")];
        let failure = || Err(Refusal::new(AnalysisFailure::Io, "Cannot read."));
        let (result, files) = at_end(failure(), read.clone(), Some(now.clone()));
        assert_eq!(
            result.err().map(|refusal| refusal.code),
            Some(AnalysisFailure::SourceChanged)
        );
        assert_eq!(files, now);
        let (result, files) = at_end(failure(), read.clone(), None);
        assert_eq!(
            result.err().map(|refusal| refusal.code),
            Some(AnalysisFailure::Io)
        );
        assert_eq!(files, read);
        let stop = Err(Refusal::new(AnalysisFailure::Cancelled, "Stopped."));
        let (result, files) = at_end(stop, read.clone(), Some(now));
        assert_eq!(
            result.err().map(|refusal| refusal.code),
            Some(AnalysisFailure::Cancelled)
        );
        assert_eq!(files, read);
    }

    #[test]
    fn an_active_scan_stops_when_verification_checks_for_cancellation()
    -> Result<(), Box<dyn std::error::Error>> {
        let request = super::super::tests::scan_request()?;
        let stop = AtomicBool::new(false);
        // The entry check sees false. The next check sees the cancellation.
        let result = scan(
            &request,
            &request.metrics,
            &|| stop.swap(true, Ordering::Relaxed),
            &stop,
            &mut |_, _| {},
        );
        assert_eq!(
            result.err().map(|error| error.code),
            Some(AnalysisFailure::Cancelled)
        );
        Ok(())
    }

    #[test]
    fn sample_order_includes_the_first_and_last_native_samples() -> Result<(), String> {
        let sizes = [(5, 3), (3, 2), (3, 2)];
        let a = [vec![64; 15], vec![512; 6], vec![512; 6]];
        let mut b = a.clone();
        b[2][5] -= 1;
        for (want, scanned, delta) in [
            (
                SamplePoint {
                    plane: SamplePlane::V,
                    x: 2,
                    y: 1,
                },
                27,
                -1,
            ),
            (
                SamplePoint {
                    plane: SamplePlane::Y,
                    x: 0,
                    y: 0,
                },
                1,
                1,
            ),
        ] {
            let frame_a = Frame::packed(&a, sizes, 10).ok_or("Expected frame A.")?;
            let frame_b = Frame::packed(&b, sizes, 10).ok_or("Expected frame B.")?;
            let mut count = 0;
            let sample = first_sample(&frame_a, &frame_b, (2, 5), &|| false, &mut count)
                .map_err(|error| error.message)?
                .ok_or("Expected a mismatch.")?;
            assert_eq!((sample.point, count, sample.delta), (want, scanned, delta));
            b[0][0] = 65;
        }
        Ok(())
    }
}
