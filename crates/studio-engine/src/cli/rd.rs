// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Offline BD-rate verification and report publication. No media paths are followed.

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::rd::report::{COMMAND, MAX_SOURCES, Report};
use studio_domain::job::SourceFingerprint;
use studio_domain::task::{MAX_TASK_REPORT_BYTES, TaskFailure, TaskStatus};

use super::task::{self, Cancellation, OutputError, OutputFile};
use super::{Cli, TaskOutput, UsageError, task_path};
use crate::output::FileId;
use crate::source;

/// Saved BD-rate reports and delivery options.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Command {
    inputs: Vec<PathBuf>,
    output: TaskOutput,
    csv: Option<PathBuf>,
}

pub(super) fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Cli, UsageError> {
    let mut cmd = Command::default();
    while let Some(arg) = args.next() {
        if (arg == "--help" || arg == "-h") && cmd == Command::default() {
            return match args.next() {
                None => Ok(Cli::Help),
                Some(extra) => Err(UsageError::Unexpected(extra)),
            };
        }
        let mut path = |name| task_path(name, args.next().ok_or(UsageError::MissingValue(name))?);
        match arg.to_str() {
            Some("--json") if !cmd.output.json => cmd.output.json = true,
            Some("--cancel-stdin") if !cmd.output.cancel_stdin => cmd.output.cancel_stdin = true,
            Some("--report") if cmd.output.report.is_none() => {
                cmd.output.report = Some(path("--report")?);
            }
            Some("--csv") if cmd.csv.is_none() => cmd.csv = Some(path("--csv")?),
            _ => {
                if cmd.inputs.len() == MAX_SOURCES {
                    return Err(UsageError::MetricOptions("Use at most 32 reports."));
                }
                cmd.inputs.push(task_path("BD-rate report", arg)?);
            }
        }
    }
    if cmd.inputs.is_empty() {
        return Err(UsageError::MissingValue("BD-rate report"));
    }
    if cmd.csv.is_some() && cmd.output.report.is_some() {
        return Err(UsageError::MetricOptions("Use either --report or --csv."));
    }
    Ok(Cli::BdRate(cmd))
}

fn read(path: &Path, remaining: usize, cancelled: &dyn Fn() -> bool) -> io::Result<Vec<u8>> {
    let file = source::open_verified(path)?;
    let before = file.metadata()?;
    if !before.is_file() || before.len() > remaining as u64 {
        return Err(io::Error::other(
            "Select regular reports within the byte limit.",
        ));
    }
    let id = FileId::of_file(&file, path)?;
    let mut bytes = Vec::new();
    let mut reader = (&file).take(remaining as u64 + 1);
    let mut block = [0; 16 * 1024];
    while !cancelled() {
        let n = reader.read(&mut block)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&block[..n]);
    }
    if bytes.len() as u64 != before.len()
        || source::verified_file(
            path,
            &id,
            SourceFingerprint::of(&before),
            &file,
            source::FileChangeStamp::of(&before),
        )
        .is_err()
    {
        return Err(io::Error::other("The report changed during the read."));
    }
    Ok(bytes)
}

fn collect(cmd: &Command, cancelled: &dyn Fn() -> bool) -> Result<Report, TaskFailure> {
    let mut remaining = MAX_TASK_REPORT_BYTES;
    let mut pairs = Vec::new();
    let invalid = |e: studio_domain::compare::rd::report::Error| TaskFailure {
        code: AnalysisFailure::InvalidRequest,
        reason: e.to_string(),
    };
    for path in &cmd.inputs {
        let bytes = read(path, remaining, cancelled).map_err(|_| TaskFailure {
            code: AnalysisFailure::Io,
            reason: "Cannot read a stable set of regular reports within 16 MiB.".into(),
        })?;
        remaining -= bytes.len();
        let file = Report::read(&bytes).map_err(invalid)?;
        pairs.extend(file.result.into_pairs());
        if pairs.len() > MAX_SOURCES || cancelled() {
            return Err(invalid(studio_domain::compare::rd::report::Error::Limit));
        }
    }
    Report::new(pairs).map_err(invalid)
}

/// Recompute the saved results. Use the same publication and exit policy as other tasks.
///
/// # Errors
/// Returns an error if monitoring or delivery fails.
pub fn run(cmd: &Command) -> Result<TaskStatus, OutputError> {
    let token = Cancellation::default();
    if cmd.output.cancel_stdin {
        token.monitor(|| {}).map_err(OutputError::PublisherIo)?;
    }
    let cancelled = || token.requested();
    let sources: Vec<_> = cmd.inputs.iter().map(PathBuf::as_path).collect();
    let result = collect(cmd, &cancelled);
    if cancelled() {
        let failure = TaskFailure {
            code: AnalysisFailure::Cancelled,
            reason: "Studio stopped the report check.".into(),
        };
        task::finish(
            COMMAND,
            (TaskStatus::Cancelled, None),
            failure,
            &cmd.output,
            &sources,
            |_, _| Ok(()),
            &cancelled,
        )?;
        return Ok(TaskStatus::Cancelled);
    }
    let report = match result {
        Ok(report) => report,
        Err(failure) => {
            let status = TaskStatus::from_failure(failure.code);
            task::finish(
                COMMAND,
                (status, None),
                &failure,
                &cmd.output,
                &sources,
                |out, _| writeln!(out, "{}", failure.reason),
                &cancelled,
            )?;
            return Ok(status);
        }
    };
    let status = report.status();
    let csv = cmd.csv.as_deref().map(|path| match report.csv() {
        Ok(bytes) => OutputFile::Prepared { path, bytes },
        Err(_) => OutputFile::EncodingFailed,
    });
    let failed = matches!(csv, Some(OutputFile::EncodingFailed));
    let status = if failed {
        TaskStatus::InfrastructureFailure
    } else {
        status
    };
    task::finish(
        COMMAND,
        (status, csv),
        &report,
        &cmd.output,
        &sources,
        |out, _| {
            if failed {
                return writeln!(out, "The CSV report exceeds the byte limit.");
            }
            writeln!(out, "{}\n{}", report.summary(), report.policy())?;
            for (heading, description) in report.details() {
                writeln!(out, "{heading}\n{description}")?;
            }
            Ok(())
        },
        &cancelled,
    )?;
    Ok(status)
}
