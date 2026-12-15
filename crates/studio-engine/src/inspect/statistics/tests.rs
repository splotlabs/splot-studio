// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::path::Path;
use std::sync::mpsc;
use std::thread;

use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::read_event;
use studio_domain::statistics::{CapturePolicy, MAX_COST_INPUT_BYTES, StatisticsCoverage};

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
            first: 0,
            stride: 1,
            frames: 2,
            records: 64,
            cost_pages: 16,
        },
    };
    Ok((opened, Box::new(StatisticsQuery { path, key })))
}

pub(super) fn running() -> Cancellation {
    Cancellation {
        stopped: std::sync::Arc::default(),
        requested: std::sync::Arc::default(),
    }
}

#[test]
fn aggregate_input_limit_stops_before_an_incomplete_unit() -> Result<(), Refusal> {
    let (mut doc, query) = fixture()?;
    let mut task = prepare(doc.document_mut(), query)?;
    task.report.replay_bytes = MAX_COST_INPUT_BYTES - 84;
    let report = task.run(&running(), |_| {}).result?;
    assert_eq!(report.replay_bytes, MAX_COST_INPUT_BYTES);
    assert_eq!(report.coverage(), StatisticsCoverage::Complete);
    assert_eq!(report.cost_coverage(), StatisticsCoverage::Partial);
    assert_eq!(report.frames[0].cost.observed, 0);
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
            active: None,
        };
        scheduler.handle((3, 1, Request::Evidence(EvidenceRequest::Statistics(query))));
        assert!(scheduler.active.is_some());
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
            stopped: std::sync::Arc::clone(&shared.stopped),
            requested: shared
                .ledger()
                .flag(operation)
                .cloned()
                .ok_or_else(|| invalid("Missing job."))?,
        };
        let task = prepare(doc.document_mut(), query)?;
        if early {
            shared.cancel(4, operation);
        }
        let outcome = task.run(&cancel, |_| {});
        if !early {
            shared.cancel(4, operation);
        }
        let (answer, pending) = outcome.finish(doc.document_mut(), 3)?;
        assert!(pending.is_none());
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

#[test]
fn cancelled_replacement_preserves_the_previous_hit_index() -> Result<(), Refusal> {
    let (mut doc, mut query) = fixture()?;
    query.key.filter = Some(studio_domain::statistics::BlockFilter::default());
    let doc = doc.document_mut();
    let first = prepare(doc, query.clone())?.run(&running(), |_| {});
    let (_, index) = first.finish(doc, 3)?;
    doc.keep_hits(index.ok_or_else(|| invalid("Missing test index."))?);
    let selected = doc.hit_page(3, 1, 1)?;
    for (job, early) in [(4, true), (5, false)] {
        let shared = Shared::new(Vec::new());
        let operation = Pending::Statistics { document: 1, job };
        shared.ledger().queue(operation);
        let cancel = running();
        cancel
            .requested
            .store(early, std::sync::atomic::Ordering::SeqCst);
        let next = prepare(doc, query.clone())?.run(&cancel, |_| {});
        let (answer, index) = next.finish(doc, job)?;
        assert_eq!(index.is_some(), !early);
        shared.cancel(6, operation);
        crate::inspect::settle_evidence(
            &shared,
            job,
            operation,
            answer,
            index.map(|v| (&mut *doc, crate::inspect::EvidenceIndex::Hits(v))),
        );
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
            return Err(invalid("Missing cancelled result."));
        };
        assert_eq!(report.hit_coverage(), StatisticsCoverage::Partial);
        assert!(
            !report
                .hits
                .ok_or_else(|| invalid("Missing counts."))?
                .indexed
        );
        assert_eq!(doc.hit_page(3, 1, 1)?, selected);
        assert!(doc.hit_page(job, 0, 1).is_err());
    }
    Ok(())
}
