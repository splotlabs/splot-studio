// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! File-oriented access to the existing framed analyze and batch validation services.

use std::io::{self, Read, Write};
use std::path::Path;

use serde::Serialize;
use studio_domain::analysis::{AnalysisFailure, DocumentSummary, MAX_PAGE_ELEMENTS};
use studio_domain::buffer::BufferPage;
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, Event};
use studio_domain::task::{
    AnalyzeResult, MAX_TASK_REPORT_BYTES, TaskFailure, TaskStatus, ValidateOutcome, ValidateResult,
};
use studio_domain::validation::{
    BatchOutcome, ContextIdentity, Finding, MAX_EXTERNAL_HLS_BYTES, MAX_VALIDATION_FINDINGS,
    ValidationSettings,
};

mod statistics;

use super::task::{self, Cancellation, OutputError, Worker, WorkerError};
use super::{TaskCommand, TaskOutput};
use crate::inspect::{report, validation};

/// Room in a report for the source name, its identity and the task result.
const ENVELOPE_BYTES: usize = 16 << 10;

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
        TaskCommand::Statistics {
            policy,
            filter,
            hit,
        } => statistics::run(source, output, policy, filter, hit),
        TaskCommand::Validate {
            buffer,
            strict,
            external_hls,
        } => run_validate(source, buffer, strict, external_hls.as_deref(), output),
    }
}

fn run_analyze(source: &Path, output: &TaskOutput) -> Result<TaskStatus, OutputError> {
    let (result, cancelled) = with_worker(output, |worker| analyze(worker, source));
    let (analysis, failure) = match result {
        Ok(Ok(analysis)) => (Some(analysis), None),
        Ok(Err(failure)) | Err(failure) => (None, Some(failure)),
    };
    let result = AnalyzeResult {
        source: task::display_name(source),
        analysis,
        failure,
    };
    let status = result.status();
    task::finish(
        "analyze",
        (status, None),
        &result,
        output,
        &[source],
        |writer, status| write_analyze(writer, status, &result),
        &|| cancelled.requested(),
    )?;
    Ok(status)
}

fn run_validate(
    source: &Path,
    buffer: bool,
    strict: bool,
    external_hls: Option<&Path>,
    output: &TaskOutput,
) -> Result<TaskStatus, OutputError> {
    let (result, cancelled) = match settings(buffer, strict, external_hls) {
        Ok((settings, context)) => {
            let (result, cancelled) = with_worker(output, |worker| {
                validate(worker, source, settings, context.as_ref())
            });
            (
                result.unwrap_or_else(|failure| {
                    declined_validation(source, failure, strict, buffer, context)
                }),
                cancelled,
            )
        }
        Err(failure) => (
            declined_validation(source, failure, strict, buffer, None),
            Cancellation::default(),
        ),
    };
    let status = result.status();
    let sources = [source, external_hls.unwrap_or(source)];
    task::finish(
        "validate",
        (status, None),
        &result,
        output,
        &sources,
        |writer, status| write_validate(writer, status, &result),
        &|| cancelled.requested(),
    )?;
    Ok(status)
}

fn declined_validation(
    source: &Path,
    failure: TaskFailure,
    strict: bool,
    buffer_requested: bool,
    context: Option<ContextIdentity>,
) -> ValidateResult {
    ValidateResult {
        source: task::display_name(source),
        outcome: ValidateOutcome::Failed {
            code: failure.code,
            reason: failure.reason,
            buffer_requested,
            strict,
            context,
        },
        findings: Vec::new(),
        buffer_pages: Vec::new(),
    }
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
            ..
        } => Ok(Ok(*summary)),
        Event::AnalysisFailed {
            document: DOCUMENT,
            code,
            message,
            ..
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

fn settings(
    buffer: bool,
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
        buffer,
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
    context: Option<&ContextIdentity>,
) -> Result<ValidateResult, WorkerError> {
    let requested = settings.buffer;
    let strict = settings.strict;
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
    let (fingerprint, digest, mut summary, total) = match outcome {
        BatchOutcome::Failed { code, message } => {
            note(&message);
            return Ok(declined_validation(
                source,
                failure(code),
                strict,
                requested,
                context.cloned(),
            ));
        }
        BatchOutcome::Validated {
            fingerprint,
            digest,
            summary,
            total,
        } => (fingerprint, digest, summary, total),
    };
    if requested != summary.buffer.is_some()
        || summary.strict != strict
        || summary.context.as_ref() != context
        || summary.schema != studio_domain::validation::VALIDATION_SCHEMA
        || summary.codec_revision != env!("SPLOT_CODEC_REVISION")
    {
        return Err(WorkerError::Unexpected("validation identity"));
    }
    let mut budget = MAX_TASK_REPORT_BYTES - ENVELOPE_BYTES;
    if !takes_room(&mut budget, &summary)? {
        return Err(WorkerError::Unexpected("report size"));
    }
    let buffer_pages = if let Some(check) = &summary.buffer {
        if !check.valid_summary() || (check.events != 0 && digest.bytes != fingerprint.len) {
            return Err(WorkerError::Unexpected("buffer coverage"));
        }
        let pages = buffer_pages(worker, validation, &digest, check.events, &mut budget)?;
        if !summary.matches_buffer(&pages, digest.bytes) {
            return Err(WorkerError::Unexpected("buffer evidence"));
        }
        pages
    } else {
        Vec::new()
    };
    let findings = findings(worker, validation, total, budget)?;
    let retained = findings.len() as u64;
    summary.omitted += total - retained;
    Ok(ValidateResult {
        source: task::display_name(source),
        outcome: ValidateOutcome::Validated {
            fingerprint,
            digest,
            policy_failed: summary.policy_failed(),
            validation: summary,
            retained,
        },
        findings,
        buffer_pages,
    })
}

/// Takes the JSON size of `value` from `budget`, if there is room.
fn takes_room(budget: &mut usize, value: &impl Serialize) -> Result<bool, WorkerError> {
    let bytes = serde_json::to_vec(value).map_err(studio_domain::protocol::ProtocolError::from)?;
    // One more byte for the comma of a list.
    let rest = budget.checked_sub(bytes.len() + 1);
    *budget = rest.unwrap_or(*budget);
    Ok(rest.is_some())
}

fn buffer_pages(
    worker: &mut Worker,
    validation: u64,
    digest: &studio_domain::analysis::SourceDigest,
    events: u32,
    budget: &mut usize,
) -> Result<Vec<BufferPage>, WorkerError> {
    let mut pages = Vec::new();
    let mut first = 0;
    while first < events {
        let page = u32::try_from(pages.len())
            .map_err(|_| WorkerError::Unexpected("buffer page number"))?;
        let request = worker.send(Command::BatchBufferPage { validation, page }, |_| None)?;
        let Event::BatchBufferPage {
            validation: id,
            page: number,
            digest: source,
            data,
        } = worker.next(request)?
        else {
            return Err(WorkerError::Unexpected("buffer reply"));
        };
        if id != validation
            || page != number
            || source != *digest
            || data.events.is_empty()
            || data.events.len() > studio_domain::buffer::BUFFER_PAGE
        {
            return Err(WorkerError::Unexpected("buffer identity"));
        }
        if !takes_room(budget, &data)? {
            return Err(WorkerError::Unexpected("buffer report size"));
        }
        first += u32::try_from(data.events.len())
            .map_err(|_| WorkerError::Unexpected("buffer event count"))?;
        pages.push(*data);
    }
    Ok(pages)
}

/// The first findings of a validation, as many as a report has room for.
fn findings(
    worker: &mut Worker,
    validation: u64,
    total: u64,
    mut budget: usize,
) -> Result<Vec<Finding>, WorkerError> {
    if total > u64::from(MAX_VALIDATION_FINDINGS) {
        return Err(WorkerError::Unexpected("finding count"));
    }
    let mut all = Vec::new();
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
        for finding in findings {
            if !takes_room(&mut budget, &finding)? {
                return Ok(all);
            }
            all.push(finding);
        }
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
            if let Some(check) = &validation.buffer {
                writeln!(
                    writer,
                    "Codec {}. Validation schema {}. Strict {}. Policy failed {}.",
                    validation.codec_revision,
                    validation.schema,
                    validation.strict,
                    validation.policy_failed()
                )?;
                report::write_buffer_header(writer, check)?;
                let mut position = 0;
                for page in &result.buffer_pages {
                    position = report::write_buffer_page(writer, page, position)?;
                }
            }
            for item in &result.findings {
                writeln!(
                    writer,
                    "{:?} {} {:?} {}",
                    item.severity, item.rule_id, item.file_offset, item.message
                )?;
            }
        }
        ValidateOutcome::Failed {
            reason,
            buffer_requested,
            ..
        } => {
            writeln!(writer, "{reason}")?;
            if *buffer_requested {
                writeln!(writer, "Buffer check unavailable.")?;
            }
        }
    }
    Ok(())
}
