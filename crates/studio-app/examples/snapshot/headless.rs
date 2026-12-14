// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Deterministic headless software rendering and environment pinning for
//! Splot Studio visual regression snapshots.
//!
//! Runs completely offscreen on Slint's `MinimalSoftwareWindow` with a virtual
//! clock, pinned bundled Inter font (`i-slint-common-1.19.1`), isolated
//! Fontconfig rules, fixed locale (`C`), fixed timezone (`UTC`), fixed 1x
//! scale, and frozen motion. Never mutates committed golden baselines.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{ErrorKind, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use serde::Serialize;
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, PlatformError, Rgb8Pixel};

use crate::png_codec::{RgbImage, sha256_hex, write_png};

/// Exact Slint common crate supplying the bundled Inter variable font.
pub const PINNED_FONT_CRATE: &str = "i-slint-common-1.19.1";
/// Bundled font filename inside `i-slint-common/sharedfontique/`.
pub const PINNED_FONT_NAME: &str = "Inter-VariableFont.ttf";
/// License identifier declared in `Inter-VariableFont.ttf.license`.
pub const PINNED_FONT_LICENSE: &str = "OFL-1.1-RFN";
/// Verified SHA-256 digest of `Inter-VariableFont.ttf`.
pub const PINNED_FONT_SHA256: &str =
    "c333e1de6d6241530a473f480cd1f59a2578cd509825828b89a751c09fb9b61c";
/// Virtual clock advance used to settle deterministic transitions (`250ms`).
pub const VIRTUAL_CLOCK_SETTLE_MS: u64 = 250;

const ENV_PINNED_MARKER: &str = "SPLOT_VISUAL_ENV_PINNED";
const ENV_FONT_OVERRIDE: &str = "SPLOT_STUDIO_VISUAL_FONT";
const ENV_CHILD_TIMEOUT_SECS: &str = "SPLOT_VISUAL_TIMEOUT_SECS";
/// Supervisor-owned unpublished staging directory passed to the pinned child.
pub const ENV_STAGING_DIR: &str = "SPLOT_VISUAL_STAGING_DIR";
/// One-time ownership token verifying a supervisor-created staging handoff.
pub const ENV_STAGING_TOKEN: &str = "SPLOT_VISUAL_STAGING_TOKEN";
/// Marker file inside a supervisor-created staging directory holding the token.
pub const STAGING_OWNER_FILE: &str = ".splot-staging-owner";
const DEFAULT_CHILD_TIMEOUT_SECS: u64 = 115;
const ANALYZE_BLOCKS_8BIT_FIXTURE: &str =
    "crates/studio-engine/tests/preview/fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Result of [`ensure_pinned_env_or_reexec`].
pub enum PinnedEnv {
    /// Current process already has pinned font, locale, and timezone active.
    Active,
    /// Re-executed a clean child process with pinned env; caller must exit with this status.
    ReexecExited(ExitStatus),
}

/// One canonical DS04 visual regression case rendered by `--generate-candidates`.
#[derive(Clone, Copy, Debug)]
pub struct CanonicalCase {
    /// Stable filename stem and case identifier (e.g. `gallery-light`).
    pub id: &'static str,
    /// Snapshot scenario name.
    pub scenario: &'static str,
    /// Snapshot CLI tokens passed after the color scheme.
    pub args: &'static [&'static str],
    /// Color scheme (`light` or `dark`).
    pub scheme_name: &'static str,
    /// Slint color scheme enum.
    pub scheme: ColorScheme,
    /// Output width in physical pixels (at 1.0x scale).
    pub width: u32,
    /// Output height in physical pixels (at 1.0x scale).
    pub height: u32,
    /// Committed repository fixture path used by this case, if any.
    pub fixture: Option<&'static str>,
}

/// The canonical DS04 visual regression suite covering the component gallery,
/// Encode error/notice/empty surfaces, modal confirmation dialog, real-engine
/// Analyze block inspector, Compare view, drawers, and compact 460x540 viewport
/// across Light and Dark themes.
pub const CANONICAL_CASES: &[CanonicalCase] = &[
    CanonicalCase {
        id: "gallery-light",
        scenario: "gallery",
        args: &["gallery"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1180,
        height: 1080,
        fixture: None,
    },
    CanonicalCase {
        id: "gallery-dark",
        scenario: "gallery",
        args: &["gallery"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1180,
        height: 1080,
        fixture: None,
    },
    CanonicalCase {
        id: "unsupported-light",
        scenario: "unsupported",
        args: &["unsupported"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "unsupported-dark",
        scenario: "unsupported",
        args: &["unsupported"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "confirm-light",
        scenario: "confirm",
        args: &["confirm"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "confirm-dark",
        scenario: "confirm",
        args: &["confirm"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "analyze-blocks-8bit-light",
        scenario: "analyze-blocks-8bit",
        args: &["analyze-blocks-8bit"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: Some(ANALYZE_BLOCKS_8BIT_FIXTURE),
    },
    CanonicalCase {
        id: "analyze-blocks-8bit-dark",
        scenario: "analyze-blocks-8bit",
        args: &["analyze-blocks-8bit"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: Some(ANALYZE_BLOCKS_8BIT_FIXTURE),
    },
    CanonicalCase {
        id: "compare-ready-light",
        scenario: "compare-ready",
        args: &["compare-ready"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "compare-ready-dark",
        scenario: "compare-ready",
        args: &["compare-ready"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "encode-empty-light",
        scenario: "empty",
        args: &["empty"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "encode-empty-dark",
        scenario: "empty",
        args: &["empty"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "drawer-jobs-light",
        scenario: "jobs",
        args: &["jobs"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "drawer-investigation-result-dark",
        scenario: "investigation-result",
        args: &["investigation-result"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "compact-460x540-light",
        scenario: "empty",
        args: &["compact", "empty"],
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 460,
        height: 540,
        fixture: None,
    },
    CanonicalCase {
        id: "compact-460x540-dark",
        scenario: "empty",
        args: &["compact", "empty"],
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 460,
        height: 540,
        fixture: None,
    },
];

/// Machine-readable manifest written beside generated candidates and committed baselines.
#[derive(Serialize)]
pub struct CandidateManifest {
    /// Manifest schema version.
    pub schema_version: u32,
    /// Target identifier (`<os>-<arch>`).
    pub target: String,
    /// Renderer identity.
    pub renderer: &'static str,
    /// Slint style compiled into the binary.
    pub style: &'static str,
    /// Fixed logical-to-physical scale factor.
    pub scale_factor: f32,
    /// Pinned locale.
    pub locale: &'static str,
    /// Pinned timezone.
    pub timezone: &'static str,
    /// Virtual clock settle duration in milliseconds.
    pub virtual_clock_ms: u64,
    /// Whether decorative animations are frozen.
    pub freeze_motion: bool,
    /// Exact pixel comparison tolerance (zero = bit-exact).
    pub tolerance: u32,
    /// Ignored pixel masks (always empty).
    pub masks: Vec<String>,
    /// Pinned font provenance and digest.
    pub font: FontProvenance,
    /// Ordered list of generated candidate images.
    pub cases: Vec<ManifestCase>,
}

/// Pinned font metadata recorded in `manifest.json`.
#[derive(Serialize)]
pub struct FontProvenance {
    /// Source crate supplying the font.
    #[serde(rename = "crate")]
    pub source_crate: &'static str,
    /// Font filename.
    pub filename: &'static str,
    /// SPDX license identifier.
    pub license: &'static str,
    /// Verified SHA-256 digest of the font file.
    pub sha256: &'static str,
}

/// One rendered case recorded in `manifest.json`.
#[derive(Serialize)]
pub struct ManifestCase {
    /// Case identifier.
    pub id: &'static str,
    /// Relative PNG filename.
    pub file: String,
    /// Snapshot scenario name.
    pub scenario: &'static str,
    /// Color scheme (`light` or `dark`).
    pub scheme: &'static str,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Committed repository fixture path used, if any.
    pub fixture: Option<&'static str>,
    /// Snapshot CLI arguments that reproduce this case.
    pub args: Vec<String>,
    /// Lowercase hex SHA-256 of the written PNG file.
    pub sha256: String,
    /// Size in bytes of the written PNG file.
    pub bytes: u64,
}

const AMBIENT_DESKTOP_VARS: &[&str] = &[
    "SLINT_SCALE_FACTOR",
    "SLINT_BACKEND",
    "SLINT_STYLE",
    "DISPLAY",
    "WAYLAND_DISPLAY",
];

/// RAII cleanup for a temporary directory owned by this process.
pub struct TempDirGuard(Option<PathBuf>);

impl TempDirGuard {
    /// Creates a guard that removes `path` on drop unless [`Self::disarm`] is called.
    pub fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    /// Returns the guarded directory path.
    pub fn path(&self) -> &Path {
        self.0.as_deref().unwrap_or_else(|| Path::new(""))
    }

    /// Transfers ownership away from this guard so `Drop` leaves the directory intact.
    pub fn disarm(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_dir_all(path);
        }
    }
}

fn private_dir_builder() -> DirBuilder {
    #[cfg(unix)]
    {
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder
    }
    #[cfg(not(unix))]
    {
        DirBuilder::new()
    }
}

/// Atomically creates a brand-new private (`0700` on Unix) temporary directory
/// directly inside `parent` using non-recursive creation and a unique suffix.
pub fn create_private_temp_dir_in(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    let builder = private_dir_builder();

    let pid = std::process::id();
    for attempt in 0..64_u32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let candidate = parent.join(format!("{prefix}-{pid}-{seq}-{nanos}-{attempt}"));
        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(format!(
                    "cannot create private directory {}: {err}",
                    candidate.display()
                ));
            }
        }
    }
    Err(format!(
        "exhausted unique private directory attempts under {}",
        parent.display()
    ))
}

/// Atomically creates a brand-new private (`0700` on Unix) temporary directory
/// inside `std::env::temp_dir()`.
pub fn create_private_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    create_private_temp_dir_in(&std::env::temp_dir(), prefix)
}

/// Writes `bytes` to a brand-new file (`create_new`, `0600` on Unix), refusing
/// to follow symlinks or overwrite an existing file.
pub fn write_new_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    file.flush()
        .map_err(|e| format!("cannot flush {}: {e}", path.display()))
}

fn validate_active_pinned_env() -> Result<(), String> {
    let font_path = std::env::var_os("SLINT_DEFAULT_FONT")
        .map(PathBuf::from)
        .ok_or("SPLOT_VISUAL_ENV_PINNED=1 was set without SLINT_DEFAULT_FONT")?;
    verify_pinned_font(&font_path)?;

    let fontconfig = std::env::var_os("FONTCONFIG_FILE")
        .map(PathBuf::from)
        .ok_or("SPLOT_VISUAL_ENV_PINNED=1 was set without FONTCONFIG_FILE")?;
    if !fontconfig.is_file() {
        return Err(format!(
            "SPLOT_VISUAL_ENV_PINNED=1 requires FONTCONFIG_FILE to point to an existing file, got {}",
            fontconfig.display()
        ));
    }

    for (key, expected) in [("LC_ALL", "C"), ("LANG", "C"), ("TZ", "UTC")] {
        let actual = std::env::var_os(key);
        if actual.as_deref() != Some(OsStr::new(expected)) {
            return Err(format!(
                "SPLOT_VISUAL_ENV_PINNED=1 requires {key}={expected}, got {actual:?}"
            ));
        }
    }

    for key in AMBIENT_DESKTOP_VARS {
        if let Some(val) = std::env::var_os(key) {
            return Err(format!(
                "SPLOT_VISUAL_ENV_PINNED=1 requires {key} to be unset, got {}",
                val.to_string_lossy()
            ));
        }
    }

    Ok(())
}

/// Validates `out_dir` (refusing `visual_baselines` and any pre-existing path)
/// and creates a private sibling staging directory guarded by [`TempDirGuard`].
pub fn prepare_candidate_staging(out_dir: &Path) -> Result<TempDirGuard, String> {
    reject_baseline_dir(out_dir)?;
    match fs::symlink_metadata(out_dir) {
        Ok(_) => {
            return Err(format!(
                "refusing to overwrite existing candidate destination {}: pass a new directory path outside visual_baselines so publication is atomic",
                out_dir.display()
            ));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!("cannot inspect {}: {err}", out_dir.display()));
        }
    }
    let parent = match out_dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    fs::create_dir_all(&parent)
        .map_err(|e| format!("cannot create parent directory {}: {e}", parent.display()))?;
    reject_baseline_dir(out_dir)?;
    let staging = create_private_temp_dir_in(&parent, ".splot-candidates-staging")?;
    Ok(TempDirGuard::new(staging))
}

/// Validates a supervisor-created staging handoff (`ENV_STAGING_DIR` +
/// `ENV_STAGING_TOKEN`) without taking recursive cleanup ownership.
///
/// Requires `staging_dir` to be a real non-symlink directory outside
/// `visual_baselines` whose sole entry is [`STAGING_OWNER_FILE`] containing the
/// exact handoff token.
pub fn validate_inherited_staging(
    staging_dir: &Path,
    expected_token: &str,
    out_dir: &Path,
) -> Result<(), String> {
    if expected_token.is_empty() {
        return Err(format!("{ENV_STAGING_TOKEN} must not be empty"));
    }
    reject_baseline_dir(out_dir)?;
    reject_baseline_dir(staging_dir)?;
    match fs::symlink_metadata(out_dir) {
        Ok(_) => {
            return Err(format!(
                "refusing to overwrite existing candidate destination {}: pass a new directory path outside visual_baselines so publication is atomic",
                out_dir.display()
            ));
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(format!("cannot inspect {}: {err}", out_dir.display()));
        }
    }
    let meta = fs::symlink_metadata(staging_dir)
        .map_err(|e| format!("cannot inspect {}: {e}", staging_dir.display()))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "{ENV_STAGING_DIR} must point to a real staging directory, got {}",
            staging_dir.display()
        ));
    }
    let owner_path = staging_dir.join(STAGING_OWNER_FILE);
    let owner_meta = fs::symlink_metadata(&owner_path).map_err(|_| {
        format!(
            "refusing unowned {ENV_STAGING_DIR} {}: missing {STAGING_OWNER_FILE} handoff marker",
            staging_dir.display()
        )
    })?;
    if owner_meta.file_type().is_symlink() || !owner_meta.is_file() {
        return Err(format!(
            "refusing {ENV_STAGING_DIR} {}: invalid {STAGING_OWNER_FILE} marker",
            staging_dir.display()
        ));
    }
    let actual_token = fs::read_to_string(&owner_path)
        .map_err(|e| format!("cannot read {}: {e}", owner_path.display()))?;
    if actual_token != expected_token {
        return Err(format!(
            "refusing unowned {ENV_STAGING_DIR} {}: {ENV_STAGING_TOKEN} mismatch",
            staging_dir.display()
        ));
    }
    for entry in fs::read_dir(staging_dir)
        .map_err(|e| format!("cannot read {}: {e}", staging_dir.display()))?
    {
        let entry =
            entry.map_err(|e| format!("dir entry error in {}: {e}", staging_dir.display()))?;
        if entry.file_name() != OsStr::new(STAGING_OWNER_FILE) {
            return Err(format!(
                "refusing populated {ENV_STAGING_DIR} {}: found unexpected entry {}",
                staging_dir.display(),
                entry.file_name().to_string_lossy()
            ));
        }
    }
    Ok(())
}

/// Ensures the process runs with pinned font, isolated fontconfig, `LC_ALL=C`,
/// `LANG=C`, `TZ=UTC`, and no ambient desktop overrides. Uses safe child
/// re-execution so `unsafe { std::env::set_var }` is never needed.
///
/// When `candidate_out_dir` is `Some`, the supervisor owns the unpublished
/// staging directory so timeout `kill()` cleanup removes partial staging data
/// after the child is reaped.
pub fn ensure_pinned_env_or_reexec(candidate_out_dir: Option<&Path>) -> Result<PinnedEnv, String> {
    if std::env::var_os(ENV_PINNED_MARKER).as_deref() == Some(OsStr::new("1")) {
        validate_active_pinned_env()?;
        return Ok(PinnedEnv::Active);
    }

    let staging_handoff = match candidate_out_dir {
        Some(out_dir) => {
            let guard = prepare_candidate_staging(out_dir)?;
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let token = format!("{}-{seq}-{nanos}", std::process::id());
            write_new_file(&guard.path().join(STAGING_OWNER_FILE), token.as_bytes())?;
            Some((guard, token))
        }
        None => None,
    };

    let source_font = locate_pinned_font()?;
    let font_bytes = verify_pinned_font(&source_font)?;
    let source_license = license_path_for(&source_font);
    let license_bytes = fs::read(&source_license)
        .map_err(|e| format!("cannot read font license {}: {e}", source_license.display()))?;

    let temp_root = create_private_temp_dir("splot-visual-env")?;
    let _cleanup = TempDirGuard::new(temp_root.clone());

    let sub_builder = private_dir_builder();
    let font_dir = temp_root.join("fonts");
    let cache_dir = temp_root.join("cache");
    sub_builder
        .create(&font_dir)
        .map_err(|e| format!("cannot create {}: {e}", font_dir.display()))?;
    sub_builder
        .create(&cache_dir)
        .map_err(|e| format!("cannot create {}: {e}", cache_dir.display()))?;

    let isolated_font = font_dir.join(PINNED_FONT_NAME);
    write_new_file(&isolated_font, &font_bytes)?;
    let isolated_license = license_path_for(&isolated_font);
    write_new_file(&isolated_license, &license_bytes)?;

    let fonts_conf = temp_root.join("fonts.conf");
    let xml = build_fonts_conf(&font_dir, &cache_dir);
    write_new_file(&fonts_conf, xml.as_bytes())?;

    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate current snapshot executable: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.args(std::env::args_os().skip(1))
        .env(ENV_PINNED_MARKER, "1")
        .env("SLINT_DEFAULT_FONT", &isolated_font)
        .env("FONTCONFIG_FILE", &fonts_conf)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("TZ", "UTC");
    if let Some((staging, token)) = staging_handoff.as_ref() {
        cmd.env(ENV_STAGING_DIR, staging.path())
            .env(ENV_STAGING_TOKEN, token);
    } else {
        cmd.env_remove(ENV_STAGING_DIR)
            .env_remove(ENV_STAGING_TOKEN);
    }
    for key in AMBIENT_DESKTOP_VARS {
        cmd.env_remove(key);
    }
    let timeout_secs = std::env::var(ENV_CHILD_TIMEOUT_SECS)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&secs| secs > 0)
        .unwrap_or(DEFAULT_CHILD_TIMEOUT_SECS);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to re-exec snapshot with pinned environment: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "pinned snapshot child process timed out after {timeout_secs}s and was terminated"
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "failed waiting for pinned snapshot child process: {err}"
                ));
            }
        }
    };

    Ok(PinnedEnv::ReexecExited(status))
}

fn license_path_for(font_path: &Path) -> PathBuf {
    let mut name = font_path.as_os_str().to_os_string();
    name.push(".license");
    PathBuf::from(name)
}

fn verify_pinned_font(font_path: &Path) -> Result<Vec<u8>, String> {
    let bytes = fs::read(font_path)
        .map_err(|e| format!("cannot read pinned font {}: {e}", font_path.display()))?;
    let actual_sha = sha256_hex(&bytes);
    if actual_sha != PINNED_FONT_SHA256 {
        return Err(format!(
            "pinned font {} SHA-256 mismatch: expected {PINNED_FONT_SHA256}, got {actual_sha}",
            font_path.display()
        ));
    }
    let license_path = license_path_for(font_path);
    if !license_path.is_file() {
        return Err(format!(
            "pinned font license file missing at {}",
            license_path.display()
        ));
    }
    Ok(bytes)
}

fn locate_pinned_font() -> Result<PathBuf, String> {
    if let Some(override_path) = std::env::var_os(ENV_FONT_OVERRIDE) {
        let path = PathBuf::from(override_path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "{ENV_FONT_OVERRIDE} points to missing file {}",
            path.display()
        ));
    }

    let mut cargo_homes = Vec::new();
    if let Some(cargo_home) = std::env::var_os("CARGO_HOME") {
        cargo_homes.push(PathBuf::from(cargo_home));
    }
    if let Some(home) = std::env::var_os("HOME") {
        cargo_homes.push(PathBuf::from(home).join(".cargo"));
    }
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        cargo_homes.push(PathBuf::from(profile).join(".cargo"));
    }

    for cargo_home in &cargo_homes {
        let src_dir = cargo_home.join("registry").join("src");
        let Ok(entries) = fs::read_dir(&src_dir) else {
            continue;
        };
        let mut registries: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        registries.sort();
        for registry in registries {
            let candidate = registry
                .join(PINNED_FONT_CRATE)
                .join("sharedfontique")
                .join(PINNED_FONT_NAME);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(format!(
        "cannot locate pinned font {PINNED_FONT_CRATE}/sharedfontique/{PINNED_FONT_NAME} under CARGO_HOME or ~/.cargo/registry/src (run `cargo build --locked -p studio-app --example snapshot` first, or set {ENV_FONT_OVERRIDE})"
    ))
}

fn build_fonts_conf(font_dir: &Path, cache_dir: &Path) -> String {
    let font_dir_escaped = xml_escape(&font_dir.to_string_lossy());
    let cache_dir_escaped = xml_escape(&cache_dir.to_string_lossy());
    format!(
        r#"<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <dir>{font_dir_escaped}</dir>
  <cachedir>{cache_dir_escaped}</cachedir>
  <alias><family>sans-serif</family><prefer><family>Inter</family></prefer></alias>
  <alias><family>system-ui</family><prefer><family>Inter</family></prefer></alias>
  <alias><family>ui-sans-serif</family><prefer><family>Inter</family></prefer></alias>
  <alias><family>serif</family><prefer><family>Inter</family></prefer></alias>
  <alias><family>monospace</family><prefer><family>Inter</family></prefer></alias>
</fontconfig>
"#
    )
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Refuses output paths inside any `visual_baselines` directory (including via
/// symlinks or nonexistent subdirectories beneath a symlinked ancestor) so
/// candidate generation can never overwrite committed golden reference images.
pub fn reject_baseline_dir(dir: &Path) -> Result<(), String> {
    if contains_visual_baselines_component(dir) {
        return Err(format!(
            "refusing to write candidates into {}: candidate generation must target a scratch directory outside visual_baselines",
            dir.display()
        ));
    }
    if let Ok(meta) = fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing to write candidates through symlink {}: candidate generation must target a real directory outside visual_baselines",
            dir.display()
        ));
    }

    let abs = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot determine current directory: {e}"))?
            .join(dir)
    };

    let mut tail: Vec<OsString> = Vec::new();
    let mut cursor = abs.as_path();
    loop {
        if let Ok(canon) = fs::canonicalize(cursor) {
            if contains_visual_baselines_component(&canon) {
                return Err(format!(
                    "refusing to write candidates into {} (ancestor resolves to {}): candidate generation must target a scratch directory outside visual_baselines",
                    dir.display(),
                    canon.display()
                ));
            }
            let mut resolved = canon;
            for segment in tail.iter().rev() {
                resolved.push(segment);
            }
            if contains_visual_baselines_component(&resolved) {
                return Err(format!(
                    "refusing to write candidates into {} (resolves to {}): candidate generation must target a scratch directory outside visual_baselines",
                    dir.display(),
                    resolved.display()
                ));
            }
            break;
        }
        if let Ok(meta) = fs::symlink_metadata(cursor)
            && meta.file_type().is_symlink()
        {
            return Err(format!(
                "refusing to write candidates through dangling symlink ancestor {}: candidate generation must target a real directory outside visual_baselines",
                cursor.display()
            ));
        }
        let Some(parent) = cursor.parent() else {
            break;
        };
        if parent == cursor {
            break;
        }
        if let Some(name) = cursor.file_name() {
            tail.push(name.to_os_string());
        }
        cursor = parent;
    }
    Ok(())
}

fn contains_visual_baselines_component(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component,
            Component::Normal(name) if name == OsStr::new("visual_baselines")
        )
    })
}

/// Shared handle to the installed headless Slint software platform.
pub struct HeadlessRuntime {
    clock_ms: Rc<Cell<u64>>,
    active_window: Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>,
    case_counter: Cell<u64>,
}

struct HeadlessPlatform {
    clock_ms: Rc<Cell<u64>>,
    active_window: Rc<RefCell<Option<Rc<MinimalSoftwareWindow>>>>,
}

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let adapter = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        *self.active_window.borrow_mut() = Some(adapter.clone());
        Ok(adapter)
    }

    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.clock_ms.get())
    }
}

impl HeadlessRuntime {
    /// Installs the deterministic headless software platform for this process.
    pub fn install() -> Result<Self, String> {
        let clock_ms = Rc::new(Cell::new(0));
        let active_window = Rc::new(RefCell::new(None));
        slint::platform::set_platform(Box::new(HeadlessPlatform {
            clock_ms: clock_ms.clone(),
            active_window: active_window.clone(),
        }))
        .map_err(|e| format!("failed to install headless Slint platform: {e}"))?;
        Ok(Self {
            clock_ms,
            active_window,
            case_counter: Cell::new(0),
        })
    }

    /// Starts a fresh virtual-clock epoch for the next window capture.
    ///
    /// Keeps `duration_since_start()` monotonically increasing across cases in
    /// one process while preserving the exact `mod 1000` phase (`0 -> 250ms`)
    /// so batch and single-case captures produce identical pixels.
    pub fn begin_case(&self) {
        let idx = self.case_counter.get();
        self.case_counter.set(idx + 1);
        self.clock_ms.set(idx * 1_000);
    }

    /// Sizes the newly created component window at 1.0x scale, shows it, and
    /// performs an initial layout pass so `stage-px-width`, `stage-px-height`,
    /// and modal `PopupWindow` sizes are computed before state rendering.
    pub fn prepare_window<T: ComponentHandle>(
        &self,
        component: &T,
        width: u32,
        height: u32,
    ) -> Result<Rc<MinimalSoftwareWindow>, String> {
        let adapter = self
            .active_window
            .borrow()
            .clone()
            .ok_or("headless platform has no active window adapter")?;
        adapter.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        adapter.set_size(PhysicalSize::new(width, height));
        component
            .show()
            .map_err(|e| format!("failed to show headless window: {e}"))?;
        let mut scratch = vec![Rgb8Pixel::default(); (width as usize) * (height as usize)];
        slint::platform::update_timers_and_animations();
        adapter.request_redraw();
        adapter.draw_if_needed(|renderer| {
            renderer.render(&mut scratch, width as usize);
        });
        Ok(adapter)
    }

    /// Advances the virtual clock to settle transitions and renders the final
    /// deterministic RGB8 frame.
    pub fn capture_rgb(
        &self,
        adapter: &MinimalSoftwareWindow,
        width: u32,
        height: u32,
    ) -> Result<RgbImage, String> {
        let pixel_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or_else(|| format!("capture dimensions overflow: {width}x{height}"))?;
        let stride = usize::try_from(width).map_err(|_| "width overflow")?;

        // Kick any animations triggered by state/overlay updates, then settle them.
        slint::platform::update_timers_and_animations();
        let mut buffer = vec![Rgb8Pixel::default(); pixel_count];
        adapter.request_redraw();
        adapter.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, stride);
        });

        self.clock_ms
            .set(self.clock_ms.get().saturating_add(VIRTUAL_CLOCK_SETTLE_MS));
        slint::platform::update_timers_and_animations();
        adapter.request_redraw();
        adapter.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, stride);
        });

        RgbImage::from_rgb8_pixels(width, height, &buffer)
    }
}

/// Returns the canonical `<os>-<arch>` target slug for the current build.
pub fn current_target_slug() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Writes an [`RgbImage`] as `.png` (preferred) or `.ppm` (legacy).
pub fn write_image(path: &Path, image: &RgbImage) -> Result<Vec<u8>, String> {
    if path.extension().and_then(OsStr::to_str) == Some("ppm") {
        let mut out = format!("P6\n{} {}\n255\n", image.width, image.height).into_bytes();
        out.extend_from_slice(&image.data);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;
        }
        fs::write(path, &out).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        Ok(out)
    } else {
        write_png(path, image)
    }
}

/// Writes `manifest.json` exclusively (`create_new`) into a staged directory
/// for a completed `--generate-candidates` run.
pub fn write_manifest(out_dir: &Path, cases: Vec<ManifestCase>) -> Result<(), String> {
    let manifest = CandidateManifest {
        schema_version: 1,
        target: current_target_slug(),
        renderer: "slint-software-minimal",
        style: "native",
        scale_factor: 1.0,
        locale: "C",
        timezone: "UTC",
        virtual_clock_ms: VIRTUAL_CLOCK_SETTLE_MS,
        freeze_motion: true,
        tolerance: 0,
        masks: Vec::new(),
        font: FontProvenance {
            source_crate: PINNED_FONT_CRATE,
            filename: PINNED_FONT_NAME,
            license: PINNED_FONT_LICENSE,
            sha256: PINNED_FONT_SHA256,
        },
        cases,
    };
    let json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("cannot serialize visual manifest: {e}"))?;
    let path = out_dir.join("manifest.json");
    write_new_file(&path, format!("{json}\n").as_bytes())
}
