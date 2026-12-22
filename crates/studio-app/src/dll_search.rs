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
//! This flag does not set the search policy of imported modules. Delay-load
//! OpenGL, DXGI and the Windows crypto modules so their dependencies resolve
//! after the process restriction. DXGI brings in the power management modules.
//! Load OpenGL before Slint checks the formats available through GDI.
//!
//! An explicit `LOAD_LIBRARY_SEARCH_*` flag in a call still overrides this.

use std::io;

/// Sets the process DLL search policy to `System32` and loads the system
/// modules that Studio delay-loads. Call first in `main`. On other systems,
/// this function succeeds immediately.
///
/// # Errors
/// Returns the Windows error if the process policy or a module load fails.
pub fn restrict() -> io::Result<()> {
    sys::restrict()
}

/// Load both optional DirectX validation modules from the system directory
/// before the graphics runtime can request them with its own search flags.
///
/// # Errors
/// Returns the Windows error if either module is unavailable.
#[cfg(windows)]
pub fn load_graphics_diagnostics() -> io::Result<()> {
    sys::load("dxgidebug.dll")?;
    sys::load("d3d12sdklayers.dll")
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
        for name in ["advapi32.dll", "bcrypt.dll", "opengl32.dll", "dxgi.dll"] {
            load(name)?;
        }
        Ok(())
    }

    pub(super) fn load(name: &'static str) -> io::Result<()> {
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: name is a live NUL-terminated UTF-16 string. The file
        // handle is null. The flag limits the search for the module and
        // its dependencies. Keep the module loaded for this process.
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
