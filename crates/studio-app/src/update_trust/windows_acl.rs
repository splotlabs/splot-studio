// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Windows access checks for the package paths the updater opens after Studio exits.

#![allow(unsafe_code)]

use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, Prefix},
    ptr::{self, null_mut},
};

use windows_sys::Win32::{
    Foundation::{GENERIC_ALL, GENERIC_WRITE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            ConvertStringSidToSidW, GetSecurityInfo, SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetTokenInformation, INHERIT_ONLY_ACE,
        IsValidAcl, IsValidSid, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid,
        WinCreatorOwnerRightsSid, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        CreateDirectoryW, DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_WRITE_ATTRIBUTES, FILE_WRITE_EA,
        GetDriveTypeW, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

use super::TrustError;

// Windows SDK constants. windows-sys places the ACE constants in SystemServices.
const DRIVE_FIXED: u32 = 3;
const ALLOW_ACE: u8 = 0;
const DENY_ACE: u8 = 1;
const SDDL_REVISION_1: u32 = 1;
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
const PATH_CHANGE: u32 = DELETE
    | WRITE_DAC
    | WRITE_OWNER
    | FILE_DELETE_CHILD
    | FILE_ADD_FILE
    | GENERIC_ALL
    | GENERIC_WRITE;
const PRIVATE_CHANGE: u32 =
    PATH_CHANGE | FILE_ADD_SUBDIRECTORY | FILE_WRITE_ATTRIBUTES | FILE_WRITE_EA;

#[derive(Default)]
struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Each populated value comes from an API that requires LocalFree.
            unsafe { LocalFree(self.0) };
        }
    }
}

struct Principals {
    user: Box<[usize; 16]>,
    installer: LocalAllocation,
}

impl Principals {
    fn new() -> io::Result<Self> {
        let mut token = null_mut();
        // SAFETY: The token output is writable and the process pseudo-handle is valid.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenProcessToken transferred one real handle to the caller.
        let token = unsafe { OwnedHandle::from_raw_handle(token) };
        // A TOKEN_USER plus the maximum 68-byte SID fits in 128 aligned bytes on x86-64.
        let mut user = Box::new([0_usize; 16]);
        let mut length = 0;
        // SAFETY: The aligned buffer and length output are writable. The handle is live.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                user.as_mut_ptr().cast(),
                u32::try_from(size_of_val(user.as_ref())).map_err(io::Error::other)?,
                &raw mut length,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let installer_text: Vec<_> = TRUSTED_INSTALLER.encode_utf16().chain([0]).collect();
        let mut installer = LocalAllocation::default();
        // SAFETY: The SID string is NUL terminated and the output is writable.
        if unsafe { ConvertStringSidToSidW(installer_text.as_ptr(), &raw mut installer.0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { user, installer })
    }

    fn user_sid(&self) -> PSID {
        // SAFETY: GetTokenInformation initialized a TOKEN_USER in this aligned buffer.
        // The box keeps the SID data at the same address for the lifetime of self.
        unsafe { (*self.user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn trusted(&self, sid: PSID) -> bool {
        // SAFETY: The caller provides a SID from an OS security descriptor in scope.
        // The other SIDs come from the token and ConvertStringSidToSidW.
        unsafe {
            !sid.is_null()
                && IsValidSid(sid) != 0
                && (EqualSid(sid, self.user_sid()) != 0
                    || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                    || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
                    || EqualSid(sid, self.installer.0) != 0)
        }
    }

    fn private_sddl(&self) -> io::Result<String> {
        let mut sid_text = ptr::null_mut::<u16>();
        // SAFETY: The token SID is live and the output pointer is writable.
        if unsafe { ConvertSidToStringSidW(self.user_sid(), &raw mut sid_text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _owned = LocalAllocation(sid_text.cast());
        let mut text = String::new();
        // Windows returns a NUL-terminated ASCII string of decimal SID components.
        for offset in 0..184 {
            // SAFETY: The API allocates a NUL-terminated string. Stop at its terminator.
            let character = unsafe { *sid_text.add(offset) };
            if character == 0 {
                return Ok(format!(
                    "O:{text}D:P(A;OICI;FA;;;{text})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
                ));
            }
            text.push(char::from(
                u8::try_from(character).map_err(io::Error::other)?,
            ));
        }
        Err(insecure())
    }
}

fn insecure() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Use a private local update directory.",
    )
}

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let name: Vec<_> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(insecure());
    }
    Ok(name.into_iter().chain([0]).collect())
}

fn local_drive(path: &Path) -> io::Result<u8> {
    let mut components = path.components();
    let drive = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => drive,
            _ => return Err(insecure()),
        },
        _ => return Err(insecure()),
    };
    if components.next() != Some(Component::RootDir) {
        return Err(insecure());
    }
    // The pinned SDK uses glob for cache cleanup. Glob recognizes a
    // verbatim disk prefix as a root, but interprets patterns in the suffix.
    for component in components {
        let Component::Normal(name) = component else {
            return Err(insecure());
        };
        let name = name.to_str().ok_or_else(insecure)?;
        if name.contains(['*', '?', '[', ']', ':', '/', '\0']) || name.ends_with(['.', ' ']) {
            return Err(insecure());
        }
    }
    Ok(drive)
}

/// Check every directory in lexical order before opening its child.
fn ancestors(path: &Path, principals: &Principals) -> io::Result<()> {
    let drive = local_drive(path)?;
    let parents: Vec<_> = path.ancestors().skip(1).collect();
    let root = [u16::from(drive), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: root is a NUL-terminated absolute DOS drive root.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return Err(insecure());
    }
    for parent in parents.into_iter().rev() {
        check_handle(parent, principals, true, false)?;
    }
    Ok(())
}

fn check_handle(
    path: &Path,
    principals: &Principals,
    directory: bool,
    leaf: bool,
) -> io::Result<()> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.is_dir() != directory
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(insecure());
    }
    check_permissions(&file, principals, leaf)
}

fn check_permissions(file: &File, principals: &Principals, leaf: bool) -> io::Result<()> {
    let mut owner = null_mut();
    let mut dacl: *mut ACL = null_mut();
    let mut descriptor = LocalAllocation::default();
    // SAFETY: The file handle is live and the output pointers are writable.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &raw mut owner,
            null_mut(),
            &raw mut dacl,
            null_mut(),
            &raw mut descriptor.0,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(
            i32::try_from(status).map_err(io::Error::other)?,
        ));
    }
    // SAFETY: The returned DACL belongs to descriptor, which remains in scope.
    if !principals.trusted(owner) || dacl.is_null() || unsafe { IsValidAcl(dacl) } == 0 {
        return Err(insecure());
    }
    // SAFETY: The OS returned a valid ACL header and bounds.
    for index in 0..unsafe { u32::from((*dacl).AceCount) } {
        let mut entry = null_mut();
        // SAFETY: The index is within the ACL and the output pointer is writable.
        if unsafe { GetAce(dacl, index, &raw mut entry) } == 0 || entry.is_null() {
            return Err(insecure());
        }
        // SAFETY: GetAce returned an ACE within the validated ACL.
        let header = unsafe { &*entry.cast::<ACE_HEADER>() };
        if u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0 && !leaf {
            continue;
        }
        match header.AceType {
            DENY_ACE => (),
            ALLOW_ACE => {
                let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
                let entry_size = usize::from(header.AceSize);
                if entry_size < sid_offset + 8 {
                    return Err(insecure());
                }
                // SAFETY: The ACE includes the fixed prefix and SID header. Check
                // the subauthority count before passing the SID to Windows.
                let allowed = unsafe { &*entry.cast::<ACCESS_ALLOWED_ACE>() };
                let sid: *mut u8 = (&raw const allowed.SidStart).cast_mut().cast();
                let count = unsafe { usize::from(*sid.add(1)) };
                if entry_size < sid_offset + 8 + count * 4 {
                    return Err(insecure());
                }
                let sid = sid.cast();
                let mask = if leaf { PRIVATE_CHANGE } else { PATH_CHANGE };
                if allowed.Mask & mask != 0 && !principals.trusted(sid) {
                    // Owner Rights refers to this object's owner. Reject
                    // untrusted owners before evaluating any of its ACEs.
                    // SAFETY: The SID is within the validated ACE bounds.
                    let owner_rights = unsafe {
                        IsValidSid(sid) != 0 && IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0
                    };
                    if !owner_rights {
                        return Err(insecure());
                    }
                }
            }
            // Conditional and object ACEs need an access evaluator. Fail closed.
            _ => return Err(insecure()),
        }
    }
    Ok(())
}

fn create_with_acl(path: &Path, sddl: &str) -> io::Result<()> {
    let name = wide(path)?;
    let sddl: Vec<_> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor = LocalAllocation::default();
    // SAFETY: The SDDL string is NUL terminated and the output is writable.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &raw mut descriptor.0,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).map_err(io::Error::other)?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: name is NUL terminated. The attributes and descriptor remain live.
    if unsafe { CreateDirectoryW(name.as_ptr(), &raw const attributes) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn create_private_directory(path: &Path) -> io::Result<()> {
    let principals = Principals::new()?;
    ancestors(path, &principals)?;
    create_with_acl(path, &principals.private_sddl()?)
}

pub(super) fn check_directory(path: &Path) -> Result<(), TrustError> {
    let check = || {
        let principals = Principals::new()?;
        ancestors(path, &principals)?;
        check_handle(path, &principals, true, true)
    };
    check().map_err(|_| TrustError::Storage)
}

pub(super) fn check_file(path: &Path) -> Result<(), TrustError> {
    let check = || {
        let principals = Principals::new()?;
        ancestors(path, &principals)?;
        check_handle(path, &principals, false, true)
    };
    check().map_err(|_| TrustError::Storage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn private_cache_accepts_canonicalized_local_paths() {
        let scratch = Scratch::new("windows-canonical-update-cache");
        let dos = scratch.path("private");
        super::super::private_directory(&dos).unwrap_or_else(|error| unreachable!("{error}"));
        let canonical = std::fs::canonicalize(&dos).unwrap_or_else(|error| unreachable!("{error}"));
        assert!(matches!(
            canonical.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_))
        ));
        assert!(super::super::private_directory(&canonical).is_ok());
        let file = canonical.join("package");
        std::fs::write(&file, b"fixture").unwrap_or_else(|error| unreachable!("{error}"));
        assert!(check_file(&file).is_ok());
        assert!(check_file(&dos.join("package")).is_ok());
        assert!(check_directory(&canonical.join("[ambiguous]")).is_err());
    }

    #[test]
    fn accepts_only_unambiguous_absolute_drive_paths() {
        for valid in [r"C:\Users\Studio\updates", r"\\?\C:\Users\Studio\updates"] {
            assert_eq!(local_drive(Path::new(valid)).ok(), Some(b'C'));
        }
        for invalid in [
            r"C:relative",
            r"\\server\share\updates",
            r"\\?\UNC\server\share\updates",
            r"\\.\C:\Users\updates",
            r"\\?\C:\Users\..\updates",
            r"\\?\C:\Users\updates:stream",
            r"\\?\C:\Users\updates.",
            r"\\?\C:\Users\update[s]",
        ] {
            assert!(local_drive(Path::new(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn protected_python_fixture_accepts_owner_rights_for_a_trusted_owner() {
        let scratch = Scratch::new("windows-owner-rights");
        let fixture = scratch.path("python-fixture");
        let private = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)";
        create_with_acl(&fixture, private).unwrap_or_else(|error| unreachable!("{error}"));
        let cache = fixture.join("cache");
        create_private_directory(&cache).unwrap_or_else(|error| unreachable!("{error}"));
        assert!(check_directory(&cache).is_ok());

        let shared = scratch.path("shared-python-fixture");
        create_with_acl(&shared, &format!("{private}(A;OICI;FA;;;WD)"))
            .unwrap_or_else(|error| unreachable!("{error}"));
        assert!(create_private_directory(&shared.join("cache")).is_err());
    }

    #[test]
    fn protected_cache_accepts_regular_files_and_rejects_shared_paths() {
        let scratch = Scratch::new("windows-update-acl");
        let cache = scratch.path("private");
        create_private_directory(&cache).unwrap_or_else(|error| unreachable!("{error}"));
        assert!(check_directory(&cache).is_ok());
        let package = cache.join("package");
        std::fs::write(&package, b"fixture").unwrap_or_else(|error| unreachable!("{error}"));
        assert!(check_file(&package).is_ok());

        let shared = scratch.path("shared");
        create_with_acl(&shared, "D:P(A;OICI;FA;;;WD)")
            .unwrap_or_else(|error| unreachable!("{error}"));
        assert!(check_directory(&shared).is_err());
        assert!(create_private_directory(&shared.join("private-child")).is_err());
    }
}
