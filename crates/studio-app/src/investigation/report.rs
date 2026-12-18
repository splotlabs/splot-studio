// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The investigation report: plain text for people, made from what this
//! session read.
//!
//! The report says for each stream, comparison and bookmark if Studio
//! verified it in this session, if its file is missing or changed, or if an
//! analysis was not computed. A quality measurement is complete, partial,
//! in progress, interrupted, not applicable to the comparison now, or not
//! computed. The report names a file by its file name only and includes no media and no
//! engine message, because a message can hold a path. Each heading and each list number starts in the first column. All
//! other lines are indented, and text from the user or from a file is
//! cleaned of line breaks, so such text cannot make a heading.

use std::fmt::Write as _;
use std::path::Path;

use studio_domain::analysis::{DocumentSummary, ScanOutcome};
use studio_domain::compare::metrics::{MetricEnd, MetricRange, Scores};
use studio_domain::compare::scan::{ScanOutcome as DifferenceOutcome, ScanRequest, ScanResult};
use studio_domain::compare::{AlignmentBasis, ComparisonSession};
use studio_domain::preview::GrainPolicy;

use super::offline::{redact, redact_notes};
use super::{
    Bookmark, MAX_LABEL, MAX_NOTES, Record, Target, VERSION, clean, document_of, mismatch_location,
    trace_of,
};
use crate::analysis::{Analysis, Document, Phase};
use crate::compare::{Compare, Status};
use crate::decisions::Decisions;
use crate::metrics::{Metrics, Phase as Measuring};
use crate::present::analysis::{offset, summary_line};
use crate::present::compare as compare_text;
use crate::present::metrics as compare_metrics;

/// Who made the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provenance<'a> {
    /// The version of Studio.
    pub app_version: &'a str,
    /// The Splot revision of the engine, when it has answered.
    pub codec_revision: Option<&'a str>,
}

/// What this session verified about the shown pair.
#[derive(Debug, Clone, Copy, Default)]
pub struct Verified<'a> {
    /// A file of the shown pair changed after the last read that verified it.
    pub files_changed: bool,
    /// The first-difference result. Supply it only from a worker result
    /// verified in this session.
    pub difference: Option<&'a ScanResult>,
    /// Native values only after a new comparison of both complete documents.
    pub canvases: Option<(
        &'a super::CanvasPair,
        &'a [studio_domain::compare::canvas::CanvasReading; 2],
    )>,
}

/// A file name that is safe to print. Never a folder.
fn name(path: &Path) -> String {
    path.file_name().map_or_else(
        || "(no file name)".to_owned(),
        |name| redact_notes(&clean(&name.to_string_lossy(), MAX_LABEL, false)),
    )
}

fn structure(summary: &DocumentSummary) -> String {
    let read = match &summary.outcome {
        ScanOutcome::Scanning => "The read is in progress.".to_owned(),
        ScanOutcome::Complete => "Complete read.".to_owned(),
        ScanOutcome::Damaged { .. } => "Complete read. Some regions did not parse.".to_owned(),
        ScanOutcome::Stopped { problem } => format!(
            "Partial read. The read stopped at byte {}.",
            offset(problem.offset)
        ),
    };
    format!("{} {read}", summary_line(summary))
}

fn validation(doc: &Document) -> String {
    let evidence = &doc.evidence;
    match &evidence.validation {
        _ if evidence.running.is_some() => "in progress.".to_owned(),
        None => "not computed.".to_owned(),
        Some((_, report)) => {
            let complete = report.complete();
            let model = report
                .buffer
                .as_ref()
                .map_or_else(String::new, |c| format!(" {}", c.description()));
            format!(
                "{} {} errors, {} warnings, {} notes in {} checked OBUs. Specification {}, \
                 codec {}.{model}",
                if complete {
                    "complete."
                } else {
                    "partial. The checks did not cover the whole stream."
                },
                report.errors,
                report.warnings,
                report.info,
                report.checked_obus,
                clean(&report.spec_revision, MAX_LABEL, false),
                clean(&report.codec_revision, MAX_LABEL, false),
            )
        }
    }
}

fn stream(text: &mut String, doc: &Document) {
    let recorded = || {
        doc.restore().and_then(|view| view.digest).map_or_else(
            || "No SHA-256 is recorded.".to_owned(),
            |digest| {
                format!(
                    "Recorded SHA-256 {}, {} bytes.",
                    clean(&digest.sha256, 64, false),
                    digest.bytes
                )
            },
        )
    };
    let identity = match (doc.phase(), doc.digest()) {
        (Phase::Open(_), Some(digest)) => format!(
            "verified in this session. SHA-256 {}, {} bytes.",
            digest.sha256, digest.bytes
        ),
        (Phase::Open(_), None) => {
            "not verified. Studio did not hash the whole file in this session.".to_owned()
        }
        (Phase::Missing, _) => format!("not verified. The file is missing. {}", recorded()),
        (Phase::Changed { .. }, _) => format!(
            "not verified. The file with this name is not the file of the investigation. {}",
            recorded()
        ),
        (Phase::Failed { .. }, _) => {
            format!("not verified. The read did not succeed. {}", recorded())
        }
        (Phase::Unread | Phase::Opening | Phase::Cancelling, _) => {
            format!(
                "not verified. The file is not read in this session. {}",
                recorded()
            )
        }
    };
    let _ = writeln!(text, "    Identity: {identity}");
    if let Some(summary) = doc.summary() {
        let _ = writeln!(text, "    Structure: {}", structure(summary));
        let _ = writeln!(text, "    Validation: {}", validation(doc));
    } else {
        let _ = writeln!(text, "    Structure: not computed.");
        let _ = writeln!(text, "    Validation: not computed.");
    }
}

/// The state of an ended measurement of `measured` of `total` pairs.
fn ended(end: &MetricEnd, measured: u64, total: &str) -> String {
    match end {
        MetricEnd::Complete => format!("complete. Measured {total}."),
        MetricEnd::Cancelled => {
            format!("partial. The user stopped the measurement after {measured} of {total}.")
        }
        // The message of the engine can hold a path. It is not reported.
        MetricEnd::Failed { .. } => {
            format!("partial. The measurement failed after {measured} of {total}.")
        }
    }
}

/// The quality measurement of the ready comparison `session`: its state,
/// and the range, coverage, scope and aggregate of the measured pairs.
fn measurement(text: &mut String, session: &ComparisonSession, metrics: &Metrics) {
    let identity = session.identity();
    let not_applicable = "Metrics: not applicable. The files, the codec, the film grain policy \
                          or the alignment changed after the measurement. Measure again.";
    let (state, request, scores, structural, vmaf, vmaf_runtime, end) =
        match (metrics.measurement(), metrics.saved()) {
            (Some(m), _) if identity.as_ref() == Some(&m.request().identity) => {
                let request = m.request();
                let measured = m.rows().len() as u64;
                let total = compare_metrics::pairs(request.coverage.pairs);
                let state = match m.phase() {
                    Measuring::Running | Measuring::Stopping => format!(
                        "in progress. {measured} of {total} are measured in this session. These \
                     values are not a result."
                    ),
                    Measuring::Ended(end) => {
                        format!("{} Measured in this session.", ended(end, measured, &total))
                    }
                    // It keeps no row, so no Scope and no Aggregate line follows.
                    Measuring::Interrupted(_) => format!(
                        "interrupted. The engine did not end the measurement. {}",
                        compare_metrics::UNCHECKED
                    ),
                };
                (
                    state,
                    request,
                    Scores::of(m.rows(), &request.format),
                    m.structural_scores(),
                    m.vmaf_scores(),
                    m.vmaf_runtime(),
                    m.end(),
                )
            }
            (None, Some(saved)) if saved.applies_to(identity.as_ref()) => {
                let total = compare_metrics::pairs(saved.request.coverage.pairs);
                let state = format!(
                    "{} Saved measurement. It applies: the files, the codec, the film grain policy \
                 and the alignment are the same. Studio did not measure it in this session.",
                    ended(&saved.end, saved.measured, &total)
                );
                (
                    state,
                    &saved.request,
                    saved.scores(),
                    saved.structural,
                    saved.vmaf,
                    saved.vmaf_runtime.as_ref(),
                    Some(&saved.end),
                )
            }
            (None, None) => {
                let _ = writeln!(text, "    Metrics: not computed.");
                return;
            }
            // A measurement of another identity.
            _ => {
                let _ = writeln!(text, "    {not_applicable}");
                return;
            }
        };
    let _ = writeln!(text, "    Metrics: {state}");
    let range = match request.range {
        MetricRange::All => "all rows of the alignment.".to_owned(),
        MetricRange::Rows { first, last } => format!("rows {first} to {last} of the alignment."),
    };
    let _ = writeln!(text, "    Range: {range}");
    let coverage = request.coverage;
    let _ = writeln!(
        text,
        "    Coverage: {} rows. {} matched pairs. {} outputs of side A and {} of side B have no \
         match. {} rows are outside the range.",
        coverage.rows, coverage.pairs, coverage.only_a, coverage.only_b, coverage.outside
    );
    if scores.pairs > 0 {
        let (scope, _) = compare_metrics::scope_text(request, scores.pairs, end);
        let _ = writeln!(text, "    Scope: {scope}");
        let vmaf_agg = request.vmaf.map(|req| req.model).zip(vmaf);
        for line in compare_metrics::aggregate(&scores, &request.format, structural, vmaf_agg) {
            let _ = writeln!(text, "    Aggregate. {}", line.label);
        }
    }
    for line in compare_metrics::policy_lines(request, vmaf_runtime) {
        let _ = writeln!(text, "    Policy: {line}");
    }
    if let Some(metric) = request.structural {
        let policy = metric.policy(&request.format);
        let _ = writeln!(
            text,
            "    Method: {}
    Reference: {}",
            policy.method, policy.reference
        );
    }
}

fn comparison(text: &mut String, compare: &Compare, metrics: &Metrics, changed: bool) {
    let mut view = compare_text::view(compare);
    // The status of a pending read can include a private path.
    view.notice.clear();
    // The exact values of a side are its digest and its path.
    for side in [&mut view.a, &mut view.b] {
        side.exact.retain(|value| value.starts_with("SHA-256 "));
        side.name = redact_notes(&clean(&side.name, MAX_LABEL, false));
    }
    match compare.status() {
        Status::Empty(_) => {
            let _ = writeln!(text, "    No comparison is open.");
        }
        Status::Ready(session) if !changed => {
            let _ = writeln!(text, "    Read and verified in this session.");
            for line in compare_text::summary(&view).lines() {
                let _ = writeln!(
                    text,
                    "    {}",
                    redact(&clean(line, MAX_NOTES, false), false)
                );
            }
            measurement(text, session, metrics);
        }
        status => {
            let _ = writeln!(text, "    Side A: {}", view.a.name);
            let _ = writeln!(text, "    Side B: {}", view.b.name);
            let _ = writeln!(
                text,
                "    {}",
                match status {
                    Status::Failed { .. } =>
                        "Not verified. Studio cannot compare this pair in this session.",
                    Status::Ready(_) =>
                        "Not verified. A file changed after Studio read it. Read the pair again.",
                    _ => "Not verified. The pair is not read in this session.",
                }
            );
            if changed {
                let _ = writeln!(
                    text,
                    "    Sample comparison, alignment and metrics: not verified. They apply \
                     again after Studio reads the pair again."
                );
            } else if metrics.saved().is_some() {
                let _ = writeln!(text, "    Sample comparison and alignment: not computed.");
                let _ = writeln!(
                    text,
                    "    Metrics: not verified. A saved measurement applies only after Studio \
                     reads the pair again."
                );
            } else {
                let _ = writeln!(
                    text,
                    "    Sample comparison, alignment and metrics: not computed."
                );
            }
        }
    }
}

fn first_difference(text: &mut String, result: &ScanResult) {
    match &result.outcome {
        DifferenceOutcome::FirstMismatch { sample } => {
            let _ = writeln!(
                text,
                "    First observed differing sample. Output A {}, output B {} (zero-based). Plane {:?} ({}, {}).",
                sample.output_a,
                sample.output_b,
                sample.point.plane,
                sample.point.x,
                sample.point.y,
            );
            let _ = writeln!(
                text,
                "    A {}. B {}. Delta (B minus A) {:+}.",
                sample.a, sample.b, sample.delta,
            );
        }
        DifferenceOutcome::NoMismatch => {
            let _ = writeln!(text, "    No difference in the verified scope.");
        }
        DifferenceOutcome::Unmatched => {
            let _ = writeln!(
                text,
                "    No difference in the matched pairs. The scope includes unmatched outputs.",
            );
        }
    }
    if let Some(note) = result.causal_note() {
        let _ = writeln!(text, "    {note}");
    }
    let coverage = result.coverage;
    let _ = writeln!(
        text,
        "    Verified scan compared {} sample pairs and completed {} of {} matched output pairs.",
        result.scanned_samples, result.scanned_pairs, coverage.pairs,
    );
    let _ = writeln!(
        text,
        "    Scope includes {} rows, {} outputs only in A and {} outputs only in B. {} rows are outside the scope.",
        coverage.rows, coverage.only_a, coverage.only_b, coverage.outside,
    );
    let alignment = match result.identity.basis {
        AlignmentBasis::Provenance => "verified encode source".to_owned(),
        AlignmentBasis::Timestamps => "equal presentation timestamps".to_owned(),
        AlignmentBasis::AssumedOffset { offset } => format!("assumed output offset {offset:+}"),
    };
    let grain = match result.identity.grain {
        GrainPolicy::Apply => "apply signaled film grain",
        GrainPolicy::Skip => "skip film grain",
    };
    let _ = writeln!(
        text,
        "    Alignment: {alignment}. Film grain policy: {grain}."
    );
}

fn bookmark(
    text: &mut String,
    analysis: &Analysis,
    decisions: &Decisions,
    verified: Option<&ScanResult>,
    canvases: Option<&super::CanvasPair>,
    bookmark: &Bookmark,
) {
    let (name, element) = bookmark.target.labels();
    let (name, element) = (
        redact_notes(&clean(name, MAX_LABEL, false)),
        redact_notes(&clean(element.unwrap_or_default(), MAX_LABEL, false)),
    );
    let evidence = match &bookmark.target {
        Target::Stream {
            offset: byte,
            output,
            digest,
            ..
        } => {
            let sha256 = clean(&digest.sha256, 64, false);
            let output = output.map_or_else(String::new, |output| format!(", output {output}"));
            let _ = writeln!(text, "{name}, byte {}, {element}{output}", offset(*byte));
            if document_of(analysis, &bookmark.target).is_some() {
                format!("verified in this session. An open stream has SHA-256 {sha256}.")
            } else {
                format!("not verified. No open stream has SHA-256 {sha256}.")
            }
        }
        Target::Decision { digest, .. } => {
            let sha256 = clean(&digest.sha256, 64, false);
            let _ = writeln!(text, "{name}, encoder decision, {element}");
            if trace_of(decisions, &bookmark.target) {
                format!(
                    "verified in this session. The attached decision trace is of the capture request of the bookmark and of an output with SHA-256 {sha256}."
                )
            } else {
                format!(
                    "not verified. No attached decision trace is of the capture request of the bookmark and of an output with SHA-256 {sha256}."
                )
            }
        }
        Target::Canvases { pair, .. } => {
            let _ = writeln!(text, "{}", pair.label());
            if canvases == Some(pair.as_ref()) {
                "verified in this session. See the canvas comparison.".to_owned()
            } else {
                "not verified. Open this bookmark to check both sources.".to_owned()
            }
        }
        Target::Mismatch { result, .. } => {
            // The saved locator is evidence only after a new scan confirms it.
            if verified == Some(result.as_ref()) {
                let _ = writeln!(
                    text,
                    "{name}, first difference, {}",
                    mismatch_location(result)
                );
                first_difference(text, result);
                "verified in this session. The current scan confirms this bookmark.".to_owned()
            } else {
                let _ = writeln!(text, "{name}, first difference");
                "not verified. Open the comparison for this bookmark and run Find First Difference."
                    .to_owned()
            }
        }
    };
    let _ = writeln!(text, "    Evidence: {evidence}");
    let note = redact_notes(&clean(&bookmark.note, MAX_NOTES, false));
    if !note.is_empty() {
        let _ = writeln!(text, "    Note: {note}");
    }
}

/// The report of the investigation as this session knows it.
#[must_use]
pub fn report(
    record: &Record,
    analysis: &Analysis,
    decisions: &Decisions,
    compare: &Compare,
    metrics: &Metrics,
    verified: &Verified<'_>,
    provenance: &Provenance<'_>,
) -> String {
    let mut text = String::from("Splot Studio investigation report\n");
    let _ = writeln!(
        text,
        "Investigation format {VERSION}. Studio {}. {}",
        clean(provenance.app_version, MAX_LABEL, false),
        provenance.codec_revision.map_or_else(
            || "Codec: not known, the engine did not answer.".to_owned(),
            |revision| format!("Codec {}.", clean(revision, MAX_LABEL, false)),
        )
    );
    text.push_str(
        "This text names each file by its file name only. It includes no media.\n\
         A value is verified only where the report says so.\n\nNotes\n",
    );
    let notes = redact_notes(&clean(&record.notes, MAX_NOTES, true));
    if notes.trim().is_empty() {
        text.push_str("    (none)\n");
    }
    for line in notes.lines().filter(|_| !notes.trim().is_empty()) {
        let _ = writeln!(text, "    {line}");
    }

    text.push_str("\nStreams\n");
    if analysis.documents().is_empty() {
        text.push_str("    No stream is open.\n");
    }
    for (at, doc) in analysis.documents().iter().enumerate() {
        let _ = writeln!(text, "{}. {}", at + 1, name(doc.path()));
        stream(&mut text, doc);
        if let Some((index, item)) = doc.evidence.selected_finding() {
            let (heading, detail) = super::task_result::show_finding(item);
            let _ = writeln!(
                text,
                "    Finding {index}. {heading}\n    {}",
                redact_notes(&detail).replace('\n', "\n    ")
            );
        }
    }

    text.push_str("\nComparison\n");
    comparison(&mut text, compare, metrics, verified.files_changed);
    let scan = match compare.status() {
        Status::Ready(session) => ScanRequest::of(session).ok(),
        _ => None,
    };
    let canvases = verified.canvases.map(|(recipe, readings)| {
        recipe.report(&mut text, readings);
        recipe
    });
    let verified = verified
        .difference
        .filter(|result| scan.as_ref().is_some_and(|request| result.applies(request)));
    if let Some(result) = verified {
        first_difference(&mut text, result);
    } else {
        text.push_str("    First difference: no verified result.\n");
    }

    text.push_str("\nBookmarks\n");
    if record.bookmarks.is_empty() {
        text.push_str("    (none)\n");
    }
    for (at, mark) in record.bookmarks.iter().enumerate() {
        let _ = write!(text, "{}. ", at + 1);
        bookmark(&mut text, analysis, decisions, verified, canvases, mark);
    }
    text
}
