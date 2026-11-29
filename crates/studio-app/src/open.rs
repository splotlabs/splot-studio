// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Opens a file that the user chose, for reading.

/// Read-only options whose open does not wait. A replacement between the
/// regular-file check and the open can be a FIFO: on Unix it then opens at
/// once, and the check of the opened handle refuses it. The engine has the
/// same options.
pub(crate) fn read_options() -> std::fs::OpenOptions {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(i32::from_ne_bytes(
            rustix::fs::OFlags::NONBLOCK.bits().to_ne_bytes(),
        ));
    }
    options
}

#[cfg(test)]
mod tests {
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
