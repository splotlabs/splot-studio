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
    Coverage, MetricEnd, MetricRange, MetricRefusal, MetricRequest, MetricRow, VmafRequest,
};
use studio_domain::compare::task::{ComparisonSummary, MetricDiagnostic, MetricResult};
use studio_domain::compare::{
    AlignmentBasis, ComparisonSession, ComparisonSetup, DescribeInput, Reference, Side, SideFacts,
    StreamInput,
};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::protocol::{Command, Event};
use studio_domain::task::TaskStatus;
use studio_engine::cli::task::{self, OutputFile, Worker};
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
        Some(Ok(Some(value)))
            if value.structural_metric() == options.structural
                && value.vmaf_request().map(|req| req.model) == options.vmaf =>
        {
            Some(value)
        }
        Some(Ok(Some(value))) => {
            return finish(
                command,
                options,
                &sources,
                Err(MetricDiagnostic::BaselineMetric {
                    expected: value.structural_metric(),
                    requested: options.structural,
                    expected_vmaf: value.vmaf_request().map(|req| req.model),
                    requested_vmaf: options.vmaf,
                }),
                &|| false,
            );
        }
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
    let result = evaluated(evidence, options, baseline.as_ref(), &cancelled);
    finish(command, options, &sources, result, &cancelled)
}

fn finish(
    command: &str,
    options: &MetricCommand,
    sources: &[&Path],
    outcome: Result<(MetricResult, Option<OutputFile<'_>>), MetricDiagnostic>,
    cancelled: &dyn Fn() -> bool,
) -> ExitCode {
    let (result, file) = outcome.unwrap_or_else(|diagnostic| (diagnostic.into(), None));
    let status = match file {
        Some(OutputFile::EncodingFailed) => TaskStatus::InfrastructureFailure,
        _ => result.status(),
    };
    let publication_requested = file.is_some() || options.output.report.is_some();
    match task::finish(
        command,
        (status, file),
        &result,
        &options.output,
        sources,
        |out, status| render(out, command, status, &result),
        cancelled,
    ) {
        Ok(()) => ExitCode::from(status.exit_code()),
        Err(task::OutputError::Cancelled) => ExitCode::from(TaskStatus::Cancelled.exit_code()),
        Err(error @ task::OutputError::Encode(_)) if options.output.json => {
            report_error(&error);
            let failure = MetricResult::from(MetricDiagnostic::ResultEncoding);
            let file = publication_requested.then_some(OutputFile::EncodingFailed);
            if let Err(error) = task::finish(
                command,
                (failure.status(), file),
                &failure,
                &options.output,
                sources,
                |out, status| render(out, command, status, &failure),
                &|| false,
            ) {
                report_error(&error);
            }
            ExitCode::from(failure.status().exit_code())
        }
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
            if let Some(structural) = measurement.structural {
                writeln!(
                    out,
                    "{} {}.",
                    structural.metric.id(),
                    structural.all.value()
                )?;
                for (plane, score) in ["Y", "U", "V"].into_iter().zip(structural.planes) {
                    if let Some(score) = score {
                        writeln!(out, "Plane {plane} {}.", score.value())?;
                    }
                }
            }
            if let Some(vmaf) = measurement.vmaf
                && let Some(req) = measurement.identity.vmaf
            {
                writeln!(
                    out,
                    "{} mean {} (harmonic_mean {}, min {}, max {}).",
                    req.model.id(),
                    vmaf.mean.value(),
                    vmaf.harmonic_mean.value(),
                    vmaf.min.value(),
                    vmaf.max.value(),
                )?;
                if let Some(runtime) = &measurement.identity.vmaf_runtime {
                    writeln!(
                        out,
                        "VMAF runtime libvmaf {} ({}) model SHA-256 {}.",
                        runtime.build.library_version,
                        runtime.build.source_tag,
                        runtime.model_sha256,
                    )?;
                }
            }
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
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::BaselineMetric { .. },
        } => writeln!(
            out,
            "Use the same --metric option that created the baseline."
        )?,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::StructuralSize { minimum },
        } => writeln!(
            out,
            "The selected metric needs at least {minimum} samples on each side of each plane."
        )?,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::VmafSize { minimum },
        } => writeln!(
            out,
            "VMAF needs at least {minimum} samples on each side of the visible luma plane."
        )?,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::VmafUnsupportedTransfer { transfer },
        } => writeln!(
            out,
            "VMAF SDR models do not support transfer characteristic {transfer}. Studio applies no tone mapping."
        )?,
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
    let request = MetricRequest::of_with_metrics(
        &session,
        options.range,
        options.structural,
        options.vmaf.map(VmafRequest::new),
    )
    .map_err(|error| match error {
        MetricRefusal::Unsupported => MetricDiagnostic::UnsupportedMeasurement,
        MetricRefusal::StructuralSize { minimum } => MetricDiagnostic::StructuralSize { minimum },
        MetricRefusal::VmafSize { minimum } => MetricDiagnostic::VmafSize { minimum },
        MetricRefusal::VmafUnsupportedTransfer { transfer } => {
            MetricDiagnostic::VmafUnsupportedTransfer { transfer }
        }
        MetricRefusal::TooManyPairs | MetricRefusal::VmafTooManyPairs => {
            MetricDiagnostic::MeasurementLimit
        }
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
                y4m_header_proof: None,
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
                    && page.len() <= request.rows_per_message()
                    && first + page.len() as u64 <= request.coverage.pairs
                    && page.iter().all(|row| request.accepts_row(row)) =>
            {
                rows.extend(page);
            }
            Event::CompareMeasured {
                measured,
                end,
                vmaf_runtime,
                ..
            } if measured <= rows.len() as u64 => {
                rows.truncate(usize::try_from(measured).map_err(|_| MetricDiagnostic::Worker)?);
                if let MetricEnd::Failed { ref message, .. } = end {
                    report_error(message);
                }
                let measurement = Measurement::from_rows_with_vmaf(
                    request,
                    &rows,
                    end,
                    vmaf_runtime.map(|rt| *rt),
                )
                .map_err(|_| MetricDiagnostic::Worker)?;
                return Ok(Evidence::Measurement(Box::new(measurement), rows));
            }
            _ => return Err(MetricDiagnostic::Worker),
        }
    }
}

fn evaluated<'options>(
    evidence: Evidence,
    options: &'options MetricCommand,
    baseline: Option<&Baseline>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(MetricResult, Option<OutputFile<'options>>), MetricDiagnostic> {
    let (measurement, rows) = match evidence {
        Evidence::Comparison(comparison) => {
            return if cancelled() {
                Err(MetricDiagnostic::Cancelled)
            } else {
                Ok((MetricResult::Comparison { comparison }, None))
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
            None,
        ));
    }
    let file = if matches!(measurement.end, MeasurementEnd::Complete)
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
        Some(match encode_baseline(&baseline) {
            Ok(bytes) => OutputFile::Prepared {
                path: &new.path,
                bytes,
            },
            Err(error) => {
                report_error(&error);
                OutputFile::EncodingFailed
            }
        })
    } else {
        None
    };
    Ok((MetricResult::Measurement { measurement, rows }, file))
}
