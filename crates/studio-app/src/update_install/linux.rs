// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fs;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod runtime {
    use std::collections::HashSet;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::OnceLock;

    use velopack::locator::VelopackLocatorConfig;

    use super::*;

    const PROC_SELF: &str = "/proc/self";
    const PIPE_READ: u32 = 0;
    const PIPE_WRITE: u32 = 1;

    static PEER: OnceLock<Option<(PathBuf, HashSet<OsString>)>> = OnceLock::new();

    fn config(bin: &Path, root: PathBuf) -> VelopackLocatorConfig {
        VelopackLocatorConfig {
            RootAppDir: root,
            UpdateExePath: bin.join("UpdateNix"),
            ManifestPath: bin.join("sq.version"),
            CurrentBinaryDir: bin.to_owned(),
            IsPortable: true,
            ..Default::default()
        }
    }

    fn binary_directory() -> Option<PathBuf> {
        let bin = std::env::current_exe().ok()?.parent()?.to_owned();
        bin.ends_with("usr/bin").then_some(bin)
    }

    // Startup uses an empty cache and disables auto-apply. It needs the local
    // manifest and helper paths, so leave backing-file detection to the worker.
    pub(crate) fn bootstrap_locator() -> Option<VelopackLocatorConfig> {
        let bin = binary_directory()?;
        Some(config(&bin, bin.clone()))
    }

    pub(crate) fn locate() -> Option<VelopackLocatorConfig> {
        let bin = binary_directory()?;
        Some(config(&bin, appimage(&bin)?))
    }

    pub(crate) fn appimage_still_matches(locator: &VelopackLocatorConfig) -> bool {
        owned_image(&locator.RootAppDir)
            && appimage(&locator.CurrentBinaryDir).as_ref() == Some(&locator.RootAppDir)
    }

    pub(crate) fn appimage_restart_arg(locator: &VelopackLocatorConfig) -> Option<&'static str> {
        locator
            .CurrentBinaryDir
            .parent()?
            .parent()
            .filter(|root| extracted_root(root))
            .map(|_| "--appimage-extract-and-run")
    }

    /// The command that starts this `AppImage` again.
    pub(crate) fn appimage_command() -> Option<Command> {
        let bin = binary_directory()?;
        let image = appimage(&bin)?;
        if !bin.parent()?.parent().is_some_and(extracted_root) {
            return Some(Command::new(image));
        }
        // The runtime of an extracted image deletes its folder after Studio
        // exits, and the next start uses the same folder.
        let mut wait = Command::new("sh");
        wait.args([
            "-c",
            "while kill -0 \"$0\" 2>/dev/null; do sleep 0.1; done; exec \"$@\"",
        ])
        .arg(std::os::unix::process::parent_id().to_string())
        .arg(image)
        .arg("--appimage-extract-and-run");
        Some(wait)
    }

    pub(crate) fn owned_image(image: &Path) -> bool {
        fs::metadata(PROC_SELF)
            .is_ok_and(|process| fs::metadata(image).is_ok_and(|file| file.uid() == process.uid()))
    }

    fn appimage(bin: &Path) -> Option<PathBuf> {
        if std::env::var_os("TARGET_APPIMAGE").is_some() {
            return None;
        }
        let app_dir = fs::canonicalize(std::env::var_os("APPDIR")?).ok()?;
        if bin != app_dir.join("usr/bin") {
            return None;
        }
        let image = fs::canonicalize(std::env::var_os("APPIMAGE")?).ok()?;
        // Velopack 1.2.161 uses a UTF-8 path in its fallback installer script.
        // Its single-quoted arguments cannot represent a literal single quote.
        if image.to_str().is_none_or(|value| value.contains('\'')) {
            return None;
        }

        // Type-2 runtime 3d17002 keeps its process alive during extract-and-run.
        // The generated AppRun execs Studio, so the kernel reports that parent.
        if extracted_root(&app_dir) {
            let status = fs::read_to_string("/proc/self/status").ok()?;
            let parent = status
                .lines()
                .find_map(|line| line.strip_prefix("PPid:"))?
                .trim()
                .parse::<u32>()
                .ok()?;
            let process = PathBuf::from(format!("/proc/{parent}"));
            return runtime_matches(&image, &process).then_some(image);
        }

        // For FUSE the runtime execs Studio after it opens the mount root on
        // fd 1023. The daemon keeps the write end of its anonymous pipe open.
        if !is_fuse_mount(&app_dir) {
            return None;
        }
        let (process, pipes) = PEER.get_or_init(|| find_fuse_peer(&image)).as_ref()?;
        (runtime_matches(&image, process)
            && has_pipe(process, PIPE_WRITE, |pipe| pipes.contains(pipe)))
        .then_some(image)
    }

    fn runtime_matches(image: &Path, process: &Path) -> bool {
        same_linux_appimage(image, &process.join("exe"))
            && fs::read(process.join("environ")).is_ok_and(|environment| {
                !environment
                    .split(|&byte| byte == 0)
                    .any(|value| value.starts_with(b"TARGET_APPIMAGE="))
            })
    }

    fn extracted_root(path: &Path) -> bool {
        path.file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("appimage_extracted_"))
            .is_some_and(|suffix| {
                suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            })
    }

    fn is_fuse_mount(app_dir: &Path) -> bool {
        if !fs::read_link("/proc/self/fd/1023").is_ok_and(|mount| mount == app_dir) {
            return false;
        }
        let mount_id = fs::read_to_string("/proc/self/fdinfo/1023")
            .ok()
            .and_then(|info| {
                info.lines()
                    .find_map(|line| line.strip_prefix("mnt_id:"))
                    .and_then(|value| value.trim().parse::<u64>().ok())
            });
        mount_id.is_some_and(|mount_id| {
            fs::read("/proc/self/mountinfo").is_ok_and(|info| {
                info.split(|&byte| byte == b'\n')
                    .any(|entry| read_only_fuse(entry, mount_id))
            })
        })
    }

    fn read_only_fuse(entry: &[u8], mount_id: u64) -> bool {
        let mut fields = entry.split(|&byte| byte == b' ');
        let id = fields
            .next()
            .and_then(|id| std::str::from_utf8(id).ok())
            .and_then(|id| id.parse::<u64>().ok());
        id == Some(mount_id)
            && fields
                .nth(4)
                .is_some_and(|flags| flags.split(|&byte| byte == b',').any(|flag| flag == b"ro"))
            && fields
                .find(|&field| field == b"-")
                .and_then(|_| fields.next())
                .is_some_and(|kind| kind == b"fuse" || kind.starts_with(b"fuse."))
    }

    fn find_fuse_peer(image: &Path) -> Option<(PathBuf, HashSet<OsString>)> {
        let mut pipes = HashSet::new();
        has_pipe(Path::new(PROC_SELF), PIPE_READ, |pipe| {
            pipes.insert(pipe.to_owned());
            false
        });
        if pipes.is_empty() {
            return None;
        }
        let owner = fs::metadata(PROC_SELF).ok()?.uid();
        let mut peer = None;
        // The kernel does not expose a reverse lookup for anonymous pipes.
        // Check a process's image before reading its descriptor information.
        for entry in fs::read_dir("/proc").ok()?.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_none_or(|name| name.parse::<u32>().is_err())
            {
                continue;
            }
            let process = entry.path();
            if !entry.metadata().is_ok_and(|meta| meta.uid() == owner)
                || !runtime_matches(image, &process)
                || !has_pipe(&process, PIPE_WRITE, |pipe| pipes.contains(pipe))
            {
                continue;
            }
            if peer.replace(process).is_some() {
                return None;
            }
        }
        Some((peer?, pipes))
    }

    fn has_pipe(
        process: &Path,
        access: u32,
        mut matches: impl FnMut(&std::ffi::OsStr) -> bool,
    ) -> bool {
        let Ok(entries) = fs::read_dir(process.join("fd")) else {
            return false;
        };
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            if matches!(name.to_str(), Some("0" | "1" | "2")) {
                return false;
            }
            let Ok(pipe) = fs::read_link(entry.path()) else {
                return false;
            };
            pipe.as_os_str().as_encoded_bytes().starts_with(b"pipe:[")
                && fs::read_to_string(process.join("fdinfo").join(name)).is_ok_and(|info| {
                    let flags = info
                        .lines()
                        .find_map(|line| line.strip_prefix("flags:"))
                        .and_then(|value| u32::from_str_radix(value.trim(), 8).ok());
                    flags.is_some_and(|flags| flags & 3 == access)
                })
                && matches(pipe.as_os_str())
        })
    }

    #[cfg(test)]
    #[test]
    fn mount_entry_requires_the_exact_read_only_fuse_mount() {
        let entry =
            b"42 18 0:80 / /tmp/.mount_studio ro,nosuid,nodev - fuse.studio studio ro,user_id=1000";
        assert!(read_only_fuse(entry, 42));
        assert!(!read_only_fuse(entry, 18));
        assert!(!read_only_fuse(
            b"42 18 0:80 / /tmp rw - fuse.studio studio rw",
            42
        ));
        assert!(!read_only_fuse(
            b"42 18 253:0 / /tmp ro - ext4 /dev/loop0 ro",
            42
        ));
    }
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use runtime::{
    appimage_command, appimage_restart_arg, appimage_still_matches, bootstrap_locator, locate,
    owned_image,
};

fn same_linux_appimage(image: &Path, runtime: &Path) -> bool {
    if !fs::canonicalize(runtime).is_ok_and(|backing| backing == image) {
        return false;
    }
    let Ok((mut file, actual)) =
        fs::File::open(runtime).and_then(|file| file.metadata().map(|metadata| (file, metadata)))
    else {
        return false;
    };
    let mut magic = [0; 11];
    actual.is_file()
        && file.read_exact(&mut magic).is_ok()
        && magic.starts_with(b"\x7fELF")
        && magic.ends_with(b"AI\x02")
        && fs::metadata(image)
            .is_ok_and(|named| named.dev() == actual.dev() && named.ino() == actual.ino())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn appimage_identity_rejects_a_different_file_with_the_same_contents() {
        let scratch = Scratch::new("appimage-identity");
        let image = scratch.path("original.AppImage");
        let other = scratch.path("other.AppImage");
        let runtime = scratch.path("runtime-exe");
        let bytes = b"\x7fELF\x02\x01\x01\0AI\x02";
        assert!(fs::write(&image, bytes).is_ok());
        assert!(fs::write(&other, bytes).is_ok());
        assert!(std::os::unix::fs::symlink(&image, &runtime).is_ok());
        let image = fs::canonicalize(image).unwrap_or_else(|error| unreachable!("{error}"));
        let other = fs::canonicalize(other).unwrap_or_else(|error| unreachable!("{error}"));
        assert!(same_linux_appimage(&image, &runtime));
        assert!(!same_linux_appimage(&other, &runtime));
        assert!(fs::write(&image, b"\x7fELF\0\0\0\0XYZ").is_ok());
        assert!(!same_linux_appimage(&image, &runtime));
    }
}
