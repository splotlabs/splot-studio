// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One memory budget for the results of all open documents. Any number of
//! documents can be open, and each result can be read again.

use std::cmp::Reverse;

use studio_domain::blocks::BlockRecord;
use studio_domain::protocol::Command;
use studio_domain::statistics::{BlockHit, FrameStatistics, MAX_STATISTICS_HITS};

use super::evidence::Request;
use super::statistics::Resume;
use super::{Analysis, Asked, Document, Effect};

/// Room for two full lists of matches, in the app and the engine together.
pub(super) const MAX_RESULT_BYTES: usize = 384 << 20;
/// A finding with its texts, in the app and in the engine.
const FINDING_BYTES: usize = 1024;

impl Document {
    fn result_bytes(&self) -> usize {
        let view = &self.timeline.statistics;
        let hits = match &view.report {
            // The number of matches is not known before the end.
            _ if view.running() => MAX_STATISTICS_HITS,
            Some(report) => report.hits.map_or(0, |hits| hits.retained),
            None => 0,
        };
        let frames = view.report.as_ref().map_or(0, |report| report.frames.len());
        let records = self
            .blocks
            .map
            .as_ref()
            .map_or(0, |map| map.records().len());
        usize::try_from(hits)
            .unwrap_or(usize::MAX / 2)
            .saturating_mul(size_of::<BlockHit>())
            + 2 * frames * size_of::<FrameStatistics>()
            + self.evidence.held_findings() * FINDING_BYTES
            + records * size_of::<BlockRecord>()
    }
}

impl Analysis {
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
        let statistics = doc.timeline.statistics.free();
        let findings = doc.evidence.free();
        if statistics | findings {
            // As for a cancel, nothing waits for the answer.
            self.send(document, Asked::Cancel, out, |document| {
                Command::AnalysisRelease { document }
            });
        }
        let page = |(owner, asked): &(u64, Asked)| {
            *owner == document && matches!(asked, Asked::Evidence(Request::Findings { .. }))
        };
        let findings = self
            .pending
            .iter()
            .find(|(_, pending)| findings && page(pending))
            .map(|(request, _)| *request);
        for request in hits.into_iter().chain(findings) {
            self.stop_request(request);
        }
    }
}
