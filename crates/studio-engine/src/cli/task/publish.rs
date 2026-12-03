// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Report publication keeps its temporary file in a child that observes parent EOF.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use studio_domain::task::MAX_TASK_REPORT_BYTES;

use super::{OutputError, child_command};
use crate::inspect::report;
use crate::job::Stop;
use crate::output;

pub(in crate::cli) const PUBLISH_COMMAND: &str = "--publish-task-report";
const READY: u8 = b'R';
const COMMIT: u8 = b'C';

/// Publishes bounded bytes at a new path and protects all input paths.
///
/// # Errors
/// Returns an error on cancellation, an invalid destination, or a child failure.
pub fn publish(
    path: &Path,
    sources: &[&Path],
    bytes: &[u8],
    cancelled: &dyn Fn() -> bool,
) -> Result<(), OutputError> {
    if cancelled() {
        return Err(OutputError::Cancelled);
    }
    let len = u32::try_from(bytes.len())
        .ok()
        .filter(|len| *len > 0 && *len as usize <= MAX_TASK_REPORT_BYTES)
        .ok_or_else(|| OutputError::Report(output::output("The report size is out of range.")))?;
    let mut child = child_command(PUBLISH_COMMAND)
        .and_then(|mut process| process.arg(path).args(sources).spawn())
        .map_err(OutputError::PublisherIo)?;
    let result = (|| {
        let mut input = child.stdin.take().ok_or_else(missing_pipe)?;
        let mut reply = child.stdout.take().ok_or_else(missing_pipe)?;
        input
            .write_all(&len.to_le_bytes())
            .map_err(OutputError::PublisherIo)?;
        input.write_all(bytes).map_err(OutputError::PublisherIo)?;
        let mut ready = [0];
        reply
            .read_exact(&mut ready)
            .map_err(OutputError::PublisherIo)?;
        if ready != [READY] {
            return Err(OutputError::PublisherIo(io::Error::other(
                "The publisher sent an invalid reply.",
            )));
        }
        if cancelled() {
            return Err(OutputError::Cancelled);
        }
        input.write_all(&[COMMIT]).map_err(OutputError::PublisherIo)
    })();
    let status = child.wait().map_err(OutputError::PublisherIo)?;
    if !status.success() && !matches!(result, Err(OutputError::Cancelled)) {
        return Err(OutputError::PublisherExit(status));
    }
    result
}

fn missing_pipe() -> OutputError {
    OutputError::PublisherIo(io::Error::other("A report publisher pipe is unavailable."))
}

/// Serves a private request to publish a report. EOF before commit removes the temporary file.
///
/// # Errors
/// Returns an error on interrupted input, an invalid request, or a filesystem failure.
pub fn serve_publisher(
    destination: &Path,
    sources: &[PathBuf],
    input: &mut impl Read,
    reply: &mut impl Write,
) -> Result<(), Stop> {
    let mut len = [0; 4];
    input.read_exact(&mut len).map_err(read_failed)?;
    let len = u32::from_le_bytes(len);
    if len == 0 || len as usize > MAX_TASK_REPORT_BYTES {
        return Err(output::output("The report size is out of range."));
    }
    let check_inputs = || {
        for source in sources {
            report::check_source_slot(source, destination)?;
        }
        Ok(())
    };
    report::check_name(destination)?;
    check_inputs()?;
    let mut temp = output::prepare_new(destination)?;
    let writer = temp.as_file_mut();
    let copied = io::copy(&mut (&mut *input).take(u64::from(len)), writer).map_err(write_failed)?;
    if copied != u64::from(len) {
        return Err(Stop::Cancelled);
    }
    writer.flush().map_err(write_failed)?;
    writer.sync_all().map_err(write_failed)?;
    reply
        .write_all(&[READY])
        .and_then(|()| reply.flush())
        .map_err(write_failed)?;
    let mut marker = [0];
    input.read_exact(&mut marker).map_err(read_failed)?;
    if marker != [COMMIT] {
        return Err(output::output("The report commit marker is invalid."));
    }
    check_inputs()?;
    output::publish(temp, destination)?;
    Ok(())
}

#[allow(clippy::needless_pass_by_value)] // Result::map_err takes the error.
fn read_failed(error: io::Error) -> Stop {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        Stop::Cancelled
    } else {
        output::output(format!("Cannot read the report request. {error}"))
    }
}

#[allow(clippy::needless_pass_by_value)] // Result::map_err takes the error.
fn write_failed(error: io::Error) -> Stop {
    if error.kind() == io::ErrorKind::BrokenPipe {
        Stop::Cancelled
    } else {
        output::output(format!("Cannot write the task report. {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publisher_discards_a_synced_report_if_the_parent_disconnects()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let report = directory.path().join("report.json");
        let body = b"{}\n";
        let mut request = body.len().try_into().map(u32::to_le_bytes)?.to_vec();
        request.extend_from_slice(body);

        let mut reply = Vec::new();
        let result = serve_publisher(&report, &[], &mut request.as_slice(), &mut reply);
        assert!(matches!(result, Err(Stop::Cancelled)));
        assert_eq!(reply, [READY]);
        assert_eq!(directory.path().read_dir()?.count(), 0);

        request.push(COMMIT);
        serve_publisher(&report, &[], &mut request.as_slice(), &mut Vec::new())?;
        assert_eq!(std::fs::read(report)?, body);
        Ok(())
    }
}
