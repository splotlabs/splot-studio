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
use studio_domain::task::{MAX_TASK_REPORT_BYTES, TASK_REPORT_SCHEMA, TaskReport, TaskStatus};
use thiserror::Error;

use super::TaskOutput;
use crate::inspect::report;
use crate::job::Stop;
use crate::output;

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
        let mut process = Process::new(std::env::current_exe()?);
        process
            .arg("inspect")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        // The parent receives the terminal interrupt. EOF then cancels the worker
        // through the same path as an app exit.
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            process.process_group(0);
        }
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
            let requested = worker.cancelled.clone();
            std::thread::Builder::new()
                .name("studio-task-cancel".into())
                .spawn(move || {
                    let _ = io::stdin().read(&mut [0]);
                    requested.0.store(true, Ordering::SeqCst);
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
    /// The user requested cancellation before publication.
    #[error("Report publication was cancelled.")]
    Cancelled,
    /// An error in the filesystem transaction.
    #[error("{0:?}")]
    Report(Stop),
}

struct ReportBytes(Vec<u8>);

impl Write for ReportBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_TASK_REPORT_BYTES - self.0.len() {
            return Err(io::Error::other("The task report exceeded the byte limit."));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Prints a final result and optionally publishes a JSON report without replacing any file.
///
/// # Errors
/// Returns an error if serialization, stdout, or report publication fails.
pub fn finish<T: Serialize>(
    command: &str,
    status: TaskStatus,
    result: T,
    options: &TaskOutput,
    sources: &[&Path],
    render: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), OutputError> {
    let save = options
        .report
        .as_deref()
        .filter(|_| status != TaskStatus::Cancelled);
    let mut bytes = ReportBytes(Vec::new());
    if options.json || save.is_some() {
        let report = TaskReport {
            schema: TASK_REPORT_SCHEMA,
            engine_version: env!("CARGO_PKG_VERSION").into(),
            codec_revision: env!("SPLOT_CODEC_REVISION").into(),
            command: command.into(),
            status,
            result,
        };
        serde_json::to_writer(&mut bytes, &report)?;
        bytes.write_all(b"\n").map_err(serde_json::Error::io)?;
    }
    {
        let mut stdout = io::stdout().lock();
        if options.json {
            stdout.write_all(&bytes.0)
        } else {
            render(&mut stdout)
        }
        .and_then(|()| stdout.flush())
        .map_err(OutputError::Stdout)?;
    }
    if let Some(path) = save {
        publish(path, sources, &bytes.0, cancelled)?;
    }
    Ok(())
}

fn publish(
    path: &Path,
    sources: &[&Path],
    bytes: &[u8],
    cancelled: &dyn Fn() -> bool,
) -> Result<(), OutputError> {
    let check = || {
        if cancelled() {
            return Err(OutputError::Cancelled);
        }
        for source in sources {
            report::check_source_slot(source, path).map_err(OutputError::Report)?;
        }
        Ok(())
    };
    report::check_name(path).map_err(OutputError::Report)?;
    check()?;
    let mut temp = output::prepare_new(path).map_err(OutputError::Report)?;
    let writer = temp.as_file_mut();
    writer
        .write_all(bytes)
        .and_then(|()| writer.flush())
        .and_then(|()| writer.sync_all())
        .map_err(|error| {
            OutputError::Report(output::output(format!(
                "Cannot write the task report. {error}"
            )))
        })?;
    check()?;
    output::publish(temp, path).map_err(OutputError::Report)?;
    Ok(())
}
