// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Gives the reports of the readers to the record of changed files and
//! brings every reader of the evidence of the comparison up to date.

use std::path::PathBuf;

use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::EvidenceIdentity;
use studio_domain::compare::metrics::MetricEnd;
use studio_domain::job::WirePath;

use super::{Outcome, Session};
use crate::changed_files::ChangedFiles;
use crate::metrics::Measurement;

/// What one read of an Analyze document found about the file now at its
/// path: the engine id of the read, the path, whether the engine found that
/// the file changed during or after the read, and the digest of the whole
/// file that the read found.
pub(super) type Finding = (u64, PathBuf, bool, Option<SourceDigest>);

impl Session {
    /// A reader found that a file of `identity` changed. The reader cannot
    /// say which file, so the record has a report about both.
    pub(super) fn files_changed(&mut self, identity: &EvidenceIdentity) -> Outcome {
        for side in [&identity.a, &identity.b] {
            self.changed_files.observe(side.input.path());
        }
        self.sync_evidence()
    }

    /// A reader found that the file at `path` changed after it read it. A
    /// report about a file that no evidence used hides nothing, and a later
    /// read of the file clears it.
    pub(super) fn file_changed(&mut self, path: &WirePath) -> Outcome {
        self.changed_files.observe(path);
        self.sync_evidence()
    }

    /// Whether the record of changed files has a report about the file at
    /// `path` that no read cleared.
    #[must_use]
    pub fn reports_changed_file(&self, path: &std::path::Path) -> bool {
        self.changed_files.reported(&WirePath::from_path(path))
    }

    /// Brings every reader of the record up to date. The journal keeps the
    /// measurements that the readers moved.
    pub(super) fn sync_evidence(&mut self) -> Outcome {
        let _ = self.changed_files.take_dirty();
        let mut outcome = self.sync_comparison();
        if self.metrics.take_dirty() {
            outcome.compare = true;
            self.persist();
        }
        outcome
    }

    /// A writer outside the comparison changed the record: a job, a queue
    /// check or the Lab. Brings the readers up to date once. The session
    /// calls this after each dispatch and delivery, so it also gives the new
    /// keys of the record to the file system.
    pub(super) fn sync_written_evidence(&mut self) -> Outcome {
        self.resolve_changed_file_keys();
        if self.changed_files.take_dirty() {
            self.sync_evidence()
        } else {
            Outcome::nothing()
        }
    }

    /// Asks the file system for the canonical paths of the new keys of the
    /// record, away from the UI thread. Without a thread the keys stay as
    /// they are: one file can then have two keys.
    fn resolve_changed_file_keys(&mut self) {
        let keys = self.changed_files.take_unresolved();
        if keys.is_empty() {
            return;
        }
        let post = std::sync::Arc::clone(&self.post);
        let _ = crate::file_task::thread()
            .name("changed-file-keys".into())
            .spawn(move || {
                let found = crate::changed_files::canonical_keys(keys);
                post(
                    super::Route::ChangedFileKeys,
                    crate::engine::Delivery::FileKeys(found),
                );
            });
    }

    /// The canonical paths of new keys of the record. Two keys of one file
    /// become one, and the readers see what the other key had.
    pub(super) fn changed_file_keys(&mut self, delivery: crate::engine::Delivery) -> Outcome {
        if let crate::engine::Delivery::FileKeys(found) = delivery {
            for (key, canonical) in found {
                self.changed_files.alias(&key, &canonical);
            }
        }
        self.sync_written_evidence()
    }

    /// The measurement ended, with an end of the engine or without one.
    /// [`measurement_end`] gives it to the record.
    pub(super) fn measurement_ended(&mut self) -> Outcome {
        let Some(measurement) = self.metrics.measurement().filter(|m| !m.active()) else {
            return Outcome::nothing();
        };
        measurement_end(&mut self.changed_files, measurement);
        self.sync_evidence()
    }

    /// The tick at which the session sent Analyze read `read`. A read that
    /// the session did not see start can be from any time: `0`.
    fn analyze_read_tick(&self, read: u64) -> u64 {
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
                    doc.changed_on_disk(),
                    doc.found_digest().cloned(),
                )
            })
            .collect()
    }

    /// Gives what the Analyze documents found since `before` to the record.
    /// A finding that the same read still shows is not a new report: it
    /// keeps the tick of its first observation. Each read has its own
    /// engine id, so a finding of an older read of the path hides nothing. The record compares a digest with
    /// the digests of the evidence. A document that holds another file than
    /// its own baseline is no report, because the baseline is not the read
    /// of Compare.
    pub(super) fn analyze_found(&mut self, before: &[Finding]) -> Outcome {
        let mut found = false;
        for (read, path, changed, digest) in self.analyze_findings() {
            let earlier = before.iter().find(|(old, ..)| *old == read);
            let was_changed = earlier.is_some_and(|(_, _, old, _)| *old);
            let had_digest = earlier.is_some_and(|(.., old)| digest.is_some() && *old == digest);
            let path = WirePath::from_path(&path);
            if changed && !was_changed {
                self.changed_files.observe(&path);
                found = true;
            }
            if let Some(digest) = digest.filter(|_| !had_digest) {
                let since = self.analyze_read_tick(read);
                self.changed_files.observe_digest(&path, digest, since);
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
/// is a report about its files. The engine keeps rows only after it checked
/// both digests to the end of the files, also after a stop or another
/// failure. So an end with rows, or a complete end, verified the files.
/// Every other end writes nothing.
pub(super) fn measurement_end(files: &mut ChangedFiles, measurement: &Measurement) -> bool {
    let identity = &measurement.request().identity;
    match measurement.end() {
        Some(MetricEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            ..
        }) => {
            for side in [&identity.a, &identity.b] {
                files.observe(side.input.path());
            }
        }
        Some(end) if *end == MetricEnd::Complete || !measurement.rows().is_empty() => {
            files.verify_identity(identity, measurement.since());
        }
        _ => {}
    }
    files.changed(identity, 0)
}

#[cfg(test)]
mod tests;
