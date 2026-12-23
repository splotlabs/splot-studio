// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Count each coding leaf once, together with its costs.

use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockFrame, BlockPrediction, BlockTree, IntraPredictor,
};
use studio_domain::statistics::{
    BlockHit, Cost, Costs, FrameStatistics, SequenceFlags, Statistics, ToolCounts,
};
use studio_domain::syntax::{SyntaxEvent, SyntaxEvidence, SyntaxValue};

use super::{Cancellation, Reading, Refusal};
use crate::inspect::blocks::CapturedBlock;

pub(super) struct Reducer<'a> {
    reading: &'a mut Reading,
    cancel: &'a Cancellation,
    progress: &'a mut dyn FnMut(&Statistics),
}

impl<'a> Reducer<'a> {
    pub fn new(
        reading: &'a mut Reading,
        cancel: &'a Cancellation,
        progress: &'a mut dyn FnMut(&Statistics),
    ) -> Self {
        Self {
            reading,
            cancel,
            progress,
        }
    }

    pub fn frame(
        &mut self,
        ordinal: u64,
        frame: BlockFrame,
        enabled: SequenceFlags,
        coverage: BlockCoverage,
        blocks: &mut dyn Iterator<Item = Result<CapturedBlock, Refusal>>,
    ) -> Result<(), Refusal> {
        // One temporal unit can have many frames.
        self.cancel.give_way();
        self.reading.settle();
        let row = self
            .read_frame(ordinal, frame, enabled, coverage, blocks)
            .inspect_err(|_| self.reading.roll_back())?;
        self.reading.report.frames.push(row);
        (self.progress)(&self.reading.report);
        Ok(())
    }

    fn read_frame(
        &mut self,
        ordinal: u64,
        frame: BlockFrame,
        enabled: SequenceFlags,
        coverage: BlockCoverage,
        blocks: &mut dyn Iterator<Item = Result<CapturedBlock, Refusal>>,
    ) -> Result<FrameStatistics, Refusal> {
        let mut row = FrameStatistics {
            ordinal,
            frame,
            enabled,
            coverage,
            shared: ToolCounts::default(),
            luma: ToolCounts::default(),
            chroma: ToolCounts::default(),
            costs: Costs::default(),
            blocks: 0,
            complete_costs: 0,
            cost: Cost::default(),
        };
        for block in blocks {
            if self.cancel.is_set() {
                break;
            }
            let (record, costs) = block?;
            let report = &mut *self.reading.report;
            report.records += 1;
            let BlockData::Coding {
                has_chroma,
                prediction,
                qindex,
                ..
            } = record.data
            else {
                continue;
            };
            let (counts, frame_counts) = match record.id.tree {
                BlockTree::Shared => (&mut report.shared, &mut row.shared),
                BlockTree::Luma => (&mut report.luma, &mut row.luma),
                BlockTree::Chroma => (&mut report.chroma, &mut row.chroma),
            };
            count(counts, has_chroma, prediction.as_ref());
            count(frame_counts, has_chroma, prediction.as_ref());
            row.blocks += 1;
            let cost = costs.map(|costs| {
                report.costs += costs;
                row.costs += costs;
                row.cost += costs.total();
                row.complete_costs += 1;
                costs.total()
            });
            if report.key.filter.is_some() {
                let hit = BlockHit {
                    ordinal,
                    frame,
                    output: None,
                    id: record.id,
                    has_chroma,
                    qindex,
                    block_microbits: cost
                        .filter(|cost| cost.priced == cost.observed)
                        .map(|cost| cost.microbits),
                };
                super::hits::observe(self.reading, hit, prediction.as_ref());
            }
        }
        if self.cancel.is_set() {
            row.coverage = BlockCoverage::Cancelled;
        }
        Ok(row)
    }
}

pub(super) fn failed_input(error: &std::io::Error) -> Refusal {
    Refusal::new(
        AnalysisFailure::Io,
        format!("Cannot read the source. {error}"),
    )
}

pub(super) fn flags(trace: &SyntaxEvidence) -> SequenceFlags {
    let flag = |key| {
        let mut matches = trace.events.iter().filter_map(|event| match event {
            SyntaxEvent::Signaled {
                name,
                value: SyntaxValue::Bool(value),
                ..
            } if name == key => Some(*value),
            _ => None,
        });
        let value = matches.next()?;
        matches.next().is_none().then_some(value)
    };
    SequenceFlags {
        cfl: flag("enable_cfl_intra"),
        bawp: flag("enable_bawp"),
        adaptive_mvd: flag("enable_adaptive_mvd"),
    }
}

fn count(t: &mut ToolCounts, has_chroma: bool, prediction: Option<&BlockPrediction>) {
    t.blocks += 1;
    t.with_chroma += u64::from(has_chroma);
    match prediction {
        Some(BlockPrediction::Intra { chroma, .. }) => {
            t.intra += 1;
            t.chroma_predictors += u64::from(chroma.is_some());
            t.cfl += u64::from(matches!(
                chroma,
                Some(IntraPredictor::ChromaFromLuma { .. })
            ));
        }
        Some(BlockPrediction::Inter {
            bawp,
            adaptive_mvd,
            skip_mode,
            ..
        }) => {
            t.inter += 1;
            t.bawp += u64::from(*bawp);
            t.adaptive_mvd += u64::from(*adaptive_mvd);
            t.skip_mode += u64::from(*skip_mode);
        }
        Some(BlockPrediction::IntraBlockCopy) => t.intra_copy += 1,
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{fixture, leaf};
    use super::*;
    use studio_domain::statistics::StatisticsCoverage;

    #[test]
    fn a_frame_waits_for_other_evidence() -> Result<(), Refusal> {
        let (mut doc, query) = fixture()?;
        let mut task = super::super::prepare(doc.document_mut(), query, None)?;
        let cancel = Cancellation::default();
        task.list(&cancel)?;
        let (ordinal, frame, enabled) = task.frames[0];
        cancel.foreground.set(true);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let cancel = &cancel;
            let reading = &mut task.reading;
            scope.spawn(move || {
                let mut progress = |_: &Statistics| {};
                let read = Reducer::new(reading, cancel, &mut progress).frame(
                    ordinal,
                    frame,
                    enabled,
                    BlockCoverage::Complete,
                    &mut std::iter::empty(),
                );
                let _ = tx.send(read.is_ok());
            });
            let early = rx.recv_timeout(std::time::Duration::from_millis(300));
            cancel.foreground.set(false);
            assert!(early.is_err(), "the frame did not wait");
            assert_eq!(rx.recv(), Ok(true));
        });
        Ok(())
    }

    #[test]
    fn missing_evidence_never_increases_usage_or_costs() -> Result<(), Refusal> {
        let cost = |observed, priced, microbits, bypass_bits| Cost {
            observed,
            priced,
            microbits,
            bypass_bits,
        };
        let (mut doc, mut query) = fixture()?;
        query.key.filter = Some(studio_domain::statistics::BlockFilter::default());
        let mut task = super::super::prepare(doc.document_mut(), query, None)?;
        let cancel = Cancellation::default();
        task.list(&cancel)?;
        let mut progress = |_: &Statistics| {};
        let mut reducer = Reducer::new(&mut task.reading, &cancel, &mut progress);
        let whole = Costs {
            y: cost(2, 2, 70, 1),
            shared_uv: cost(1, 1, 30, 0),
            ..Costs::default()
        };
        let unpriced = Costs {
            block: cost(3, 2, 5, 4),
            ..Costs::default()
        };
        let mut blocks = [
            (leaf(0, None), Some(whole)),
            (
                leaf(4, Some(BlockPrediction::IntraBlockCopy)),
                Some(unpriced),
            ),
            (leaf(8, None), None),
        ]
        .into_iter()
        .map(Ok);
        let (ordinal, frame, enabled) = task.frames[0];
        reducer.frame(
            ordinal,
            frame,
            enabled,
            BlockCoverage::Truncated,
            &mut blocks,
        )?;
        let (ordinal, frame, enabled) = task.frames[1];
        let none = &mut std::iter::empty();
        reducer.frame(ordinal, frame, enabled, BlockCoverage::Unavailable, none)?;

        let report = &task.reading.report;
        assert_eq!(report.coverage(), StatisticsCoverage::Partial);
        assert_eq!(report.cost_coverage(), StatisticsCoverage::Partial);
        assert_eq!(report.frames[1].coverage, BlockCoverage::Unavailable);
        assert_eq!(report.frames[1].blocks, 0);
        let counts = report.shared;
        assert_eq!((counts.blocks, counts.intra_copy), (3, 1));
        assert_eq!(
            (counts.intra, counts.inter, counts.chroma_predictors),
            (0, 0, 0)
        );
        let row = &report.frames[0];
        assert_eq!((row.blocks, row.complete_costs), (3, 2));
        assert_eq!(row.cost, cost(6, 5, 105, 5));
        assert_eq!((row.costs, row.costs.total()), (report.costs, row.cost));
        assert_eq!((row.costs.y, row.costs.block), (whole.y, unpriced.block));
        // Only the block with an estimate for each operation has a cost.
        let costs = task.reading.hits.iter().map(|hit| hit.block_microbits);
        assert!(costs.eq([Some(100), None, None]));
        Ok(())
    }
}
