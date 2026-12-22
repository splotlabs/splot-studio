// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Retain the matching block locators. A page never replays input.

use studio_domain::analysis::MAX_PAGE_ELEMENTS;
use studio_domain::blocks::BlockPrediction;
use studio_domain::statistics::{BlockHit, HitPage, MAX_STATISTICS_HITS};
use studio_domain::timeline::TimelineTarget;

use super::{Document, Reading, Refusal, StatisticsQuery, invalid, verify};
use crate::inspect::document::evidence::page_with_budget;
use studio_domain::protocol::MAX_MESSAGE_BYTES;

pub(super) fn observe(reading: &mut Reading, hit: BlockHit, prediction: Option<&BlockPrediction>) {
    let report = &mut *reading.report;
    let (Some(filter), Some(counts)) = (report.key.filter, &mut report.hits) else {
        return;
    };
    counts.examined += 1;
    match filter.matches(&hit, prediction) {
        Some(true) => {
            counts.matched += 1;
            if counts.retained < MAX_STATISTICS_HITS {
                reading.hits.push(hit);
                counts.retained += 1;
            }
        }
        None => counts.unknown += 1,
        Some(false) => {}
    }
}

#[derive(Debug)]
pub(in crate::inspect) struct Index {
    pub(in crate::inspect) job: u64,
    pub(in crate::inspect) query: Box<StatisticsQuery>,
    pub(super) reading: Box<Reading>,
}

impl Index {
    fn link_outputs(&self, doc: &Document, hits: &mut [BlockHit]) -> Result<(), Refusal> {
        for group in hits.chunk_by_mut(|a, b| a.ordinal == b.ordinal) {
            let Some(first) = group.first() else {
                continue;
            };
            let selection = doc.timeline_locate(
                self.query.key.scan,
                TimelineTarget::Coded {
                    index: first.ordinal,
                },
            )?;
            if selection.coded_offset != first.frame.coded_offset {
                return Err(invalid("The selected block does not match the timeline."));
            }
            for hit in group {
                hit.output = selection.output_ordinal;
            }
        }
        Ok(())
    }

    pub(in crate::inspect) fn read(
        &self,
        doc: &Document,
        first: u64,
        count: u32,
    ) -> Result<HitPage, Refusal> {
        verify(doc, &self.query)?;
        let report = &self.reading.report;
        let counts = report
            .hits
            .ok_or_else(|| invalid("This statistics job did not search for blocks."))?;
        // Reserve space for the source key, predicates, counts, envelope and
        // the output ordinal of each hit.
        let budget = MAX_MESSAGE_BYTES as usize - 4096 - 20 * MAX_PAGE_ELEMENTS as usize;
        let mut hits = page_with_budget(&self.reading.hits, first, count, budget)?.entries;
        self.link_outputs(doc, &mut hits)?;
        Ok(HitPage {
            job: self.job,
            key: self.query.key.clone(),
            counts,
            coverage: report.hit_coverage(),
            first,
            hits,
        })
    }
}
