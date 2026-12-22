// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A coded-order reduction over the existing structure and identity indexes.

mod collect;
mod hits;
pub(super) use hits::Index;

use splot_core::ivf::IVF_FRAME_HEADER_SIZE;
use std::fs::File;
use std::time::Instant;

use studio_domain::analysis::{AnalysisFailure, ScanOutcome};
use studio_domain::blocks::BlockFrame;
use studio_domain::identity::{
    IDENTITY_SCHEMA, IdentityCompletion, IdentityKind, IdentityRow, IdentitySummary,
    MAX_IDENTITY_PAGE,
};
use studio_domain::protocol::Event;
use studio_domain::statistics::{
    BlockHit, CapturePolicy, Costs, FileAccounting, FrameStatistics, HitCounts, STATISTICS_SCHEMA,
    SequenceFlags, Statistics, StatisticsEnd, StatisticsKey, StatisticsQuery, ToolCounts,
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
        || key.policy.selected(scan.coded).is_none()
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

type Totals = (ToolCounts, ToolCounts, ToolCounts, Costs, Option<HitCounts>);

/// What a job has read so far. A resumed job goes on with it.
#[derive(Debug)]
struct Reading {
    report: Box<Statistics>,
    hits: Vec<BlockHit>,
    /// The totals before the frame that is being read.
    settled: Totals,
}

impl Reading {
    fn settle(&mut self) {
        let r = &self.report;
        self.settled = (r.shared, r.luma, r.chroma, r.costs, r.hits);
    }

    fn finished_frames(&self) -> u64 {
        let frames = &self.report.frames;
        let unfinished = frames.last().is_some_and(FrameStatistics::is_interrupted);
        frames.len() as u64 - u64::from(unfinished)
    }

    fn drop_unfinished_frame(&mut self) {
        if self
            .report
            .frames
            .pop_if(|frame| frame.is_interrupted())
            .is_some()
        {
            self.roll_back();
        }
    }

    /// Takes back the counts of a frame that the job did not finish.
    fn roll_back(&mut self) {
        let r = &mut *self.report;
        (r.shared, r.luma, r.chroma, r.costs, r.hits) = self.settled;
        let retained = r.hits.map_or(0, |hits| hits.retained);
        self.hits
            .truncate(usize::try_from(retained).unwrap_or(usize::MAX));
    }
}

pub(super) struct Task {
    query: Box<StatisticsQuery>,
    reading: Box<Reading>,
    input: File,
    entropy: Option<File>,
    frames: Vec<(u64, BlockFrame, SequenceFlags)>,
}

#[derive(Debug)]
pub(super) struct Outcome {
    query: Box<StatisticsQuery>,
    reading: Box<Reading>,
}

impl Outcome {
    pub(super) fn finish(self, doc: &Document, job: u64) -> Result<(Event, Index), Refusal> {
        verify(doc, &self.query)?;
        let report = self.reading.report.clone();
        let index = Index {
            job,
            query: self.query,
            reading: self.reading,
        };
        Ok((Event::StatisticsReady { report }, index))
    }
}

pub(super) fn prepare(
    doc: &mut Document,
    query: Box<StatisticsQuery>,
    resume: Option<u64>,
) -> Result<Box<Task>, Refusal> {
    let scan = verify(doc, &query)?;
    let key = &query.key;
    let policy = key.policy;
    let selected = policy.selected(scan.coded).unwrap_or_default();
    let read = match resume {
        Some(job) => doc.statistics(job, Some(&query))?.reading.finished_frames(),
        None => 0,
    };
    let frames = frames(doc, key, read..selected)?;
    let input = doc.open_evidence_source()?;
    let entropy = policy
        .reads_costs()
        .then(|| doc.open_evidence_source())
        .transpose()?;
    let bytes = account(doc, key)?;
    // A new job frees the results of the last one before it reads.
    let earlier = doc.take_statistics().filter(|_| resume.is_some());
    let reading = if let Some(index) = earlier {
        let mut reading = index.reading;
        reading.drop_unfinished_frame();
        reading
    } else {
        Box::new(Reading {
            report: Box::new(Statistics {
                key: key.clone(),
                bytes,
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
            }),
            hits: Vec::new(),
            settled: Totals::default(),
        })
    };
    Ok(Box::new(Task {
        query,
        reading,
        input,
        entropy,
        frames,
    }))
}

/// The identities of a part of the selected frames.
fn frames(
    doc: &mut Document,
    key: &StatisticsKey,
    selected: std::ops::Range<u64>,
) -> Result<Vec<(u64, BlockFrame, SequenceFlags)>, Refusal> {
    let mut frames: Vec<(u64, BlockFrame, SequenceFlags)> = Vec::new();
    let mut page: Vec<IdentityRow> = Vec::new();
    let mut first = 0;
    for index in selected {
        let ordinal = key.policy.first + index * u64::from(key.policy.stride);
        if page.is_empty() || ordinal - first >= page.len() as u64 {
            first = ordinal;
            page = doc
                .identity_page(key.scan, IdentityKind::Coded, first, MAX_IDENTITY_PAGE)?
                .rows;
        }
        let row = usize::try_from(ordinal - first)
            .ok()
            .and_then(|at| page.get(at));
        let Some(&IdentityRow::Coded {
            coded_offset,
            sequence_offset,
            layers,
        }) = row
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
    Ok(frames)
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
        let read = self.reading.finished_frames();
        let report = &mut *self.reading.report;
        let policy = report.key.policy;
        let to_the_end = CapturePolicy {
            frames: None,
            ..policy
        };
        report.end = if Some(read) == policy.selected(report.coded) {
            if Some(read) == to_the_end.selected(report.coded) {
                StatisticsEnd::EndOfStream
            } else {
                StatisticsEnd::EndOfRange
            }
        } else if cancel.is_set() {
            StatisticsEnd::Cancelled
        } else if let Err(error) = result {
            StatisticsEnd::Failed {
                message: error.message,
            }
        } else {
            StatisticsEnd::CaptureStopped
        };
        Outcome {
            query: self.query,
            reading: self.reading,
        }
    }

    fn collect(
        &mut self,
        cancel: &Cancellation,
        mut progress: impl FnMut(Event),
    ) -> Result<(), Refusal> {
        let read = self.reading.report.frames.len() as u64;
        let selected = read + self.frames.len() as u64;
        let mut update = |frames, pages| {
            progress(Event::StatisticsProgress {
                frames,
                selected,
                pages,
            });
        };
        update(read, self.reading.report.pages);
        let offsets = self
            .frames
            .iter()
            .map(|(_, frame, _)| frame.coded_offset)
            .collect();
        let mut reducer = collect::Reducer::new(
            self.entropy.as_mut(),
            &mut self.reading,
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
        )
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
