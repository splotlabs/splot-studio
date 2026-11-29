// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Writes the reports and exports that the app process makes itself as new
//! files. The bytes go to a temporary file beside the destination, named
//! as the engine names its temporary files (`.<name>.<random>.partial`).
//! The journal records that file before anything is written to it, so
//! startup recovery removes it after a forced termination. A hard link then
//! publishes it, which refuses every existing destination, the source
//! included.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use studio_domain::job::WirePath;

use crate::journal::{StagedFile, Staging};
use crate::recovery;

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

/// Writes `bytes` to a new file at `path`. An existing file is never
/// replaced. With `staging`, the journal records the temporary file first,
/// and the file is not written when that record cannot be saved. Without
/// it (the session saves no journal), nothing can recover the temporary
/// file after a forced termination.
///
/// This needs a file system that can publish a new hard link in the folder.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`] when something is at `path`, or the
/// error of any other step. The temporary file is removed in all cases.
pub(crate) fn new_file(path: &Path, bytes: &[u8], staging: Option<&Staging>) -> io::Result<()> {
    let mut stage = Stage::create(path, staging)?;
    stage.write(bytes)?;
    stage.publish()
}

/// The temporary file of one publication. Dropping it removes the file,
/// then the record of it.
struct Stage<'a> {
    partial: PathBuf,
    destination: PathBuf,
    file: Option<File>,
    staging: Option<&'a Staging>,
    recorded: bool,
}

impl<'a> Stage<'a> {
    /// Creates the temporary file of `path` exclusively and records it.
    ///
    /// # Errors
    /// When the path has no file name, the file cannot be created, or its
    /// record cannot be saved.
    fn create(path: &Path, staging: Option<&'a Staging>) -> io::Result<Self> {
        let destination = std::path::absolute(path)?;
        let (Some(folder), Some(name)) = (destination.parent(), destination.file_name()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a file name.",
            ));
        };
        for _ in 0..32 {
            let mut stage_name = std::ffi::OsString::from(".");
            stage_name.push(name);
            stage_name.push(format!(
                ".{}n{}.partial",
                std::process::id(),
                NEXT_FILE.fetch_add(1, Ordering::Relaxed)
            ));
            let partial = folder.join(stage_name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&partial)
            {
                Ok(file) => {
                    let mut stage = Self {
                        partial,
                        destination,
                        file: Some(file),
                        staging,
                        recorded: false,
                    };
                    stage.record()?;
                    return Ok(stage);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other(
            "Choose a folder where Studio can create a temporary file.",
        ))
    }

    fn record(&mut self) -> io::Result<()> {
        let Some(staging) = self.staging else {
            return Ok(());
        };
        // A record that recovery would refuse protects nothing.
        recovery::check_partial_path(&self.partial, &self.destination).map_err(|why| {
            io::Error::other(format!(
                "Studio cannot recover the temporary file {}: {why}.",
                self.partial.display()
            ))
        })?;
        self.recorded = true;
        staging
            .record(StagedFile {
                partial: WirePath::from_path(&self.partial),
                destination: WirePath::from_path(&self.destination),
            })
            .map_err(|why| {
                io::Error::other(format!(
                    "Studio cannot record the temporary file in its journal. {why}"
                ))
            })
    }

    /// Writes `bytes` to the temporary file and syncs it.
    ///
    /// # Errors
    /// Any write or sync error.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("The temporary file is closed."))?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    /// Publishes the written file at its destination.
    ///
    /// # Errors
    /// [`io::ErrorKind::AlreadyExists`] when something is at the destination.
    fn publish(mut self) -> io::Result<()> {
        drop(self.file.take());
        fs::hard_link(&self.partial, &self.destination)
    }
}

impl Drop for Stage<'_> {
    fn drop(&mut self) {
        drop(self.file.take());
        let removed = match fs::remove_file(&self.partial) {
            Ok(()) => true,
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        };
        // A file that is still there keeps its record for the next start.
        if let (true, true, Some(staging)) = (removed, self.recorded, self.staging) {
            staging.forget(&WirePath::from_path(&self.partial));
        }
    }
}

#[cfg(test)]
mod tests;
