// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Deterministic headless visual regression test suite for Splot Studio (DS04).
//!
//! Verifies:
//! 1. Pure-Rust PNG codec lossless roundtrip, corruption rejection, and parity
//!    with Slint's own PNG decoder.
//! 2. Candidate generation refuses to write into `visual_baselines`.
//! 3. Two independent headless subprocess runs (`run_a` and `run_b`) produce
//!    byte-for-byte identical PNGs across all 16 canonical surfaces (gallery,
//!    Encode error/notice/empty, confirmation modal, real-engine Analyze block
//!    table, Compare view, drawers, and compact 460x540 viewport; Light and
//!    Dark) with visible focus rings.
//! 4. Committed Linux golden baselines in `tests/visual_baselines/linux-x86_64/`
//!    exist, obey size/format/manifest/font-pin invariants, and are never
//!    mutated by running tests.
//! 5. Zero-tolerance, zero-mask pixel comparator detects missing references,
//!    dimension mismatches, and removed focus-ring pixels, writes actionable
//!    `expected.png`/`actual.png`/`diff.png` artifacts, and passes after a
//!    reviewed intentional baseline update.
//! 6. On `linux-x86_64` (including PR CI on `ubuntu-24.04`) or when
//!    `SPLOT_STUDIO_VISUAL_BASELINE_DIR` is set, compares freshly rendered
//!    candidates against the baseline directory with zero tolerance and zero
//!    masks.

#![forbid(unsafe_code)]

#[path = "../examples/snapshot/png_codec.rs"]
mod png_codec;

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;

use png_codec::{
    RgbImage, decode_png, encode_png, parse_png_dimensions, read_png, read_png_dimensions,
    sha256_hex, write_png,
};
use serde::{Deserialize, Serialize};

const PINNED_FONT_CRATE: &str = "i-slint-common-1.19.1";
const PINNED_FONT_NAME: &str = "Inter-VariableFont.ttf";
const PINNED_FONT_LICENSE: &str = "OFL-1.1-RFN";
const PINNED_FONT_SHA256: &str = "c333e1de6d6241530a473f480cd1f59a2578cd509825828b89a751c09fb9b61c";
const MAX_GOLDEN_BYTES: usize = 300 * 1024;

const LIGHT_FOCUS_RING: [u8; 3] = [0x0B, 0x72, 0xA8];
const DARK_FOCUS_RING: [u8; 3] = [0x5E, 0xE7, 0xFF];

const EXPECTED_CASES: &[(&str, u32, u32)] = &[
    ("gallery-light", 1180, 1080),
    ("gallery-dark", 1180, 1080),
    ("unsupported-light", 1320, 840),
    ("unsupported-dark", 1320, 840),
    ("confirm-light", 1320, 840),
    ("confirm-dark", 1320, 840),
    ("analyze-blocks-8bit-light", 1320, 840),
    ("analyze-blocks-8bit-dark", 1320, 840),
    ("compare-ready-light", 1320, 840),
    ("compare-ready-dark", 1320, 840),
    ("encode-empty-light", 1320, 840),
    ("encode-empty-dark", 1320, 840),
    ("drawer-jobs-light", 1320, 840),
    ("drawer-investigation-result-dark", 1320, 840),
    ("compact-460x540-light", 460, 540),
    ("compact-460x540-dark", 460, 540),
];

const REPRODUCE_CMD: &str = "CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo build --locked -p studio-engine && CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo run --locked -p studio-app --example snapshot -- --generate-candidates \"target/visual-regression-candidates-$(date +%s)\"";
const CANDIDATE_TIMEOUT: Duration = Duration::from_secs(120);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn host_target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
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

fn create_private_dir_in(parent: &Path, label: &str) -> Result<PathBuf, String> {
    let builder = private_dir_builder();

    let pid = std::process::id();
    for attempt in 0..64_u32 {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = parent.join(format!(
            "splot-visual-test-{label}-{pid}-{seq}-{nanos}-{attempt}"
        ));
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => {
                return Err(format!(
                    "cannot create private scratch dir {}: {err}",
                    path.display()
                ));
            }
        }
    }
    Err(format!(
        "exhausted unique private directory attempts under {}",
        parent.display()
    ))
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, String> {
        create_private_dir_in(&std::env::temp_dir(), label).map(Self)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Deserialize)]
struct Manifest {
    schema_version: u32,
    target: String,
    renderer: String,
    style: String,
    scale_factor: f32,
    locale: String,
    timezone: String,
    virtual_clock_ms: u64,
    freeze_motion: bool,
    tolerance: u32,
    masks: Vec<String>,
    font: FontManifest,
    cases: Vec<ManifestCase>,
}

#[derive(Deserialize)]
struct FontManifest {
    #[serde(rename = "crate")]
    source_crate: String,
    filename: String,
    license: String,
    sha256: String,
}

#[derive(Deserialize)]
struct ManifestCase {
    id: String,
    file: String,
    width: u32,
    height: u32,
    sha256: String,
    bytes: u64,
}

#[derive(Debug)]
struct CaseFailure {
    case_id: String,
    detail: String,
    artifact_subdir: PathBuf,
    artifacts_written: Vec<String>,
    artifact_errors: Vec<String>,
}

#[derive(Serialize)]
struct CaseFailureJson<'a> {
    case_id: &'a str,
    detail: &'a str,
    artifact_subdir: String,
    artifacts_written: &'a [String],
    artifact_errors: &'a [String],
}

#[derive(Serialize)]
struct SuiteReportJson<'a> {
    schema_version: u32,
    tolerance: u32,
    masks: &'a [&'a str],
    total_cases: usize,
    failed_cases: usize,
    baseline_dir: String,
    candidate_dir: String,
    artifact_dir: String,
    reproduce_command: &'a str,
    failures: Vec<CaseFailureJson<'a>>,
}

#[derive(Debug)]
struct SuiteDiff {
    failures: Vec<CaseFailure>,
    report: String,
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    manifest_dir()
        .parent()
        .and_then(Path::parent)
        .map_or_else(manifest_dir, Path::to_path_buf)
}

fn committed_linux_baseline_dir() -> PathBuf {
    manifest_dir()
        .join("tests")
        .join("visual_baselines")
        .join("linux-x86_64")
}

fn profile_dir() -> Result<PathBuf, String> {
    Path::new(env!("CARGO_BIN_EXE_splot-studio"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "CARGO_BIN_EXE_splot-studio has no parent directory".into())
}

fn snapshot_exe() -> Result<PathBuf, String> {
    let profile = profile_dir()?;
    let engine = profile.join(format!(
        "splot-studio-engine{}",
        std::env::consts::EXE_SUFFIX
    ));
    if !engine.is_file() {
        return Err(format!(
            "missing engine binary at {}; build first with `cargo build --locked -p studio-engine`",
            engine.display()
        ));
    }
    let snapshot = profile
        .join("examples")
        .join(format!("snapshot{}", std::env::consts::EXE_SUFFIX));
    if !snapshot.is_file() {
        return Err(format!(
            "missing snapshot example binary at {}; build first with `cargo build --locked -p studio-app --example snapshot`",
            snapshot.display()
        ));
    }
    Ok(snapshot)
}

fn create_log_file(path: &Path) -> Result<fs::File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("cannot create log file {}: {e}", path.display()))
}

fn run_generate_candidates(out_dir: &Path) -> Result<Output, String> {
    let exe = snapshot_exe()?;
    let logs = TempDir::new("snapshot-logs")?;
    let stdout_path = logs.path().join("stdout.log");
    let stderr_path = logs.path().join("stderr.log");
    let stdout_file = create_log_file(&stdout_path)?;
    let stderr_file = create_log_file(&stderr_path)?;

    let mut child = Command::new(&exe)
        .arg("--generate-candidates")
        .arg(out_dir)
        .env("SPLOT_VISUAL_TIMEOUT_SECS", "115")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("SLINT_BACKEND")
        .env_remove("SLINT_SCALE_FACTOR")
        .env_remove("SLINT_STYLE")
        .env_remove("SPLOT_VISUAL_ENV_PINNED")
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {e}", exe.display()))?;

    let deadline = Instant::now() + CANDIDATE_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let stdout = fs::read(&stdout_path).unwrap_or_default();
                    let stderr = fs::read(&stderr_path).unwrap_or_default();
                    return Err(format!(
                        "{} timed out after {}s\nstdout:\n{}\nstderr:\n{}",
                        exe.display(),
                        CANDIDATE_TIMEOUT.as_secs(),
                        String::from_utf8_lossy(&stdout),
                        String::from_utf8_lossy(&stderr),
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting for {}: {err}", exe.display()));
            }
        }
    };

    let stdout = fs::read(&stdout_path).unwrap_or_default();
    let stderr = fs::read(&stderr_path).unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn contains_visual_baselines_component(path: &Path) -> bool {
    path.components().any(|component| {
        matches!(
            component,
            Component::Normal(name) if name == OsStr::new("visual_baselines")
        )
    })
}

fn reject_artifact_dir_in_baselines(dir: &Path) -> Result<(), String> {
    if contains_visual_baselines_component(dir) {
        return Err(format!(
            "refusing to write visual regression artifacts inside {}",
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
                    "refusing to write visual regression artifacts into {} (resolves through {})",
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
                    "refusing to write visual regression artifacts into {} (resolves to {})",
                    dir.display(),
                    resolved.display()
                ));
            }
            break;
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

fn directory_sha256_map(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    let entries =
        fs::read_dir(dir).map_err(|e| format!("cannot read directory {}: {e}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|e| format!("cannot read dir entry in {}: {e}", dir.display()))?;
        let path = entry.path();
        if path.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let bytes =
                fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            map.insert(name, sha256_hex(&bytes));
        }
    }
    Ok(map)
}

fn validate_manifest_header(
    manifest: &Manifest,
    expected_target: Option<&str>,
) -> Result<(), String> {
    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported manifest schema_version {}",
            manifest.schema_version
        ));
    }
    if let Some(target) = expected_target
        && manifest.target != target
    {
        return Err(format!(
            "manifest target {:?} does not match expected {:?}",
            manifest.target, target
        ));
    }
    if manifest.renderer != "slint-software-minimal" || manifest.style != "native" {
        return Err(format!(
            "unexpected renderer/style {:?}/{:?}",
            manifest.renderer, manifest.style
        ));
    }
    if (manifest.scale_factor - 1.0).abs() > f32::EPSILON {
        return Err(format!(
            "expected scale_factor 1.0, got {}",
            manifest.scale_factor
        ));
    }
    if manifest.locale != "C" || manifest.timezone != "UTC" {
        return Err(format!(
            "expected locale=C timezone=UTC, got locale={:?} timezone={:?}",
            manifest.locale, manifest.timezone
        ));
    }
    if manifest.virtual_clock_ms != 250 || !manifest.freeze_motion {
        return Err(format!(
            "expected virtual_clock_ms=250 freeze_motion=true, got {} / {}",
            manifest.virtual_clock_ms, manifest.freeze_motion
        ));
    }
    if manifest.tolerance != 0 || !manifest.masks.is_empty() {
        return Err(format!(
            "expected zero tolerance and zero masks, got tolerance={} masks={:?}",
            manifest.tolerance, manifest.masks
        ));
    }
    if manifest.font.source_crate != PINNED_FONT_CRATE
        || manifest.font.filename != PINNED_FONT_NAME
        || manifest.font.license != PINNED_FONT_LICENSE
        || manifest.font.sha256 != PINNED_FONT_SHA256
    {
        return Err(format!(
            "manifest font provenance mismatch: crate={} file={} license={} sha256={}",
            manifest.font.source_crate,
            manifest.font.filename,
            manifest.font.license,
            manifest.font.sha256
        ));
    }
    Ok(())
}

fn validate_manifest_structure(
    dir: &Path,
    expected_target: Option<&str>,
) -> Result<Manifest, String> {
    let manifest_path = dir.join("manifest.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?;
    let manifest: Manifest = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid {}: {e}", manifest_path.display()))?;
    validate_manifest_header(&manifest, expected_target)?;

    if manifest.cases.len() != EXPECTED_CASES.len() {
        return Err(format!(
            "manifest has {} cases, expected {}",
            manifest.cases.len(),
            EXPECTED_CASES.len()
        ));
    }
    for (case, &(expected_id, expected_w, expected_h)) in
        manifest.cases.iter().zip(EXPECTED_CASES.iter())
    {
        if case.id != expected_id || case.file != format!("{expected_id}.png") {
            return Err(format!(
                "manifest case order/id mismatch: got {} ({}), expected {expected_id}",
                case.id, case.file
            ));
        }
        if case.width != expected_w || case.height != expected_h {
            return Err(format!(
                "manifest case {} size {}x{} != expected {expected_w}x{expected_h}",
                case.id, case.width, case.height
            ));
        }
    }
    Ok(manifest)
}

fn validate_manifest_and_files(
    dir: &Path,
    expected_target: Option<&str>,
) -> Result<Manifest, String> {
    let manifest = validate_manifest_structure(dir, expected_target)?;
    for (case, &(_, expected_w, expected_h)) in manifest.cases.iter().zip(EXPECTED_CASES.iter()) {
        let png_path = dir.join(&case.file);
        let bytes = fs::read(&png_path)
            .map_err(|e| format!("missing baseline PNG {}: {e}", png_path.display()))?;
        if bytes.len() > MAX_GOLDEN_BYTES {
            return Err(format!(
                "PNG {} is {} bytes, exceeding the {MAX_GOLDEN_BYTES}-byte budget",
                png_path.display(),
                bytes.len()
            ));
        }
        if u64::try_from(bytes.len()) != Ok(case.bytes) {
            return Err(format!(
                "PNG {} byte length {} does not match manifest {}",
                png_path.display(),
                bytes.len(),
                case.bytes
            ));
        }
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != case.sha256 {
            return Err(format!(
                "PNG {} SHA-256 {actual_sha} does not match manifest {}",
                png_path.display(),
                case.sha256
            ));
        }
        let (hdr_w, hdr_h) = parse_png_dimensions(&bytes)
            .map_err(|e| format!("invalid PNG header in {}: {e}", png_path.display()))?;
        if hdr_w != expected_w || hdr_h != expected_h {
            return Err(format!(
                "PNG header {} is {hdr_w}x{hdr_h}, expected {expected_w}x{expected_h}",
                png_path.display()
            ));
        }
        let decoded = decode_png(&bytes)
            .map_err(|e| format!("failed to decode {}: {e}", png_path.display()))?;
        if decoded.width != expected_w || decoded.height != expected_h {
            return Err(format!(
                "decoded PNG {} is {}x{}, expected {expected_w}x{expected_h}",
                png_path.display(),
                decoded.width,
                decoded.height
            ));
        }
    }
    Ok(manifest)
}

#[derive(Clone, Copy)]
struct HorizontalRun {
    y: u32,
    x0: u32,
    x1: u32,
}

#[derive(Clone, Copy)]
struct VerticalRun {
    x: u32,
    y0: u32,
    y1: u32,
}

/// Verifies that `image` renders a genuine hollow 4-edge rectangular focus ring
/// in `ring_rgb` (top, bottom, left, and right runs framing a non-ring center),
/// rather than a stray pixel or solid color swatch.
fn has_four_edge_focus_ring(image: &RgbImage, ring_rgb: [u8; 3]) -> bool {
    const MIN_HORIZ_LEN: u32 = 16;
    const MIN_VERT_LEN: u32 = 10;
    const MIN_RING_HEIGHT: u32 = 20;
    const MAX_RING_HEIGHT: u32 = 96;
    const MAX_CORNER_INSET: u32 = 16;

    let mut h_runs = Vec::new();
    for y in 0..image.height {
        let mut x = 0_u32;
        while x < image.width {
            if image.pixel(x, y) == ring_rgb {
                let x0 = x;
                while x + 1 < image.width && image.pixel(x + 1, y) == ring_rgb {
                    x += 1;
                }
                if x - x0 + 1 >= MIN_HORIZ_LEN {
                    h_runs.push(HorizontalRun { y, x0, x1: x });
                }
            }
            x += 1;
        }
    }

    let mut v_runs = Vec::new();
    for x in 0..image.width {
        let mut y = 0_u32;
        while y < image.height {
            if image.pixel(x, y) == ring_rgb {
                let y0 = y;
                while y + 1 < image.height && image.pixel(x, y + 1) == ring_rgb {
                    y += 1;
                }
                if y - y0 + 1 >= MIN_VERT_LEN {
                    v_runs.push(VerticalRun { x, y0, y1: y });
                }
            }
            y += 1;
        }
    }

    for &top in &h_runs {
        for &bottom in &h_runs {
            if bottom.y <= top.y {
                continue;
            }
            let height = bottom.y - top.y;
            if !(MIN_RING_HEIGHT..=MAX_RING_HEIGHT).contains(&height) {
                continue;
            }
            if top.x0.abs_diff(bottom.x0) > 4 || top.x1.abs_diff(bottom.x1) > 4 {
                continue;
            }
            let Some(left) = v_runs.iter().copied().find(|v| {
                v.x <= top.x0
                    && top.x0 - v.x <= MAX_CORNER_INSET
                    && v.y0 >= top.y
                    && v.y0 - top.y <= MAX_CORNER_INSET
                    && v.y1 <= bottom.y
                    && bottom.y - v.y1 <= MAX_CORNER_INSET
            }) else {
                continue;
            };
            let Some(right) = v_runs.iter().copied().find(|v| {
                v.x >= top.x1
                    && v.x - top.x1 <= MAX_CORNER_INSET
                    && v.y0 >= top.y
                    && v.y0 - top.y <= MAX_CORNER_INSET
                    && v.y1 <= bottom.y
                    && bottom.y - v.y1 <= MAX_CORNER_INSET
            }) else {
                continue;
            };
            let center_x = u32::midpoint(left.x, right.x);
            let center_y = u32::midpoint(top.y, bottom.y);
            if image.pixel(center_x, center_y) != ring_rgb {
                return true;
            }
        }
    }
    false
}

fn build_diff_image(
    expected: &RgbImage,
    actual: &RgbImage,
) -> Result<(RgbImage, DiffStats), String> {
    let width = expected.width;
    let height = expected.height;
    let mut diff_data = vec![0_u8; expected.data.len()];
    let mut differing_pixels = 0_usize;
    let mut max_channel_delta = 0_u8;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0_u32;
    let mut max_y = 0_u32;

    for y in 0..height {
        for x in 0..width {
            let offset = (usize::try_from(y).unwrap_or(0) * usize::try_from(width).unwrap_or(0)
                + usize::try_from(x).unwrap_or(0))
                * 3;
            let er = expected.data[offset];
            let eg = expected.data[offset + 1];
            let eb = expected.data[offset + 2];
            let ar = actual.data[offset];
            let ag = actual.data[offset + 1];
            let ab = actual.data[offset + 2];

            let dr = er.abs_diff(ar);
            let dg = eg.abs_diff(ag);
            let db = eb.abs_diff(ab);
            let delta = dr.max(dg).max(db);

            if delta > 0 {
                differing_pixels += 1;
                max_channel_delta = max_channel_delta.max(delta);
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                let marker = if delta <= 8 {
                    [255, 64, 0]
                } else {
                    [255, 0, 128]
                };
                diff_data[offset..offset + 3].copy_from_slice(&marker);
            } else {
                let luma = (u16::from(er) + u16::from(eg) + u16::from(eb)) / 12;
                let dim = u8::try_from(luma).unwrap_or(0);
                diff_data[offset] = dim;
                diff_data[offset + 1] = dim;
                diff_data[offset + 2] = dim;
            }
        }
    }

    let diff_img = RgbImage::new(width, height, diff_data)?;
    Ok((
        diff_img,
        DiffStats {
            differing_pixels,
            max_channel_delta,
            bbox: (differing_pixels > 0).then_some((min_x, min_y, max_x, max_y)),
        },
    ))
}

struct DiffStats {
    differing_pixels: usize,
    max_channel_delta: u8,
    bbox: Option<(u32, u32, u32, u32)>,
}

fn build_dimension_mismatch_diff(
    expected: &RgbImage,
    actual: &RgbImage,
) -> Result<(RgbImage, DiffStats), String> {
    let width = expected.width.max(actual.width);
    let height = expected.height.max(actual.height);
    let total_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| format!("diff dimensions overflow: {width}x{height}"))?;
    let mut diff_data = vec![0_u8; total_bytes];
    let mut differing_pixels = 0_usize;
    let mut max_channel_delta = 0_u8;
    let mut min_x = u32::MAX;
    let mut min_y = u32::MAX;
    let mut max_x = 0_u32;
    let mut max_y = 0_u32;

    for y in 0..height {
        for x in 0..width {
            let offset = (usize::try_from(y).unwrap_or(0) * usize::try_from(width).unwrap_or(0)
                + usize::try_from(x).unwrap_or(0))
                * 3;
            let in_expected = x < expected.width && y < expected.height;
            let in_actual = x < actual.width && y < actual.height;
            match (in_expected, in_actual) {
                (true, true) => {
                    let [er, eg, eb] = expected.pixel(x, y);
                    let [ar, ag, ab] = actual.pixel(x, y);
                    let delta = er.abs_diff(ar).max(eg.abs_diff(ag)).max(eb.abs_diff(ab));
                    if delta > 0 {
                        differing_pixels += 1;
                        max_channel_delta = max_channel_delta.max(delta);
                        min_x = min_x.min(x);
                        min_y = min_y.min(y);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y);
                        let marker = if delta <= 8 {
                            [255, 64, 0]
                        } else {
                            [255, 0, 128]
                        };
                        diff_data[offset..offset + 3].copy_from_slice(&marker);
                    } else {
                        let luma = (u16::from(er) + u16::from(eg) + u16::from(eb)) / 12;
                        let dim = u8::try_from(luma).unwrap_or(0);
                        diff_data[offset..offset + 3].copy_from_slice(&[dim, dim, dim]);
                    }
                }
                (true, false) => {
                    differing_pixels += 1;
                    max_channel_delta = 255;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                    diff_data[offset..offset + 3].copy_from_slice(&[255, 192, 0]);
                }
                (false, true) => {
                    differing_pixels += 1;
                    max_channel_delta = 255;
                    min_x = min_x.min(x);
                    min_y = min_y.min(y);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y);
                    diff_data[offset..offset + 3].copy_from_slice(&[0, 192, 255]);
                }
                (false, false) => {
                    diff_data[offset..offset + 3].copy_from_slice(&[32, 32, 32]);
                }
            }
        }
    }

    let diff_img = RgbImage::new(width, height, diff_data)?;
    Ok((
        diff_img,
        DiffStats {
            differing_pixels,
            max_channel_delta,
            bbox: (differing_pixels > 0).then_some((min_x, min_y, max_x, max_y)),
        },
    ))
}

fn copy_if_present(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::copy(src, dst)
        .map(|_| ())
        .map_err(|e| format!("cannot copy {} to {}: {e}", src.display(), dst.display()))
}

fn record_copy(
    src: &Path,
    dst: &Path,
    label: &str,
    written: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    match copy_if_present(src, dst) {
        Ok(()) => written.push(label.to_owned()),
        Err(err) => errors.push(format!("{label}: {err}")),
    }
}

fn record_png(
    dst: &Path,
    img: &RgbImage,
    label: &str,
    written: &mut Vec<String>,
    errors: &mut Vec<String>,
) {
    match write_png(dst, img) {
        Ok(_) => written.push(label.to_owned()),
        Err(err) => errors.push(format!("{label}: {err}")),
    }
}

#[allow(clippy::too_many_lines)]
fn compare_single_case(
    case_id: &str,
    expected_dir: &Path,
    actual_dir: &Path,
    artifact_dir: &Path,
    manifest_case: Option<&ManifestCase>,
) -> Option<CaseFailure> {
    let filename = format!("{case_id}.png");
    let expected_path = expected_dir.join(&filename);
    let actual_path = actual_dir.join(&filename);
    let case_artifact_dir = artifact_dir.join(case_id);
    let mut artifacts_written = Vec::new();
    let mut artifact_errors = Vec::new();

    if !expected_path.is_file() {
        if actual_path.is_file() {
            record_copy(
                &actual_path,
                &case_artifact_dir.join("actual.png"),
                "actual.png",
                &mut artifacts_written,
                &mut artifact_errors,
            );
        }
        return Some(CaseFailure {
            case_id: case_id.to_owned(),
            detail: format!("missing expected baseline {}", expected_path.display()),
            artifact_subdir: case_artifact_dir,
            artifacts_written,
            artifact_errors,
        });
    }
    if !actual_path.is_file() {
        record_copy(
            &expected_path,
            &case_artifact_dir.join("expected.png"),
            "expected.png",
            &mut artifacts_written,
            &mut artifact_errors,
        );
        return Some(CaseFailure {
            case_id: case_id.to_owned(),
            detail: format!("missing rendered candidate {}", actual_path.display()),
            artifact_subdir: case_artifact_dir,
            artifacts_written,
            artifact_errors,
        });
    }

    // Validate PNG IHDR dimensions and memory limits before decompressing IDAT.
    let (ew, eh) = match read_png_dimensions(&expected_path) {
        Ok(dims) => dims,
        Err(err) => {
            record_copy(
                &actual_path,
                &case_artifact_dir.join("actual.png"),
                "actual.png",
                &mut artifacts_written,
                &mut artifact_errors,
            );
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("unreadable expected baseline header: {err}"),
                artifact_subdir: case_artifact_dir,
                artifacts_written,
                artifact_errors,
            });
        }
    };
    let (aw, ah) = match read_png_dimensions(&actual_path) {
        Ok(dims) => dims,
        Err(err) => {
            record_copy(
                &expected_path,
                &case_artifact_dir.join("expected.png"),
                "expected.png",
                &mut artifacts_written,
                &mut artifact_errors,
            );
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("unreadable candidate PNG header: {err}"),
                artifact_subdir: case_artifact_dir,
                artifacts_written,
                artifact_errors,
            });
        }
    };

    let expected = match read_png(&expected_path) {
        Ok(img) => img,
        Err(err) => {
            record_copy(
                &actual_path,
                &case_artifact_dir.join("actual.png"),
                "actual.png",
                &mut artifacts_written,
                &mut artifact_errors,
            );
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("unreadable expected baseline: {err}"),
                artifact_subdir: case_artifact_dir,
                artifacts_written,
                artifact_errors,
            });
        }
    };
    let actual = match read_png(&actual_path) {
        Ok(img) => img,
        Err(err) => {
            record_copy(
                &expected_path,
                &case_artifact_dir.join("expected.png"),
                "expected.png",
                &mut artifacts_written,
                &mut artifact_errors,
            );
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("unreadable candidate PNG: {err}"),
                artifact_subdir: case_artifact_dir,
                artifacts_written,
                artifact_errors,
            });
        }
    };

    if (ew, eh) != (aw, ah) || expected.width != actual.width || expected.height != actual.height {
        record_copy(
            &expected_path,
            &case_artifact_dir.join("expected.png"),
            "expected.png",
            &mut artifacts_written,
            &mut artifact_errors,
        );
        record_copy(
            &actual_path,
            &case_artifact_dir.join("actual.png"),
            "actual.png",
            &mut artifacts_written,
            &mut artifact_errors,
        );
        match build_dimension_mismatch_diff(&expected, &actual) {
            Ok((diff_img, _)) => record_png(
                &case_artifact_dir.join("diff.png"),
                &diff_img,
                "diff.png",
                &mut artifacts_written,
                &mut artifact_errors,
            ),
            Err(err) => artifact_errors.push(format!("diff.png: {err}")),
        }
        return Some(CaseFailure {
            case_id: case_id.to_owned(),
            detail: format!(
                "dimension mismatch: expected {}x{}, got {}x{}",
                expected.width, expected.height, actual.width, actual.height
            ),
            artifact_subdir: case_artifact_dir,
            artifacts_written,
            artifact_errors,
        });
    }

    if expected.data == actual.data {
        if let Some(mc) = manifest_case {
            match fs::read(&expected_path) {
                Ok(expected_bytes) => {
                    if expected_bytes.len() > MAX_GOLDEN_BYTES {
                        record_copy(
                            &expected_path,
                            &case_artifact_dir.join("expected.png"),
                            "expected.png",
                            &mut artifacts_written,
                            &mut artifact_errors,
                        );
                        record_copy(
                            &actual_path,
                            &case_artifact_dir.join("actual.png"),
                            "actual.png",
                            &mut artifacts_written,
                            &mut artifact_errors,
                        );
                        return Some(CaseFailure {
                            case_id: case_id.to_owned(),
                            detail: format!(
                                "baseline PNG {} is {} bytes, exceeding the {MAX_GOLDEN_BYTES}-byte budget",
                                expected_path.display(),
                                expected_bytes.len()
                            ),
                            artifact_subdir: case_artifact_dir,
                            artifacts_written,
                            artifact_errors,
                        });
                    }
                    if u64::try_from(expected_bytes.len()) != Ok(mc.bytes) {
                        record_copy(
                            &expected_path,
                            &case_artifact_dir.join("expected.png"),
                            "expected.png",
                            &mut artifacts_written,
                            &mut artifact_errors,
                        );
                        record_copy(
                            &actual_path,
                            &case_artifact_dir.join("actual.png"),
                            "actual.png",
                            &mut artifacts_written,
                            &mut artifact_errors,
                        );
                        return Some(CaseFailure {
                            case_id: case_id.to_owned(),
                            detail: format!(
                                "baseline PNG {} byte length {} does not match manifest {}",
                                expected_path.display(),
                                expected_bytes.len(),
                                mc.bytes
                            ),
                            artifact_subdir: case_artifact_dir,
                            artifacts_written,
                            artifact_errors,
                        });
                    }
                    let actual_sha = sha256_hex(&expected_bytes);
                    if actual_sha != mc.sha256 {
                        record_copy(
                            &expected_path,
                            &case_artifact_dir.join("expected.png"),
                            "expected.png",
                            &mut artifacts_written,
                            &mut artifact_errors,
                        );
                        record_copy(
                            &actual_path,
                            &case_artifact_dir.join("actual.png"),
                            "actual.png",
                            &mut artifacts_written,
                            &mut artifact_errors,
                        );
                        return Some(CaseFailure {
                            case_id: case_id.to_owned(),
                            detail: format!(
                                "baseline PNG {} SHA-256 {actual_sha} does not match manifest {}",
                                expected_path.display(),
                                mc.sha256
                            ),
                            artifact_subdir: case_artifact_dir,
                            artifacts_written,
                            artifact_errors,
                        });
                    }
                }
                Err(err) => {
                    record_copy(
                        &actual_path,
                        &case_artifact_dir.join("actual.png"),
                        "actual.png",
                        &mut artifacts_written,
                        &mut artifact_errors,
                    );
                    return Some(CaseFailure {
                        case_id: case_id.to_owned(),
                        detail: format!(
                            "cannot hash baseline PNG {}: {err}",
                            expected_path.display()
                        ),
                        artifact_subdir: case_artifact_dir,
                        artifacts_written,
                        artifact_errors,
                    });
                }
            }
        }
        return None;
    }

    let (diff_img, stats) = match build_diff_image(&expected, &actual) {
        Ok(res) => res,
        Err(err) => {
            record_copy(
                &expected_path,
                &case_artifact_dir.join("expected.png"),
                "expected.png",
                &mut artifacts_written,
                &mut artifact_errors,
            );
            record_copy(
                &actual_path,
                &case_artifact_dir.join("actual.png"),
                "actual.png",
                &mut artifacts_written,
                &mut artifact_errors,
            );
            artifact_errors.push(format!("diff.png: {err}"));
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("failed to build diff image: {err}"),
                artifact_subdir: case_artifact_dir,
                artifacts_written,
                artifact_errors,
            });
        }
    };

    record_copy(
        &expected_path,
        &case_artifact_dir.join("expected.png"),
        "expected.png",
        &mut artifacts_written,
        &mut artifact_errors,
    );
    record_copy(
        &actual_path,
        &case_artifact_dir.join("actual.png"),
        "actual.png",
        &mut artifacts_written,
        &mut artifact_errors,
    );
    record_png(
        &case_artifact_dir.join("diff.png"),
        &diff_img,
        "diff.png",
        &mut artifacts_written,
        &mut artifact_errors,
    );

    let bbox_str = stats.bbox.map_or_else(
        || "none".to_owned(),
        |(x0, y0, x1, y1)| format!("({x0}, {y0})..=({x1}, {y1})"),
    );
    Some(CaseFailure {
        case_id: case_id.to_owned(),
        detail: format!(
            "{} differing pixel(s), max channel delta {}, bounding box {bbox_str}",
            stats.differing_pixels, stats.max_channel_delta
        ),
        artifact_subdir: case_artifact_dir,
        artifacts_written,
        artifact_errors,
    })
}

fn compare_suite(
    expected_dir: &Path,
    actual_dir: &Path,
    artifact_dir: &Path,
) -> Result<(), SuiteDiff> {
    compare_suite_with_manifest(expected_dir, actual_dir, artifact_dir, None)
}

fn compare_suite_with_manifest(
    expected_dir: &Path,
    actual_dir: &Path,
    artifact_dir: &Path,
    manifest: Option<&Manifest>,
) -> Result<(), SuiteDiff> {
    let failures: Vec<CaseFailure> = EXPECTED_CASES
        .iter()
        .enumerate()
        .filter_map(|(idx, &(case_id, _, _))| {
            let mc = manifest.and_then(|m| m.cases.get(idx));
            compare_single_case(case_id, expected_dir, actual_dir, artifact_dir, mc)
        })
        .collect();

    if failures.is_empty() {
        return Ok(());
    }

    let mut report = String::new();
    let _ = writeln!(
        report,
        "Visual regression failed ({} of {} cases mismatched; tolerance=0, masks=[]):",
        failures.len(),
        EXPECTED_CASES.len()
    );
    for failure in &failures {
        let written_list = if failure.artifacts_written.is_empty() {
            "none".to_owned()
        } else {
            failure.artifacts_written.join(", ")
        };
        let _ = writeln!(
            report,
            "  - {}: {} (artifacts in {}: [{}])",
            failure.case_id,
            failure.detail,
            failure.artifact_subdir.display(),
            written_list
        );
        for err in &failure.artifact_errors {
            let _ = writeln!(report, "    artifact write error: {err}");
        }
    }
    let _ = writeln!(report, "Baseline directory: {}", expected_dir.display());
    let _ = writeln!(report, "Candidate directory: {}", actual_dir.display());
    let _ = writeln!(report, "Reproduce candidates:\n  {REPRODUCE_CMD}");

    if let Err(err) = fs::create_dir_all(artifact_dir) {
        let _ = writeln!(
            report,
            "Artifact directory error (cannot create {}): {err}",
            artifact_dir.display()
        );
    } else {
        let summary_path = artifact_dir.join("summary.txt");
        if let Err(err) = fs::write(&summary_path, &report) {
            let _ = writeln!(
                report,
                "Artifact write error (cannot write {}): {err}",
                summary_path.display()
            );
        }

        let report_json = SuiteReportJson {
            schema_version: 1,
            tolerance: 0,
            masks: &[],
            total_cases: EXPECTED_CASES.len(),
            failed_cases: failures.len(),
            baseline_dir: expected_dir.display().to_string(),
            candidate_dir: actual_dir.display().to_string(),
            artifact_dir: artifact_dir.display().to_string(),
            reproduce_command: REPRODUCE_CMD,
            failures: failures
                .iter()
                .map(|f| CaseFailureJson {
                    case_id: &f.case_id,
                    detail: &f.detail,
                    artifact_subdir: f.artifact_subdir.display().to_string(),
                    artifacts_written: &f.artifacts_written,
                    artifact_errors: &f.artifact_errors,
                })
                .collect(),
        };
        match serde_json::to_string_pretty(&report_json) {
            Ok(json) => {
                let json_path = artifact_dir.join("report.json");
                if let Err(err) = fs::write(&json_path, format!("{json}\n")) {
                    let _ = writeln!(
                        report,
                        "Artifact write error (cannot write {}): {err}",
                        json_path.display()
                    );
                }
            }
            Err(err) => {
                let _ = writeln!(report, "Artifact serialization error (report.json): {err}");
            }
        }
    }

    Err(SuiteDiff { failures, report })
}

fn copy_dir_files(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("cannot create {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|e| format!("cannot read {}: {e}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry error in {}: {e}", src.display()))?;
        let path = entry.path();
        if path.is_file() {
            let target = dst.join(entry.file_name());
            fs::copy(&path, &target).map_err(|e| {
                format!(
                    "cannot copy {} to {}: {e}",
                    path.display(),
                    target.display()
                )
            })?;
        }
    }
    Ok(())
}

fn replace_rgb_color(image: &mut RgbImage, from: [u8; 3], to: [u8; 3]) -> usize {
    let mut replaced = 0_usize;
    for px in image.data.as_chunks_mut::<3>().0 {
        if *px == from {
            *px = to;
            replaced += 1;
        }
    }
    replaced
}

fn verify_focus_ring_and_update_modes(
    expected_copy: &Path,
    candidate_dir: &Path,
) -> Result<(), String> {
    // 4. Removed focus-ring pixels on gallery-light and confirm-light fail with expected/actual/diff PNGs.
    let mutated_actual = TempDir::new("cmp-focus-mutated")?;
    let focus_artifacts = TempDir::new("cmp-focus-art")?;
    copy_dir_files(candidate_dir, mutated_actual.path())?;
    for case_id in ["gallery-light", "confirm-light"] {
        let path = mutated_actual.path().join(format!("{case_id}.png"));
        let mut img = read_png(&path)?;
        let replaced = replace_rgb_color(&mut img, LIGHT_FOCUS_RING, [0xFF, 0xFF, 0xFF]);
        if replaced == 0 {
            return Err(format!(
                "expected Light focus ring pixels (#0B72A8) in {case_id}.png"
            ));
        }
        let _ = write_png(&path, &img)?;
    }
    let Err(focus_diff) =
        compare_suite(expected_copy, mutated_actual.path(), focus_artifacts.path())
    else {
        return Err("comparator failed to reject removed focus ring".into());
    };
    if focus_diff.failures.len() != 2 {
        return Err(format!(
            "expected 2 focus-ring failures (collecting all failures), got {}:\n{}",
            focus_diff.failures.len(),
            focus_diff.report
        ));
    }
    for case_id in ["gallery-light", "confirm-light"] {
        let dir = focus_artifacts.path().join(case_id);
        for file in ["expected.png", "actual.png", "diff.png"] {
            let p = dir.join(file);
            if !p.is_file() {
                return Err(format!("missing failure artifact {}", p.display()));
            }
            let _ = read_png(&p)?;
        }
    }
    let focus_json_raw = fs::read_to_string(focus_artifacts.path().join("report.json"))
        .map_err(|e| format!("missing focus report.json: {e}"))?;
    let focus_json: serde_json::Value = serde_json::from_str(&focus_json_raw)
        .map_err(|e| format!("invalid focus report.json: {e}"))?;
    if focus_json["failed_cases"].as_u64() != Some(2) {
        return Err(format!(
            "expected report.json failed_cases == 2, got {focus_json}"
        ));
    }
    if focus_diff
        .failures
        .iter()
        .any(|f| !f.artifact_errors.is_empty())
    {
        return Err(format!(
            "unexpected artifact write errors during focus-ring check:\n{}",
            focus_diff.report
        ));
    }

    // 5. Reviewed intentional update into expected baseline passes cleanly again.
    let updated_expected = TempDir::new("cmp-updated-expected")?;
    let updated_artifacts = TempDir::new("cmp-updated-art")?;
    copy_dir_files(mutated_actual.path(), updated_expected.path())?;
    compare_suite(
        updated_expected.path(),
        mutated_actual.path(),
        updated_artifacts.path(),
    )
    .map_err(|diff| {
        format!(
            "reviewed updated baseline should pass, got:\n{}",
            diff.report
        )
    })
}

fn verify_wrong_size_and_manifest_modes(candidate_dir: &Path) -> Result<(), String> {
    // 3. Wrong-size reference fails with dimension mismatch.
    let wrong_size_dir = TempDir::new("cmp-wrong-size")?;
    let wrong_size_artifacts = TempDir::new("cmp-wrong-size-art")?;
    copy_dir_files(candidate_dir, wrong_size_dir.path())?;
    let tiny = RgbImage::new(32, 32, vec![128_u8; 32 * 32 * 3])?;
    let _ = write_png(&wrong_size_dir.path().join("confirm-dark.png"), &tiny)?;
    let Err(size_diff) = compare_suite(
        wrong_size_dir.path(),
        candidate_dir,
        wrong_size_artifacts.path(),
    ) else {
        return Err("comparator failed to reject wrong-size reference".into());
    };
    if !size_diff
        .failures
        .iter()
        .any(|f| f.case_id == "confirm-dark" && f.detail.contains("dimension mismatch"))
    {
        return Err(format!(
            "wrong-size failure did not name confirm-dark:\n{}",
            size_diff.report
        ));
    }
    let size_case_dir = wrong_size_artifacts.path().join("confirm-dark");
    for file in ["expected.png", "actual.png", "diff.png"] {
        let p = size_case_dir.join(file);
        if !p.is_file() {
            return Err(format!(
                "wrong-size failure did not write {} artifact",
                p.display()
            ));
        }
    }
    let size_diff_dims = read_png_dimensions(&size_case_dir.join("diff.png"))?;
    if size_diff_dims != (1320, 840) {
        return Err(format!(
            "expected dimension-mismatch diff.png to be 1320x840, got {}x{}",
            size_diff_dims.0, size_diff_dims.1
        ));
    }
    if !wrong_size_artifacts.path().join("summary.txt").is_file()
        || !wrong_size_artifacts.path().join("report.json").is_file()
    {
        return Err("wrong-size failure did not write summary.txt and report.json".into());
    }

    // 3b. Manifest-backed comparison preserves mismatch artifacts on missing/wrong-size files.
    let wrong_size_manifest = validate_manifest_structure(wrong_size_dir.path(), None)?;
    let manifest_fail_artifacts = TempDir::new("cmp-manifest-fail-art")?;
    let Err(manifest_size_diff) = compare_suite_with_manifest(
        wrong_size_dir.path(),
        candidate_dir,
        manifest_fail_artifacts.path(),
        Some(&wrong_size_manifest),
    ) else {
        return Err("manifest-backed comparator failed to reject wrong-size reference".into());
    };
    if !manifest_size_diff
        .failures
        .iter()
        .any(|f| f.case_id == "confirm-dark" && f.detail.contains("dimension mismatch"))
        || !manifest_fail_artifacts
            .path()
            .join("confirm-dark")
            .join("diff.png")
            .is_file()
        || !manifest_fail_artifacts.path().join("report.json").is_file()
    {
        return Err(
            "manifest-backed wrong-size failure did not write diff.png and report.json".into(),
        );
    }
    Ok(())
}

fn verify_comparator_failure_modes(candidate_dir: &Path) -> Result<(), String> {
    // 1. Exact match against identical copy passes cleanly.
    let expected_copy = TempDir::new("cmp-expected")?;
    let artifacts_ok = TempDir::new("cmp-artifacts-ok")?;
    copy_dir_files(candidate_dir, expected_copy.path())?;
    compare_suite(expected_copy.path(), candidate_dir, artifacts_ok.path())
        .map_err(|diff| format!("identical suite should pass, got:\n{}", diff.report))?;

    // 2. Missing expected reference fails and names the missing case.
    let missing_dir = TempDir::new("cmp-missing")?;
    let missing_artifacts = TempDir::new("cmp-missing-art")?;
    copy_dir_files(candidate_dir, missing_dir.path())?;
    fs::remove_file(missing_dir.path().join("unsupported-dark.png"))
        .map_err(|e| format!("cannot delete scratch ref: {e}"))?;
    let Err(missing_diff) =
        compare_suite(missing_dir.path(), candidate_dir, missing_artifacts.path())
    else {
        return Err("comparator failed to reject missing reference".into());
    };
    if !missing_diff
        .failures
        .iter()
        .any(|f| f.case_id == "unsupported-dark" && f.detail.contains("missing expected baseline"))
    {
        return Err(format!(
            "missing-ref failure did not name unsupported-dark:\n{}",
            missing_diff.report
        ));
    }
    if !missing_artifacts
        .path()
        .join("unsupported-dark")
        .join("actual.png")
        .is_file()
    {
        return Err("missing-ref failure did not write actual.png artifact".into());
    }

    verify_wrong_size_and_manifest_modes(candidate_dir)?;
    verify_focus_ring_and_update_modes(expected_copy.path(), candidate_dir)
}

#[test]
fn focus_ring_geometry_rejects_disconnected_and_solid_shapes() {
    let ring = LIGHT_FOCUS_RING;
    let bg = [0xFF, 0xFF, 0xFF];

    let paint = |img: &mut RgbImage, x: u32, y: u32, color: [u8; 3]| {
        let offset = (y as usize * img.width as usize + x as usize) * 3;
        img.data[offset..offset + 3].copy_from_slice(&color);
    };

    // 1. Disconnected outline: top y=10, bottom y=50, short middle verticals y=25..=34 (gap=15? use y=27..=36 -> gap=17 > 16).
    let mut disconnected =
        RgbImage::new(100, 70, bg.repeat(100 * 70)).unwrap_or_else(|e| unreachable!("{e}"));
    for x in 20..=70 {
        paint(&mut disconnected, x, 10, ring);
        paint(&mut disconnected, x, 50, ring);
    }
    for y in 27..=36 {
        paint(&mut disconnected, 15, y, ring);
        paint(&mut disconnected, 75, y, ring);
    }
    assert!(
        !has_four_edge_focus_ring(&disconnected, ring),
        "disconnected vertical marks far from horizontal edges must not pass as a focus ring"
    );

    // 2. Solid filled swatch rectangle must be rejected (hollow center required).
    let mut solid =
        RgbImage::new(100, 70, bg.repeat(100 * 70)).unwrap_or_else(|e| unreachable!("{e}"));
    for y in 10..=50 {
        for x in 15..=75 {
            paint(&mut solid, x, y, ring);
        }
    }
    assert!(
        !has_four_edge_focus_ring(&solid, ring),
        "solid filled rectangle must not pass as a hollow focus ring"
    );

    // 3. Valid rounded-corner hollow 4-edge focus ring (inset = 6 <= 16) must pass.
    let mut valid =
        RgbImage::new(100, 70, bg.repeat(100 * 70)).unwrap_or_else(|e| unreachable!("{e}"));
    for x in 20..=70 {
        paint(&mut valid, x, 10, ring);
        paint(&mut valid, x, 50, ring);
    }
    for y in 16..=44 {
        paint(&mut valid, 14, y, ring);
        paint(&mut valid, 76, y, ring);
    }
    assert!(
        has_four_edge_focus_ring(&valid, ring),
        "connected rounded-corner 4-edge hollow ring must pass"
    );
}

#[test]
fn png_codec_roundtrip_corruption_and_slint_parity() {
    let width = 73_u32;
    let height = 41_u32;
    let mut data = Vec::with_capacity((width * height * 3) as usize);
    for y in 0..height {
        for x in 0..width {
            let r = u8::try_from((x * 7 + y * 3) % 256).unwrap_or(0);
            let g = u8::try_from((x * 13 + y * 17) % 256).unwrap_or(0);
            let b = u8::try_from((x ^ y) % 256).unwrap_or(0);
            data.extend_from_slice(&[r, g, b]);
        }
    }
    let original = RgbImage::new(width, height, data).unwrap_or_else(|e| unreachable!("{e}"));
    let encoded = encode_png(&original).unwrap_or_else(|e| unreachable!("{e}"));
    let decoded = decode_png(&encoded).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(original, decoded, "PNG encode/decode must be lossless");

    // Verify Slint's own PNG decoder reads the exact same pixels.
    let dir = TempDir::new("png-slint").unwrap_or_else(|e| unreachable!("{e}"));
    let path = dir.path().join("roundtrip.png");
    let _ = write_png(&path, &original).unwrap_or_else(|e| unreachable!("{e}"));
    let slint_img = slint::Image::load_from_path(&path).unwrap_or_else(|e| unreachable!("{e}"));
    let slint_rgb = slint_img
        .to_rgb8()
        .unwrap_or_else(|| unreachable!("slint::Image::to_rgb8 returned None"));
    assert_eq!(slint_rgb.width(), width);
    assert_eq!(slint_rgb.height(), height);
    let slint_rebuilt = RgbImage::from_rgb8_pixels(width, height, slint_rgb.as_slice())
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(original, slint_rebuilt);

    // Verify IHDR-only dimension pre-check matches and rejects oversized dimensions
    // (with a valid CRC so the dimension limit itself is exercised before decompression).
    assert_eq!(
        read_png_dimensions(&path).unwrap_or_else(|e| unreachable!("{e}")),
        (width, height)
    );
    let mut oversized_hdr = encoded[..33].to_vec();
    oversized_hdr[16..20].copy_from_slice(&5_000_u32.to_be_bytes());
    oversized_hdr[20..24].copy_from_slice(&5_000_u32.to_be_bytes());
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in &oversized_hdr[12..29] {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    oversized_hdr[29..33].copy_from_slice(&(!crc).to_be_bytes());
    let dim_err = parse_png_dimensions(&oversized_hdr)
        .err()
        .unwrap_or_else(|| unreachable!("oversized PNG IHDR must fail before decompression"));
    assert!(
        dim_err.contains("invalid image dimensions"),
        "expected dimension-limit rejection, got: {dim_err}"
    );

    // Flip one byte inside IDAT and verify CRC rejection.
    let mut corrupted = encoded.clone();
    let idx = corrupted.len().saturating_sub(20);
    corrupted[idx] ^= 0x01;
    assert!(
        decode_png(&corrupted).is_err(),
        "corrupted PNG byte must fail CRC or zlib validation"
    );
    assert!(
        decode_png(&encoded[..12]).is_err(),
        "truncated PNG must fail decoding"
    );
}

#[test]
fn candidate_generator_refuses_visual_baselines_path() {
    let baseline_dir = committed_linux_baseline_dir();
    let output = run_generate_candidates(&baseline_dir).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        !output.status.success(),
        "candidate generation must refuse writing into visual_baselines"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("visual_baselines"),
        "refusal message should explain visual_baselines guard, got: {stderr}"
    );

    #[cfg(unix)]
    {
        let scratch = TempDir::new("symlink-guard").unwrap_or_else(|e| unreachable!("{e}"));
        let symlink_path = scratch.path().join("alias");
        std::os::unix::fs::symlink(&baseline_dir, &symlink_path)
            .unwrap_or_else(|e| unreachable!("cannot create test symlink: {e}"));
        let nested_nonexistent = symlink_path.join("new-child").join("nested");
        let symlink_out =
            run_generate_candidates(&nested_nonexistent).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            !symlink_out.status.success(),
            "candidate generation must refuse nonexistent child beneath symlink to visual_baselines"
        );
        let symlink_stderr = String::from_utf8_lossy(&symlink_out.stderr);
        assert!(
            symlink_stderr.contains("visual_baselines"),
            "symlink refusal should explain visual_baselines guard, got: {symlink_stderr}"
        );
        assert!(
            !baseline_dir.join("new-child").exists(),
            "refused symlinked write must not create any directory inside visual_baselines"
        );
    }
}

fn verify_active_baseline_if_configured(linux_baselines: &Path, candidates: &Path) {
    let active_baseline_dir = std::env::var_os("SPLOT_STUDIO_VISUAL_BASELINE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            cfg!(all(target_os = "linux", target_arch = "x86_64"))
                .then(|| linux_baselines.to_path_buf())
        });

    let Some(baseline_dir) = active_baseline_dir else {
        return;
    };

    // Validate manifest header + host target upfront, while delegating per-file PNG
    // checks to compare_suite_with_manifest so missing/wrong-size baselines still write
    // all available mismatch artifacts and report.json.
    let target = host_target();
    let manifest = validate_manifest_structure(&baseline_dir, Some(&target)).unwrap_or_else(|e| {
        unreachable!(
            "active baseline directory {} failed manifest/target validation for host target {target}: {e}",
            baseline_dir.display()
        )
    });

    let artifact_parent = std::env::var_os("SPLOT_STUDIO_VISUAL_ARTIFACTS").map_or_else(
        || {
            workspace_root()
                .join("target")
                .join("visual-regression-failures")
        },
        PathBuf::from,
    );
    reject_artifact_dir_in_baselines(&artifact_parent).unwrap_or_else(|e| unreachable!("{e}"));

    // Never remove_dir_all on SPLOT_STUDIO_VISUAL_ARTIFACTS; write mismatches into
    // a fresh per-run subdirectory created only if a failure occurs.
    let run_seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let run_nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let artifact_dir =
        artifact_parent.join(format!("run-{}-{run_seq}-{run_nanos}", std::process::id()));
    if let Err(diff) =
        compare_suite_with_manifest(&baseline_dir, candidates, &artifact_dir, Some(&manifest))
    {
        unreachable!("{}", diff.report);
    }
}

#[test]
fn visual_regression_determinism_baselines_and_golden_check() {
    let linux_baselines = committed_linux_baseline_dir();
    let pre_hashes = directory_sha256_map(&linux_baselines)
        .unwrap_or_else(|e| unreachable!("cannot hash committed baselines: {e}"));
    let _ = validate_manifest_and_files(&linux_baselines, Some("linux-x86_64"))
        .unwrap_or_else(|e| unreachable!("committed linux-x86_64 baseline integrity failed: {e}"));

    // Two clean independent subprocess runs must produce byte-identical PNGs.
    let first_scratch = TempDir::new("run-a").unwrap_or_else(|e| unreachable!("{e}"));
    let second_scratch = TempDir::new("run-b").unwrap_or_else(|e| unreachable!("{e}"));
    let run_a = first_scratch.path().join("candidates");
    let run_b = second_scratch.path().join("candidates");
    for (label, dir) in [("run_a", run_a.as_path()), ("run_b", run_b.as_path())] {
        let out = run_generate_candidates(dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "{label} candidate generation failed ({}):\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Re-running into an already-populated destination must be refused atomically without mutating it.
    let pre_run_a_hashes = directory_sha256_map(&run_a).unwrap_or_else(|e| unreachable!("{e}"));
    let rerun_out = run_generate_candidates(&run_a).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        !rerun_out.status.success(),
        "candidate generation must refuse overwriting an existing destination directory"
    );
    let post_run_a_hashes = directory_sha256_map(&run_a).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        pre_run_a_hashes, post_run_a_hashes,
        "refused rerun must leave existing candidate set completely intact"
    );

    let _ = validate_manifest_and_files(&run_a, None)
        .unwrap_or_else(|e| unreachable!("run_a manifest invalid: {e}"));
    let _ = validate_manifest_and_files(&run_b, None)
        .unwrap_or_else(|e| unreachable!("run_b manifest invalid: {e}"));

    for &(case_id, width, height) in EXPECTED_CASES {
        let file = format!("{case_id}.png");
        let path_a = run_a.join(&file);
        let path_b = run_b.join(&file);
        let bytes_a = fs::read(&path_a).unwrap_or_else(|e| unreachable!("{e}"));
        let bytes_b = fs::read(&path_b).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            bytes_a, bytes_b,
            "non-deterministic PNG output across clean subprocesses for {case_id}"
        );
        let img_a = read_png(&path_a).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((img_a.width, img_a.height), (width, height));

        // Cross-verify against Slint's own PNG decoder on every rendered image.
        let slint_img =
            slint::Image::load_from_path(&path_a).unwrap_or_else(|e| unreachable!("{e}"));
        let slint_rgb = slint_img
            .to_rgb8()
            .unwrap_or_else(|| unreachable!("slint::Image::to_rgb8 returned None for {case_id}"));
        let slint_rebuilt = RgbImage::from_rgb8_pixels(width, height, slint_rgb.as_slice())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            img_a, slint_rebuilt,
            "pure-Rust PNG decoder disagreed with Slint PNG decoder on {case_id}"
        );
    }

    // Canonical golden comparison runs before secondary assertions so any real
    // UI regression (including a removed focus ring) always writes actionable
    // expected/actual/diff PNGs, summary.txt, and report.json into SPLOT_STUDIO_VISUAL_ARTIFACTS.
    verify_active_baseline_if_configured(&linux_baselines, &run_a);

    // Confirm a true 4-edge hollow focus ring renders in both gallery and modal confirm surfaces.
    for (case_id, expected_color) in [
        ("gallery-light", LIGHT_FOCUS_RING),
        ("confirm-light", LIGHT_FOCUS_RING),
        ("gallery-dark", DARK_FOCUS_RING),
        ("confirm-dark", DARK_FOCUS_RING),
    ] {
        let img =
            read_png(&run_a.join(format!("{case_id}.png"))).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            has_four_edge_focus_ring(&img, expected_color),
            "expected visible 4-edge hollow focus ring {expected_color:?} in {case_id}.png"
        );
    }

    // Verify all 5 comparator / failure modes on isolated scratch directories.
    verify_comparator_failure_modes(&run_a)
        .unwrap_or_else(|e| unreachable!("comparator self-check failed: {e}"));

    // Tests must never mutate committed golden baselines.
    let post_hashes = directory_sha256_map(&linux_baselines)
        .unwrap_or_else(|e| unreachable!("cannot re-hash committed baselines: {e}"));
    assert_eq!(
        pre_hashes, post_hashes,
        "visual regression tests must never mutate committed baselines"
    );
}

#[test]
fn manifest_rejects_mismatched_case_bytes() {
    let linux_baselines = committed_linux_baseline_dir();
    let scratch = TempDir::new("manifest-bytes-mismatch").unwrap_or_else(|e| unreachable!("{e}"));
    copy_dir_files(&linux_baselines, scratch.path()).unwrap_or_else(|e| unreachable!("{e}"));

    let manifest_path = scratch.path().join("manifest.json");
    let raw = fs::read_to_string(&manifest_path).unwrap_or_else(|e| unreachable!("{e}"));
    let mut doc: serde_json::Value =
        serde_json::from_str(&raw).unwrap_or_else(|e| unreachable!("{e}"));
    let original_bytes = doc["cases"][0]["bytes"]
        .as_u64()
        .unwrap_or_else(|| unreachable!("expected cases[0].bytes in manifest.json"));
    doc["cases"][0]["bytes"] = serde_json::Value::from(original_bytes.saturating_add(1));
    let tampered = serde_json::to_string_pretty(&doc).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&manifest_path, format!("{tampered}\n")).unwrap_or_else(|e| unreachable!("{e}"));

    let err = validate_manifest_and_files(scratch.path(), Some("linux-x86_64"))
        .err()
        .unwrap_or_else(|| unreachable!("tampered case bytes must fail manifest validation"));
    assert!(
        err.contains("byte length") && err.contains("does not match manifest"),
        "expected explicit byte-length mismatch error, got: {err}"
    );

    let tampered_manifest = validate_manifest_structure(scratch.path(), Some("linux-x86_64"))
        .unwrap_or_else(|e| unreachable!("structure check should parse tampered bytes: {e}"));
    let artifacts = TempDir::new("manifest-bytes-art").unwrap_or_else(|e| unreachable!("{e}"));
    let suite_err = compare_suite_with_manifest(
        scratch.path(),
        &linux_baselines,
        artifacts.path(),
        Some(&tampered_manifest),
    )
    .err()
    .unwrap_or_else(|| unreachable!("compare_single_case must reject mismatched case bytes"));
    assert!(
        suite_err.failures.iter().any(|f| {
            f.detail.contains("byte length") && f.detail.contains("does not match manifest")
        }),
        "expected explicit byte-length mismatch in compare_single_case, got:\n{}",
        suite_err.report
    );
}
