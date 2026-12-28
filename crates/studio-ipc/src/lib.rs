// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Carries the output of an engine process to the process that started it.
//!
//! The bytes are in shared memory, which both processes map: a 4K picture
//! has 25 MB, and a pipe moves that in pieces of 64 KB. The memory is a ring
//! of [`CAPACITY`] bytes. A pipe carries only a bell: one byte that wakes the
//! reader. The pipe also tells each side that the other one ended.
//!
//! The parent makes the [`Memory`] and starts the child with its name. The
//! child writes to a [`Sender`], the parent reads from a [`Receiver`].

mod map;

use std::io::{self, Read, Write};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use map::Map;

/// The bytes that can wait for the reader: one 4K picture with 10-bit samples
/// fits, so its writer does not wait. A longer message goes through in parts.
pub const CAPACITY: usize = 32 * 1024 * 1024;

/// The environment variable that gives a child the name of its memory.
const MEMORY_VAR: &str = "SPLOT_STUDIO_SHARED_MEMORY";

/// The only byte that is valid in the pipe.
const BELL: u8 = 7;

/// The bytes after which the reader is woken inside a long message.
const PIECE: usize = 1024 * 1024;

/// The pause of a writer whose ring is full. No system has a wait between
/// processes that the others have too.
const FULL_PAUSE: Duration = Duration::from_micros(200);

/// The memory for the output of one child process. The process that reads
/// makes it.
#[derive(Debug)]
pub struct Memory {
    map: Map,
    name: String,
}

impl Memory {
    /// Makes the memory for one child.
    ///
    /// # Errors
    /// Returns the error of the operating system, for example when no memory
    /// is left.
    pub fn create() -> io::Result<Self> {
        let (map, name) = Map::create()?;
        Ok(Self { map, name })
    }

    /// Tells the child that `command` starts where its memory is.
    pub fn share_with<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        command.env(MEMORY_VAR, &self.name)
    }

    /// Reads what the child writes. `bell` is the standard output of the
    /// child.
    pub fn receiver<R: Read>(self, bell: R) -> Receiver<R> {
        Receiver {
            memory: self,
            bell,
            read: 0,
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // The child removes the name when it opens the memory. This is for a
        // child that did not get that far.
        map::forget(&self.name);
    }
}

/// The reading end, in the parent.
#[derive(Debug)]
pub struct Receiver<R> {
    memory: Memory,
    bell: R,
    /// All bytes read so far.
    read: u64,
}

impl<R: Read> Read for Receiver<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let mut ended = false;
        let ready = loop {
            let written = self.memory.map.written().load(Ordering::Acquire);
            match in_ring(written, self.read)? {
                0 if ended => return Ok(0),
                0 => {}
                ready => break ready,
            }
            let mut bells = [0; 64];
            let count = self.bell.read(&mut bells)?;
            // A writer that was killed can leave bytes without a bell.
            ended = count == 0;
            if bells[..count].iter().any(|byte| *byte != BELL) {
                return Err(invalid(
                    "The engine does not use the shared memory. It can be another version.",
                ));
            }
        };
        let at = offset(self.read);
        let len = bytes.len().min(ready).min(CAPACITY - at);
        self.memory.map.get(at, &mut bytes[..len])?;
        self.read += len as u64;
        // From here on the writer can use these bytes again.
        self.memory.map.read().store(self.read, Ordering::Release);
        Ok(len)
    }
}

/// The writing end, in the child.
#[derive(Debug)]
pub struct Sender<W> {
    map: Map,
    bell: W,
    /// All bytes written so far.
    written: u64,
    /// The bytes that the reader was told about.
    announced: u64,
}

impl<W: Write> Sender<W> {
    /// Opens the memory that the parent made for this process. `bell` is the
    /// standard output.
    ///
    /// # Errors
    /// Returns an error when the parent made no memory, or when it cannot be
    /// opened.
    pub fn open(bell: W) -> io::Result<Self> {
        let name = std::env::var(MEMORY_VAR).map_err(|_| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("{MEMORY_VAR} is not set. Only Splot Studio can start this mode."),
            )
        })?;
        Self::open_name(&name, bell)
    }

    fn open_name(name: &str, bell: W) -> io::Result<Self> {
        let map = Map::open(name)?;
        // The memory now goes away with the last of the two processes.
        map::forget(name);
        Ok(Self {
            map,
            bell,
            written: 0,
            announced: 0,
        })
    }

    /// The free bytes of the ring, at least one. Waits for the reader when
    /// the ring is full.
    fn free(&mut self) -> io::Result<usize> {
        loop {
            let used = in_ring(self.written, self.map.read().load(Ordering::Acquire))?;
            if used < CAPACITY {
                return Ok(CAPACITY - used);
            }
            // This fails when the reader ended. When the reader stands still,
            // the pipe becomes full too, and the writer sleeps here.
            self.ring()?;
            thread::sleep(FULL_PAUSE);
        }
    }

    fn ring(&mut self) -> io::Result<()> {
        self.bell.write_all(&[BELL])?;
        self.bell.flush()?;
        self.announced = self.written;
        Ok(())
    }
}

impl<W: Write> Write for Sender<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        // Before the copy: after an error, the caller sends the bytes again.
        if self.written - self.announced >= PIECE as u64 {
            self.ring()?;
        }
        let at = offset(self.written);
        let len = bytes.len().min(self.free()?).min(CAPACITY - at).min(PIECE);
        self.map.put(at, &bytes[..len])?;
        self.written += len as u64;
        self.map.written().store(self.written, Ordering::Release);
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.written == self.announced {
            return Ok(());
        }
        self.ring()
    }
}

/// The bytes between the two ends. The other process wrote one of the
/// numbers, so this checks them.
fn in_ring(written: u64, read: u64) -> io::Result<usize> {
    written
        .checked_sub(read)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .filter(|bytes| *bytes <= CAPACITY)
        .ok_or_else(|| invalid("The shared memory of the engine is damaged."))
}

/// Where the ring holds the byte after the first `bytes`.
#[allow(clippy::cast_possible_truncation)] // Less than `CAPACITY`.
const fn offset(bytes: u64) -> usize {
    (bytes % CAPACITY as u64) as usize
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests;
