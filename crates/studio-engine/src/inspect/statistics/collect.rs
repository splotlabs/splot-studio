// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Count each coding leaf once. Only block scopes own entropy operations.
//! Transform ownership partitions those observations without another capture.

use std::fs::File;
use std::io::Seek;
use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidenceKind, BlockFrame, BlockId, BlockPrediction, BlockQuery,
    BlockRecord, BlockTransformId, BlockTree, EntropyBoundary, EntropyEvidence, EntropyScope,
    EntropySymbol, IntraPredictor, MAX_ENTROPY_BYTES, MAX_ENTROPY_EVENTS,
};
use studio_domain::preview::SamplePlane;
use studio_domain::statistics::{
    BlockHit, Cost, Costs, FrameStatistics, SequenceFlags, Statistics, ToolCounts,
};
use studio_domain::syntax::{SyntaxEvent, SyntaxEvidence, SyntaxValue};

use super::{Cancellation, Reading, Refusal, blocks, invalid};

pub(super) struct Reducer<'a> {
    entropy: Option<&'a mut File>,
    reading: &'a mut Reading,
    cancel: &'a Cancellation,
    progress: &'a mut dyn FnMut(&Statistics, (u64, u64)),
    /// How many records of the frame are read, and how many it has.
    records: (u64, u64),
}

impl<'a> Reducer<'a> {
    pub fn new(
        entropy: Option<&'a mut File>,
        reading: &'a mut Reading,
        cancel: &'a Cancellation,
        progress: &'a mut dyn FnMut(&Statistics, (u64, u64)),
    ) -> Self {
        Self {
            entropy,
            reading,
            cancel,
            progress,
            records: (0, 0),
        }
    }

    pub fn frame(
        &mut self,
        ordinal: u64,
        frame: BlockFrame,
        enabled: SequenceFlags,
        coverage: BlockCoverage,
        records: &mut dyn ExactSizeIterator<Item = Result<BlockRecord, Refusal>>,
    ) -> Result<(), Refusal> {
        // One temporal unit can have many frames, and a frame without costs
        // starts no replay that gives way.
        self.cancel.give_way();
        self.reading.settle();
        let row = self.read_frame(ordinal, frame, enabled, coverage, records)?;
        self.reading.report.frames.push(row);
        self.records = (0, 0);
        self.update();
        Ok(())
    }

    fn read_frame(
        &mut self,
        ordinal: u64,
        frame: BlockFrame,
        enabled: SequenceFlags,
        coverage: BlockCoverage,
        records: &mut dyn ExactSizeIterator<Item = Result<BlockRecord, Refusal>>,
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
        self.records = (0, records.len() as u64);
        for record in records {
            if self.cancel.is_set() {
                break;
            }
            let record = record?;
            let report = &mut *self.reading.report;
            report.records += 1;
            self.records.0 += 1;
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
            let before = row.cost;
            let mut transform = None;
            let complete = self.read_cost(&mut row, record.id, &mut transform)?;
            row.complete_costs += u64::from(complete);
            if self.reading.report.key.filter.is_some() {
                let priced = row.cost.observed - before.observed == row.cost.priced - before.priced;
                let hit = BlockHit {
                    ordinal,
                    frame,
                    output: None,
                    id: record.id,
                    has_chroma,
                    qindex,
                    transform,
                    block_microbits: (complete && priced)
                        .then_some(row.cost.microbits - before.microbits),
                };
                super::hits::observe(self.reading, hit, prediction.as_ref());
            }
        }
        if self.cancel.is_set() {
            row.coverage = BlockCoverage::Cancelled;
        }
        Ok(row)
    }

    fn update(&mut self) {
        (self.progress)(&self.reading.report, self.records);
    }

    fn read_cost(
        &mut self,
        row: &mut FrameStatistics,
        block: BlockId,
        transform: &mut Option<BlockTransformId>,
    ) -> Result<bool, Refusal> {
        let mut cursor = Cursor::default();
        while !self.cancel.is_set() {
            let report = &mut *self.reading.report;
            if report
                .key
                .policy
                .cost_pages
                .is_some_and(|pages| report.pages >= pages)
            {
                return Ok(false);
            }
            let query = BlockQuery {
                coded_offset: row.frame.coded_offset,
                selection: report.key.selection,
                kind: BlockEvidenceKind::Entropy {
                    scope: EntropyScope::Block(block),
                    start: cursor.next,
                },
                region: None,
                detail: None,
                max_events: MAX_ENTROPY_EVENTS,
                max_bytes: MAX_ENTROPY_BYTES,
            };
            let source = self
                .entropy
                .as_deref_mut()
                .ok_or_else(|| invalid("Missing entropy input."))?;
            source.rewind().map_err(|error| failed_input(&error))?;
            let result = blocks::replay(
                &mut *source,
                report.key.digest.bytes,
                false,
                query,
                self.cancel.clone(),
            );
            report.replay_bytes += source
                .stream_position()
                .map_err(|error| failed_input(&error))?;
            if self.cancel.is_set() {
                return Ok(false);
            }
            let capture = result?;
            report.pages += 1;
            self.update();
            let report = &mut *self.reading.report;
            if !matches!(
                capture.coverage,
                BlockCoverage::Complete | BlockCoverage::Truncated
            ) {
                return Ok(false);
            }
            if capture.frame != Some(row.frame) {
                return Err(invalid("The entropy page belongs to another frame."));
            }
            let Some(page) = capture.entropy else {
                return Ok(false);
            };
            let complete = capture.coverage == BlockCoverage::Complete;
            if !cursor.accept(&page, &mut report.costs, &mut row.costs, &mut row.cost)? {
                return Ok(false);
            }
            if transform.is_none()
                && let Some(filter) = report.key.filter
            {
                *transform = page
                    .symbols
                    .iter()
                    .filter_map(|s| s.transform)
                    .find(|id| filter.plane.is_none_or(|plane| plane == id.plane));
            }
            if complete {
                return Ok(cursor.next == page.end_ordinal);
            }
        }
        Ok(false)
    }
}

pub(super) fn failed_input(error: &std::io::Error) -> Refusal {
    Refusal::new(
        AnalysisFailure::Io,
        format!("Cannot read the entropy input. {error}"),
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

#[derive(Default)]
struct Cursor {
    next: u64,
    boundary: Option<EntropyBoundary>,
}

impl Cursor {
    // Capture validates the requested owner and schema. Verify continuity
    // across pages before charging any of this page's operations.
    fn accept(
        &mut self,
        page: &EntropyEvidence,
        costs: &mut Costs,
        frame: &mut Costs,
        total: &mut Cost,
    ) -> Result<bool, Refusal> {
        if page.start != self.next
            || self
                .boundary
                .as_ref()
                .is_some_and(|boundary| !boundary.accepts(page))
        {
            return Err(invalid("The entropy page repeats or skips observations."));
        }
        let mut next = self.next;
        for symbol in &page.symbols {
            if symbol.ordinal != next {
                return Err(invalid("The symbol ordinals are discontinuous."));
            }
            next = symbol
                .end_ordinal()
                .ok_or_else(|| invalid("The symbol ordinal exceeds the limit."))?;
        }
        if next > page.end_ordinal {
            return Err(invalid("The entropy page exceeds the declared scope."));
        }
        if next == self.next && next < page.end_ordinal {
            return Ok(false);
        }
        self.next = next;
        self.boundary = page.boundary();
        for symbol in &page.symbols {
            for costs in [&mut *costs, &mut *frame] {
                let group = match symbol.transform.map(|t| t.plane) {
                    Some(SamplePlane::Y) => &mut costs.y,
                    Some(SamplePlane::U) => &mut costs.u,
                    Some(SamplePlane::V) => &mut costs.v,
                    None if symbol.is_shared_between_transforms() => &mut costs.shared_uv,
                    None => &mut costs.block,
                };
                charge(group, symbol);
            }
            charge(total, symbol);
        }
        Ok(true)
    }
}

fn charge(cost: &mut Cost, symbol: &EntropySymbol) {
    cost.observed += 1;
    if let Some(bits) = symbol.estimated_microbits {
        cost.priced += 1;
        cost.microbits += u64::from(bits);
    }
    cost.bypass_bits += u64::from(symbol.bypass_bits.unwrap_or_default());
}

#[cfg(test)]
mod tests {
    use super::*;
    use studio_domain::blocks::{BlockRect, EntropyCoding};

    use super::super::tests::fixture;
    use studio_domain::statistics::{StatisticsCoverage, StatisticsEnd};

    fn partial_range() -> Result<Box<Statistics>, Refusal> {
        let (mut doc, mut query) = fixture()?;
        query.key.policy.cost_pages = Some(0);
        let mut task = super::super::prepare(doc.document_mut(), query, None)?;
        let cancel = Cancellation::default();
        task.list(&cancel)?;
        let mut progress = |_: &Statistics, _| {};
        let mut reducer = Reducer::new(None, &mut task.reading, &cancel, &mut progress);
        let mut records = [None, Some(BlockPrediction::IntraBlockCopy)]
            .into_iter()
            .enumerate()
            .map(|(i, prediction)| {
                Ok(BlockRecord {
                    id: BlockId {
                        tile: 0,
                        tree: BlockTree::Shared,
                        coded: BlockRect {
                            x: if i == 0 { 4 } else { 0 },
                            y: 0,
                            width: 4,
                            height: 4,
                        },
                    },
                    visible: None,
                    parent: None,
                    data: BlockData::Coding {
                        has_chroma: false,
                        prediction,
                        qindex: 0,
                        segment: 0,
                    },
                })
            });
        let (ordinal, frame, enabled) = task.frames[0];
        reducer.frame(
            ordinal,
            frame,
            enabled,
            BlockCoverage::Truncated,
            &mut records,
        )?;
        let (ordinal, frame, enabled) = task.frames[1];
        reducer.frame(
            ordinal,
            frame,
            enabled,
            BlockCoverage::Unavailable,
            &mut std::iter::empty(),
        )?;
        task.reading.report.end = StatisticsEnd::CaptureStopped;
        Ok(task.reading.report)
    }

    #[test]
    fn a_frame_without_costs_waits_for_other_evidence() -> Result<(), Refusal> {
        let (mut doc, mut query) = fixture()?;
        query.key.policy.cost_pages = Some(0);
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
                let mut progress = |_: &Statistics, _| {};
                let read = Reducer::new(None, reading, cancel, &mut progress).frame(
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
    fn missing_regions_and_repeated_pages_never_increase_usage() -> Result<(), Refusal> {
        let mut report = partial_range()?;
        assert_eq!(report.coverage(), StatisticsCoverage::Partial);
        assert_eq!(report.frames[1].coverage, BlockCoverage::Unavailable);
        assert_eq!(report.frames[1].blocks, 0);
        let counts = report.shared;
        assert_eq!((counts.blocks, counts.intra_copy), (2, 1));
        assert_eq!(
            (counts.intra, counts.inter, counts.chroma_predictors),
            (0, 0, 0)
        );

        let mut page = EntropyEvidence {
            schema: studio_domain::blocks::ENTROPY_SCHEMA,
            spec: "1.0.0".into(),
            codec_revision: env!("SPLOT_CODEC_REVISION").into(),
            scope: EntropyScope::Block(BlockId {
                tile: 0,
                tree: BlockTree::Shared,
                coded: BlockRect {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            }),
            start: 0,
            tile_payload_bytes: 8,
            end_ordinal: 3,
            symbols: vec![EntropySymbol {
                ordinal: 0,
                transform: None,
                syntax: None,
                context: None,
                coding: EntropyCoding::Bypass,
                value: 0,
                bypass_bits: Some(2),
                before: studio_domain::blocks::EntropyState {
                    range: 32768,
                    value: 0,
                    max_bits: 49,
                    consumed_bits: 15,
                },
                after: studio_domain::blocks::EntropyState {
                    range: 32768,
                    value: 0,
                    max_bits: 47,
                    consumed_bits: 17,
                },
                normalization_bits: 0,
                cdf_after: None,
                cdf: None,
                estimated_microbits: Some(2_000_000),
                range: 0,
                interval: 0,
            }],
        };
        let mut cursor = Cursor::default();
        let row = &mut report.frames[0];
        let (costs, frame, total) = (&mut report.costs, &mut row.costs, &mut row.cost);
        assert!(cursor.accept(&page, costs, frame, total)?);
        assert!(cursor.accept(&page, costs, frame, total).is_err());
        page.start = 2;
        assert!(cursor.accept(&page, costs, frame, total).is_err());
        let symbol = &mut page.symbols[0];
        symbol.ordinal = 2;
        symbol.before = symbol.after;
        symbol.coding = EntropyCoding::Cdf;
        symbol.syntax = Some("cctx_type".into());
        symbol.bypass_bits = None;
        symbol.estimated_microbits = None;
        assert!(cursor.accept(&page, costs, frame, total)?);
        assert_eq!(cursor.next, 3);
        assert_eq!(costs, frame);
        assert_eq!((costs.block.observed, costs.shared_uv.observed), (1, 1));
        assert_eq!((total.observed, total.priced), (2, 1));
        assert_eq!((total.microbits, total.bypass_bits), (2_000_000, 2));
        Ok(())
    }
}
