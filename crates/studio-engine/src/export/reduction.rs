// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Check the same predicate twice in memory. Jobs repeats this search before writing.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use splot_encode::extraction::{DiagnosticPrefixes, extract_output};
use studio_domain::analysis::{Framing, SourceDigest};
use studio_domain::compare::{DescribeInput, Side, scan::ScanOutcome};
use studio_domain::export::ExportStage;
use studio_domain::job::FailureCode;
use studio_domain::reduction::{MAX_ATTEMPTS, Predicate, ReductionPreview, ReductionRequest};
use studio_domain::validation::{ValidationSettings, ValidationSummary};

use super::{Source, extraction::Clip, unsupported};
use crate::inspect::{extraction, replay_scan, validation};
use crate::job::Stop;
use crate::output::ExportControl;

const TIME: Duration = Duration::from_secs(60);
const REPORT_BYTES: usize = 1 << 20;
const UNSTABLE: &str = "The checks gave different results. Studio cannot verify this failure.";
const LOST: &str = "The source no longer shows the selected failure. Check it again.";

pub(super) fn check_request(request: &ReductionRequest) -> Result<(), Stop> {
    if !request.supported() || request.codec_revision != env!("SPLOT_CODEC_REVISION") {
        return Err(unsupported(
            "Check the source, codec and failure settings again.",
        ));
    }
    Ok(())
}

pub(crate) fn preview(
    request: &ReductionRequest,
    stop: &AtomicBool,
    stopped: &dyn Fn() -> bool,
) -> Result<ReductionPreview, Stop> {
    let start = Instant::now();
    if stopped() || stop.load(Ordering::Relaxed) {
        return Err(Stop::Cancelled);
    }
    check_request(request)?;
    let mut source = Source::open(&request.source, crate::source::open_verified)?;
    let (preview, _) = search(&mut source, request, stop, stopped, start)?;
    Ok(preview)
}

pub(super) fn recheck(
    source: &mut Source<'_>,
    request: &ReductionRequest,
    approved: &ReductionPreview,
    control: &dyn ExportControl,
) -> Result<Clip, Stop> {
    control.stage(ExportStage::Decoding);
    let (current, clip) = search(
        source,
        request,
        &control.cancel_flag(),
        &|| control.cancelled(),
        Instant::now(),
    )?;
    control.stage(ExportStage::Verifying);
    if &current != approved {
        return Err(failed("The smaller case changed. Check the preview again."));
    }
    Ok(clip)
}

fn failed(message: impl Into<String>) -> Stop {
    Stop::failed(FailureCode::VerificationFailed, message)
}

fn search(
    source: &mut Source<'_>,
    request: &ReductionRequest,
    stop: &AtomicBool,
    stopped: &dyn Fn() -> bool,
    start: Instant,
) -> Result<(ReductionPreview, Clip), Stop> {
    let cancelled = || stopped() || stop.load(Ordering::Relaxed);
    let expired = || cancelled() || start.elapsed() >= TIME;
    let result = (|| {
        if let Predicate::Difference { scan, side, .. } = &request.predicate {
            let identity = &scan.metrics.identity;
            source.hold_comparison(match side {
                Side::A => &identity.b,
                Side::B => &identity.a,
            })?;
        }
        let input = source.extraction_bytes(&expired)?;
        if input.starts_with(b"DKIF") != (request.source.framing == Framing::Ivf) {
            return Err(failed("The framing changed. Open the source again."));
        }
        let case = confirm(|| reduce(request, &input, stop, &expired), &expired)?;
        let Case {
            preview,
            bytes,
            original,
            reduced,
            signature,
            decoded,
        } = case;
        if !preview.matches(request) {
            return Err(failed("The case does not match the selected unit."));
        }
        let count = preview.last - preview.first + 1;
        let json = serde_json::to_vec_pretty(&json!({
            "schema":"splot-reproducer-v1",
            "source":request.source.digest, "framing":request.source.framing,
            "codec_revision":request.codec_revision, "predicate":signature,
            "source_validation":original, "case_validation":reduced,
            "mapping":preview, "case_target":preview.target - preview.first,
            "case_first":0, "retained_units":count, "accepted":1,
            "repetitions":2, "minimality":"unknown",
            "limits":{"candidates_per_pass":MAX_ATTEMPTS, "seconds":TIME.as_secs(),
                "media_bytes":splot_decode::extraction::MAX_SOURCE_BYTES, "report_bytes":REPORT_BYTES},
        })).map_err(|e|unsupported(e.to_string()))?;
        if json.len() > REPORT_BYTES {
            return Err(Stop::failed(
                FailureCode::TooLarge,
                "The mapping exceeds 1 MiB.",
            ));
        }
        Ok((
            preview,
            Clip {
                bytes,
                json,
                count,
                decoded,
            },
        ))
    })();
    if result.is_ok() {
        source.check_at_end(cancelled())?;
    }
    if cancelled() {
        return Err(Stop::Cancelled);
    }
    if start.elapsed() >= TIME {
        return Err(Stop::failed(
            FailureCode::TooLarge,
            "The search exceeded 60 seconds. Studio accepted no case.",
        ));
    }
    result
}

fn confirm(
    mut check: impl FnMut() -> Result<Case, Stop>,
    expired: &dyn Fn() -> bool,
) -> Result<Case, Stop> {
    let first = check()?;
    if expired() {
        return Err(Stop::Cancelled);
    }
    match check() {
        Ok(second) if first == second => Ok(second),
        Err(Stop::Cancelled) => Err(Stop::Cancelled),
        _ => Err(failed(UNSTABLE)),
    }
}

#[derive(PartialEq)]
struct Case {
    preview: ReductionPreview,
    bytes: Vec<u8>,
    original: ValidationSummary,
    reduced: ValidationSummary,
    signature: Value,
    decoded: u64,
}

fn validate(
    mut bytes: &[u8],
    predicate: &Predicate,
    cancelled: &dyn Fn() -> bool,
) -> Result<(ValidationSummary, SourceDigest, bool), Stop> {
    let strict = matches!(predicate, Predicate::Diagnostic { strict: true, .. });
    let settings = ValidationSettings {
        strict,
        ..Default::default()
    };
    let (result, digest) = validation::validate(&mut bytes, &settings, cancelled)
        .map_err(|e| unsupported(e.message))?;
    if !bytes.is_empty() || !result.summary.complete() {
        return Err(failed(
            "Validation stopped early. Studio cannot verify this case.",
        ));
    }
    let matches = match predicate {
        Predicate::Diagnostic { finding, .. } => {
            result.summary.policy_failed() && result.findings.contains(finding)
        }
        Predicate::Difference { .. } if result.summary.policy_failed() => {
            return Err(failed(
                "Validation found errors. The source and the smaller case must pass validation for a mismatch.",
            ));
        }
        Predicate::Difference { .. } => true,
    };
    Ok((result.summary, digest, matches))
}

fn reduce(
    request: &ReductionRequest,
    input: &[u8],
    stop: &AtomicBool,
    cancelled: &dyn Fn() -> bool,
) -> Result<Case, Stop> {
    let predicate = &request.predicate;
    let (original, digest, matched) = validate(input, predicate, cancelled)?;
    if digest != request.source.digest || !matched {
        return Err(failed(LOST));
    }
    match predicate {
        Predicate::Diagnostic { finding, .. } => {
            prefixes(input, predicate, finding, original, cancelled)
        }
        Predicate::Difference {
            scan,
            side,
            sample,
            coded_offset,
        } => {
            let verified = replay_scan(scan, cancelled, stop, &mut |_, _| {})
                .0
                .map_err(|e| failed(e.message))?;
            if verified.outcome != (ScanOutcome::FirstMismatch { sample: *sample }) {
                return Err(failed(LOST));
            }
            let result = extract_output(input, *coded_offset, extraction::limits(), cancelled)
                .map_err(|e| failed(e.to_string()))?;
            if result.bytes.len() >= input.len() {
                return Err(failed(
                    "The target needs the entire stream. Studio accepted no smaller case.",
                ));
            }
            let (reduced, digest, _) = validate(&result.bytes, predicate, cancelled)?;
            let point = sample.point;
            let value = crate::stream::frame(&result.output.target)
                .and_then(|frame| frame.plane(point.plane)?.sample(point.x, point.y));
            let (target, expected) = match side {
                Side::A => (sample.output_a, sample.a),
                Side::B => (sample.output_b, sample.b),
            };
            let old = result.source.units.last().ok_or_else(|| failed(LOST))?;
            let new = result.output.units.last().ok_or_else(|| failed(LOST))?;
            let first = result.source.verified_start as u64;
            if old.index as u64 != target
                || new.index as u64 + first != target
                || value != Some(expected)
            {
                return Err(failed(
                    "Tried 1 case. The mapped sample did not pass verification. Accepted 0.",
                ));
            }
            let identity = verified.identity;
            let settings = |input: &DescribeInput| match input {
                DescribeInput::Stream { selection, .. } => json!({"stream":selection}),
                DescribeInput::Reference { reference } => {
                    json!({"reference":reference.format, "grain":reference.grain})
                }
                DescribeInput::Source { source } => json!({"source_stream":source.video_stream}),
            };
            Ok(Case {
                preview: ReductionPreview {
                    digest,
                    first,
                    last: target,
                    target,
                    attempted: 1,
                },
                bytes: result.bytes,
                original,
                reduced,
                decoded: result.source.units.len() as u64,
                signature: json!({"kind":"native_sample_mismatch", "side":side, "sample":sample,
                    "source_coded_offset":coded_offset, "case_coded_offset":new.coded,
                    "a_settings":settings(&identity.a.input), "b_settings":settings(&identity.b.input),
                    "a":identity.a.digest,"b":identity.b.digest, "grain":identity.grain, "alignment":identity.basis,
                    "format":verified.format,"policy":"verified_independent_start", "selection":"default",
                    "source_pts":old.pts,"case_pts":new.pts}),
            })
        }
    }
}

fn prefixes(
    input: &[u8],
    predicate: &Predicate,
    finding: &studio_domain::validation::Finding,
    original: ValidationSummary,
    cancelled: &dyn Fn() -> bool,
) -> Result<Case, Stop> {
    let at = finding
        .file_offset
        .ok_or_else(|| unsupported("Select an error with a file offset."))?;
    let prefixes = DiagnosticPrefixes::new(input, at, cancelled)
        .map_err(|e| unsupported(e.to_string()))?
        .ok_or_else(|| unsupported("Select an error inside a complete temporal unit."))?;
    let target = prefixes.target_unit() as u64;
    let mut attempted = 0;
    for candidate in prefixes.candidates().take(MAX_ATTEMPTS as usize) {
        if cancelled() {
            return Err(Stop::Cancelled);
        }
        let bytes = candidate.map_err(|e| unsupported(e.to_string()))?;
        attempted += 1;
        let (reduced, digest, matched) = validate(&bytes, predicate, cancelled)?;
        if matched {
            return Ok(Case {
                preview: ReductionPreview {
                    digest,
                    first: 0,
                    last: target + u64::from(attempted) - 1,
                    target,
                    attempted,
                },
                bytes,
                original,
                reduced,
                decoded: 0,
                signature: json!({"kind":"deliberately_malformed", "rule_id":finding.rule_id,
                            "severity":finding.severity,"file_offset":at,"bit_offset":finding.bit_offset,
                            "spec_section":finding.spec_section,
                            "source_units":prefixes.unit_count(), "policy":"retain_all_earlier_units"}),
            });
        }
    }
    Err(failed(format!(
        "Tried {attempted} of {} shorter prefixes (limit {MAX_ATTEMPTS}). None retained this error. Accepted 0.",
        prefixes.candidates().len()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losing_the_error_on_replay_or_stopping_between_passes_never_confirms_a_case()
    -> Result<(), Stop> {
        let input = &[1, 8, 2, 8, 0, 1, 8][..];
        let (report, _) =
            validation::validate(&mut &input[..], &ValidationSettings::default(), &|| false)
                .map_err(|e| failed(e.message))?;
        let finding = report
            .findings
            .into_iter()
            .find(|f| f.rule_id == "trailing-bits/missing-one-bit")
            .ok_or_else(|| failed(LOST))?;
        let predicate = Predicate::Diagnostic {
            finding: finding.clone(),
            strict: false,
        };
        let check = |bytes: &[u8]| {
            let (summary, _, matched) = validate(bytes, &predicate, &|| false)?;
            if !matched {
                return Err(failed(LOST));
            }
            prefixes(bytes, &predicate, &finding, summary, &|| false)
        };
        for changed in [0x80, 0xc0] {
            let mut next = input.to_vec();
            let result = confirm(
                || {
                    let case = check(&next);
                    next[4] = changed;
                    case
                },
                &|| false,
            );
            assert!(matches!(result,Err(Stop::Failed(f)) if f.message==UNSTABLE));
        }
        assert!(matches!(
            confirm(|| check(input), &|| true),
            Err(Stop::Cancelled)
        ));
        Ok(())
    }
}
