// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Shared inspect worker and report publication for file-oriented commands.

use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use studio_domain::protocol::{
    Command, Envelope, Event, ProtocolError, read_message, write_message,
};
use studio_domain::task::{
    MAX_TASK_REPORT_BYTES, PublicationFailure, TASK_REPORT_SCHEMA, TaskReport, TaskStatus,
};
use thiserror::Error;

use super::TaskOutput;
use crate::job::Stop;

mod publish;
pub(super) use publish::PUBLISH_COMMAND;
pub use publish::{publish, serve_publisher};

const CANCEL_REQUEST: u64 = 0;

/// Failure to communicate with a one-shot inspect worker.
#[derive(Debug, Error)]
pub enum WorkerError {
    /// The process could not start or could not be reaped.
    #[error("Cannot run the inspect worker. {0}")]
    Process(#[from] io::Error),
    /// Malformed or interrupted worker control stream.
    #[error("The inspect worker protocol failed. {0}")]
    Protocol(#[from] ProtocolError),
    /// The worker stopped before its reply arrived.
    #[error("The inspect worker ended before it replied.")]
    Ended,
    /// The worker reported an unsuccessful exit status.
    #[error("The inspect worker failed. {0}")]
    Exit(ExitStatus),
    /// The replies did not match the request.
    #[error("The inspect worker returned an unexpected {0}.")]
    Unexpected(&'static str),
    /// The task ran out of request IDs.
    #[error("The task exceeded the inspect request limit.")]
    RequestLimit,
}

struct Control {
    input: Option<ChildStdin>,
    cancel: Option<Command>,
    active: bool,
    delivered: bool,
}

impl Control {
    fn cancel(&mut self) {
        if !self.active || self.delivered {
            return;
        }
        self.delivered = true;
        if let Some(command) = self.cancel.take()
            && let Some(input) = &mut self.input
            && write_message(input, &Envelope::new(CANCEL_REQUEST, command)).is_ok()
        {
            return;
        }
        self.input.take();
    }
}

/// A token shared with the stdin cancellation monitor.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub(super) fn monitor(&self, action: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let requested = self.clone();
        std::thread::Builder::new()
            .name("studio-task-cancel".into())
            .spawn(move || {
                let _ = io::stdin().read(&mut [0]);
                requested.0.store(true, Ordering::SeqCst);
                action();
            })
            .map(drop)
    }

    /// Whether the stdin monitor requested cancellation.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// A single inspect process. Only this executable's framed protocol crosses the pipe.
pub struct Worker {
    child: Child,
    replies: ChildStdout,
    control: Arc<Mutex<Control>>,
    cancelled: Cancellation,
    request: u64,
    waited: bool,
}

impl Worker {
    /// Starts this executable in inspect mode. Optional stdin input requests cancellation.
    ///
    /// # Errors
    /// Returns an error if the process, its pipes or the stdin monitor cannot start.
    pub fn spawn(cancel_stdin: bool) -> Result<Self, WorkerError> {
        let mut process = child_command("inspect")?;
        let mut child = process.spawn()?;
        let (Some(input), Some(replies)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(WorkerError::Unexpected("pipe"));
        };
        let worker = Self {
            child,
            replies,
            control: Arc::new(Mutex::new(Control {
                input: Some(input),
                cancel: None,
                active: false,
                delivered: false,
            })),
            cancelled: Cancellation::default(),
            request: 1,
            waited: false,
        };
        if cancel_stdin {
            let control = Arc::clone(&worker.control);
            worker.cancelled.monitor(move || {
                control
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .cancel();
            })?;
        }
        Ok(worker)
    }

    /// The ID that the next request will use.
    #[must_use]
    pub const fn request_id(&self) -> u64 {
        self.request
    }

    /// Sends one request. The caller must receive its terminal reply before sending another.
    /// The worker uses EOF to interrupt an operation without a typed cancellation command.
    ///
    /// # Errors
    /// Returns an error if the request cannot be sent.
    pub fn send(
        &mut self,
        command: Command,
        cancel: impl FnOnce(u64) -> Option<Command>,
    ) -> Result<u64, WorkerError> {
        let request = self.request;
        self.request = request.checked_add(1).ok_or(WorkerError::RequestLimit)?;
        let mut control = self.control.lock().unwrap_or_else(PoisonError::into_inner);
        let input = control.input.as_mut().ok_or(WorkerError::Ended)?;
        write_message(input, &Envelope::new(request, command))?;
        control.cancel = cancel(request);
        control.active = true;
        control.delivered = false;
        if self.cancelled() {
            control.cancel();
        }
        Ok(request)
    }

    /// Receives the next event for a request.
    ///
    /// # Errors
    /// Returns an error if the worker ends or sends an invalid reply.
    pub fn next(&mut self, request: u64) -> Result<Event, WorkerError> {
        loop {
            let reply: Envelope<Event> =
                read_message(&mut self.replies)?.ok_or(WorkerError::Ended)?;
            if reply.request_id == request {
                return Ok(reply.body);
            }
            if reply.request_id != CANCEL_REQUEST
                || !matches!(reply.body, Event::CancelRequested | Event::Error { .. })
            {
                return Err(WorkerError::Unexpected("request ID"));
            }
        }
    }

    /// Whether the stdin monitor requested cancellation.
    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.cancelled.requested()
    }

    /// Closes the request pipe and waits for the worker. Returns the cancellation token.
    /// Call this only after receiving the last request's terminal reply.
    ///
    /// # Errors
    /// Returns an error if the worker did not exit successfully.
    pub fn finish(mut self) -> Result<Cancellation, WorkerError> {
        self.close_input();
        let status = self.child.wait()?;
        self.waited = true;
        if !status.success() {
            return Err(WorkerError::Exit(status));
        }
        Ok(self.cancelled.clone())
    }

    fn close_input(&self) {
        self.control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .input
            .take();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if !self.waited {
            self.close_input();
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

// Keep workers alive long enough to observe EOF when the terminal stops the parent.
fn child_command(mode: &str) -> io::Result<Process> {
    let mut process = Process::new(std::env::current_exe()?);
    process
        .arg(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A new console process group disables Ctrl+C for this child.
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        process.creation_flags(CREATE_NEW_PROCESS_GROUP);
    }
    Ok(process)
}

/// The file name for display in a report. A report contains no local path.
#[must_use]
pub fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || "Unnamed source".into(),
        |name| name.to_string_lossy().into(),
    )
}

/// A task result could not be delivered.
#[derive(Debug, Error)]
pub enum OutputError {
    /// Stdout stopped accepting the result.
    #[error("Cannot write the task result. {0}")]
    Stdout(#[source] io::Error),
    /// The result exceeded the report size limit or could not be serialized.
    #[error("Cannot encode the task report. {0}")]
    Encode(#[from] serde_json::Error),
    /// The user requested cancellation before delivery.
    #[error("The task stopped before result delivery.")]
    Cancelled,
    /// An error in the filesystem transaction.
    #[error("Cannot publish the task report. {0}")]
    Report(Stop),
    /// The publisher process could not start or communicate with the CLI.
    #[error("Cannot communicate with the report publisher. {0}")]
    PublisherIo(#[source] io::Error),
    /// The publisher refused the request or could not save the report.
    #[error("The report publisher failed. {0}")]
    PublisherExit(ExitStatus),
    /// The publisher installed the file and could not sync the directory.
    #[error("The engine installed the file. It could not sync the directory.")]
    DirectorySyncFailed,
}

impl OutputError {
    /// The publication state when an output error occurs during publication.
    #[must_use]
    pub const fn publication_failure(&self) -> PublicationFailure {
        match self {
            Self::DirectorySyncFailed => PublicationFailure::DirectorySyncFailed,
            _ => PublicationFailure::InstallationUnconfirmed,
        }
    }
}

struct ReportBytes(Vec<u8>);

// Allow room for the longest publication failure field and its status.
const PUBLICATION_FAILURE_HEADROOM: usize = r#","publication_failure":"installation_unconfirmed""#
    .len()
    + r#""infrastructure_failure""#.len();

impl ReportBytes {
    fn encode(&mut self, report: &TaskReport<impl Serialize>) -> Result<(), OutputError> {
        self.0.clear();
        serde_json::to_writer(&mut *self, report)?;
        self.write_all(b"\n").map_err(serde_json::Error::io)?;
        Ok(())
    }

    fn check_room(&self, len: usize) -> io::Result<()> {
        if len > MAX_TASK_REPORT_BYTES - self.0.len() {
            return Err(io::Error::other("The task report exceeded the byte limit."));
        }
        Ok(())
    }
}

impl Write for ReportBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check_room(bytes.len())?;
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A separate file requested for publication with the task result.
pub enum OutputFile<'a> {
    /// The file is ready to publish after the task result checks.
    Prepared {
        /// The new path.
        path: &'a Path,
        /// The complete file contents.
        bytes: Vec<u8>,
    },
    /// An encoding error prevented publication.
    EncodingFailed,
}

/// Prints a final result and optionally publishes a JSON report without replacing any file.
///
/// # Errors
/// Returns an error if serialization, stdout, or report publication fails.
/// If cancellation interrupts delivery, prints the cancellation result and returns
/// [`OutputError::Cancelled`].
pub fn finish<T: Serialize>(
    command: &str,
    (status, file): (TaskStatus, Option<OutputFile<'_>>),
    result: T,
    options: &TaskOutput,
    sources: &[&Path],
    render: impl FnOnce(&mut dyn Write, TaskStatus) -> io::Result<()>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), OutputError> {
    let mut interrupted = cancelled();
    let can_publish = !interrupted
        && !matches!(
            status,
            TaskStatus::Cancelled | TaskStatus::InfrastructureFailure | TaskStatus::UsageError
        );
    let report_path = options.report.as_deref().filter(|_| can_publish);
    let prepared = match &file {
        Some(OutputFile::Prepared { path, bytes }) if can_publish => {
            Some((*path, bytes.as_slice()))
        }
        _ => None,
    };
    let save = prepared.map(|(path, _)| path).or(report_path);
    let publication_failure = matches!(file, Some(OutputFile::EncodingFailed))
        .then_some(PublicationFailure::InstallationUnconfirmed);
    let mut report = TaskReport {
        schema: TASK_REPORT_SCHEMA,
        engine_version: env!("CARGO_PKG_VERSION").into(),
        studio_build_commit: option_env!("SPLOT_STUDIO_BUILD_COMMIT").map(str::to_owned),
        codec_revision: env!("SPLOT_CODEC_REVISION").into(),
        command: command.into(),
        status,
        publication_failure,
        result,
    };
    let mut bytes = ReportBytes(Vec::new());
    if options.json || report_path.is_some() {
        bytes.encode(&report)?;
        if options.json && save.is_some() {
            bytes
                .check_room(PUBLICATION_FAILURE_HEADROOM)
                .map_err(serde_json::Error::io)?;
        }
    }
    let (published, publication_error) = if let Some(path) = save {
        let contents = prepared.map_or(bytes.0.as_slice(), |(_, contents)| contents);
        match publish(path, sources, contents, cancelled) {
            Ok(()) => (true, None),
            Err(OutputError::Cancelled) => {
                interrupted = true;
                (false, None)
            }
            Err(error) if options.json || prepared.is_some() => {
                report.status = TaskStatus::InfrastructureFailure;
                report.publication_failure = Some(error.publication_failure());
                if options.json {
                    bytes.encode(&report)?;
                }
                (false, Some(error))
            }
            Err(error) => return Err(error),
        }
    } else {
        (false, None)
    };
    let delivered = deliver(
        &mut io::stdout().lock(),
        &mut report,
        options.json.then_some(&mut bytes),
        published,
        render,
        &|| interrupted || cancelled(),
    );
    publication_error.map_or(delivered, Err)
}

fn deliver(
    stdout: &mut impl Write,
    report: &mut TaskReport<impl Serialize>,
    json: Option<&mut ReportBytes>,
    published: bool,
    render: impl FnOnce(&mut dyn Write, TaskStatus) -> io::Result<()>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), OutputError> {
    let stopped = !published
        && !matches!(
            report.status,
            TaskStatus::Cancelled | TaskStatus::InfrastructureFailure
        )
        && cancelled();
    if stopped {
        report.status = TaskStatus::Cancelled;
    }
    if let Some(bytes) = json {
        if stopped {
            bytes.encode(report)?;
        }
        stdout.write_all(&bytes.0)
    } else if stopped {
        writeln!(stdout, "{}", OutputError::Cancelled)
    } else {
        render(stdout, report.status)
    }
    .and_then(|()| stdout.flush())
    .map_err(OutputError::Stdout)?;
    if stopped {
        return Err(OutputError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_json_prevents_publication_of_a_prepared_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("baseline.json");
        let file = OutputFile::Prepared {
            path: &path,
            bytes: b"{}\n".to_vec(),
        };
        let options = TaskOutput {
            json: true,
            ..TaskOutput::default()
        };
        let evidence = "x".repeat(MAX_TASK_REPORT_BYTES);
        let result = finish(
            "measure",
            (TaskStatus::Complete, Some(file)),
            &evidence,
            &options,
            &[],
            |_, _| Err(io::Error::other("Expected the JSON writer.")),
            &|| false,
        );
        assert!(matches!(result, Err(OutputError::Encode(_))));
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn cancellation_preserves_published_and_failed_statuses()
    -> Result<(), Box<dyn std::error::Error>> {
        for (status, published, expected) in [
            (TaskStatus::Complete, false, TaskStatus::Cancelled),
            (TaskStatus::Complete, true, TaskStatus::Complete),
            (
                TaskStatus::InfrastructureFailure,
                false,
                TaskStatus::InfrastructureFailure,
            ),
        ] {
            let mut report = TaskReport {
                schema: TASK_REPORT_SCHEMA,
                engine_version: "test".into(),
                studio_build_commit: None,
                codec_revision: "test".into(),
                command: "analyze".into(),
                status,
                publication_failure: None,
                result: "complete scan evidence",
            };
            let mut bytes = ReportBytes(Vec::new());
            bytes.encode(&report)?;
            let mut stdout = Vec::new();
            let delivered = deliver(
                &mut stdout,
                &mut report,
                Some(&mut bytes),
                published,
                |_, _| Err(io::Error::other("Expected the JSON writer.")),
                &|| true,
            );
            let decoded: TaskReport<String> = serde_json::from_slice(&stdout)?;
            if expected == TaskStatus::Cancelled {
                assert!(matches!(delivered, Err(OutputError::Cancelled)));
            } else {
                delivered?;
            }
            assert_eq!(decoded.status, expected);
            assert_eq!(decoded.result, "complete scan evidence");
        }
        Ok(())
    }
}
