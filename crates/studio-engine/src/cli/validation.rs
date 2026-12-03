// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! File-oriented access to the existing framed analyze and batch validation services.

use std::io::{self, Read, Write};
use std::path::Path;

use studio_domain::analysis::{
    AnalysisFailure, DocumentSummary, MAX_PAGE_ELEMENTS, ProblemKind, ScanOutcome,
};
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, Event};
use studio_domain::task::{
    AnalyzeResult, MAX_TASK_REPORT_BYTES, TaskFailure, TaskStatus, ValidateOutcome, ValidateResult,
};
use studio_domain::validation::{
    BatchOutcome, ContextIdentity, Finding, MAX_EXTERNAL_HLS_BYTES, MAX_VALIDATION_FINDINGS,
    ValidationCompletion, ValidationSettings,
};

use super::task::{self, Cancellation, OutputError, Worker, WorkerError};
use super::{TaskCommand, TaskOutput};
use crate::inspect::{report, validation};

/// Performs one task and prints its final result.
///
/// # Errors
/// Returns an error if stdout or the optional report file cannot receive the result.
pub fn run(
    source: &Path,
    command: TaskCommand,
    output: &TaskOutput,
) -> Result<TaskStatus, OutputError> {
    match command {
        TaskCommand::Analyze => run_analyze(source, output),
        TaskCommand::Validate {
            strict,
            external_hls,
        } => run_validate(source, strict, external_hls.as_deref(), output),
    }
}

fn run_analyze(source: &Path, output: &TaskOutput) -> Result<TaskStatus, OutputError> {
    let (result, cancelled) = with_worker(output, |worker| analyze(worker, source));
    let source_name = task::display_name(source);
    let (status, result) = match result {
        Ok(Ok(analysis)) => (
            analyze_status(&analysis),
            AnalyzeResult {
                source: source_name,
                analysis: Some(analysis),
                failure: None,
            },
        ),
        Ok(Err(failure)) | Err(failure) => (
            failure_status(failure.code),
            AnalyzeResult {
                source: source_name,
                analysis: None,
                failure: Some(failure),
            },
        ),
    };
    task::finish(
        "analyze",
        status,
        &result,
        output,
        &[source],
        |writer| write_analyze(writer, status, &result),
        &|| cancelled.requested(),
    )?;
    Ok(status)
}

fn run_validate(
    source: &Path,
    strict: bool,
    external_hls: Option<&Path>,
    output: &TaskOutput,
) -> Result<TaskStatus, OutputError> {
    let source_name = task::display_name(source);
    let (result, cancelled, context) = match settings(strict, external_hls) {
        Ok((settings, context)) => {
            let (result, cancelled) =
                with_worker(output, |worker| validate(worker, source, settings));
            (result, cancelled, context)
        }
        Err(failure) => (Err(failure), Cancellation::default(), None),
    };
    let (status, outcome, findings) = match result {
        Ok((
            BatchOutcome::Validated {
                fingerprint,
                digest,
                summary,
                total,
            },
            findings,
        )) => {
            let policy_failed = summary.policy_failed();
            let status = match summary.completion {
                ValidationCompletion::EndOfInput
                    if summary.finalized
                        && summary.checked_obus > 0
                        && summary.malformed_units == 0
                        && digest.bytes == fingerprint.len =>
                {
                    if policy_failed {
                        TaskStatus::PolicyFailed
                    } else {
                        TaskStatus::Complete
                    }
                }
                ValidationCompletion::Cancelled => TaskStatus::Cancelled,
                ValidationCompletion::Unsupported => TaskStatus::Unsupported,
                ValidationCompletion::Io { .. } => TaskStatus::InfrastructureFailure,
                _ => TaskStatus::Partial,
            };
            (
                status,
                ValidateOutcome::Validated {
                    fingerprint,
                    digest,
                    validation: summary,
                    policy_failed,
                    retained: total,
                },
                findings,
            )
        }
        Ok((BatchOutcome::Failed { code, message }, _)) => {
            note(&message);
            declined_validation(failure(code), strict, context)
        }
        Err(failure) => declined_validation(failure, strict, context),
    };
    let result = ValidateResult {
        source: source_name,
        outcome,
        findings,
    };
    let sources = [source, external_hls.unwrap_or(source)];
    task::finish(
        "validate",
        status,
        &result,
        output,
        &sources,
        |writer| write_validate(writer, status, &result),
        &|| cancelled.requested(),
    )?;
    Ok(status)
}

fn declined_validation(
    failure: TaskFailure,
    strict: bool,
    context: Option<ContextIdentity>,
) -> (TaskStatus, ValidateOutcome, Vec<Finding>) {
    (
        failure_status(failure.code),
        ValidateOutcome::Failed {
            code: failure.code,
            reason: failure.reason,
            strict,
            context,
        },
        Vec::new(),
    )
}

fn with_worker<T>(
    output: &TaskOutput,
    operation: impl FnOnce(&mut Worker) -> Result<T, WorkerError>,
) -> (Result<T, TaskFailure>, Cancellation) {
    let mut worker = match Worker::spawn(output.cancel_stdin) {
        Ok(worker) => worker,
        Err(error) => return (Err(worker_failed(&error)), Cancellation::default()),
    };
    let result = match operation(&mut worker) {
        Ok(result) => result,
        Err(error) => {
            let failure = if worker.cancelled() {
                failure(AnalysisFailure::Cancelled)
            } else {
                worker_failed(&error)
            };
            return (Err(failure), Cancellation::default());
        }
    };
    match worker.finish() {
        Ok(cancelled) => (Ok(result), cancelled),
        Err(error) => (Err(worker_failed(&error)), Cancellation::default()),
    }
}

fn worker_failed(error: &WorkerError) -> TaskFailure {
    note(error);
    TaskFailure {
        code: AnalysisFailure::Io,
        reason: "The inspect worker could not return a result.".into(),
    }
}

fn analyze(
    worker: &mut Worker,
    source: &Path,
) -> Result<Result<DocumentSummary, TaskFailure>, WorkerError> {
    const DOCUMENT: u64 = 1;
    let request = worker.send(
        Command::AnalysisOpen {
            document: DOCUMENT,
            source: WirePath::from_path(source),
            expected: None,
        },
        |_| Some(Command::AnalysisCancel { document: DOCUMENT }),
    )?;
    match worker.next(request)? {
        Event::AnalysisOpened {
            document: DOCUMENT,
            summary,
        } => Ok(Ok(summary)),
        Event::AnalysisFailed {
            document: DOCUMENT,
            code,
            message,
        } => {
            note(message);
            Ok(Err(failure(code)))
        }
        Event::AnalysisChanged {
            document: DOCUMENT, ..
        } => Ok(Err(failure(AnalysisFailure::SourceChanged))),
        _ => Err(WorkerError::Unexpected("analysis reply")),
    }
}

fn analyze_status(summary: &DocumentSummary) -> TaskStatus {
    match &summary.outcome {
        ScanOutcome::Complete
            if summary
                .digest
                .as_deref()
                .is_some_and(|digest| digest.bytes == summary.fingerprint.len) =>
        {
            TaskStatus::Complete
        }
        ScanOutcome::Stopped { problem } => match problem.kind {
            ProblemKind::Unsupported => TaskStatus::Unsupported,
            ProblemKind::Io => TaskStatus::InfrastructureFailure,
            ProblemKind::Cancelled => TaskStatus::Cancelled,
            _ => TaskStatus::Partial,
        },
        _ => TaskStatus::Partial,
    }
}

fn settings(
    strict: bool,
    external_hls: Option<&Path>,
) -> Result<(ValidationSettings, Option<ContextIdentity>), TaskFailure> {
    let external_hls = external_hls
        .map(read_context)
        .transpose()
        .map_err(|error| {
            note(&error);
            TaskFailure {
                code: AnalysisFailure::Io,
                reason: "Cannot read the external AV2 context.".into(),
            }
        })?;
    let settings = ValidationSettings {
        strict,
        external_hls,
    };
    let context = validation::check_settings(&settings).map_err(|error| {
        note(&error.message);
        // Diagnostics for these bounded bytes contain no path.
        TaskFailure {
            code: error.code,
            reason: error.message,
        }
    })?;
    Ok((settings, context))
}

fn read_context(path: &Path) -> io::Result<Vec<u8>> {
    if !path.metadata()?.is_file() {
        return Err(io::Error::other(
            "External AV2 context requires a regular file.",
        ));
    }
    let file = crate::source::open_verified(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(
            "External AV2 context requires a regular file.",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_EXTERNAL_HLS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn validate(
    worker: &mut Worker,
    source: &Path,
    settings: ValidationSettings,
) -> Result<(BatchOutcome, Vec<Finding>), WorkerError> {
    let validation = worker.send(
        Command::BatchValidate {
            source: WirePath::from_path(source),
            settings,
        },
        |validation| Some(Command::BatchCancel { validation }),
    )?;
    let outcome = loop {
        match worker.next(validation)? {
            Event::BatchValidating { validation: id } if id == validation => {}
            Event::BatchValidated { outcome } => break *outcome,
            _ => return Err(WorkerError::Unexpected("validation reply")),
        }
    };
    let findings = match &outcome {
        BatchOutcome::Validated { total, .. } => findings(worker, validation, *total)?,
        BatchOutcome::Failed { .. } => Vec::new(),
    };
    Ok((outcome, findings))
}

fn findings(worker: &mut Worker, validation: u64, total: u64) -> Result<Vec<Finding>, WorkerError> {
    if total > u64::from(MAX_VALIDATION_FINDINGS) {
        return Err(WorkerError::Unexpected("finding count"));
    }
    let mut all = Vec::new();
    let mut budget = MAX_TASK_REPORT_BYTES;
    let mut first = 0;
    while first < total {
        let request = worker.send(
            Command::BatchFindings {
                validation,
                first,
                count: MAX_PAGE_ELEMENTS,
            },
            |_| None,
        )?;
        let Event::BatchFindings {
            validation: id,
            first: start,
            total: retained,
            findings,
        } = worker.next(request)?
        else {
            return Err(WorkerError::Unexpected("findings reply"));
        };
        let end = first + findings.len() as u64;
        if id != validation
            || start != first
            || retained != total
            || end <= first
            || end > total
            || findings.len() > MAX_PAGE_ELEMENTS as usize
        {
            return Err(WorkerError::Unexpected("findings page"));
        }
        let bytes =
            serde_json::to_vec(&findings).map_err(studio_domain::protocol::ProtocolError::from)?;
        budget = budget
            .checked_sub(bytes.len())
            .ok_or(WorkerError::Unexpected("report size"))?;
        all.extend(findings);
        first = end;
    }
    Ok(all)
}

fn failure(code: AnalysisFailure) -> TaskFailure {
    TaskFailure {
        code,
        reason: report::failure_reason(code).into(),
    }
}

fn failure_status(code: AnalysisFailure) -> TaskStatus {
    match code {
        AnalysisFailure::Cancelled => TaskStatus::Cancelled,
        AnalysisFailure::Unsupported => TaskStatus::Unsupported,
        AnalysisFailure::LimitReached => TaskStatus::Partial,
        AnalysisFailure::InvalidRequest => TaskStatus::UsageError,
        _ => TaskStatus::InfrastructureFailure,
    }
}

fn note(message: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "{}: {message}", crate::ENGINE_NAME);
}

fn write_analyze(
    writer: &mut dyn Write,
    status: TaskStatus,
    result: &AnalyzeResult,
) -> io::Result<()> {
    writeln!(writer, "Analyze {:?} {status:?}", result.source)?;
    if let Some(analysis) = &result.analysis {
        writeln!(
            writer,
            "Framing {:?}. Packets {}. OBUs {}. Unparsed regions {}.",
            analysis.framing, analysis.packets, analysis.obus, analysis.unparsed,
        )?;
        if let Some(digest) = &analysis.digest {
            writeln!(
                writer,
                "SHA-256 {} ({} bytes read).",
                digest.sha256, digest.bytes
            )?;
        }
        writeln!(writer, "Coverage {:?}", analysis.outcome)?;
    }
    if let Some(failure) = &result.failure {
        writeln!(writer, "{}", failure.reason)?;
    }
    Ok(())
}

fn write_validate(
    writer: &mut dyn Write,
    status: TaskStatus,
    result: &ValidateResult,
) -> io::Result<()> {
    writeln!(writer, "Validate {:?} {status:?}", result.source)?;
    match &result.outcome {
        ValidateOutcome::Validated {
            validation, digest, ..
        } => {
            writeln!(
                writer,
                "Coverage {:?}. Checked {} OBUs.",
                validation.completion, validation.checked_obus
            )?;
            writeln!(
                writer,
                "SHA-256 {} ({} bytes read).",
                digest.sha256, digest.bytes
            )?;
            writeln!(
                writer,
                "Errors {}. Warnings {}. Info {}. Omitted {}.",
                validation.errors, validation.warnings, validation.info, validation.omitted
            )?;
            for item in &result.findings {
                writeln!(
                    writer,
                    "{:?} {} {:?} {}",
                    item.severity, item.rule_id, item.file_offset, item.message
                )?;
            }
        }
        ValidateOutcome::Failed { reason, .. } => {
            writeln!(writer, "{reason}")?;
        }
    }
    Ok(())
}
