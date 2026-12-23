// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One memory budget for the results of all open documents. Any number of
//! documents can be open. Each result can be read again, except a report from
//! Jobs, so a new report opens only when the open ones leave room for it.

use std::cmp::Reverse;

use studio_domain::blocks::BlockRecord;
use studio_domain::protocol::{Command, Event};
use studio_domain::statistics::{BlockHit, FrameStatistics, MAX_STATISTICS_HITS};
use studio_domain::validation::MAX_VALIDATION_FINDINGS;

use super::evidence::Request;
use super::statistics::Resume;
use super::{Analysis, Asked, Document, Effect};

/// Room for four full lists of matches, in the app and the engine together.
pub(super) const MAX_RESULT_BYTES: usize = 384 << 20;
/// A finding with its texts. The app and the engine have one copy each.
pub(super) const FINDING_BYTES: usize = 512;

/// The bytes of the results that the engine has for a document. They count
/// until it confirms the release, also when the app has freed its part.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Held {
    statistics: usize,
    findings: usize,
}

fn hit_bytes(hits: u64) -> usize {
    capped(hits, MAX_STATISTICS_HITS) * size_of::<BlockHit>()
}

/// A count from the engine, which keeps at most `max`.
fn capped(count: u64, max: u64) -> usize {
    usize::try_from(count.min(max)).unwrap_or_default()
}

impl Document {
    fn result_bytes(&self) -> usize {
        let view = &self.timeline.statistics;
        let held = if self.in_engine() {
            self.held
        } else {
            Held::default()
        };
        let statistics = if view.running() {
            // The number of matches is not known before the end.
            hit_bytes(MAX_STATISTICS_HITS)
        } else {
            held.statistics
        };
        let frames = view.report.as_ref().map_or(0, |report| report.frames.len());
        let records = self
            .blocks
            .map
            .as_ref()
            .map_or(0, |map| map.records().len());
        statistics
            + held.findings
            + frames * size_of::<FrameStatistics>()
            + self.evidence.findings.len() * FINDING_BYTES
            + records * size_of::<BlockRecord>()
    }
}

impl Analysis {
    /// Records which results the engine has, also after nobody waits for them.
    pub(super) fn count_held(&mut self, event: &Event) {
        let document = match event {
            Event::StatisticsReady { report } => report.key.document,
            Event::AnalysisValidated { document, .. } | Event::AnalysisReleased { document } => {
                *document
            }
            _ => return,
        };
        let Some(at) = self.index_of(document) else {
            return;
        };
        let held = &mut self.documents[at].held;
        match event {
            Event::StatisticsReady { report } => {
                held.statistics = hit_bytes(report.hits.map_or(0, |hits| hits.retained))
                    + report.frames.len() * size_of::<FrameStatistics>();
            }
            Event::AnalysisValidated { total, .. } => {
                held.findings = capped(*total, MAX_VALIDATION_FINDINGS.into()) * FINDING_BYTES;
            }
            _ => *held = Held::default(),
        }
    }

    /// Keeps the results of the documents shown last, within `limit` bytes.
    /// A document reads its freed results again when it is shown.
    pub(super) fn trim_results(&mut self, limit: usize, out: &mut Vec<Effect>) {
        let mut order: Vec<_> = (0..self.documents.len()).collect();
        order.sort_by_key(|&at| (at != self.shown, Reverse(self.documents[at].left)));
        let mut bytes = 0;
        for at in order {
            bytes += self.documents[at].result_bytes();
            if bytes > limit && at != self.shown {
                self.free_results(at, out);
            }
        }
    }

    fn free_results(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.documents[at].blocks.map = None;
        let view = &mut self.documents[at].timeline.statistics;
        if view.running() {
            // The capture ends first. Then its results count with their real size.
            if !view.stopping {
                view.resume = Resume::Continue;
                self.stop_statistics(at, out);
            }
            return;
        }
        let doc = &mut self.documents[at];
        let document = doc.id;
        let hits = doc.timeline.statistics.pending;
        doc.timeline.statistics.free();
        doc.evidence.free();
        // A release also frees the report of a check that ends before it.
        let releases =
            doc.in_engine() && doc.held != Held::default() && doc.evidence.running.is_none();
        let page = |(owner, asked): &(u64, Asked)| {
            *owner == document && matches!(asked, Asked::Evidence(Request::Findings { .. }))
        };
        let findings = self
            .pending
            .iter()
            .find(|(_, pending)| page(pending))
            .map(|(request, _)| *request);
        for request in hits.into_iter().chain(findings) {
            self.stop_request(request);
        }
        // The engine can refuse a release. The next trim then sends it again.
        if releases
            && !self
                .pending
                .values()
                .any(|pending| *pending == (document, Asked::Release))
        {
            self.send(document, Asked::Release, out, |document| {
                Command::AnalysisRelease { document }
            });
        }
    }
}
