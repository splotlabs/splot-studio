// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Unix process lifecycle checks for the CLI and its inspect worker.

use std::io::{self, Read, Seek};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Which process to interrupt.
#[derive(Clone, Copy)]
pub enum Disruption {
    /// Send SIGINT to the CLI.
    Interrupt,
    /// Send SIGKILL to the inspect worker.
    WorkerDeath,
}

/// Interrupts a running CLI or kills its worker, then checks that both exit.
///
/// # Errors
/// Returns an error if startup, process control, or termination fails.
pub fn disrupt(
    command: &mut Command,
    disruption: Disruption,
) -> Result<Output, Box<dyn std::error::Error>> {
    // The worker inherits stderr. A stopped worker must not block collection of
    // the parent's exit status through that pipe.
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut cli = command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone()?)
        .stderr(stderr.try_clone()?)
        .spawn()?;
    let mut worker = None;
    let result: io::Result<Output> = (|| {
        let pid = wait_for("the inspect worker to start", || {
            if cli.try_wait()?.is_some() {
                return Err(io::Error::other(
                    "The CLI exited before the worker started.",
                ));
            }
            Ok(processes()?
                .into_iter()
                .find(|process| process.parent == cli.id() && process.alive())
                .map(|process| process.pid))
        })?;
        worker = Some(pid);
        signal(pid, "-STOP")?;
        wait_for("the inspect worker to stop", || {
            if cli.try_wait()?.is_some() {
                return Err(io::Error::other(
                    "The CLI finished before the worker stopped.",
                ));
            }
            Ok(processes()?
                .into_iter()
                .find(|process| process.pid == pid && process.stopped()))
        })?;

        let status = match disruption {
            Disruption::Interrupt => {
                signal(cli.id(), "-INT")?;
                let status = wait_for("the interrupted CLI to exit", || cli.try_wait())?;
                // Unix can send SIGHUP and SIGCONT when a stopped process group
                // becomes orphaned. The worker can therefore exit with its parent.
                if let Err(error) = signal(pid, "-CONT")
                    && processes()?
                        .iter()
                        .any(|process| process.pid == pid && process.alive())
                {
                    return Err(error);
                }
                status
            }
            Disruption::WorkerDeath => {
                signal(pid, "-KILL")?;
                wait_for("the CLI with a killed worker to exit", || cli.try_wait())?
            }
        };
        wait_for("the inspect worker to exit", || {
            Ok((!processes()?
                .into_iter()
                .any(|process| process.pid == pid && process.alive()))
            .then_some(()))
        })?;
        stdout.rewind()?;
        stderr.rewind()?;
        let mut output = Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        stdout.read_to_end(&mut output.stdout)?;
        stderr.read_to_end(&mut output.stderr)?;
        Ok(output)
    })();

    if result.is_err() {
        let _ = cli.kill();
        let _ = cli.wait();
        if let Some(pid) = worker {
            let _ = signal(pid, "-KILL");
        }
    }
    result.map_err(Into::into)
}

fn wait_for<T>(action: &str, mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("Timed out waiting for {action}."),
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn signal(pid: u32, signal: &str) -> io::Result<()> {
    let status = Command::new("kill")
        .args([signal, &pid.to_string()])
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Cannot send {signal} to process {pid}."
        )))
    }
}

struct Process {
    pid: u32,
    parent: u32,
    state: u8,
}

impl Process {
    fn alive(&self) -> bool {
        !matches!(self.state, b'Z' | b'X')
    }

    fn stopped(&self) -> bool {
        matches!(self.state, b'T' | b't')
    }
}

fn processes() -> io::Result<Vec<Process>> {
    let result = Command::new("ps")
        .args(["-ax", "-o", "pid=", "-o", "ppid=", "-o", "stat="])
        .output()?;
    if !result.status.success() {
        return Err(io::Error::other("Cannot list Unix processes."));
    }
    Ok(String::from_utf8_lossy(&result.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some(Process {
                pid: fields.next()?.parse().ok()?,
                parent: fields.next()?.parse().ok()?,
                state: *fields.next()?.as_bytes().first()?,
            })
        })
        .collect())
}
