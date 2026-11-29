// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The free space of the file system of a folder.
//!
//! The answer is the value at the time of the call. Another program can
//! fill the disk after it. So Studio only warns with it, and the write
//! checks of each job stay the real protection.

use std::io;
use std::path::Path;

/// Why Studio could not read the free space of a folder.
#[derive(Debug, thiserror::Error)]
pub enum SpaceError {
    /// The operating system did not give the free space.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The free space does not fit in 64 bits.
    #[error("The file system reports more free space than Studio can count.")]
    Overflow,
    /// Studio has no free-space check for this operating system.
    #[error("Studio cannot check the free space on this operating system.")]
    Unsupported,
}

/// The bytes that the user who runs Studio can write on the file system of
/// `folder`, without the space that the system keeps for privileged users
/// or that a quota does not give to this user.
///
/// # Errors
/// The folder is missing or not readable, or the system has no answer.
pub fn available_bytes(folder: &Path) -> Result<u64, SpaceError> {
    sys::available_bytes(folder)
}

/// `blocks` blocks of `block_size` bytes each, in bytes.
#[cfg(unix)]
fn block_bytes(blocks: u64, block_size: u64) -> Result<u64, SpaceError> {
    blocks.checked_mul(block_size).ok_or(SpaceError::Overflow)
}

// macOS `statvfs` has 32-bit block counts. It keeps only the low 32 bits of
// a larger count and does not scale the block size (splotlabs/splot-studio#166).
// `statfs` has 64-bit counts.
#[cfg(target_os = "macos")]
mod sys {
    use super::{Path, SpaceError, block_bytes, io};

    pub(super) fn available_bytes(folder: &Path) -> Result<u64, SpaceError> {
        let stat = rustix::fs::statfs(folder).map_err(io::Error::from)?;
        // The blocks for unprivileged users, in units of the fundamental block size.
        block_bytes(stat.f_bavail, u64::from(stat.f_bsize))
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod sys {
    use super::{Path, SpaceError, block_bytes, io};

    pub(super) fn available_bytes(folder: &Path) -> Result<u64, SpaceError> {
        let stat = rustix::fs::statvfs(folder).map_err(io::Error::from)?;
        // The blocks for unprivileged users, in units of the fragment size.
        block_bytes(stat.f_bavail, stat.f_frsize)
    }
}

// App-owned `unsafe` code, with `dll_search`. The owner approved it for
// this one call in splotlabs/splot-studio#161 (2026-11-28).
#[cfg(windows)]
#[allow(unsafe_code)]
#[deny(
    clippy::undocumented_unsafe_blocks,
    clippy::multiple_unsafe_ops_per_block
)]
mod sys {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;

    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    use super::{Path, SpaceError, io};

    /// The folder as a NUL-terminated UTF-16 name that ends in a backslash.
    /// The canonical form is a verbatim (`\\?\`) path, so a long path works,
    /// and a missing folder is an error. The call needs the backslash at the
    /// end of a network share name.
    fn wide_folder(folder: &Path) -> io::Result<Vec<u16>> {
        let canonical = std::fs::canonicalize(folder)?;
        let mut wide: Vec<u16> = canonical.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The folder name contains a NUL character.",
            ));
        }
        if wide.last() != Some(&u16::from(b'\\')) {
            wide.push(u16::from(b'\\'));
        }
        wide.push(0);
        Ok(wide)
    }

    pub(super) fn available_bytes(folder: &Path) -> Result<u64, SpaceError> {
        let name = wide_folder(folder)?;
        let mut available: u64 = 0;
        // SAFETY: `name` is a NUL-terminated UTF-16 string with no other NUL
        // (`wide_folder` checks this), and it lives until the end of this
        // function, after the call. `&raw mut available` points to a live,
        // aligned `u64` that only this call writes. The two other out
        // pointers are null, which the API allows for optional values. The
        // call keeps no pointer after it returns.
        let succeeded = unsafe {
            GetDiskFreeSpaceExW(
                name.as_ptr(),
                &raw mut available,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if succeeded == 0 {
            // `last_os_error` reads `GetLastError` before another call can change it.
            return Err(io::Error::last_os_error().into());
        }
        Ok(available)
    }
}

#[cfg(not(any(unix, windows)))]
mod sys {
    use super::{Path, SpaceError};

    pub(super) fn available_bytes(_folder: &Path) -> Result<u64, SpaceError> {
        Err(SpaceError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::{SpaceError, available_bytes};
    use crate::testing::Scratch;

    #[test]
    fn a_real_folder_has_free_space_and_a_missing_one_is_an_error() {
        let scratch = Scratch::new("free-space");
        let free = available_bytes(&scratch.0);
        assert!(free.as_ref().is_ok_and(|&bytes| bytes > 0), "{free:?}");
        let missing = available_bytes(&scratch.path("missing"));
        assert!(matches!(missing, Err(SpaceError::Io(_))), "{missing:?}");
    }

    #[test]
    fn a_name_with_a_nul_character_is_an_error_not_another_folder() {
        let scratch = Scratch::new("free-space-nul");
        let name = scratch.0.join("a\0b");
        assert!(matches!(available_bytes(&name), Err(SpaceError::Io(_))));
    }

    #[cfg(unix)]
    #[test]
    fn block_counts_above_32_bits_give_the_full_bytes_or_an_overflow() {
        use super::block_bytes;

        // 5 × 2^32 + 7 free blocks of 4 KiB: about 80 TiB. A 32-bit count
        // would keep only the 7.
        let blocks = 5 * (1_u64 << 32) + 7;
        assert_eq!(block_bytes(blocks, 4096).ok(), Some(87_960_930_250_752));
        // The largest count that fits, and one block more.
        let most = u64::MAX / 4096;
        assert_eq!(block_bytes(most, 4096).ok(), Some(most * 4096));
        assert!(matches!(
            block_bytes(most + 1, 4096),
            Err(SpaceError::Overflow)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_name_that_is_not_utf8_works_where_the_file_system_allows_it() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let scratch = Scratch::new("free-space-bytes");
        let folder = scratch.0.join(OsStr::from_bytes(b"caf\xe9"));
        // APFS refuses names that are not UTF-8. Linux file systems keep them.
        if let Err(error) = std::fs::create_dir(&folder) {
            eprintln!("skipped: the file system refused the name: {error}");
            return;
        }
        let free = available_bytes(&folder);
        assert!(free.as_ref().is_ok_and(|&bytes| bytes > 0), "{free:?}");
    }

    #[cfg(windows)]
    #[test]
    fn a_folder_with_a_non_ascii_name_and_a_long_path_works() {
        let scratch = Scratch::new("free-space-wide");
        let folder = scratch.0.join("Żółw ドライブ");
        std::fs::create_dir(&folder).unwrap_or_else(|e| unreachable!("{e}"));
        let free = available_bytes(&folder);
        assert!(free.as_ref().is_ok_and(|&bytes| bytes > 0), "{free:?}");

        // Longer than MAX_PATH (260 characters).
        let mut long = folder;
        for _ in 0..12 {
            long.push("a-folder-name-of-thirty-chars-");
        }
        assert!(long.as_os_str().len() > 260);
        std::fs::create_dir_all(&long).unwrap_or_else(|e| unreachable!("{e}"));
        let free = available_bytes(&long);
        assert!(free.as_ref().is_ok_and(|&bytes| bytes > 0), "{free:?}");
    }
}
