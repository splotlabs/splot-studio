// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Where Windows looks for a DLL that the app loads while it runs.
//!
//! The standard search order looks in the folder of the executable and in
//! the working directory, so a DLL put there could be loaded in place of a
//! system DLL. [`restrict`] limits the search to `System32`. The linker
//! option `/DEPENDENTLOADFLAG:0x800` (see `build.rs`) does the same for the
//! DLLs that the executable imports when it starts.
//!
//! An explicit `LOAD_LIBRARY_SEARCH_*` flag in a call still overrides this.

use std::io;

/// Makes `System32` the only folder that Windows searches for a DLL that is
/// loaded without a full path or without search flags. Call it first in
/// `main`, before any other code can load a DLL. It does nothing on other
/// systems.
///
/// # Errors
/// Returns the Windows error if the search order cannot be set.
pub fn restrict() -> io::Result<()> {
    sys::restrict()
}

#[cfg(not(windows))]
mod sys {
    use std::io;

    // The same signature as the Windows call, which can fail.
    #[allow(clippy::unnecessary_wraps)]
    pub(super) fn restrict() -> io::Result<()> {
        Ok(())
    }
}

// The owner approved this call in splotlabs/splot-studio#29 (2026-11-29).
#[cfg(windows)]
#[allow(unsafe_code)]
#[deny(
    clippy::undocumented_unsafe_blocks,
    clippy::multiple_unsafe_ops_per_block
)]
mod sys {
    use std::io;

    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
    };

    pub(super) fn restrict() -> io::Result<()> {
        // SAFETY: the call takes one flag value and no pointer. The flag is
        // a documented `LOAD_LIBRARY_SEARCH_*` value. The call changes only
        // the DLL search order of this process.
        let succeeded = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if succeeded == 0 {
            // `last_os_error` reads `GetLastError` before another call can change it.
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
