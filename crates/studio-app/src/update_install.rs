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
            drop(file);
            fs::remove_file(probe).is_ok()
        })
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
