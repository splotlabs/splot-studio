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

/// What one Analyze document found about its file: its path, whether the
/// file changed and the digest of its last read.
pub(super) type Finding = (PathBuf, bool, Option<SourceDigest>);

impl Session {
    /// A reader found that a file of `identity` changed. The reader cannot
    /// say which file, so the record has a report about both.
    pub(super) fn files_changed(&mut self, identity: &EvidenceIdentity) -> Outcome {
        for side in [&identity.a, &identity.b] {
            self.changed_files.observe(side.input.path());
        }
        self.sync_evidence()
    }

    /// Brings every reader of the record up to date. The journal keeps the
    /// measurements that the readers moved.
    pub(super) fn sync_evidence(&mut self) -> Outcome {
        let mut outcome = self.sync_comparison();
        if self.metrics.take_dirty() {
            outcome.compare = true;
            self.persist();
        }
        outcome
    }

    /// The measurement ended. A complete measurement verified its files; a
    /// measurement that found a changed input is a report about them.
    pub(super) fn measurement_ended(&mut self) -> Outcome {
        let Some(measurement) = self.metrics.measurement().filter(|m| !m.active()) else {
            return Outcome::nothing();
        };
        let identity = measurement.request().identity.clone();
        match measurement.end() {
            Some(MetricEnd::Complete) => {
                self.changed_files
                    .verify_identity(&identity, measurement.since());
                self.sync_evidence()
            }
            Some(MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }) => self.files_changed(&identity),
            _ => Outcome::nothing(),
        }
    }

    /// What the Analyze documents found about their files.
    pub(super) fn analyze_findings(&self) -> Vec<Finding> {
        self.analysis
            .documents()
            .iter()
            .map(|doc| {
                (
                    doc.path().to_path_buf(),
                    doc.source_changed(),
                    doc.digest().cloned(),
                )
            })
            .collect()
    }

    /// Gives what the Analyze documents found since `before` to the record.
    /// A finding that a document still shows is not a new report: it keeps
    /// the tick of its first observation.
    pub(super) fn analyze_found(&mut self, before: &[Finding]) -> Outcome {
        let mut found = false;
        for (path, changed, digest) in self.analyze_findings() {
            if before.contains(&(path.clone(), changed, digest.clone())) {
                continue;
            }
            let path = WirePath::from_path(&path);
            if changed {
                self.changed_files.observe(&path);
                found = true;
            }
            if let Some(digest) = digest {
                self.changed_files.observe_digest(&path, digest);
                found = true;
            }
        }
        if found {
            self.sync_evidence()
        } else {
            Outcome::nothing()
        }
    }
}

#[cfg(test)]
mod tests;
