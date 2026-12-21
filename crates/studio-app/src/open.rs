// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Opens a file that the user chose, for reading.

use std::path::Path;

/// Whether the name says that Analyze reads the file. Encode does not take
/// these files.
pub(crate) fn is_av2_stream(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ivf") || ext.eq_ignore_ascii_case("obu"))
}

/// Read-only options whose open does not wait. A replacement between the
/// regular-file check and the open can be a FIFO: on Unix it then opens at
/// once, and the check of the opened handle refuses it. The engine has the
/// same options.
pub(crate) fn read_options() -> std::fs::OpenOptions {
    options(false)
}

/// Read-only options that do not follow a link at the selected file name.
pub(crate) fn read_options_no_follow() -> std::fs::OpenOptions {
    options(true)
}

fn options(no_follow: bool) -> std::fs::OpenOptions {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        use std::os::unix::fs::OpenOptionsExt;

        let mut flags = OFlags::NONBLOCK;
        flags.set(OFlags::NOFOLLOW, no_follow);
        options.custom_flags(i32::from_ne_bytes(flags.bits().to_ne_bytes()));
    }
    #[cfg(windows)]
    if no_follow {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;

        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options
}

#[cfg(test)]
mod tests {
    #[test]
    fn analyze_reads_av2_streams_by_name() {
        let is_stream = |name: &str| super::is_av2_stream(std::path::Path::new(name));
        for name in ["clip.ivf", "dir.y4m/CLIP.IVF", "clip.obu", "a.y4m.Obu"] {
            assert!(is_stream(name), "{name}");
        }
        for name in ["clip.y4m", "clip.mp4", "ivf", "clip.ivf.json"] {
            assert!(!is_stream(name), "{name}");
        }
    }

    /// A FIFO opens at once, and its handle is not a regular file.
    #[cfg(unix)]
    #[test]
    fn a_fifo_opens_without_waiting() -> Result<(), Box<dyn std::error::Error>> {
        let scratch = crate::testing::Scratch::new("open-fifo");
        let fifo = scratch.path("pipe.json");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()?
                .success()
        );
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let opened = super::read_options().open(&fifo);
            let _ = tx.send(opened.and_then(|file| file.metadata()).map(|m| m.is_file()));
        });
        let regular = rx.recv_timeout(std::time::Duration::from_secs(10))??;
        assert!(!regular);
        Ok(())
    }
}
