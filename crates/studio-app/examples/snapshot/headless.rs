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
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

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
/// Encode error/notice surface, modal confirmation dialog, and real-engine
/// Analyze block inspector across Light and Dark themes.
pub const CANONICAL_CASES: &[CanonicalCase] = &[
    CanonicalCase {
        id: "gallery-light",
        scenario: "gallery",
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1180,
        height: 1080,
        fixture: None,
    },
    CanonicalCase {
        id: "gallery-dark",
        scenario: "gallery",
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1180,
        height: 1080,
        fixture: None,
    },
    CanonicalCase {
        id: "unsupported-light",
        scenario: "unsupported",
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "unsupported-dark",
        scenario: "unsupported",
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "confirm-light",
        scenario: "confirm",
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "confirm-dark",
        scenario: "confirm",
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: None,
    },
    CanonicalCase {
        id: "analyze-blocks-8bit-light",
        scenario: "analyze-blocks-8bit",
        scheme_name: "light",
        scheme: ColorScheme::Light,
        width: 1320,
        height: 840,
        fixture: Some(ANALYZE_BLOCKS_8BIT_FIXTURE),
    },
    CanonicalCase {
        id: "analyze-blocks-8bit-dark",
        scenario: "analyze-blocks-8bit",
        scheme_name: "dark",
        scheme: ColorScheme::Dark,
        width: 1320,
        height: 840,
        fixture: Some(ANALYZE_BLOCKS_8BIT_FIXTURE),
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
}

/// RAII cleanup for the temporary isolated font/fontconfig directory.
struct TempEnvDir(PathBuf);

impl Drop for TempEnvDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Ensures the process runs with pinned font, isolated fontconfig, `LC_ALL=C`,
/// `LANG=C`, `TZ=UTC`, and no ambient desktop overrides. Uses safe child
/// re-execution so `unsafe { std::env::set_var }` is never needed.
pub fn ensure_pinned_env_or_reexec() -> Result<PinnedEnv, String> {
    if std::env::var_os(ENV_PINNED_MARKER).as_deref() == Some(OsStr::new("1")) {
        let font_path = std::env::var_os("SLINT_DEFAULT_FONT")
            .map(PathBuf::from)
            .ok_or("SPLOT_VISUAL_ENV_PINNED=1 was set without SLINT_DEFAULT_FONT")?;
        verify_pinned_font(&font_path)?;
        return Ok(PinnedEnv::Active);
    }

    let source_font = locate_pinned_font()?;
    verify_pinned_font(&source_font)?;

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_root =
        std::env::temp_dir().join(format!("splot-visual-env-{}-{seq}", std::process::id()));
    let font_dir = temp_root.join("fonts");
    let cache_dir = temp_root.join("cache");
    fs::create_dir_all(&font_dir)
        .map_err(|e| format!("cannot create {}: {e}", font_dir.display()))?;
    fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("cannot create {}: {e}", cache_dir.display()))?;
    let _cleanup = TempEnvDir(temp_root.clone());

    let isolated_font = font_dir.join(PINNED_FONT_NAME);
    fs::copy(&source_font, &isolated_font).map_err(|e| {
        format!(
            "cannot copy pinned font {} to {}: {e}",
            source_font.display(),
            isolated_font.display()
        )
    })?;
    let source_license = license_path_for(&source_font);
    let isolated_license = license_path_for(&isolated_font);
    fs::copy(&source_license, &isolated_license).map_err(|e| {
        format!(
            "cannot copy font license {} to {}: {e}",
            source_license.display(),
            isolated_license.display()
        )
    })?;

    let fonts_conf = temp_root.join("fonts.conf");
    let xml = build_fonts_conf(&font_dir, &cache_dir);
    fs::write(&fonts_conf, xml)
        .map_err(|e| format!("cannot write {}: {e}", fonts_conf.display()))?;

    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate current snapshot executable: {e}"))?;
    let status = Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(ENV_PINNED_MARKER, "1")
        .env("SLINT_DEFAULT_FONT", &isolated_font)
        .env("FONTCONFIG_FILE", &fonts_conf)
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("TZ", "UTC")
        .env_remove("SLINT_SCALE_FACTOR")
        .env_remove("SLINT_BACKEND")
        .env_remove("SLINT_STYLE")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .status()
        .map_err(|e| format!("failed to re-exec snapshot with pinned environment: {e}"))?;

    Ok(PinnedEnv::ReexecExited(status))
}

fn license_path_for(font_path: &Path) -> PathBuf {
    let mut name = font_path.as_os_str().to_os_string();
    name.push(".license");
    PathBuf::from(name)
}

fn verify_pinned_font(font_path: &Path) -> Result<(), String> {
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
    Ok(())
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

/// Refuses output paths inside any `visual_baselines` directory so candidate
/// generation can never overwrite committed golden reference images.
pub fn reject_baseline_dir(dir: &Path) -> Result<(), String> {
    if contains_visual_baselines_component(dir) {
        return Err(format!(
            "refusing to write candidates into {}: candidate generation must target a scratch directory outside visual_baselines",
            dir.display()
        ));
    }
    if let Ok(canon) = fs::canonicalize(dir)
        && contains_visual_baselines_component(&canon)
    {
        return Err(format!(
            "refusing to write candidates into {} (resolves to {}): candidate generation must target a scratch directory outside visual_baselines",
            dir.display(),
            canon.display()
        ));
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

/// Writes `manifest.json` for a completed `--generate-candidates` run.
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
    fs::write(&path, format!("{json}\n"))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}
