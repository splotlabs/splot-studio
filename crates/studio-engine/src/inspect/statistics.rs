// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A bounded coded-order reduction over the existing structure and identity indexes.

mod collect;
mod hits;
pub(super) use hits::Index;

use splot_core::ivf::IVF_FRAME_HEADER_SIZE;
use std::fs::File;
use std::time::Instant;

use studio_domain::analysis::{AnalysisFailure, ScanOutcome};
use studio_domain::blocks::{BlockCoverage, BlockFrame};
use studio_domain::identity::{
    IDENTITY_SCHEMA, IdentityCompletion, IdentityKind, IdentityRow, IdentitySummary,
};
use studio_domain::protocol::Event;
use studio_domain::statistics::{
    BlockHit, Costs, FileAccounting, HitCounts, STATISTICS_SCHEMA, SequenceFlags, Statistics,
    StatisticsEnd, StatisticsKey, StatisticsQuery, ToolCounts,
};
use studio_domain::timeline::TimelineView;

use super::{Cancellation, Document, Refusal, blocks};
use crate::source;

fn invalid(message: &str) -> Refusal {
    Refusal::new(AnalysisFailure::InvalidRequest, message)
}

fn verify(doc: &Document, query: &StatisticsQuery) -> Result<IdentitySummary, Refusal> {
    let file = doc.verified_path()?;
    source::still_names(&query.path, Some(&file))
        .map_err(|_| invalid("Select a path that still refers to the open document."))?;
    let key = &query.key;
    let scan = doc.identity_summary(key.scan)?;
    if key.schema != STATISTICS_SCHEMA
        || !key.policy.is_valid()
        || key.policy.first >= scan.coded
        || scan.schema != IDENTITY_SCHEMA
        || scan.completion != IdentityCompletion::Complete
        || !scan.matches_structure
        || doc.summary().outcome != ScanOutcome::Complete
        || scan.digest.as_ref() != Some(&key.digest)
        || scan.codec_revision != key.codec_revision
        || scan.selection != key.selection
        || scan.grain != key.grain
    {
        return Err(invalid(
            "Select a valid coded range and complete matching source and identity scans.",
        ));
    }
    Ok(scan)
}

pub(super) struct Task {
    query: Box<StatisticsQuery>,
    report: Box<Statistics>,
    input: File,
    entropy: Option<File>,
    frames: Vec<(u64, BlockFrame, SequenceFlags)>,
    remaining: u64,
    hits: Vec<BlockHit>,
}

#[derive(Debug)]
pub(super) struct Outcome {
    query: Box<StatisticsQuery>,
    result: Result<Box<Statistics>, Refusal>,
    hits: Vec<BlockHit>,
}

impl Outcome {
    pub(super) fn finish(
        self,
        doc: &Document,
        job: u64,
    ) -> Result<(Event, Option<Index>), Refusal> {
        verify(doc, &self.query)?;
        let mut report = self.result?;
        let mut pending = None;
        if let Some(counts) = &mut report.hits {
            if report.end == StatisticsEnd::Cancelled {
                counts.retained = 0;
            } else {
                counts.indexed = true;
                let mut index = Index {
                    job,
                    query: self.query,
                    counts: *counts,
                    coverage: report.hit_coverage(),
                    hits: self.hits,
                };
                index.link_outputs(doc)?;
                pending = Some(index);
            }
        }
        Ok((Event::StatisticsReady { report }, pending))
    }
}

pub(super) fn prepare(
    doc: &mut Document,
    query: Box<StatisticsQuery>,
) -> Result<Box<Task>, Refusal> {
    let scan = verify(doc, &query)?;
    let key = &query.key;
    let policy = key.policy;
    let report = Box::new(Statistics {
        key: query.key.clone(),
        bytes: account(doc, key)?,
        coded: scan.coded,
        outputs: scan.outputs,
        frames: Vec::new(),
        shared: ToolCounts::default(),
        luma: ToolCounts::default(),
        chroma: ToolCounts::default(),
        records: 0,
        pages: 0,
        replay_bytes: 0,
        costs: Costs::default(),
        end: StatisticsEnd::Cancelled,
        hits: key.filter.map(|_| HitCounts::default()),
    });
    let selected = (scan.coded - policy.first).div_ceil(u64::from(policy.stride));
    let count = u32::try_from(selected.min(u64::from(policy.frames)))
        .map_err(|_| invalid("The selected range is too large."))?;
    let mut frames: Vec<(u64, BlockFrame, SequenceFlags)> = Vec::new();
    for index in 0..count {
        let ordinal = key.policy.first + u64::from(index) * u64::from(key.policy.stride);
        let page = doc.identity_page(key.scan, IdentityKind::Coded, ordinal, 1)?;
        let [
            IdentityRow::Coded {
                coded_offset,
                sequence_offset,
                layers,
            },
        ] = page.rows[..]
        else {
            return Err(invalid("The coded frame is missing from this scan."));
        };
        let enabled = match frames.last() {
            Some((_, previous, flags)) if previous.sequence_offset == sequence_offset => *flags,
            _ => collect::flags(doc, sequence_offset)?,
        };
        frames.push((
            ordinal,
            BlockFrame {
                coded_offset,
                sequence_offset,
                layers,
            },
            enabled,
        ));
    }
    Ok(Box::new(Task {
        query,
        report,
        frames,
        remaining: selected,
        hits: Vec::new(),
        input: doc.open_evidence_source()?,
        entropy: (policy.cost_pages > 0)
            .then(|| doc.open_evidence_source())
            .transpose()?,
    }))
}

impl Task {
    pub(super) fn run(mut self, cancel: &Cancellation, mut progress: impl FnMut(Event)) -> Outcome {
        let mut last = None;
        let result = self.collect(cancel, |event| {
            if last.is_none_or(|t: Instant| t.elapsed() >= super::PROGRESS_INTERVAL) {
                progress(event);
                last = Some(Instant::now());
            }
        });
        Outcome {
            query: self.query,
            result: result.map(|()| self.report),
            hits: self.hits,
        }
    }

    fn collect(
        &mut self,
        cancel: &Cancellation,
        mut progress: impl FnMut(Event),
    ) -> Result<(), Refusal> {
        let count =
            u32::try_from(self.frames.len()).map_err(|_| invalid("Too many selected frames."))?;
        let mut update = |frames, pages| {
            progress(Event::StatisticsProgress {
                frames,
                selected: count,
                pages,
            });
        };
        update(0, 0);
        let offsets = self
            .frames
            .iter()
            .map(|(_, frame, _)| frame.coded_offset)
            .collect();
        let mut reducer = collect::Reducer::new(
            self.entropy.as_mut(),
            &mut self.report,
            &mut self.hits,
            cancel,
            &mut update,
        );
        let mut selected = self.frames.iter().copied();
        blocks::walk(
            &self.input,
            &self.query.key,
            offsets,
            cancel,
            |frame, coverage, records| {
                let Some((ordinal, expected, enabled)) = selected.next() else {
                    return Err(invalid("The decoder returned an extra frame."));
                };
                if frame != expected {
                    return Err(invalid(
                        "The captured frame does not match the selected identity.",
                    ));
                }
                reducer.frame(ordinal, frame, enabled, coverage, records)
            },
        )?;
        if !cancel.is_set() {
            self.report.end = if self.report.frames.len() < self.frames.len()
                || self
                    .report
                    .frames
                    .iter()
                    .any(|f| f.coverage == BlockCoverage::Truncated)
            {
                StatisticsEnd::CaptureStopped
            } else if self.remaining > u64::from(count) {
                StatisticsEnd::FrameLimit
            } else {
                StatisticsEnd::EndOfStream
            };
        }
        Ok(())
    }
}

fn account(doc: &Document, key: &StatisticsKey) -> Result<FileAccounting, Refusal> {
    let timeline = doc
        .timeline(key.scan, TimelineView::Coded, 0, 1, 1)?
        .file_bytes;
    let (prefixes, headers) = doc.identity_index(key.scan)?.obu_overhead();
    let summary = doc.summary();
    let wrapper = summary.ivf_header.map_or(0, |h| u64::from(h.header_len))
        + summary.packets * IVF_FRAME_HEADER_SIZE as u64;
    let bytes = FileAccounting {
        timeline,
        wrapper,
        prefixes,
        headers,
        payloads: timeline
            .obu
            .checked_sub(headers)
            .ok_or_else(|| invalid("Invalid OBU header lengths."))?,
    };
    if summary.unparsed != 0 || !bytes.reconciles() || timeline.file != key.digest.bytes {
        return Err(invalid("The structure and timeline byte totals disagree."));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests;
