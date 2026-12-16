// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Writes the reports and exports that the app process makes itself as new
//! files. The bytes go to a temporary file beside the destination, named
//! as the engine names its temporary files
//! ([`partial_prefix`]`<random>.partial`). The journal records that file
//! before Studio creates it, so startup recovery removes it after a forced
//! termination. A hard link then publishes it, which refuses every
//! existing destination, the source included.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use studio_domain::job::{WirePath, partial_prefix};

use crate::journal::{StagedFile, Staging};
use crate::recovery;

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

/// A file that [`new_file`] saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// Why the journal has no record of the temporary file, when it had to
    /// have one.
    unrecorded: Option<String>,
}

impl Saved {
    /// `done`, the message of the caller, and the caution about the
    /// temporary file when the journal could not record it.
    #[must_use]
    pub fn say(&self, done: &str) -> String {
        match &self.unrecorded {
            None => done.to_owned(),
            Some(why) => format!("{done} {}", crate::present::unrecorded(why)),
        }
    }
}

/// Writes `bytes` to a new file at `path`. An existing file is never
/// replaced. With `staging`, the journal records the temporary file before
/// Studio creates it. When that record cannot be saved, the file is saved
/// as without `staging` (the session saves no journal), and [`Saved`] says
/// so: nothing can then recover the temporary file after a forced
/// termination.
///
/// This needs a file system that can publish a new hard link in the folder.
///
/// # Errors
/// [`io::ErrorKind::AlreadyExists`] when something is at `path`, or the
/// error of any other step. The temporary file is removed in all cases.
pub(crate) fn new_file(path: &Path, bytes: &[u8], staging: Option<&Staging>) -> io::Result<Saved> {
    publish_with(path, staging, bytes, File::sync_all)
}

fn publish_with(
    path: &Path,
    staging: Option<&Staging>,
    bytes: &[u8],
    sync: impl FnOnce(&File) -> io::Result<()>,
) -> io::Result<Saved> {
    let mut stage = Stage::create(path, staging)?;
    stage.write(bytes, sync)?;
    let unrecorded = stage.unrecorded.take();
    stage.publish()?;
    Ok(Saved { unrecorded })
}

/// The temporary file of one publication. Dropping it removes the file
/// that it created, then the record of it.
struct Stage<'a> {
    partial: PathBuf,
    destination: PathBuf,
    file: Option<File>,
    created: bool,
    staging: Option<&'a Staging>,
    recorded: bool,
    unrecorded: Option<String>,
}

impl<'a> Stage<'a> {
    /// Records the temporary file of `path`, then creates it exclusively.
    ///
    /// # Errors
    /// When the path has no file name or the file cannot be created.
    fn create(path: &Path, staging: Option<&'a Staging>) -> io::Result<Self> {
        let destination = std::path::absolute(path)?;
        let (Some(folder), Some(name)) = (destination.parent(), destination.file_name()) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose a file name.",
            ));
        };
        for _ in 0..32 {
            let mut stage_name = partial_prefix(name);
            stage_name.push(format!(
                "{}n{}.partial",
                std::process::id(),
                NEXT_FILE.fetch_add(1, Ordering::Relaxed)
            ));
            let mut stage = Self {
                partial: folder.join(stage_name),
                destination: destination.clone(),
                file: None,
                created: false,
                staging,
                recorded: false,
                unrecorded: None,
            };
            // A forced stop after the record and before the create leaves a
            // record of a missing file, which recovery treats as gone.
            stage.record();
            let mut options = OpenOptions::new();
            // The final hard link shares these permissions with the temporary file.
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            match options.write(true).create_new(true).open(&stage.partial) {
                Ok(file) => {
                    stage.file = Some(file);
                    stage.created = true;
                    return Ok(stage);
                }
                // The drop forgets the record and keeps the file of another.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other(
            "Choose a folder where Studio can create a temporary file.",
        ))
    }

    /// Records the temporary file in the journal. A failure goes to
    /// `unrecorded`: the user keeps the file, without its cleanup record.
    fn record(&mut self) {
        let Some(staging) = self.staging else {
            return;
        };
        // A record that recovery would refuse protects nothing.
        let recorded =
            recovery::check_partial_path(&self.partial, &self.destination).and_then(|()| {
                self.recorded = true;
                staging.record(StagedFile {
                    partial: WirePath::from_path(&self.partial),
                    destination: WirePath::from_path(&self.destination),
                })
            });
        self.unrecorded = recorded.err();
    }

    /// Writes `bytes` to the temporary file and syncs it.
    ///
    /// # Errors
    /// Any write or sync error.
    fn write(
        &mut self,
        bytes: &[u8],
        sync: impl FnOnce(&File) -> io::Result<()>,
    ) -> io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("The temporary file is closed."))?;
        file.write_all(bytes)?;
        sync(file)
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
        let removed = !self.created
            || match fs::remove_file(&self.partial) {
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
