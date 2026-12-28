// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The mapped memory: two counters, then the ring. All `unsafe` code of the
//! crate is in this module.

// The owner approved this module for splotlabs/splot-studio#565 (2026-12-28).
#![allow(unsafe_code)]
#![deny(
    clippy::undocumented_unsafe_blocks,
    clippy::multiple_unsafe_ops_per_block
)]

use std::io;
use std::ptr::{self, NonNull};
use std::sync::atomic::AtomicU64;

use crate::{CAPACITY, invalid};

/// Where the counters are. Each has its own cache line, also on processors
/// with lines of 128 bytes.
const WRITTEN_AT: usize = 0;
const READ_AT: usize = 128;
const RING_AT: usize = 4096;
const LEN: usize = RING_AT + CAPACITY;

/// One mapping of the memory, `LEN` bytes from `base`.
#[derive(Debug)]
pub(crate) struct Map {
    base: NonNull<u8>,
    /// Linux and Windows find the memory by its name only while the process
    /// that made it has this open.
    #[allow(dead_code)] // Only a test reads it.
    pub(crate) memory: sys::Handle,
}

// SAFETY: a mapping belongs to the process, not to a thread, and `Map` has
// the only pointer to it.
unsafe impl Send for Map {}

impl Map {
    /// Makes new memory, filled with zeros, and its name.
    pub(crate) fn create() -> io::Result<(Self, String)> {
        sys::create()
    }

    /// Maps the memory that another process made.
    pub(crate) fn open(name: &str) -> io::Result<Self> {
        sys::open(name)
    }

    /// All bytes that the writer put into the ring. Only the writer changes
    /// it.
    pub(crate) fn written(&self) -> &AtomicU64 {
        self.counter::<WRITTEN_AT>()
    }

    /// All bytes that the reader took out of the ring. Only the reader
    /// changes it.
    pub(crate) fn read(&self) -> &AtomicU64 {
        self.counter::<READ_AT>()
    }

    fn counter<const AT: usize>(&self) -> &AtomicU64 {
        const { assert!(AT + size_of::<AtomicU64>() <= RING_AT && AT.is_multiple_of(8)) };
        // SAFETY: `AT` is inside the mapping, before the ring.
        let counter = unsafe { self.base.as_ptr().add(AT) };
        // SAFETY: the mapping starts at a page, so the address is aligned.
        // It stays valid while `self` is borrowed. Both processes use these
        // bytes only as an atomic number.
        unsafe { AtomicU64::from_ptr(counter.cast()) }
    }

    /// Copies `bytes` into the ring at `at`. The caller owns that part: the
    /// reader has released it.
    pub(crate) fn put(&mut self, at: usize, bytes: &[u8]) -> io::Result<()> {
        let ring = self.ring(at, bytes.len())?;
        // SAFETY: `ring` checked that the target is inside the mapping. It
        // cannot overlap `bytes`, because no reference to the ring exists.
        // The reader does not use this part until `written` includes it.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), ring, bytes.len()) };
        Ok(())
    }

    /// Copies a part of the ring at `at` to `bytes`. The caller owns that
    /// part: the writer has announced it.
    pub(crate) fn get(&self, at: usize, bytes: &mut [u8]) -> io::Result<()> {
        let ring = self.ring(at, bytes.len())?;
        // SAFETY: as in `put`. The writer does not use this part until
        // `read` includes it. If a damaged writer does, the copy has wrong
        // values, and the reader checks all values that it uses.
        unsafe { ptr::copy_nonoverlapping(ring, bytes.as_mut_ptr(), bytes.len()) };
        Ok(())
    }

    /// The address of `len` bytes of the ring at `at`.
    fn ring(&self, at: usize, len: usize) -> io::Result<*mut u8> {
        if at.checked_add(len).is_none_or(|end| end > CAPACITY) {
            return Err(invalid("The position is outside the shared memory."));
        }
        // SAFETY: the check above keeps the address inside the mapping.
        Ok(unsafe { self.base.as_ptr().add(RING_AT + at) })
    }
}

/// Removes the name. The memory stays until no process maps it.
pub(crate) fn forget(name: &str) {
    sys::forget(name);
}

/// Makes memory with the first free name.
#[cfg(not(target_os = "linux"))]
fn numbered(prefix: &str, make: impl Fn(&str) -> io::Result<Map>) -> io::Result<(Map, String)> {
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        // macOS allows 31 characters.
        let name = format!("{prefix}splot-{:x}-{number:x}", std::process::id());
        match make(&name) {
            Ok(map) => return Ok((map, name)),
            // From a process with the same ID that was killed.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::fs::File;
    use std::io;
    use std::ptr::{self, NonNull};

    use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};

    use super::{LEN, Map, invalid};

    pub(super) type Handle = File;

    pub(super) use name::{create, forget};

    pub(super) fn open(name: &str) -> io::Result<Map> {
        let memory = name::open(name)?;
        // An access after the end of the memory stops the process.
        if memory.metadata()?.len() < LEN as u64 {
            return Err(invalid("The shared memory is too small."));
        }
        map(memory)
    }

    /// Memory without a file system: the small limit of `/dev/shm` in
    /// a container does not apply, and no name can stay behind.
    #[cfg(target_os = "linux")]
    mod name {
        use std::fs::File;
        use std::io;
        use std::os::fd::AsRawFd;

        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};

        use super::{LEN, Map, map};

        pub(in super::super) fn create() -> io::Result<(Map, String)> {
            let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
            let memory = File::from(memfd_create("splot-studio", flags)?);
            memory.set_len(LEN as u64)?;
            // The other process cannot make it shorter. macOS and Windows
            // never allow that.
            fcntl_add_seals(&memory, SealFlags::SHRINK | SealFlags::SEAL)?;
            let name = format!("/proc/{}/fd/{}", std::process::id(), memory.as_raw_fd());
            Ok((map(memory)?, name))
        }

        pub(super) fn open(name: &str) -> io::Result<File> {
            File::options().read(true).write(true).open(name)
        }

        pub(in super::super) const fn forget(_name: &str) {}
    }

    #[cfg(not(target_os = "linux"))]
    mod name {
        use std::fs::File;
        use std::io;

        use rustix::fs::Mode;
        use rustix::shm::{self, OFlags};

        use super::super::numbered;
        use super::{LEN, Map, map};

        pub(in super::super) fn create() -> io::Result<(Map, String)> {
            let flags = OFlags::CREATE | OFlags::EXCL | OFlags::RDWR;
            numbered("/", |name| {
                let memory = File::from(shm::open(name, flags, Mode::RUSR | Mode::WUSR)?);
                memory
                    .set_len(LEN as u64)
                    .and_then(|()| map(memory))
                    .inspect_err(|_| forget(name))
            })
        }

        pub(super) fn open(name: &str) -> io::Result<File> {
            Ok(File::from(shm::open(name, OFlags::RDWR, Mode::empty())?))
        }

        pub(in super::super) fn forget(name: &str) {
            // Usually the other process has removed it.
            let _ = shm::unlink(name);
        }
    }

    fn map(memory: File) -> io::Result<Map> {
        // SAFETY: the address is free to choose, so this replaces no other
        // mapping. The memory has at least `LEN` bytes.
        let base = unsafe {
            mmap(
                ptr::null_mut(),
                LEN,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::SHARED,
                &memory,
                0,
            )
        }?;
        NonNull::new(base.cast())
            .map(|base| Map { base, memory })
            .ok_or_else(|| invalid("The shared memory has no address."))
    }

    impl Drop for Map {
        fn drop(&mut self) {
            // SAFETY: `map` made this mapping with this length. No reference
            // to it can live longer than `self`.
            let _ = unsafe { munmap(self.base.as_ptr().cast(), LEN) };
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::{self, NonNull};

    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
        MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
    };

    use super::{LEN, Map, numbered};

    pub(super) type Handle = OwnedHandle;

    const ACCESS: u32 = FILE_MAP_READ | FILE_MAP_WRITE;

    pub(super) fn create() -> io::Result<(Map, String)> {
        // A name of the session of the user.
        numbered("Local\\", section)
    }

    fn section(name: &str) -> io::Result<Map> {
        let name = wide(name);
        let len = u32::try_from(LEN).map_err(io::Error::other)?;
        // SAFETY: `INVALID_HANDLE_VALUE` asks for memory without a file. The
        // null pointer selects the default access, which is that of the user.
        // `name` ends with a NUL and lives until the call returns.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                ptr::null(),
                PAGE_READWRITE,
                0,
                len,
                name.as_ptr(),
            )
        };
        // Before another call can change it.
        let error = io::Error::last_os_error();
        let section = owned(section, &error)?;
        // Windows then gives the memory of the other owner.
        if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS.cast_signed()) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        map(section)
    }

    pub(super) fn open(name: &str) -> io::Result<Map> {
        let name = wide(name);
        // SAFETY: `name` ends with a NUL and lives until the call returns.
        let section = unsafe { OpenFileMappingW(ACCESS, 0, name.as_ptr()) };
        let error = io::Error::last_os_error();
        map(owned(section, &error)?)
    }

    /// Windows removes the name with the last handle.
    pub(super) const fn forget(_name: &str) {}

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain([0]).collect()
    }

    fn owned(section: HANDLE, error: &io::Error) -> io::Result<OwnedHandle> {
        if section.is_null() {
            return Err(io::Error::from_raw_os_error(
                error.raw_os_error().unwrap_or_default(),
            ));
        }
        // SAFETY: the call that made this handle succeeded, and nothing else
        // owns the handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(section) })
    }

    fn map(section: OwnedHandle) -> io::Result<Map> {
        // SAFETY: the handle is open. The call fails if the memory has less
        // than `LEN` bytes.
        let view = unsafe { MapViewOfFile(section.as_raw_handle(), ACCESS, 0, 0, LEN) };
        NonNull::new(view.Value.cast())
            .map(|base| Map {
                base,
                memory: section,
            })
            .ok_or_else(io::Error::last_os_error)
    }

    impl Drop for Map {
        fn drop(&mut self) {
            let view = MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.base.as_ptr().cast(),
            };
            // SAFETY: `map` made this view. No reference to it can live
            // longer than `self`.
            unsafe { UnmapViewOfFile(view) };
        }
    }
}
