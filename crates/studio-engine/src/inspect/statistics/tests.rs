// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::path::Path;
use std::sync::mpsc;
use std::thread;

use studio_domain::blocks::{
    BlockData, BlockId, BlockPrediction, BlockRecord, BlockRect, BlockTree,
};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::read_event;
use studio_domain::statistics::{BlockFilter, CapturePolicy, StatisticsCoverage};

use super::*;
use crate::inspect::{
    EvidenceRequest, OpeningDocument, Pending, Query, Request, Scheduler, Shared,
};

pub(super) fn fixture() -> Result<(OpeningDocument<'static>, Box<StatisticsQuery>), Refusal> {
    let path = WirePath::from_path(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/inspect/fixtures/syn-output-ci-2frame-64x64.ivf"),
    );
    // The scheduler opens the resolved file and keeps the requested path for alias checks.
    let file = source::resolve(&mut path.clone())
        .ok_or_else(|| invalid("Cannot resolve the statistics fixture."))?;
    let mut opened = Document::open_complete(&file, None, || false)?;
    let doc = opened.document_mut();
    let grain = GrainPolicy::Skip;
    let selection = LayerDecodeSelection::Default;
    let index = doc.begin_identity(2, grain, selection)?;
    let result = index.scan(
        &mut doc.open_evidence_source()?,
        doc.summary().digest.as_deref(),
        &|| false,
    );
    let summary = doc.complete_identity(2, result)?;
    let key = StatisticsKey {
        schema: STATISTICS_SCHEMA,
        document: 1,
        scan: 2,
        digest: summary
            .digest
            .ok_or_else(|| invalid("Missing test digest."))?,
        codec_revision: summary.codec_revision,
        selection,
        grain,
        filter: None,
        policy: CapturePolicy {
            costs: true,
            ..CapturePolicy::default()
        },
    };
    Ok((opened, Box::new(StatisticsQuery { path, key })))
}

/// A coding leaf of 4 by 4 samples.
pub(super) fn leaf(x: u32, prediction: Option<BlockPrediction>) -> BlockRecord {
    BlockRecord {
        id: BlockId {
            tile: 0,
            tree: BlockTree::Shared,
            coded: BlockRect {
                x,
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
    }
}

/// Counts `stop` records, and then cancels.
fn read_until(mut task: Box<Task>, stop: u64) -> Result<Outcome, Refusal> {
    let cancel = Cancellation::default();
    task.list(&cancel)?;
    let mut read = 0;
    let mut update = |_: &Statistics| {};
    let mut reducer = collect::Reducer::new(&mut task.reading, &cancel, &mut update);
    let mut frames = task.frames.iter().copied();
    let result = blocks::walk(
        &task.input,
        &task.query.key,
        task.frames.iter().map(|(_, f, _)| f.coded_offset).collect(),
        &cancel,
        |frame, coverage, blocks| {
            let (ordinal, _, enabled) = frames.next().ok_or_else(|| invalid("Extra frame."))?;
            let mut blocks = blocks.inspect(|_| {
                if read == stop {
                    cancel
                        .requested
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                read += 1;
            });
            reducer.frame(ordinal, frame, enabled, coverage, &mut blocks)
        },
    );
    assert!(result.is_ok());
    task.reading.report.end = StatisticsEnd::Cancelled;
    Ok(Outcome {
        query: task.query,
        reading: task.reading,
    })
}

#[test]
fn a_resumed_job_counts_every_frame_once() -> Result<(), Refusal> {
    let (mut doc, mut query) = fixture()?;
    query.key.filter = Some(BlockFilter::default());
    let doc = doc.document_mut();
    let whole = prepare(doc, query.clone(), None)?.run(&Cancellation::default(), |_| {});
    let (Event::StatisticsReady { report: whole }, index) = whole.finish(doc, 3)? else {
        return Err(invalid("Missing the whole report."));
    };
    let page = |index: &Index, doc: &Document| index.read(doc, 0, 16).map(|page| page.hits);
    let hits = page(&index, doc)?;
    assert_eq!(whole.end, StatisticsEnd::EndOfStream);

    // The stop is inside the first frame, after one of its two blocks.
    let stopped = read_until(prepare(doc, query.clone(), None)?, 1)?;
    let (Event::StatisticsReady { report }, index) = stopped.finish(doc, 4)? else {
        return Err(invalid("Missing the stopped report."));
    };
    assert_eq!(report.frames.len(), 1);
    assert!(report.frames[0].is_interrupted());
    assert_eq!(report.resumes_at(), Some(0));
    assert_eq!(report.coverage(), StatisticsCoverage::Partial);
    assert_eq!(page(&index, doc)?.len(), 1);
    doc.keep_statistics(index);

    let mut other = query.clone();
    other.key.policy.costs = false;
    for (job, query) in [(9, query.clone()), (4, other)] {
        assert!(prepare(doc, query, Some(job)).is_err());
    }
    let resumed = prepare(doc, query, Some(4))?.run(&Cancellation::default(), |_| {});
    let (Event::StatisticsReady { report }, index) = resumed.finish(doc, 5)? else {
        return Err(invalid("Missing the resumed report."));
    };
    assert_eq!(report.frames, whole.frames);
    assert_eq!(report.costs, whole.costs);
    assert_eq!(report.records, whole.records);
    assert_eq!(report.hits, whole.hits);
    assert_eq!((report.shared, report.luma), (whole.shared, whole.luma));
    assert_eq!(report.end, StatisticsEnd::EndOfStream);
    assert_eq!(report.resumes_at(), None);
    assert_eq!(page(&index, doc)?, hits);
    Ok(())
}

/// A paused job keeps its place, and a cancel reaches it.
#[test]
fn a_paused_job_waits_for_other_evidence_or_a_cancel() -> Result<(), Refusal> {
    for cancelled in [false, true] {
        let (mut doc, query) = fixture()?;
        let doc = doc.document_mut();
        let shared = Shared::new(Vec::new());
        let operation = Pending::Statistics {
            document: 1,
            job: 3,
        };
        shared.ledger().queue(operation);
        shared.foreground.set(true);
        let cancel = Cancellation {
            requested: shared
                .ledger()
                .flag(operation)
                .cloned()
                .ok_or_else(|| invalid("Missing job."))?,
            foreground: std::sync::Arc::clone(&shared.foreground),
            ..Cancellation::default()
        };
        let task = prepare(doc, query, None)?;
        // The job lists the frames itself, not the scheduler.
        assert_eq!(task.frames, []);
        let (tx, rx) = mpsc::channel();
        let job = thread::spawn(move || {
            let _ = tx.send(task.run(&cancel, |_| {}));
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err()
        );
        if cancelled {
            shared.cancel(4, operation);
        } else {
            shared.foreground.set(false);
        }
        let outcome = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| invalid("The job still waits."))?;
        let _ = job.join();
        let report = outcome.reading.report;
        let (end, frames) = if cancelled {
            (StatisticsEnd::Cancelled, 0)
        } else {
            (StatisticsEnd::EndOfStream, 2)
        };
        assert_eq!((report.end, report.frames.len()), (end, frames));
    }
    Ok(())
}

#[test]
fn a_failed_job_keeps_the_frames_before_the_failure() -> Result<(), Refusal> {
    let (mut doc, query) = fixture()?;
    let doc = doc.document_mut();
    let mut task = prepare(doc, query.clone(), None)?;
    // This input ends inside the packet of the second frame.
    let io = |error: std::io::Error| collect::failed_input(&error);
    let mut cut = tempfile::tempfile().map_err(io)?;
    std::io::copy(&mut std::io::Read::take(&task.input, 112), &mut cut).map_err(io)?;
    task.input = cut;
    let (Event::StatisticsReady { report }, index) =
        task.run(&Cancellation::default(), |_| {}).finish(doc, 3)?
    else {
        return Err(invalid("Missing the failed report."));
    };
    assert_eq!(report.frames.len(), 1);
    assert_eq!(report.resumes_at(), Some(1));
    assert!(matches!(&report.end, StatisticsEnd::Failed { message } if !message.is_empty()));
    doc.keep_statistics(index);
    let (Event::StatisticsReady { report }, _) = prepare(doc, query, Some(3))?
        .run(&Cancellation::default(), |_| {})
        .finish(doc, 4)?
    else {
        return Err(invalid("Missing the resumed report."));
    };
    assert_eq!(report.end, StatisticsEnd::EndOfStream);
    assert_eq!(report.frames.len(), 2);
    Ok(())
}

/// The records fail inside the first frame, and the codec unwinds after it. Both keep what was read, so the job can still continue.
#[test]
fn a_failure_inside_a_job_never_loses_the_frames_before_it() -> Result<(), Refusal> {
    let (mut doc, mut query) = fixture()?;
    query.key.filter = Some(BlockFilter::default());
    let doc = doc.document_mut();
    let whole = prepare(doc, query.clone(), None)?.run(&Cancellation::default(), |_| {});
    let whole = whole.reading;

    let mut task = prepare(doc, query.clone(), None)?;
    let cancel = Cancellation::default();
    task.list(&cancel)?;
    let (ordinal, frame, enabled) = task.frames[0];
    let mut update = |_: &Statistics| {};
    let read = collect::Reducer::new(&mut task.reading, &cancel, &mut update).frame(
        ordinal,
        frame,
        enabled,
        BlockCoverage::Complete,
        &mut [Ok((leaf(0, None), None)), Err(invalid("Invalid record."))].into_iter(),
    );
    assert!(read.is_err());
    assert_eq!(task.reading.report.records, 1);
    task.reading.drop_frame_without_row();
    let Task {
        query: asked,
        reading,
        ..
    } = *task;
    let (_, index) = Outcome {
        query: asked,
        reading,
    }
    .finish(doc, 3)?;
    let report = &index.reading.report;
    assert_eq!((report.frames.len(), report.records), (0, 0));
    assert_eq!((report.shared.blocks, index.reading.hits.len()), (0, 0));
    doc.keep_statistics(index);

    let first = read_until(
        prepare(doc, query.clone(), Some(3))?,
        whole.report.frames[0].blocks,
    )?;
    let (Event::StatisticsReady { report: kept }, index) = first.finish(doc, 4)? else {
        return Err(invalid("Missing the stopped report."));
    };
    doc.keep_statistics(index);
    let unwound = prepare(doc, query.clone(), Some(4))?.run(&Cancellation::default(), |_| {
        unreachable!("the codec unwinds")
    });
    let (Event::StatisticsReady { report }, index) = unwound.finish(doc, 5)? else {
        return Err(invalid("Missing the failed report."));
    };
    assert!(matches!(&report.end, StatisticsEnd::Failed { message } if !message.is_empty()));
    assert_eq!(report.resumes_at(), kept.resumes_at());
    doc.keep_statistics(index);

    let last = prepare(doc, query, Some(5))?.run(&Cancellation::default(), |_| {});
    let read = last.reading;
    assert_eq!(read.report.end, StatisticsEnd::EndOfStream);
    assert_eq!(read.report.frames, whole.report.frames);
    assert_eq!(read.report.costs, whole.report.costs);
    assert_eq!(read.report.shared, whole.report.shared);
    assert_eq!(read.hits, whole.hits);
    Ok(())
}

#[test]
fn close_precedes_settlement_even_when_the_evidence_thread_finishes() -> Result<(), Refusal> {
    let (doc, query) = fixture()?;
    let (tx, rx) = mpsc::sync_channel(1);
    let shared = Shared::new(Vec::new());
    let operation = Pending::Statistics {
        document: 1,
        job: 3,
    };
    shared.ledger().queue(operation);
    let flag = shared
        .ledger()
        .flag(operation)
        .cloned()
        .ok_or_else(|| invalid("Missing job."))?;
    thread::scope(|scope| {
        let mut scheduler = Scheduler {
            shared: &shared,
            scope,
            replies: &tx,
            documents: vec![(1, doc)],
            batch: crate::inspect::batch::Archive::default(),
            trace: None,
            metrics: crate::inspect::metrics::Archive::default(),
            scans: std::collections::VecDeque::new(),
            waiting: std::collections::VecDeque::new(),
            active: Vec::new(),
        };
        scheduler.handle((
            3,
            1,
            Request::Evidence(EvidenceRequest::Statistics {
                query,
                resume: None,
            }),
        ));
        assert!(!scheduler.active.is_empty());
        // Hold the worker's result in the channel until the read and close settle.
        scheduler.handle((4, 1, Request::Inspect(Query::Bytes { offset: 0, len: 1 })));
        scheduler.handle((5, 1, Request::Close));
        assert!(flag.load(std::sync::atomic::Ordering::SeqCst));
        scheduler.handle(
            rx.recv_timeout(std::time::Duration::from_secs(10))
                .map_err(|_| invalid("Missing result."))?,
        );
        Ok::<(), Refusal>(())
    })?;
    let output = shared.out();
    let mut bytes = output.writer.as_slice();
    let mut order = Vec::new();
    while let Some((event, _)) =
        read_event(&mut bytes).map_err(|_| invalid("Invalid test event."))?
    {
        match event.body {
            Event::StatisticsProgress { .. } => {}
            Event::AnalysisBytes { .. }
            | Event::AnalysisClosed { .. }
            | Event::AnalysisFailed {
                code: AnalysisFailure::UnknownDocument,
                ..
            } => order.push(event.request_id),
            _ => return Err(invalid("Unexpected reply during close.")),
        }
    }
    assert_eq!(order, [4, 5, 3]);
    Ok(())
}

#[test]
fn cancellation_before_collection_and_after_collection_have_distinct_coverage()
-> Result<(), Refusal> {
    for early in [true, false] {
        let (mut doc, query) = fixture()?;
        let shared = Shared::new(Vec::new());
        let operation = Pending::Statistics {
            document: 1,
            job: 3,
        };
        shared.ledger().queue(operation);
        let cancel = Cancellation {
            requested: shared
                .ledger()
                .flag(operation)
                .cloned()
                .ok_or_else(|| invalid("Missing job."))?,
            ..Cancellation::default()
        };
        let task = prepare(doc.document_mut(), query, None)?;
        if early {
            shared.cancel(4, operation);
        }
        let outcome = task.run(&cancel, |_| {});
        if !early {
            shared.cancel(4, operation);
        }
        let (answer, _) = outcome.finish(doc.document_mut(), 3)?;
        crate::inspect::settle_evidence(&shared, 3, operation, answer, None);
        let output = shared.out();
        let mut bytes = output.writer.as_slice();
        let mut next = || {
            read_event(&mut bytes)
                .ok()
                .flatten()
                .map(|(event, _)| event.body)
        };
        assert!(matches!(next(), Some(Event::CancelRequested)));
        let Some(Event::StatisticsReady { report }) = next() else {
            return Err(invalid("Missing statistics reply."));
        };
        if early {
            assert_eq!(report.end, StatisticsEnd::Cancelled);
            assert_eq!(report.frames.len(), 0);
            assert_eq!(report.coverage(), StatisticsCoverage::Partial);
        } else {
            assert_eq!(report.end, StatisticsEnd::EndOfStream);
            assert_eq!(report.frames.len(), 2);
            assert_eq!(report.coverage(), StatisticsCoverage::Complete);
        }
    }
    Ok(())
}
