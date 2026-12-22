// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Use the same verified scan, capture and hit index as Analyze.

use std::path::Path;

use studio_domain::analysis::{AnalysisFailure, ProblemKind, ScanOutcome};
use studio_domain::identity::IdentityCompletion;
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{Command, Event};
use studio_domain::statistics::{
    BlockFilter, CapturePolicy, HIT_PAGE_SIZE, HitPage, Statistics, StatisticsCoverage,
    StatisticsEnd, StatisticsKey, StatisticsQuery,
};
use studio_domain::task::{TaskFailure, TaskStatus};

use super::{
    OutputError, TaskOutput, Worker, WorkerError, analyze, failure, note, task, with_worker,
};

const DOCUMENT: u64 = 1;

pub(super) fn run(
    source: &Path,
    output: &TaskOutput,
    policy: CapturePolicy,
    filter: BlockFilter,
    hit: u64,
) -> Result<TaskStatus, OutputError> {
    let (result, cancelled) = with_worker(output, |worker| {
        collect(worker, source, policy, filter, hit)
    });
    let (status, evidence) = match result {
        Ok(Ok((report, page))) => {
            let export = report.export(page.as_deref(), hit);
            let status = if report.end == StatisticsEnd::Cancelled {
                TaskStatus::Cancelled
            } else if [export.coverage, export.cost_coverage, export.hit_coverage]
                .contains(&StatisticsCoverage::Partial)
            {
                TaskStatus::Partial
            } else {
                TaskStatus::Complete
            };
            task::finish(
                "statistics",
                (status, None),
                &export,
                output,
                &[source],
                |writer, status| write_text(writer, status, &export),
                &|| cancelled.requested(),
            )?;
            return Ok(status);
        }
        Err(error) | Ok(Err(error)) => (TaskStatus::from_failure(error.code), error),
    };
    task::finish(
        "statistics",
        (status, None),
        &evidence,
        output,
        &[source],
        |writer, status| writeln!(writer, "Statistics {status:?}. {}", evidence.reason),
        &|| cancelled.requested(),
    )?;
    Ok(status)
}

type Capture = (Box<Statistics>, Option<Box<HitPage>>);

fn collect(
    worker: &mut Worker,
    source: &Path,
    policy: CapturePolicy,
    filter: BlockFilter,
    hit: u64,
) -> Result<Result<Capture, TaskFailure>, WorkerError> {
    let source_summary = match analyze(worker, source)? {
        Ok(summary) => summary,
        Err(error) => return Ok(Err(error)),
    };
    if source_summary.outcome != ScanOutcome::Complete {
        let code = match source_summary.outcome {
            ScanOutcome::Stopped { problem } => match problem.kind {
                ProblemKind::Unsupported => AnalysisFailure::Unsupported,
                ProblemKind::Io => AnalysisFailure::Io,
                ProblemKind::Cancelled => AnalysisFailure::Cancelled,
                ProblemKind::Malformed | ProblemKind::LimitReached => AnalysisFailure::LimitReached,
            },
            _ => AnalysisFailure::LimitReached,
        };
        return Ok(Err(TaskFailure {
            code,
            reason:
                "The framing scan did not complete. Run analyze without --statistics for details."
                    .into(),
        }));
    }
    if worker.cancelled() {
        return Ok(Err(failure(AnalysisFailure::Cancelled)));
    }
    let document = DOCUMENT;
    let scan = worker.send(
        Command::AnalysisIdentityScan {
            document,
            selection: LayerDecodeSelection::Default,
            grain: GrainPolicy::Skip,
        },
        |scan| Some(Command::AnalysisCancelIdentity { document, scan }),
    )?;
    let summary = match worker.next(scan)? {
        Event::AnalysisIdentityScanned {
            document: DOCUMENT,
            summary,
        } => summary,
        event => return refused(event),
    };
    let Some(mut key) = StatisticsKey::from_scan(document, scan, &summary) else {
        return Ok(Err(TaskFailure {
            code: match summary.completion {
                IdentityCompletion::Cancelled => AnalysisFailure::Cancelled,
                IdentityCompletion::Stopped { .. } => AnalysisFailure::LimitReached,
                _ => AnalysisFailure::Unsupported,
            },
            reason: "The scan did not verify a complete coded timeline.".into(),
        }));
    };
    if source_summary.digest.as_deref() != Some(&key.digest) {
        return Ok(Err(failure(AnalysisFailure::SourceChanged)));
    }
    if worker.cancelled() {
        return Ok(Err(failure(AnalysisFailure::Cancelled)));
    }
    key.policy = policy;
    key.filter = Some(filter);
    let query = Box::new(StatisticsQuery {
        path: WirePath::from_path(source),
        key: key.clone(),
    });
    let job = worker.send(
        Command::Statistics {
            query,
            resume: None,
        },
        |job| Some(Command::StatisticsCancel { document, job }),
    )?;
    let report = loop {
        match worker.next(job)? {
            Event::StatisticsProgress { .. } => {}
            Event::StatisticsReady { report }
                if report.key == key
                    && report.bytes.reconciles()
                    && report.coded == summary.coded =>
            {
                break report;
            }
            event => return refused(event),
        }
    };
    fetch_page(worker, job, report, hit)
}

fn fetch_page(
    worker: &mut Worker,
    job: u64,
    report: Box<Statistics>,
    hit: u64,
) -> Result<Result<Capture, TaskFailure>, WorkerError> {
    let document = DOCUMENT;
    if worker.cancelled()
        || report.end == StatisticsEnd::Cancelled
        || (hit == 0 && report.hits.is_some_and(|h| h.retained == 0))
    {
        return Ok(Ok((report, None)));
    }
    if report.hits.is_none_or(|h| hit >= h.retained) {
        return Ok(Err(failure(AnalysisFailure::InvalidRequest)));
    }
    let count = HIT_PAGE_SIZE;
    let first = hit - hit % u64::from(count);
    let request = worker.send(
        Command::StatisticsPage {
            document,
            job,
            first,
            count,
        },
        |_| None,
    )?;
    match worker.next(request)? {
        Event::StatisticsPage { page } if page.matches(&report, job, first, count) => {
            Ok(Ok((report, Some(page))))
        }
        event => refused(event),
    }
}

fn refused(event: Event) -> Result<Result<Capture, TaskFailure>, WorkerError> {
    match event {
        Event::AnalysisFailed {
            document: DOCUMENT,
            code,
            message,
            ..
        } => {
            note(message);
            Ok(Err(failure(code)))
        }
        _ => Err(WorkerError::Unexpected("statistics reply")),
    }
}

fn write_text(
    writer: &mut dyn std::io::Write,
    status: TaskStatus,
    export: &studio_domain::statistics::StatisticsExport<'_>,
) -> std::io::Result<()> {
    let report = export.statistics;
    let policy = report.key.policy;
    let page = export.page;

    let b = report.bytes;
    writeln!(
        writer,
        "Statistics {status:?}. Coded start {}. Captured {} of {} coded frames. Coverage {:?}.",
        policy.first,
        report.frames.len(),
        report.coded,
        export.coverage
    )?;
    if let StatisticsEnd::Failed { message } = &report.end {
        writeln!(writer, "The read stopped. {message}")?;
    }
    writeln!(
        writer,
        "File {} bytes. Wrapper {}, prefixes {}, headers {}, payloads {}, unclassified {}.",
        b.timeline.file, b.wrapper, b.prefixes, b.headers, b.payloads, b.timeline.unclassified
    )?;
    write!(writer, "Query ")?;
    serde_json::to_writer(&mut *writer, &report.key)?;
    writeln!(writer)?;
    for (tree, t) in [
        ("Shared", report.shared),
        ("Luma", report.luma),
        ("Chroma", report.chroma),
    ] {
        if t.blocks == 0 {
            continue;
        }
        writeln!(
            writer,
            "{tree} tree. {} leaves, {} intra, {} inter, {} intra copy. CfL {}/{} chroma predictors. BAWP {}, adaptive MVD {}, skip mode {} of {} inter.",
            t.blocks,
            t.intra,
            t.inter,
            t.intra_copy,
            t.cfl,
            t.chroma_predictors,
            t.bawp,
            t.adaptive_mvd,
            t.skip_mode,
            t.inter
        )?;
    }
    writeln!(
        writer,
        "Estimated cost coverage {:?}. Hit coverage {:?}.",
        export.cost_coverage, export.hit_coverage
    )?;
    for frame in &report.frames {
        writeln!(
            writer,
            "Coded {}. {:?} structure. {} blocks. {} priced of {} operations. Estimate {}.",
            frame.ordinal,
            frame.coverage,
            frame.blocks,
            frame.cost.priced,
            frame.cost.observed,
            if frame.cost.priced == 0 {
                "unavailable".into()
            } else {
                format!("{} microbits", frame.cost.microbits)
            }
        )?;
    }
    if let Some(hits) = report.hits {
        writeln!(
            writer,
            "{} matches of {} examined, {} unknown, {} retained.",
            hits.matched, hits.examined, hits.unknown, hits.retained
        )?;
    }
    if let Some(page) = &page {
        for (i, row) in page.hits.iter().enumerate() {
            writeln!(
                writer,
                "Hit {}. Coded {} at byte {}. {:?}. Q index {}.",
                studio_domain::number(page.first + i as u64),
                row.ordinal,
                row.frame.coded_offset,
                row.id,
                row.qindex
            )?;
        }
    }
    writeln!(writer, "{}", export.accounting)
}
