// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Velopack startup hooks and installed package detection.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;

use velopack::VelopackApp;
use velopack::locator::VelopackLocatorConfig;

use crate::BUILD_COMMIT;
use crate::update_trust::{APP_ID, Target};

/// Why update operations are unavailable for this process.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unavailable {
    /// This executable came from a development build.
    Development,
    /// This executable came from a raw archive or has no Velopack metadata.
    Unmanaged,
    /// This build or its installation metadata does not match a stable release.
    Unsupported,
    /// Studio cannot write to the installation.
    ReadOnly,
    /// Studio has no usable data folder.
    NoDataFolder,
}

impl Unavailable {
    /// Explanation for the update controls.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Development => "Updates are disabled in development builds.",
            Self::Unmanaged => "This installation has no managed updates.",
            Self::Unsupported => "Managed updates are unavailable for this build.",
            #[cfg(target_os = "macos")]
            Self::ReadOnly => {
                "Studio cannot replace this app. Quit Studio. Install the signed package for your account. Open Studio from Applications in your home folder."
            }
            #[cfg(not(target_os = "macos"))]
            Self::ReadOnly => "Studio cannot write to this installation.",
            Self::NoDataFolder => "Studio has no data folder for updates.",
        }
    }
}

fn fast_hook(arg: &OsStr) -> bool {
    arg.to_str().is_some_and(|arg| {
        [
            "--veloapp-install",
            "--veloapp-updated",
            "--veloapp-obsolete",
            "--veloapp-uninstall",
        ]
        .iter()
        .any(|hook| arg.eq_ignore_ascii_case(hook))
    })
}

/// Routes a Velopack hook before Studio uses arguments or opens its journal.
///
/// The SDK normally exits on a hook. Studio also exits if the SDK returns,
/// including for an incomplete hook command or in Velopack debug mode.
#[must_use]
pub fn run_hook(args: &[OsString]) -> bool {
    if !args.first().is_some_and(|arg| fast_hook(arg)) {
        return false;
    }
    if let Some(args) = args
        .iter()
        .map(|arg| arg.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .filter(|args| args.len() >= 2)
    {
        VelopackApp::build()
            .set_args(args)
            .set_locator(VelopackLocatorConfig::default())
            .set_auto_apply_on_startup(false)
            .run();
    }
    true
}

/// Initializes the SDK for a normal managed launch.
///
/// The SDK scans and cleans its package directory even with auto-apply off.
/// Give it a new, empty directory so it never parses unverified cache files.
pub fn bootstrap(args: &[OsString]) {
    // The pinned SDK reads env::args() inside build() before set_args().
    if args.iter().any(|arg| arg.to_str().is_none()) {
        return;
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    let installation = installed_with(linux::bootstrap_locator);
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
    let installation = installed();
    let Ok(mut locator) = installation else {
        return;
    };
    let folder =
        std::env::temp_dir().join(format!("splot-studio-bootstrap-{}", std::process::id()));
    if create_private_dir(&folder).is_err() {
        return;
    }
    locator.PackagesDir.clone_from(&folder);
    VelopackApp::build()
        .set_args(Vec::new())
        .set_locator(locator)
        .set_auto_apply_on_startup(false)
        .run();
    let _ = fs::remove_dir(&folder);
}

pub(crate) fn installed() -> Result<VelopackLocatorConfig, Unavailable> {
    installed_with(locate)
}

fn installed_with(
    locate: impl FnOnce() -> Option<VelopackLocatorConfig>,
) -> Result<VelopackLocatorConfig, Unavailable> {
    if BUILD_COMMIT.is_none_or(|commit| commit.ends_with("-dirty")) {
        return Err(Unavailable::Development);
    }
    let channel = Target::current().channel();
    if channel.is_empty() {
        return Err(Unavailable::Unsupported);
    }
    let locator = locate().ok_or(Unavailable::Unmanaged)?;
    if !locator.UpdateExePath.is_file() || !locator.ManifestPath.is_file() {
        return Err(Unavailable::Unmanaged);
    }
    let manifest = locator
        .load_manifest()
        .map_err(|_| Unavailable::Unsupported)?;
    if manifest.id != APP_ID
        || manifest.channel != channel
        || !manifest.version.pre.is_empty()
        || !manifest.version.build.is_empty()
        || manifest.version.to_string() != env!("CARGO_PKG_VERSION")
    {
        return Err(Unavailable::Unsupported);
    }
    Ok(locator)
}

// Avoid SDK auto-location: it can copy Update.exe or inspect a shared cache
// before Studio selects a private package directory.
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn locate() -> Option<VelopackLocatorConfig> {
    let exe = std::env::current_exe().ok()?;
    let current = exe.parent()?;
    if !current.file_name()?.eq_ignore_ascii_case("current") {
        return None;
    }
    let root = current.parent()?;
    Some(velopack::locator::create_config_from_root_dir(root))
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn locate() -> Option<VelopackLocatorConfig> {
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let contents = bin.parent()?;
    let root = contents.parent()?;
    if bin.file_name()? != "MacOS"
        || contents.file_name()? != "Contents"
        || root.extension()? != "app"
    {
        return None;
    }
    let manifest = bin.join("sq.version");
    Some(VelopackLocatorConfig {
        RootAppDir: root.to_owned(),
        UpdateExePath: bin.join("UpdateMac"),
        ManifestPath: if manifest.is_file() {
            manifest
        } else {
            contents.join("Resources").join("sq.version")
        },
        CurrentBinaryDir: bin.to_owned(),
        IsPortable: true,
        ..Default::default()
    })
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use linux::locate;

#[cfg(any(all(target_os = "linux", target_arch = "x86_64"), all(test, unix)))]
mod linux;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use linux::{appimage_restart_arg, appimage_still_matches};

/// The command that starts this Studio again, without arguments.
///
/// # Errors
/// Returns an error when the system does not name the running program.
pub(crate) fn relaunch() -> std::io::Result<std::process::Command> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if let Some(image) = linux::appimage_command() {
        return Ok(image);
    }
    std::env::current_exe().map(std::process::Command::new)
}

#[cfg(not(any(
    all(target_os = "windows", target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64"),
    all(target_os = "linux", target_arch = "x86_64"),
)))]
fn locate() -> Option<VelopackLocatorConfig> {
    None
}

pub(crate) fn can_replace(locator: &VelopackLocatorConfig) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if !linux::owned_image(&locator.RootAppDir) {
        return false;
    }
    let directory = if cfg!(windows) {
        Some(locator.RootAppDir.as_path())
    } else {
        locator.RootAppDir.parent()
    };
    let Some(directory) = directory else {
        return false;
    };
    let probe = directory.join(format!(".splot-studio-write-test-{}", std::process::id()));
    fs::File::options()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok_and(|file| {
            #[cfg(target_os = "macos")]
            let replaceable = {
                use std::os::unix::fs::MetadataExt as _;
                file.metadata()
                    .is_ok_and(|owner| macos_bundle_owned_by(&locator.RootAppDir, owner.uid()))
            };
            #[cfg(not(target_os = "macos"))]
            let replaceable = true;
            drop(file);
            fs::remove_file(probe).is_ok() && replaceable
        })
}

#[cfg(target_os = "macos")]
fn macos_bundle_owned_by(bundle: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    // A writable parent does not establish that Velopack can swap a managed
    // bundle. The system-wide pkg can leave a root-owned bundle in that parent.
    bundle
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir() && metadata.uid() == uid)
}

pub(crate) fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    fs::DirBuilder::new().create(path)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::testing::Scratch;
    use std::os::unix::fs::{MetadataExt as _, symlink};

    #[test]
    fn macos_bundle_must_have_the_current_installation_owner() {
        let scratch = Scratch::new("macos-update-owner");
        let bundle = scratch.path("Splot Studio.app");
        let link = scratch.path("Copy.app");
        assert!(fs::create_dir(&bundle).is_ok());
        assert!(symlink(&bundle, &link).is_ok());
        let probe = fs::File::create(scratch.path("probe"))
            .and_then(|file| file.metadata())
            .unwrap_or_else(|error| unreachable!("{error}"));
        assert!(macos_bundle_owned_by(&bundle, probe.uid()));
        assert!(!macos_bundle_owned_by(&bundle, probe.uid() ^ 1));
        assert!(!macos_bundle_owned_by(&link, probe.uid()));
        let mut locator = VelopackLocatorConfig {
            RootAppDir: bundle,
            ..Default::default()
        };
        assert!(can_replace(&locator));
        locator.RootAppDir = link;
        assert!(!can_replace(&locator));
        assert!(
            !scratch
                .entries()
                .iter()
                .any(|name| name.starts_with(".splot-studio-write-test-"))
        );
    }
}
