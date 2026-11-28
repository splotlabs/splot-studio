// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The investigation report: plain text for people, made from what this
//! session read.
//!
//! The report says for each stream, comparison and bookmark if Studio
//! verified it in this session, if its file is missing or changed, or if an
//! analysis was not computed. It names a file by its file name only and
//! includes no media and no engine message, because a message can hold a
//! path. Each heading and each list number starts in the first column. All
//! other lines are indented, and text from the user or from a file is
//! cleaned of line breaks, so such text cannot make a heading.

use std::fmt::Write as _;
use std::path::Path;

use studio_domain::analysis::{DocumentSummary, ScanOutcome};
use studio_domain::validation::ValidationCompletion;

use super::{
    Bookmark, MAX_LABEL, MAX_NOTES, Record, Target, VERSION, clean, document_of, trace_of,
};
use crate::analysis::{Analysis, Document, Phase};
use crate::compare::{Compare, Status};
use crate::decisions::Decisions;
use crate::present::analysis::{offset, summary_line};
use crate::present::compare as compare_text;

/// Who made the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provenance<'a> {
    /// The version of Studio.
    pub app_version: &'a str,
    /// The Splot revision of the engine, when it has answered.
    pub codec_revision: Option<&'a str>,
}

/// A file name that is safe to print. Never a folder.
fn name(path: &Path) -> String {
    path.file_name().map_or_else(
        || "(no file name)".to_owned(),
        |name| clean(&name.to_string_lossy(), MAX_LABEL, false),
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
            let complete = report.completion == ValidationCompletion::EndOfInput
                && report.malformed_units == 0
                && report.finalized;
            format!(
                "{} {} errors, {} warnings, {} notes in {} checked OBUs. Specification {}, \
                 codec {}.",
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

fn comparison(text: &mut String, compare: &Compare) {
    let mut view = compare_text::view(compare);
    // The exact values of a side are its digest and its path.
    for side in [&mut view.a, &mut view.b] {
        side.exact.retain(|value| value.starts_with("SHA-256 "));
        side.name = clean(&side.name, MAX_LABEL, false);
    }
    match compare.status() {
        Status::Empty(_) => {
            let _ = writeln!(text, "    No comparison is open.");
        }
        Status::Ready(_) => {
            let _ = writeln!(text, "    Read and verified in this session.");
            for line in compare_text::summary(&view).lines() {
                let _ = writeln!(text, "    {}", clean(line, MAX_NOTES, false));
            }
            let _ = writeln!(text, "    Metrics: not computed.");
        }
        status => {
            let _ = writeln!(text, "    Side A: {}", view.a.name);
            let _ = writeln!(text, "    Side B: {}", view.b.name);
            let _ = writeln!(
                text,
                "    {}",
                if matches!(status, Status::Failed { .. }) {
                    "Not verified. Studio cannot compare this pair in this session."
                } else {
                    "Not verified. The pair is not read in this session."
                }
            );
            let _ = writeln!(
                text,
                "    Sample comparison, alignment and metrics: not computed."
            );
        }
    }
}

fn bookmark(text: &mut String, analysis: &Analysis, decisions: &Decisions, bookmark: &Bookmark) {
    let (name, element) = bookmark.target.labels();
    let (name, element) = (
        clean(name, MAX_LABEL, false),
        clean(element, MAX_LABEL, false),
    );
    let sha256 = clean(&bookmark.target.digest().sha256, 64, false);
    let evidence = match &bookmark.target {
        Target::Stream {
            offset: byte,
            output,
            ..
        } => {
            let output = output.map_or_else(String::new, |output| format!(", output {output}"));
            let _ = writeln!(text, "{name}, byte {}, {element}{output}", offset(*byte));
            if document_of(analysis, &bookmark.target).is_some() {
                format!("verified in this session. An open stream has SHA-256 {sha256}.")
            } else {
                format!("not verified. No open stream has SHA-256 {sha256}.")
            }
        }
        Target::Decision { .. } => {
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
    };
    let _ = writeln!(text, "    Evidence: {evidence}");
    let note = clean(&bookmark.note, MAX_NOTES, false);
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
        "This report names each file by its file name only. It includes no media.\n\
         A value is verified only where the report says so.\n\nNotes\n",
    );
    let notes = clean(&record.notes, MAX_NOTES, true);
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
    }

    text.push_str("\nComparison\n");
    comparison(&mut text, compare);

    text.push_str("\nBookmarks\n");
    if record.bookmarks.is_empty() {
        text.push_str("    (none)\n");
    }
    for (at, mark) in record.bookmarks.iter().enumerate() {
        let _ = write!(text, "{}. ", at + 1);
        bookmark(&mut text, analysis, decisions, mark);
    }
    text
}
