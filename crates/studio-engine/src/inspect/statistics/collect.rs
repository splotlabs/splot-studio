// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Count each coding leaf once. Only block scopes own entropy operations.
//! Transform ownership partitions those observations without another capture.

use std::fs::File;
use std::io::{Read, Seek};
use studio_domain::analysis::{AnalysisFailure, LocateTarget, RowFilter};
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidenceKind, BlockFrame, BlockId, BlockPrediction, BlockQuery,
    BlockRecord, BlockTransformId, BlockTree, EntropyBoundary, EntropyEvidence, EntropyScope,
    EntropySymbol, IntraPredictor, MAX_ENTROPY_EVENT_BYTES,
};
use studio_domain::preview::SamplePlane;
use studio_domain::statistics::{
    BlockHit, Cost, Costs, FrameStatistics, MAX_COST_INPUT_BYTES, SequenceFlags, Statistics,
    ToolCounts,
};
use studio_domain::syntax::{SyntaxEvent, SyntaxValue};

use super::{Cancellation, Document, Refusal, blocks, invalid};

/// Symbols in one cost page. The user's budget counts pages of this size.
const PAGE_EVENTS: u32 = 96;

pub(super) struct Reducer<'a> {
    entropy: Option<&'a mut File>,
    report: &'a mut Statistics,
    hits: &'a mut Vec<BlockHit>,
    cancel: &'a Cancellation,
    progress: &'a mut dyn FnMut(u32, u32),
}

impl<'a> Reducer<'a> {
    pub fn new(
        entropy: Option<&'a mut File>,
        report: &'a mut Statistics,
        hits: &'a mut Vec<BlockHit>,
        cancel: &'a Cancellation,
        progress: &'a mut dyn FnMut(u32, u32),
    ) -> Self {
        Self {
            entropy,
            report,
            hits,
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
        records: &mut dyn Iterator<Item = Result<BlockRecord, Refusal>>,
    ) -> Result<(), Refusal> {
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
        for record in records {
            if self.cancel.is_set() {
                row.coverage = BlockCoverage::Cancelled;
                break;
            }
            let record = record?;
            self.report.records += 1;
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
                BlockTree::Shared => (&mut self.report.shared, &mut row.shared),
                BlockTree::Luma => (&mut self.report.luma, &mut row.luma),
                BlockTree::Chroma => (&mut self.report.chroma, &mut row.chroma),
            };
            count(counts, has_chroma, prediction.as_ref());
            count(frame_counts, has_chroma, prediction.as_ref());
            row.blocks += 1;
            let before = row.cost;
            let mut transform = None;
            let complete = self.read_cost(&mut row, record.id, &mut transform)?;
            row.complete_costs += u32::from(complete);
            if self.report.key.filter.is_some() {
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
                super::hits::observe(self.report, self.hits, hit, prediction.as_ref());
            }
        }
        self.report.frames.push(row);
        self.update()
    }

    fn update(&mut self) -> Result<(), Refusal> {
        let frames = u32::try_from(self.report.frames.len())
            .map_err(|_| invalid("Too many frame summaries."))?;
        (self.progress)(frames, self.report.pages);
        Ok(())
    }

    fn read_cost(
        &mut self,
        row: &mut FrameStatistics,
        block: BlockId,
        transform: &mut Option<BlockTransformId>,
    ) -> Result<bool, Refusal> {
        let mut cursor = Cursor::default();
        while self.report.pages < self.report.key.policy.cost_pages && !self.cancel.is_set() {
            let remaining = MAX_COST_INPUT_BYTES - self.report.replay_bytes;
            if row.frame.coded_offset >= remaining {
                return Ok(false);
            }
            let query = BlockQuery {
                coded_offset: row.frame.coded_offset,
                selection: self.report.key.selection,
                kind: BlockEvidenceKind::Entropy {
                    scope: EntropyScope::Block(block),
                    start: cursor.next,
                },
                region: None,
                detail: None,
                max_events: PAGE_EVENTS,
                max_bytes: PAGE_EVENTS * MAX_ENTROPY_EVENT_BYTES,
            };
            let source = self
                .entropy
                .as_deref_mut()
                .ok_or_else(|| invalid("Missing entropy input."))?;
            source.rewind().map_err(|error| {
                Refusal::new(
                    AnalysisFailure::Io,
                    format!("Cannot rewind the entropy input. {error}"),
                )
            })?;
            let mut input = source.take(remaining);
            let result = blocks::replay(
                &mut input,
                self.report.key.digest.bytes,
                false,
                query,
                self.cancel.clone(),
            );
            self.report.replay_bytes += remaining - input.limit();
            // The input cap can cut a temporal unit short. Never charge a
            // page that could have observed this artificial end of input.
            if self.cancel.is_set()
                || (input.limit() == 0 && remaining < self.report.key.digest.bytes)
            {
                return Ok(false);
            }
            let capture = result?;
            self.report.pages += 1;
            self.update()?;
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
            if !cursor.accept(&page, &mut self.report.costs, &mut row.costs, &mut row.cost)? {
                return Ok(false);
            }
            if transform.is_none()
                && let Some(filter) = self.report.key.filter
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

pub(super) fn flags(doc: &mut Document, offset: u64) -> Result<SequenceFlags, Refusal> {
    let (_, row) = doc.locate(RowFilter::default(), LocateTarget::Offset { offset })?;
    let trace = doc.observe_syntax(row.index)?;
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
    Ok(SequenceFlags {
        cfl: flag("enable_cfl_intra"),
        bawp: flag("enable_bawp"),
        adaptive_mvd: flag("enable_adaptive_mvd"),
    })
}

fn count(t: &mut ToolCounts, has_chroma: bool, prediction: Option<&BlockPrediction>) {
    t.blocks += 1;
    t.with_chroma += u32::from(has_chroma);
    match prediction {
        Some(BlockPrediction::Intra { chroma, .. }) => {
            t.intra += 1;
            t.chroma_predictors += u32::from(chroma.is_some());
            t.cfl += u32::from(matches!(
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
            t.bawp += u32::from(*bawp);
            t.adaptive_mvd += u32::from(*adaptive_mvd);
            t.skip_mode += u32::from(*skip_mode);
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

    use super::super::tests::{fixture, running};
    use studio_domain::statistics::{StatisticsCoverage, StatisticsEnd};

    fn partial_range() -> Result<Box<Statistics>, Refusal> {
        let (mut doc, mut query) = fixture()?;
        query.key.policy.cost_pages = 0;
        let mut task = super::super::prepare(doc.document_mut(), query)?;
        let cancel = running();
        let mut progress = |_, _| {};
        let mut reducer = Reducer::new(
            None,
            &mut task.report,
            &mut task.hits,
            &cancel,
            &mut progress,
        );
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
        task.report.end = StatisticsEnd::CaptureStopped;
        Ok(task.report)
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
