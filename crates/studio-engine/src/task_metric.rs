// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Run metric task commands through the same inspect process as Studio.

use std::io::{self, Write};
use std::path::Path;
use std::process::ExitCode;

use studio_domain::compare::baseline::{
    Baseline, BaselineError, ComparisonIdentity, Measurement, MeasurementEnd, PsnrValue,
};
use studio_domain::compare::metrics::{
    Coverage, MAX_METRIC_ROWS_PER_MESSAGE, MetricRange, MetricRefusal, MetricRequest, MetricRow,
};
use studio_domain::compare::task::{ComparisonSummary, MetricDiagnostic, MetricResult};
use studio_domain::compare::{
    AlignmentBasis, ComparisonSession, ComparisonSetup, DescribeInput, Reference, Side, SideFacts,
    StreamInput,
};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::protocol::{Command, Event};
use studio_domain::task::{PublicationFailure, TaskStatus};
use studio_engine::cli::task::{self, Worker};
use studio_engine::cli::{MetricCommand, MetricOperation};
use studio_engine::regression::{encode_baseline, read_baseline};

pub(super) fn run(options: &MetricCommand) -> ExitCode {
    let (command, baseline) = match &options.operation {
        MetricOperation::Compare => ("compare", None),
        MetricOperation::Measure(_) => ("measure", None),
        MetricOperation::Regress(path) => ("regress", Some(path.as_path())),
    };
    let mut sources = vec![options.reference.as_path(), options.candidate.as_path()];
    sources.extend(baseline);
    let baseline = match baseline.map(read_baseline) {
        Some(Ok(Some(value))) => Some(value),
        Some(Ok(None)) => {
            return finish(
                command,
                options,
                &sources,
                Err(MetricDiagnostic::MissingBaseline),
                &|| false,
            );
        }
        Some(Err(error)) => {
            report_error(&error);
            return finish(
                command,
                options,
                &sources,
                Err(MetricDiagnostic::InvalidBaseline),
                &|| false,
            );
        }
        None => None,
    };
    let mut worker = match Worker::spawn(options.output.cancel_stdin) {
        Ok(worker) => worker,
        Err(error) => {
            report_error(&error);
            return finish(
                command,
                options,
                &sources,
                Err(MetricDiagnostic::Worker),
                &|| false,
            );
        }
    };
    let evidence = match inspect(&mut worker, options) {
        Ok(result) => result,
        Err(failure) => {
            drop(worker);
            return finish(command, options, &sources, Err(failure), &|| false);
        }
    };
    let was_cancelled = worker.cancelled();
    let cancellation = match worker.finish() {
        Ok(token) => token,
        Err(error) => {
            report_error(&error);
            let failure = if was_cancelled {
                MetricDiagnostic::Cancelled
            } else {
                MetricDiagnostic::Worker
            };
            return finish(command, options, &sources, Err(failure), &|| false);
        }
    };
    let cancelled = || cancellation.requested();
    let result = evaluated(evidence, options, baseline.as_ref(), &sources, &cancelled);
    finish(command, options, &sources, result, &cancelled)
}

enum BaselineOutput {
    NotWritten,
    Published,
    Failed(PublicationFailure),
}

fn finish(
    command: &str,
    options: &MetricCommand,
    sources: &[&Path],
    outcome: Result<(MetricResult, BaselineOutput), MetricDiagnostic>,
    cancelled: &dyn Fn() -> bool,
) -> ExitCode {
    let (result, baseline_output) =
        outcome.unwrap_or_else(|diagnostic| (diagnostic.into(), BaselineOutput::NotWritten));
    let (status, publication_failure) = match baseline_output {
        BaselineOutput::Failed(failure) => (TaskStatus::InfrastructureFailure, Some(failure)),
        _ => (result.status(), None),
    };
    let render = |out: &mut dyn Write| render(out, command, status, &result);
    match task::finish(
        command,
        (status, publication_failure),
        &result,
        &options.output,
        sources,
        render,
        &|| !matches!(baseline_output, BaselineOutput::Published) && cancelled(),
    ) {
        Ok(()) => ExitCode::from(status.exit_code()),
        Err(task::OutputError::Cancelled) => ExitCode::from(TaskStatus::Cancelled.exit_code()),
        Err(error) => {
            report_error(&error);
            ExitCode::from(TaskStatus::InfrastructureFailure.exit_code())
        }
    }
}

fn render(
    out: &mut dyn Write,
    command: &str,
    status: TaskStatus,
    result: &MetricResult,
) -> io::Result<()> {
    writeln!(out, "{command}: {status:?}")?;
    match result {
        MetricResult::Comparison { comparison } => {
            if let Some(coverage) = comparison.coverage {
                writeln!(
                    out,
                    "Matched pairs {}. Unmatched outputs A {} and B {}.",
                    coverage.pairs, coverage.only_a, coverage.only_b
                )?;
            }
        }
        MetricResult::Measurement { measurement, .. }
        | MetricResult::Regression { measurement, .. } => {
            writeln!(
                out,
                "Measured pairs {}. Scope {:?}.",
                measurement.measured, measurement.scope
            )?;
            let scores = &measurement.scores.all;
            writeln!(out, "Samples {}. SSE {}.", scores.samples, scores.sse)?;
            if let Some(mse) = scores.mse {
                writeln!(out, "MSE {mse} squared code values.")?;
                match scores.psnr {
                    PsnrValue::Infinite => writeln!(out, "PSNR is infinite.")?,
                    PsnrValue::Decibels { decibels } => writeln!(out, "PSNR {decibels} dB.")?,
                    PsnrValue::Unavailable => {}
                }
            }
        }
        MetricResult::Failure { diagnostic } => writeln!(out, "{diagnostic:?}")?,
    }
    Ok(())
}

fn report_error(error: &dyn std::fmt::Display) {
    let _ = writeln!(io::stderr(), "{}: {error}", studio_engine::ENGINE_NAME);
}

enum Evidence {
    Comparison(Box<ComparisonSummary>),
    Measurement(Box<Measurement>, Vec<MetricRow>),
}

fn inspect(worker: &mut Worker, options: &MetricCommand) -> Result<Evidence, MetricDiagnostic> {
    let stream = |file: &Path| StreamInput {
        path: WirePath::from_path(file),
        selection: LayerDecodeSelection::default(),
        encode: None,
    };
    let mut setup = ComparisonSetup::new(
        Reference::Stream(stream(&options.reference)),
        stream(&options.candidate),
    );
    setup.grain = options.grain;
    if let Some(offset) = options.offset {
        setup.basis = AlignmentBasis::AssumedOffset { offset };
    }
    let (revision, a) = describe(worker, &setup, Side::A)?;
    let (other, b) = describe(worker, &setup, Side::B)?;
    if revision != other {
        return Err(MetricDiagnostic::Worker);
    }
    let session =
        ComparisonSession::resolve(setup, revision, a, b).map_err(|_| MetricDiagnostic::Pairing)?;
    if matches!(options.operation, MetricOperation::Compare) {
        return compare(&session);
    }
    let request = MetricRequest::of(&session, options.range).map_err(|error| match error {
        MetricRefusal::Unsupported => MetricDiagnostic::UnsupportedMeasurement,
        MetricRefusal::TooManyPairs => MetricDiagnostic::MeasurementLimit,
        MetricRefusal::NoPairs if matches!(options.range, MetricRange::Rows { .. }) => {
            MetricDiagnostic::RangeIncomplete
        }
        _ => MetricDiagnostic::MeasurementRefused,
    })?;
    if let MetricRange::Rows { first, last } = options.range
        && request.coverage.rows != last - first + 1
    {
        return Err(MetricDiagnostic::RangeIncomplete);
    }
    measure(worker, &request)
}

fn describe(
    worker: &mut Worker,
    setup: &ComparisonSetup,
    side: Side,
) -> Result<(String, SideFacts), MetricDiagnostic> {
    let input: DescribeInput = setup.describe(side).map_err(|_| MetricDiagnostic::Worker)?;
    let id = worker
        .send(Command::CompareDescribe { input }, |_| None)
        .map_err(|_| worker_failure(worker))?;
    loop {
        match worker.next(id).map_err(|_| worker_failure(worker))? {
            Event::CompareProgress { .. } => {}
            Event::CompareDescribed {
                codec_revision,
                facts,
            } => return Ok((codec_revision, *facts)),
            Event::CompareFailed { code, .. } => {
                return Err(MetricDiagnostic::Input { side, code });
            }
            _ => return Err(MetricDiagnostic::Worker),
        }
    }
}

fn worker_failure(worker: &Worker) -> MetricDiagnostic {
    if worker.cancelled() {
        MetricDiagnostic::Cancelled
    } else {
        MetricDiagnostic::Worker
    }
}

fn compare(session: &ComparisonSession) -> Result<Evidence, MetricDiagnostic> {
    let identity = session.identity().ok_or(MetricDiagnostic::Worker)?;
    let identity = ComparisonIdentity::of(&identity).map_err(|_| MetricDiagnostic::Worker)?;
    let coverage = session.alignment().ok().map(|mapping| {
        let pairs = mapping.matched();
        let only_a = mapping.unmatched(Side::A);
        let only_b = mapping.unmatched(Side::B);
        Coverage {
            rows: pairs + only_a + only_b,
            pairs,
            only_a,
            only_b,
            outside: 0,
        }
    });
    Ok(Evidence::Comparison(Box::new(ComparisonSummary {
        identity,
        a_domain: session.a.domain,
        b_domain: session.b.domain,
        compatibility: session.compatibility(),
        coverage,
    })))
}

fn measure(worker: &mut Worker, request: &MetricRequest) -> Result<Evidence, MetricDiagnostic> {
    let id = worker
        .send(
            Command::CompareMeasure {
                request: Box::new(request.clone()),
            },
            |measurement| Some(Command::CompareMeasureCancel { measurement }),
        )
        .map_err(|_| worker_failure(worker))?;
    let mut rows = Vec::new();
    loop {
        match worker.next(id).map_err(|_| worker_failure(worker))? {
            Event::CompareMetricRows { first, rows: page }
                if first == rows.len() as u64
                    && !page.is_empty()
                    && page.len() <= MAX_METRIC_ROWS_PER_MESSAGE
                    && first + page.len() as u64 <= request.coverage.pairs =>
            {
                rows.extend(page);
            }
            Event::CompareMeasured { measured, end } if measured <= rows.len() as u64 => {
                rows.truncate(usize::try_from(measured).map_err(|_| MetricDiagnostic::Worker)?);
                let measurement = Measurement::from_rows(request, &rows, end)
                    .map_err(|_| MetricDiagnostic::Worker)?;
                return Ok(Evidence::Measurement(Box::new(measurement), rows));
            }
            _ => return Err(MetricDiagnostic::Worker),
        }
    }
}

fn evaluated(
    evidence: Evidence,
    options: &MetricCommand,
    baseline: Option<&Baseline>,
    sources: &[&Path],
    cancelled: &dyn Fn() -> bool,
) -> Result<(MetricResult, BaselineOutput), MetricDiagnostic> {
    let (measurement, rows) = match evidence {
        Evidence::Comparison(comparison) => {
            return if cancelled() {
                Err(MetricDiagnostic::Cancelled)
            } else {
                Ok((
                    MetricResult::Comparison { comparison },
                    BaselineOutput::NotWritten,
                ))
            };
        }
        Evidence::Measurement(measurement, rows) => (measurement, rows),
    };
    if cancelled() && !matches!(measurement.end, MeasurementEnd::Cancelled) {
        return Err(MetricDiagnostic::Cancelled);
    }
    if let Some(baseline) = baseline {
        let regression = baseline.evaluate(&measurement);
        return Ok((
            MetricResult::Regression {
                measurement,
                rows,
                baseline: Box::new(baseline.clone()),
                regression,
            },
            BaselineOutput::NotWritten,
        ));
    }
    let baseline_output = if matches!(measurement.end, MeasurementEnd::Complete)
        && let MetricOperation::Measure(Some(new)) = &options.operation
    {
        let baseline = match new.expected_sse {
            Some(sse) => {
                Baseline::with_expected_sse(&measurement, sse, new.threshold, new.coverage)
            }
            None => Baseline::new(&measurement, new.threshold, new.coverage),
        };
        let baseline = match baseline {
            Ok(baseline) => baseline,
            Err(error) => {
                report_error(&error);
                return Err(match error {
                    BaselineError::Coverage => MetricDiagnostic::BaselineCoverage,
                    BaselineError::ExpectedSse => MetricDiagnostic::BaselineExpectation,
                    _ => MetricDiagnostic::BaselineWrite,
                });
            }
        };
        publish_baseline(&new.path, &baseline, sources, cancelled)?
    } else {
        BaselineOutput::NotWritten
    };
    Ok((
        MetricResult::Measurement { measurement, rows },
        baseline_output,
    ))
}

fn publish_baseline(
    path: &Path,
    baseline: &Baseline,
    sources: &[&Path],
    cancelled: &dyn Fn() -> bool,
) -> Result<BaselineOutput, MetricDiagnostic> {
    let bytes = match encode_baseline(baseline) {
        Ok(bytes) => bytes,
        Err(error) => {
            report_error(&error);
            return Ok(BaselineOutput::Failed(
                PublicationFailure::InstallationUnconfirmed,
            ));
        }
    };
    match task::publish(path, sources, &bytes, cancelled) {
        Ok(()) => Ok(BaselineOutput::Published),
        Err(task::OutputError::Cancelled) => Err(MetricDiagnostic::Cancelled),
        Err(error) => {
            report_error(&error);
            Ok(BaselineOutput::Failed(error.publication_failure()))
        }
    }
}
