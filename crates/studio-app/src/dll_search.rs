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
//! That flag does not reach the imports of an imported DLL, and
//! `opengl32.dll` imports `GLU32.dll`. So `opengl32.dll` is a delay-loaded
//! import (`build.rs`), and [`restrict`] loads it from `System32`, with
//! its imports, before anything else can. It must be loaded before Slint
//! probes OpenGL: without it, `ChoosePixelFormat` offers only the OpenGL
//! 1.1 formats of GDI.
//!
//! An explicit `LOAD_LIBRARY_SEARCH_*` flag in a call still overrides this.

use std::io;

/// Makes `System32` the only folder that Windows searches for a DLL that is
/// loaded without a full path or without search flags, then loads
/// `opengl32.dll` from there. Call it first in `main`, before any other code
/// can load a DLL. It does nothing on other systems.
///
/// # Errors
/// Returns the Windows error if the search order cannot be set or
/// `opengl32.dll` cannot be loaded.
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

// The owner approved these calls for #29 in splotlabs/splot-studio#29
// (2026-11-29).
#[cfg(windows)]
#[allow(unsafe_code)]
#[deny(
    clippy::undocumented_unsafe_blocks,
    clippy::multiple_unsafe_ops_per_block
)]
mod sys {
    use std::io;

    use windows_sys::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW, SetDefaultDllDirectories,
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
        let name: Vec<u16> = "opengl32.dll\0".encode_utf16().collect();
        // SAFETY: `name` is a NUL-terminated UTF-16 string with no other NUL,
        // and it lives until after the call. The file handle must be null.
        // The flag is a documented `LOAD_LIBRARY_SEARCH_*` value. The module
        // stays loaded for the life of the process (it is never freed), as
        // a load-time import would, so the delay-loaded imports and the
        // later `LoadLibraryW` of glutin get this module.
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
