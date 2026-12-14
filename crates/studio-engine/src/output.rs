// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The output transaction and the two packet formats.
//!
//! A job writes into an exclusively created temporary file next to the
//! destination, verifies it, and only then moves it into place with a
//! no-clobber rename. Dropping the [`NamedTempFile`] on any failure or
//! cancellation removes it; nothing is ever written at the destination path
//! itself, and an existing file there is never replaced.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use splot_encode::ivf::IvfWriter;
use splot_encode::{Config, Packet};
use studio_domain::export::{ExportArtifactKind, ExportProgress, ExportStage, ExportTempIdentity};
use studio_domain::job::FailureCode;
use studio_domain::settings::OutputKind;
use tempfile::NamedTempFile;

use crate::job::Stop;

/// Synchronous worker services for the decoded export job.
pub(crate) trait ExportControl {
    /// The same cancellation flag for callbacks retained by the decoder.
    fn cancel_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool>;

    /// Whether the worker accepted a cancellation.
    fn cancelled(&self) -> bool;

    /// Creates an exclusive temporary file and registers it with the worker.
    fn create_temp(
        &self,
        kind: ExportArtifactKind,
        destination: &Path,
        source: &FileId,
    ) -> Result<NamedTempFile, Stop>;

    /// Waits for the app to save the temporary paths. Call before writing output.
    fn await_prepared(&self) -> Result<(), Stop>;

    /// Reports the current phase. The publication claim reports `Publishing`.
    fn stage(&self, stage: ExportStage);

    /// Reports counts. The worker may replace a progress event that is still pending.
    fn progress(&self, progress: ExportProgress);

    /// Waits for permission to publish the full batch.
    /// Flush, sync and verify the files first.
    fn claim_publish(&self, frames: u64) -> Result<(), Stop>;

    /// Publishes one verified file. Records its path even if a directory sync fails.
    fn publish(
        &self,
        kind: ExportArtifactKind,
        temp: NamedTempFile,
        destination: &Path,
    ) -> Result<(), Stop>;
}

/// Which file a path names.
///
/// Unix compares device and inode. Windows uses the volume and file index
/// when available. A canonical path is sufficient for legacy path checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileId(FileIdentity);

#[derive(Debug, Clone, PartialEq, Eq)]
enum FileIdentity {
    #[cfg(any(unix, windows))]
    Native { device: u64, inode: u64 },
    #[cfg(not(unix))]
    Canonical(PathBuf),
}

impl FileId {
    /// File identity that remains usable across a new process on this platform.
    #[cfg_attr(
        unix,
        expect(
            clippy::unnecessary_wraps,
            reason = "other platforms can lack a stable identity"
        )
    )]
    pub(crate) fn export_identity(
        &self,
        created: Option<SystemTime>,
    ) -> Option<ExportTempIdentity> {
        match &self.0 {
            #[cfg(any(unix, windows))]
            FileIdentity::Native { device, inode } => Some(ExportTempIdentity {
                device: *device,
                inode: *inode,
                created: created.filter(|time| *time >= UNIX_EPOCH),
            }),
            #[cfg(not(unix))]
            FileIdentity::Canonical(_) => None,
        }
    }

    /// The identity of the already opened `file` at `path`.
    ///
    /// # Errors
    /// Any error from reading its identity or resolving the fallback path.
    #[allow(unused_variables)] // each platform reads one of the two arguments
    pub fn of_file(file: &File, path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::from_metadata(&file.metadata()?))
        }
        #[cfg(windows)]
        {
            if let Ok(info) = winapi_util::file::information(file)
                && ExportTempIdentity::is_known_windows_index(info.file_index())
            {
                return Ok(Self(FileIdentity::Native {
                    device: info.volume_serial_number(),
                    inode: info.file_index(),
                }));
            }
            Self::canonical(path)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self::canonical(path)
        }
    }

    /// The identity of the file or directory `path` names, following symlinks.
    ///
    /// # Errors
    /// Any error from opening `path` or reading its identity.
    pub fn of_path(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self::from_metadata(&fs::metadata(path)?))
        }
        #[cfg(windows)]
        {
            match winapi_util::Handle::from_path_any(path) {
                Ok(handle) => Self::of_file(handle.as_file(), path),
                Err(_) => Self::canonical(path),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self::canonical(path)
        }
    }

    /// The identity and the metadata of the file or directory `path` names.
    /// One lookup gives both, so they describe the same object.
    ///
    /// On Windows a path that does not open has no identity here, not the
    /// canonical fallback of [`Self::of_path`]. That fallback is never equal
    /// to the native identity of an open file, so a comparison would show a
    /// file that cannot be inspected as another file.
    ///
    /// # Errors
    /// Any error from opening `path` or reading its identity or metadata.
    pub(crate) fn with_metadata(path: &Path) -> io::Result<(Self, fs::Metadata)> {
        #[cfg(unix)]
        {
            let metadata = fs::metadata(path)?;
            Ok((Self::from_metadata(&metadata), metadata))
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            // The flag opens a directory too.
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            // No data access: the share mode of another handle does not
            // refuse this open, as it does not refuse `fs::metadata`.
            let file = fs::OpenOptions::new()
                .access_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)?;
            let metadata = file.metadata()?;
            Ok((Self::of_file(&file, path)?, metadata))
        }
        #[cfg(not(any(unix, windows)))]
        {
            let metadata = fs::metadata(path)?;
            Ok((Self::canonical(path)?, metadata))
        }
    }

    #[cfg(unix)]
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self(FileIdentity::Native {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }

    #[cfg(not(unix))]
    fn canonical(path: &Path) -> io::Result<Self> {
        Ok(Self(FileIdentity::Canonical(fs::canonicalize(path)?)))
    }
}

/// Checks `destination` and creates the temporary file beside it.
///
/// # Errors
/// [`FailureCode::SourceIsDestination`] when it names the source,
/// [`FailureCode::DestinationExists`] when anything exists there (including
/// a dangling symlink), or [`FailureCode::Output`] when the temporary file
/// cannot be created.
pub fn prepare(destination: &Path, source: &FileId) -> Result<NamedTempFile, Stop> {
    check_destination(destination, source)?;
    temporary(destination, false)
}

/// Starts a no-clobber transaction when there is no verified source identity.
pub(crate) fn prepare_new(destination: &Path) -> Result<NamedTempFile, Stop> {
    check_absent(destination)?;
    temporary(destination, false)
}

/// Requests mode 0600 on Unix. The destination can also supply inherited access rules.
pub(crate) fn prepare_private(destination: &Path) -> Result<NamedTempFile, Stop> {
    check_absent(destination)?;
    temporary(destination, true)
}

fn temporary(destination: &Path, owner_only: bool) -> Result<NamedTempFile, Stop> {
    let name = destination
        .file_name()
        .ok_or_else(|| output("the destination has no file name"))?;
    let dir = match destination.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let prefix = studio_domain::job::partial_prefix(name);
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix).suffix(".partial");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if owner_only { 0o600 } else { 0o666 };
        builder.permissions(fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = owner_only;
    builder.tempfile_in(&dir).map_err(|e| {
        output(format!(
            "cannot create a temporary file in {}: {e}",
            dir.display()
        ))
    })
}

/// The checks of [`prepare`] without creating anything, so a long job can
/// fail early. [`prepare`] repeats them.
///
/// # Errors
/// As [`prepare`], except for creating the temporary file.
pub fn check_destination(destination: &Path, source: &FileId) -> Result<(), Stop> {
    if destination.file_name().is_none() {
        return Err(output("the destination has no file name"));
    }
    if FileId::of_path(destination).is_ok_and(|id| id == *source) {
        return Err(Stop::failed(
            FailureCode::SourceIsDestination,
            "the destination is the source file",
        ));
    }
    check_absent(destination)
}

/// Whether two paths refer to the same directory entry, even before a file exists.
pub(crate) fn same_destination_slot(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    let parent_id = |path: &Path| {
        let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty());
        FileId::of_path(parent.unwrap_or_else(|| Path::new(".")))
    };
    left.file_name()
        .zip(right.file_name())
        .is_some_and(|(left, right)| same_name(left, right))
        && parent_id(left).is_ok_and(|left| parent_id(right).is_ok_and(|right| left == right))
}

fn same_name(left: &OsStr, right: &OsStr) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        left.to_str().zip(right.to_str()).map_or_else(
            || {
                left.as_encoded_bytes()
                    .eq_ignore_ascii_case(right.as_encoded_bytes())
            },
            |(left, right)| left.to_uppercase() == right.to_uppercase(),
        )
    } else {
        left == right
    }
}

fn check_absent(destination: &Path) -> Result<(), Stop> {
    match fs::symlink_metadata(destination) {
        Ok(_) => Err(exists()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(output(format!("cannot inspect the destination: {e}"))),
    }
}

/// Moves the verified `temp` to `destination` without replacing anything
/// that appeared there meanwhile, and returns the published size.
///
/// # Errors
/// [`FailureCode::DestinationExists`] when the destination appeared, or
/// [`FailureCode::Output`]. The temporary file is removed in both cases.
pub fn publish(temp: NamedTempFile, destination: &Path) -> Result<u64, Stop> {
    publish_file(temp, destination).map(|(bytes, _)| bytes)
}

/// As [`publish`], and also returns the published file.
///
/// # Errors
/// As [`publish`].
pub(crate) fn publish_file(temp: NamedTempFile, destination: &Path) -> Result<(u64, File), Stop> {
    let (publication, file) = publish_with_sync(temp, destination, sync_folder)?;
    publication.sync?;
    Ok((publication.bytes, file))
}

/// The file exists at its final path. A sync error does not remove it.
pub(crate) struct Publication {
    pub(crate) bytes: u64,
    pub(crate) sync: Result<(), Stop>,
}

/// Publishes without replacing another file. Keeps sync errors separate from rename errors.
pub(crate) fn publish_recorded(
    temp: NamedTempFile,
    destination: &Path,
) -> Result<Publication, Stop> {
    publish_with_sync(temp, destination, sync_folder).map(|(publication, _)| publication)
}

/// Syncs the folder of a published file. Other systems have no folder sync.
#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "the Unix version can fail")
)]
fn sync_folder(destination: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        sync_parent(destination)
    }
    #[cfg(not(unix))]
    {
        let _ = destination;
        Ok(())
    }
}

fn publish_with_sync(
    temp: NamedTempFile,
    destination: &Path,
    sync: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(Publication, File), Stop> {
    let bytes = temp
        .as_file()
        .metadata()
        .map_err(|e| output(format!("Cannot read the temporary file size. {e}")))?
        .len();
    let file = temp.persist_noclobber(destination).map_err(|e| {
        if e.error.kind() == io::ErrorKind::AlreadyExists {
            exists()
        } else {
            output(format!("cannot publish the output: {}", e.error))
        }
    })?;
    let sync = sync(destination).map_err(|e| {
        output(format!(
            "The file was published, but its folder sync failed. {e}"
        ))
    });
    Ok((Publication { bytes, sync }, file))
}

#[cfg(unix)]
fn sync_parent(destination: &Path) -> io::Result<()> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let folder = crate::source::read_options().open(parent)?;
    if !folder.metadata()?.is_dir() {
        return Err(io::Error::other("the output folder is not a folder"));
    }
    folder.sync_all()
}

/// Writes packets in one output format and counts the bytes.
#[derive(Debug)]
pub struct PacketSink<W: Write> {
    format: Format<Counted<W>>,
    written: Rc<Cell<u64>>,
}

#[derive(Debug)]
enum Format<W: Write> {
    Ivf(IvfWriter<W>),
    /// [`Packet::data`] is one complete AV2 Annex B temporal unit: a
    /// temporal delimiter and the length-prefixed OBUs after it. Writing the
    /// packets in order is the length-delimited stream; no prefix is added.
    AnnexB(W),
}

impl<W: Write> PacketSink<W> {
    /// Starts an output of `kind` for `config` on `writer`. IVF writes its
    /// file header now.
    ///
    /// # Errors
    /// Any write error, or [`io::ErrorKind::InvalidInput`] when IVF cannot
    /// hold the frame size.
    pub fn new(kind: OutputKind, writer: W, config: &Config) -> io::Result<Self> {
        let written = Rc::new(Cell::new(0));
        let writer = Counted {
            inner: writer,
            written: Rc::clone(&written),
        };
        let format = match kind {
            OutputKind::Ivf => Format::Ivf(IvfWriter::new(writer, config)?),
            OutputKind::Av2AnnexB => Format::AnnexB(writer),
        };
        Ok(Self { format, written })
    }

    /// Appends one packet.
    ///
    /// # Errors
    /// Any write error.
    pub fn write(&mut self, packet: &Packet) -> io::Result<()> {
        match &mut self.format {
            Format::Ivf(writer) => writer.write_packet(packet),
            Format::AnnexB(writer) => writer.write_all(&packet.data),
        }
    }

    /// Bytes handed to the writer so far.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.written.get()
    }

    /// Flushes and returns the writer.
    ///
    /// # Errors
    /// Any flush error.
    pub fn finish(self) -> io::Result<W> {
        let mut writer = match self.format {
            Format::Ivf(writer) => writer.finish()?,
            Format::AnnexB(writer) => writer,
        };
        writer.flush()?;
        Ok(writer.inner)
    }
}

/// Counts the bytes its writer accepts.
#[derive(Debug)]
struct Counted<W> {
    inner: W,
    written: Rc<Cell<u64>>,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written.set(self.written.get() + n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn exists() -> Stop {
    Stop::failed(
        FailureCode::DestinationExists,
        "the destination already exists",
    )
}

/// An [`FailureCode::Output`] failure.
pub fn output(message: impl Into<String>) -> Stop {
    Stop::failed(FailureCode::Output, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Accepts `room` bytes, then fails like a full disk.
    struct Full {
        room: usize,
    }

    impl Write for Full {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.room == 0 {
                return Err(io::Error::other("no space left"));
            }
            let n = buf.len().min(self.room);
            self.room -= n;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn write_errors_surface_in_both_formats() {
        let config = Config::new(16, 16);
        assert!(PacketSink::new(OutputKind::Ivf, Full { room: 8 }, &config).is_err());
        let mut sink = PacketSink::new(OutputKind::Av2AnnexB, Full { room: 8 }, &config);
        let mut packet = placeholder_packet();
        packet.data = vec![0; 16];
        let failed = sink.as_mut().map(|sink| sink.write(&packet));
        assert!(matches!(failed, Ok(Err(_))));
        assert_eq!(sink.map(|s| s.bytes()).ok(), Some(8));
    }

    /// A packet value; `Packet` is non-exhaustive, so it comes from a real
    /// one-frame encode.
    fn placeholder_packet() -> Packet {
        let config = Config::new(16, 16);
        let frame =
            splot_encode::SourceFrame::new(&config, 0, [vec![0; 256], vec![0; 64], vec![0; 64]]);
        let packet = frame
            .and_then(|frame| {
                let mut encoder = splot_encode::Encoder::new(config)?;
                encoder.send_frame(frame)?;
                encoder.flush()?;
                encoder.receive_packet()
            })
            .ok()
            .flatten();
        packet.unwrap_or_else(|| unreachable!("a one-frame encode yields a packet"))
    }

    #[test]
    fn the_obu_format_is_the_packet_bytes_in_order() {
        let config = Config::new(16, 16);
        let packet = placeholder_packet();
        let mut sink = PacketSink::new(OutputKind::Av2AnnexB, Vec::new(), &config)
            .unwrap_or_else(|_| unreachable!());
        assert!(sink.write(&packet).is_ok() && sink.write(&packet).is_ok());
        assert_eq!(sink.bytes(), 2 * packet.data.len() as u64);
        let bytes = sink.finish().unwrap_or_default();
        assert_eq!(bytes, [packet.data.clone(), packet.data].concat());
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_identities_follow_open_handles_and_hard_links() -> io::Result<()> {
        let scratch = tempfile::tempdir()?;
        let source = scratch.path().join("source.obu");
        let link = scratch.path().join("link.obu");
        let other = scratch.path().join("other.obu");
        fs::write(&source, b"source")?;
        fs::write(&other, b"other")?;
        fs::hard_link(&source, &link)?;
        let opened = File::open(&source)?;
        let id = FileId::of_file(&opened, &source)?;
        assert_eq!(FileId::of_path(&source)?, id);
        assert_eq!(FileId::of_path(&link)?, id);
        assert_ne!(FileId::of_path(&other)?, id);
        assert!(
            matches!(check_destination(&link, &id), Err(Stop::Failed(failure))
            if failure.code == FailureCode::SourceIsDestination)
        );
        let directory = FileId::of_path(scratch.path())?;
        assert_ne!(directory, id);
        assert!(
            directory
                .export_identity(scratch.path().metadata()?.created().ok())
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn a_post_rename_sync_failure_preserves_the_published_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let destination = dir.path().join("export.yuv");
        let mut temp = tempfile::NamedTempFile::new_in(dir.path())?;
        temp.write_all(b"verified samples")?;
        temp.as_file().sync_all()?;
        let (publication, _) = publish_with_sync(temp, &destination, |_| {
            Err(io::Error::other("injected folder sync failure"))
        })
        .map_err(|stop| io::Error::other(format!("{stop:?}")))?;
        assert_eq!(publication.bytes, 16);
        assert!(publication.sync.is_err());
        assert_eq!(fs::read(&destination)?, b"verified samples");
        Ok(())
    }

    /// A 250-byte destination name gets a temporary name that the file
    /// system accepts, with the shared bounded prefix.
    #[test]
    fn a_long_destination_name_gets_a_short_temporary_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let name = format!("{}.ivf", "n".repeat(246));
        let destination = dir.path().join(&name);
        let temp =
            prepare_new(&destination).map_err(|stop| io::Error::other(format!("{stop:?}")))?;
        let partial = temp.path().file_name().ok_or("no name")?;
        let prefix = studio_domain::job::partial_prefix(OsStr::new(&name));
        assert!(
            partial
                .as_encoded_bytes()
                .starts_with(prefix.as_encoded_bytes())
        );
        assert!(partial.len() < 255, "{}", partial.len());
        Ok(())
    }

    /// The folder sync opens without a wait and refuses a parent that is
    /// not a folder, such as a FIFO.
    #[cfg(unix)]
    #[test]
    fn the_folder_sync_refuses_a_fifo_without_waiting() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let fifo = dir.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()?
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(sync_parent(&fifo.join("out.ivf")).is_err());
        });
        assert!(rx.recv_timeout(std::time::Duration::from_secs(10))?);
        sync_parent(&dir.path().join("out.ivf"))?;
        Ok(())
    }
}
