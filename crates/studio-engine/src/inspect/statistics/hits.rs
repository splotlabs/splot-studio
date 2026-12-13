// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Retain only the first matching block locators. A page never replays input.

use studio_domain::blocks::BlockPrediction;
use studio_domain::statistics::{
    BlockHit, HitCounts, HitPage, MAX_STATISTICS_HITS, StatisticsCoverage,
};
use studio_domain::timeline::TimelineTarget;

use super::{Document, Refusal, Statistics, StatisticsQuery, invalid, verify};
use crate::inspect::document::evidence::page_with_budget;
use studio_domain::protocol::MAX_MESSAGE_BYTES;

pub(super) fn observe(
    report: &mut Statistics,
    hits: &mut Vec<BlockHit>,
    hit: BlockHit,
    prediction: Option<&BlockPrediction>,
) {
    let (Some(filter), Some(counts)) = (report.key.filter, &mut report.hits) else {
        return;
    };
    counts.examined += 1;
    match filter.matches(&hit, prediction) {
        Some(true) => {
            counts.matched += 1;
            if counts.retained < MAX_STATISTICS_HITS {
                hits.push(hit);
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
    pub(super) query: Box<StatisticsQuery>,
    pub(super) counts: HitCounts,
    pub(super) coverage: StatisticsCoverage,
    pub(super) hits: Vec<BlockHit>,
}

impl Index {
    pub(super) fn link_outputs(&mut self, doc: &Document) -> Result<(), Refusal> {
        for group in self.hits.chunk_by_mut(|a, b| a.ordinal == b.ordinal) {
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
        // Reserve space for the source key, predicates, counts and envelope.
        let rows = page_with_budget(&self.hits, first, count, MAX_MESSAGE_BYTES as usize - 4096)?;
        Ok(HitPage {
            job: self.job,
            key: self.query.key.clone(),
            counts: self.counts,
            coverage: self.coverage,
            first,
            hits: rows.entries,
        })
    }
}
