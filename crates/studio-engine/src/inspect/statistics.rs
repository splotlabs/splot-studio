// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A bounded coded-order reduction over the existing structure and identity indexes.

mod collect;

use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use studio_domain::analysis::{
    AnalysisFailure, Element, MAX_PAGE_ELEMENTS, RowFilter, ScanOutcome,
};
use studio_domain::blocks::BlockFrame;
use studio_domain::identity::{IDENTITY_SCHEMA, IdentityCompletion, IdentityKind, IdentityRow};
use studio_domain::protocol::Event;
use studio_domain::statistics::{
    Costs, FileAccounting, STATISTICS_SCHEMA, Statistics, StatisticsEnd, StatisticsKey,
    StatisticsQuery, ToolCounts,
};
use studio_domain::timeline::TimelineView;

use super::{Cancellation, Document, Pending, Refusal, Scheduler, blocks, unknown_document};
use crate::source;

fn invalid(message: &str) -> Refusal {
    Refusal::new(AnalysisFailure::InvalidRequest, message)
}

impl<W: Write + Send> Scheduler<'_, '_, W> {
    pub(super) fn statistics(&mut self, id: u64, query: &StatisticsQuery) {
        let shared = self.shared;
        let document = query.key.document;
        let pending = Pending::Statistics { document, job: id };
        let flag = shared.ledger().flag(pending).cloned();
        let result = self
            .document_index(document)
            .ok_or_else(|| unknown_document(document))
            .and_then(|at| {
                let cancel = Cancellation {
                    stopped: Arc::clone(&shared.stopped),
                    requested: flag.ok_or_else(|| invalid("The statistics request expired."))?,
                };
                let mut last = None;
                run(
                    self.documents[at].1.document_mut(),
                    query,
                    &cancel,
                    |progress| {
                        if last.is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(200)) {
                            shared.send(id, progress);
                            last = Some(Instant::now());
                        }
                    },
                )
            });
        let mut ledger = shared.ledger();
        let stopped = ledger.is_cancelled(pending);
        ledger.settle(pending);
        if !shared.stopped() {
            shared.send(
                id,
                match result {
                    Ok(mut report) => {
                        if stopped {
                            report.end = StatisticsEnd::Cancelled;
                        }
                        Event::StatisticsReady {
                            report: Box::new(report),
                        }
                    }
                    Err(Refusal { code, message, .. }) => Event::StatisticsFailed { code, message },
                },
            );
        }
    }
}

fn verify(doc: &Document, query: &StatisticsQuery) -> Result<(), Refusal> {
    let file = doc.verified_path()?;
    source::still_names(&query.path, Some(&file))
        .map_err(|_| Refusal::new(AnalysisFailure::SourceChanged, source::RETARGETED))?;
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
    Ok(())
}

pub(super) fn run(
    doc: &mut Document,
    query: &StatisticsQuery,
    cancel: &Cancellation,
    mut progress: impl FnMut(Event),
) -> Result<Statistics, Refusal> {
    verify(doc, query)?;
    let scan = doc.identity_summary(query.key.scan)?;
    let policy = query.key.policy;
    let mut report = Statistics {
        key: query.key.clone(),
        bytes: None,
        coded: scan.coded,
        outputs: scan.outputs,
        frames: Vec::new(),
        shared: ToolCounts::default(),
        luma: ToolCounts::default(),
        chroma: ToolCounts::default(),
        records: 0,
        pages: 0,
        costs: Costs::default(),
        end: StatisticsEnd::Cancelled,
    };
    let selected = (scan.coded - policy.first).div_ceil(u64::from(policy.stride));
    let count = u32::try_from(selected.min(u64::from(policy.frames)))
        .map_err(|_| invalid("The selected range is too large."))?;
    let mut update = |frames, pages| {
        progress(Event::StatisticsProgress {
            frames,
            selected: count,
            pages,
        });
    };
    update(0, 0);
    let result = gather(doc, &mut report, count, cancel, &mut update);
    verify(doc, query)?;
    result?;
    if !cancel.is_set() {
        report.end = if report.frames.len() < count as usize
            || report
                .frames
                .iter()
                .any(|f| f.coverage == studio_domain::blocks::BlockCoverage::Truncated)
        {
            StatisticsEnd::CaptureStopped
        } else if selected > u64::from(count) {
            StatisticsEnd::FrameLimit
        } else {
            StatisticsEnd::EndOfStream
        };
    }
    Ok(report)
}

fn gather(
    doc: &mut Document,
    report: &mut Statistics,
    count: u32,
    cancel: &Cancellation,
    update: &mut impl FnMut(u32, u32),
) -> Result<(), Refusal> {
    let key = report.key.clone();
    report.bytes = account(doc, &key, cancel)?;
    let mut frames = Vec::new();
    for index in 0..count {
        if cancel.is_set() {
            return Ok(());
        }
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
        frames.push((
            ordinal,
            BlockFrame {
                coded_offset,
                sequence_offset,
                layers,
            },
        ));
    }
    let offsets = frames.iter().map(|(_, frame)| frame.coded_offset).collect();
    let (input, _) = doc.prepare_replay(0)?;
    let mut reducer = collect::Reducer::new(doc, report, cancel, update);
    let mut selected = frames.into_iter();
    blocks::walk(input, &key, offsets, cancel, |frame, coverage, records| {
        let Some((ordinal, expected)) = selected.next() else {
            return Err(invalid("The decoder returned an extra frame."));
        };
        if frame != expected {
            return Err(invalid(
                "The captured frame does not match the selected identity.",
            ));
        }
        reducer.frame(ordinal, frame, coverage, records)
    })
}

// A packet's payload contains the indexed OBUs. Only its wrapper is additional.
fn account(
    doc: &Document,
    key: &StatisticsKey,
    cancel: &Cancellation,
) -> Result<Option<FileAccounting>, Refusal> {
    let timeline = doc
        .timeline(key.scan, TimelineView::Coded, 0, 1, 1)?
        .file_bytes;
    let mut bytes = FileAccounting {
        timeline,
        wrapper: 0,
        prefixes: 0,
        headers: 0,
        payloads: 0,
    };
    let mut first = 0;
    while first < doc.summary().elements {
        if cancel.is_set() {
            return Ok(None);
        }
        let (_, rows) = doc.page(RowFilter::default(), first, MAX_PAGE_ELEMENTS)?;
        if rows.is_empty() {
            return Err(invalid("The structure index ended early."));
        }
        for row in rows {
            if row.index != first {
                return Err(invalid("The structure page is out of order."));
            }
            first += 1;
            match row.element {
                Element::IvfHeader { span } => bytes.wrapper += span.len,
                Element::Packet { packet } => bytes.wrapper += packet.header.len,
                Element::Obu { obu } => {
                    bytes.prefixes += obu.length_prefix.len;
                    bytes.headers += obu.header.len;
                    bytes.payloads += obu.payload.len;
                }
                Element::Unparsed { .. } => return Err(invalid("The source has unparsed bytes.")),
            }
        }
    }
    if !bytes.reconciles() || timeline.file != key.digest.bytes {
        return Err(invalid("The structure and timeline byte totals disagree."));
    }
    Ok(Some(bytes))
}
