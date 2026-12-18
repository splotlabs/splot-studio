// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Gives the reports of the readers to the record of changed files and
//! brings every reader of the evidence of the comparison up to date.

use std::path::PathBuf;

use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::metrics::MetricEnd;
use studio_domain::compare::{EvidenceIdentity, SideFiles};
use studio_domain::job::WirePath;

use super::{Outcome, Session};
use crate::changed_files::ChangedFiles;
use crate::compare;
use crate::metrics::Measurement;

/// What one read of an Analyze document found about the file now at its
/// path: the engine id of the read, the path, the canonical path of the
/// file that the read opened, whether the engine found that the file
/// changed during or after the read, and the digest of the whole file that
/// the read found.
pub(super) type Finding = (u64, PathBuf, Option<WirePath>, bool, Option<SourceDigest>);

impl Session {
    /// A reader that started at tick `started` found that a file of
    /// `identity`, with the canonical paths `files`, changed. It read the
    /// files at the canonical paths `read`. The reader cannot say which
    /// file, so the record has a report about both.
    pub(super) fn files_changed(
        &mut self,
        identity: &EvidenceIdentity,
        (files, read): (&SideFiles, &SideFiles),
        started: u64,
    ) -> Outcome {
        for ((side, file), expected) in [&identity.a, &identity.b].into_iter().zip(read).zip(files)
        {
            self.changed_files.observe(
                side.input.path(),
                file.as_ref(),
                expected.as_ref(),
                started,
            );
        }
        self.sync_evidence()
    }

    /// A picture read of `document` asked for `asked`, opened the file at
    /// the canonical path `file` and found that it changed after the
    /// document read it. The report applies only when `file` is the file
    /// that the document read. A report about a file that no evidence used
    /// hides nothing, and a later read of the file clears it.
    pub(super) fn file_changed(
        &mut self,
        document: u64,
        asked: &WirePath,
        file: Option<&WirePath>,
    ) -> Outcome {
        let read = self
            .analysis
            .documents()
            .iter()
            .find(|doc| doc.id() == document)
            .and_then(|doc| doc.file().cloned());
        self.changed_files.observe(asked, file, read.as_ref(), 0);
        self.sync_evidence()
    }

    /// Gives what a Compare read verified or found changed to the record.
    pub(super) fn compare_found(&mut self, effect: &compare::Effect) {
        match effect {
            compare::Effect::Verified { inputs, since } => {
                for (input, file) in inputs {
                    self.changed_files.verify(input, file.as_ref(), *since);
                }
            }
            compare::Effect::Changed { files, since } => {
                for found in files {
                    self.changed_files.observe(
                        &found.asked,
                        found.file.as_ref(),
                        found.expected.as_ref(),
                        *since,
                    );
                }
            }
            compare::Effect::Read(_) | compare::Effect::Stop => {}
        }
    }

    /// Whether the record of changed files cannot say that `path` names a
    /// file without a report that no read cleared.
    #[must_use]
    pub fn reports_changed_file(&self, path: &std::path::Path) -> bool {
        self.changed_files.path_reported(&WirePath::from_path(path))
    }

    /// Brings every reader of the record up to date. The journal keeps the
    /// measurements that the readers moved.
    pub(super) fn sync_evidence(&mut self) -> Outcome {
        let _ = self.changed_files.take_dirty();
        let mut outcome = self.sync_comparison();
        outcome.compare |= self.sync_canvases();
        outcome.decisions |= self.invalidate_changed_pair();
        if self.metrics.take_dirty() {
            outcome.compare = true;
            self.persist();
        }
        outcome
    }

    /// A writer outside the comparison changed the record: a job, a queue
    /// check or the Lab. Brings the readers up to date once.
    pub(super) fn sync_written_evidence(&mut self) -> Outcome {
        if self.changed_files.take_dirty() {
            self.sync_evidence()
        } else {
            Outcome::nothing()
        }
    }

    /// The measurement ended, with an end of the engine or without one.
    /// [`measurement_end`] gives it to the record.
    pub(super) fn measurement_ended(&mut self) -> Outcome {
        let Some(measurement) = self.metrics.measurement().filter(|m| !m.active()) else {
            return Outcome::nothing();
        };
        let _ = measurement_end(&mut self.changed_files, measurement);
        self.sync_evidence()
    }

    /// The tick at which the session sent Analyze read `read`. A read that
    /// the session did not see start can be from any time: `0`.
    pub(super) fn analyze_read_tick(&self, read: u64) -> u64 {
        self.analyze_reads
            .iter()
            .find(|(id, _)| *id == read)
            .map_or(0, |(_, tick)| *tick)
    }

    /// What the Analyze documents found about their files.
    pub(super) fn analyze_findings(&self) -> Vec<Finding> {
        self.analysis
            .documents()
            .iter()
            .map(|doc| {
                (
                    doc.id(),
                    doc.path().to_path_buf(),
                    doc.file().cloned(),
                    doc.changed_on_disk(),
                    doc.found_digest().cloned(),
                )
            })
            .collect()
    }

    /// Gives what the Analyze documents found since `before` to the record.
    /// A finding that the same read still shows is not a new report: it
    /// keeps the tick of its first observation. The file that a read opened
    /// is what the path names now. Each read has its own engine id, so a
    /// finding of an older read of the path hides nothing. The record
    /// compares a digest with the digests of the evidence. A document that
    /// holds another file than its own baseline is no report, because the
    /// baseline is not the read of Compare.
    pub(super) fn analyze_found(&mut self, before: &[Finding]) -> Outcome {
        let mut found = false;
        for (read, path, file, changed, digest) in self.analyze_findings() {
            let earlier = before.iter().find(|(old, ..)| *old == read);
            let was_changed = earlier.is_some_and(|(_, _, _, old, _)| *old);
            let had_digest = earlier.is_some_and(|(.., old)| digest.is_some() && *old == digest);
            let path = WirePath::from_path(&path);
            let since = self.analyze_read_tick(read);
            let had_file = earlier.is_some_and(|(_, _, old, ..)| *old == file);
            if let Some(file) = file.as_ref().filter(|_| !had_file) {
                // The read found which file the path names now, also when
                // that is another file than the document expected.
                self.changed_files.resolved(&path, Some(file), since);
                found = true;
            }
            if changed && !was_changed {
                // The document checks the file that it opened.
                self.changed_files
                    .observe(&path, file.as_ref(), file.as_ref(), since);
                found = true;
            }
            if let Some(digest) = digest.filter(|_| !had_digest) {
                self.changed_files
                    .observe_digest(&path, file.as_ref(), digest, since);
                found = true;
            }
        }
        let documents = self.analysis.documents();
        self.analyze_reads
            .retain(|(read, _)| documents.iter().any(|doc| doc.id() == *read));
        if found {
            self.sync_evidence()
        } else {
            Outcome::nothing()
        }
    }
}

/// Gives the end of `measurement` to the record. Returns whether a file of
/// the measurement is changed now. A measurement that found a changed input
/// is a report about the files that its end read. The engine keeps rows only after it checked
/// both digests to the end of the files, also after a stop or another
/// failure. So an end with rows, or a complete end, verified the files.
/// Every other end writes nothing.
pub(super) fn measurement_end(files: &mut ChangedFiles, measurement: &Measurement) -> bool {
    let identity = &measurement.request().identity;
    let read = measurement.read();
    match measurement.end() {
        Some(MetricEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            ..
        }) => {
            let sides = [&identity.a, &identity.b].into_iter().zip(read);
            for ((side, file), expected) in sides.zip(measurement.files()) {
                files.observe(
                    side.input.path(),
                    file.as_ref(),
                    expected.as_ref(),
                    measurement.since(),
                );
            }
        }
        Some(end) if *end == MetricEnd::Complete || !measurement.rows().is_empty() => {
            files.verify_identity(identity, read, measurement.since());
        }
        _ => {}
    }
    files.changed(identity, measurement.files(), 0)
}

#[cfg(test)]
mod tests;
