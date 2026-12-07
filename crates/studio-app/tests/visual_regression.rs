// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Deterministic headless visual regression test suite for Splot Studio (DS04).
//!
//! Verifies:
//! 1. Pure-Rust PNG codec lossless roundtrip, corruption rejection, and parity
//!    with Slint's own PNG decoder.
//! 2. Candidate generation refuses to write into `visual_baselines`.
//! 3. Two independent headless subprocess runs (`run_a` and `run_b`) produce
//!    byte-for-byte identical PNGs across all 8 canonical surfaces (gallery,
//!    Encode error/notice, confirmation modal, real-engine Analyze block table;
//!    Light and Dark) with visible focus rings.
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
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use png_codec::{RgbImage, decode_png, encode_png, read_png, sha256_hex, write_png};
use serde::Deserialize;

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
];

const REPRODUCE_CMD: &str = "CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo run --locked -p studio-app --example snapshot -- --generate-candidates target/visual-regression-candidates";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, String> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "splot-visual-test-{label}-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path)
            .map_err(|e| format!("cannot create scratch dir {}: {e}", path.display()))?;
        Ok(Self(path))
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
}

#[derive(Debug)]
struct CaseFailure {
    case_id: String,
    detail: String,
    artifact_subdir: PathBuf,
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
            "missing engine binary at {}; build first with `cargo build --locked -p studio-engine -p studio-app --example snapshot`",
            engine.display()
        ));
    }
    let snapshot = profile
        .join("examples")
        .join(format!("snapshot{}", std::env::consts::EXE_SUFFIX));
    if !snapshot.is_file() {
        return Err(format!(
            "missing snapshot example binary at {}; build first with `cargo build --locked -p studio-engine -p studio-app --example snapshot`",
            snapshot.display()
        ));
    }
    Ok(snapshot)
}

fn run_generate_candidates(out_dir: &Path) -> Result<std::process::Output, String> {
    let exe = snapshot_exe()?;
    Command::new(&exe)
        .arg("--generate-candidates")
        .arg(out_dir)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("SLINT_BACKEND")
        .env_remove("SLINT_SCALE_FACTOR")
        .env_remove("SLINT_STYLE")
        .env_remove("SPLOT_VISUAL_ENV_PINNED")
        .output()
        .map_err(|e| format!("failed to run {}: {e}", exe.display()))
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

fn validate_manifest_and_files(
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
        let actual_sha = sha256_hex(&bytes);
        if actual_sha != case.sha256 {
            return Err(format!(
                "PNG {} SHA-256 {actual_sha} does not match manifest {}",
                png_path.display(),
                case.sha256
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

fn count_rgb(image: &RgbImage, target: [u8; 3]) -> usize {
    image
        .data
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|&&px| px == target)
        .count()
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

fn copy_if_present(src: &Path, dst: &Path) -> Result<(), String> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    fs::copy(src, dst)
        .map(|_| ())
        .map_err(|e| format!("cannot copy {} to {}: {e}", src.display(), dst.display()))
}

fn compare_single_case(
    case_id: &str,
    expected_dir: &Path,
    actual_dir: &Path,
    artifact_dir: &Path,
) -> Option<CaseFailure> {
    let filename = format!("{case_id}.png");
    let expected_path = expected_dir.join(&filename);
    let actual_path = actual_dir.join(&filename);
    let case_artifact_dir = artifact_dir.join(case_id);

    if !expected_path.is_file() {
        if actual_path.is_file() {
            let _ = copy_if_present(&actual_path, &case_artifact_dir.join("actual.png"));
        }
        return Some(CaseFailure {
            case_id: case_id.to_owned(),
            detail: format!("missing expected baseline {}", expected_path.display()),
            artifact_subdir: case_artifact_dir,
        });
    }
    if !actual_path.is_file() {
        let _ = copy_if_present(&expected_path, &case_artifact_dir.join("expected.png"));
        return Some(CaseFailure {
            case_id: case_id.to_owned(),
            detail: format!("missing rendered candidate {}", actual_path.display()),
            artifact_subdir: case_artifact_dir,
        });
    }

    let expected = match read_png(&expected_path) {
        Ok(img) => img,
        Err(err) => {
            let _ = copy_if_present(&actual_path, &case_artifact_dir.join("actual.png"));
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("unreadable expected baseline: {err}"),
                artifact_subdir: case_artifact_dir,
            });
        }
    };
    let actual = match read_png(&actual_path) {
        Ok(img) => img,
        Err(err) => {
            let _ = copy_if_present(&expected_path, &case_artifact_dir.join("expected.png"));
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("unreadable candidate PNG: {err}"),
                artifact_subdir: case_artifact_dir,
            });
        }
    };

    if expected.width != actual.width || expected.height != actual.height {
        let _ = copy_if_present(&expected_path, &case_artifact_dir.join("expected.png"));
        let _ = copy_if_present(&actual_path, &case_artifact_dir.join("actual.png"));
        return Some(CaseFailure {
            case_id: case_id.to_owned(),
            detail: format!(
                "dimension mismatch: expected {}x{}, got {}x{}",
                expected.width, expected.height, actual.width, actual.height
            ),
            artifact_subdir: case_artifact_dir,
        });
    }

    if expected.data == actual.data {
        return None;
    }

    let (diff_img, stats) = match build_diff_image(&expected, &actual) {
        Ok(res) => res,
        Err(err) => {
            return Some(CaseFailure {
                case_id: case_id.to_owned(),
                detail: format!("failed to build diff image: {err}"),
                artifact_subdir: case_artifact_dir,
            });
        }
    };

    let _ = copy_if_present(&expected_path, &case_artifact_dir.join("expected.png"));
    let _ = copy_if_present(&actual_path, &case_artifact_dir.join("actual.png"));
    let _ = write_png(&case_artifact_dir.join("diff.png"), &diff_img);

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
    })
}

fn compare_suite(
    expected_dir: &Path,
    actual_dir: &Path,
    artifact_dir: &Path,
) -> Result<(), SuiteDiff> {
    let failures: Vec<CaseFailure> = EXPECTED_CASES
        .iter()
        .filter_map(|&(case_id, _, _)| {
            compare_single_case(case_id, expected_dir, actual_dir, artifact_dir)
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
        let _ = writeln!(
            report,
            "  - {}: {} (artifacts: {})",
            failure.case_id,
            failure.detail,
            failure.artifact_subdir.display()
        );
    }
    let _ = writeln!(report, "Baseline directory: {}", expected_dir.display());
    let _ = writeln!(report, "Candidate directory: {}", actual_dir.display());
    let _ = writeln!(report, "Reproduce candidates:\n  {REPRODUCE_CMD}");

    let _ = fs::create_dir_all(artifact_dir);
    let _ = fs::write(artifact_dir.join("summary.txt"), &report);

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

    verify_focus_ring_and_update_modes(expected_copy.path(), candidate_dir)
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
}

#[test]
fn visual_regression_determinism_baselines_and_golden_check() {
    let linux_baselines = committed_linux_baseline_dir();
    let pre_hashes = directory_sha256_map(&linux_baselines)
        .unwrap_or_else(|e| unreachable!("cannot hash committed baselines: {e}"));
    let _ = validate_manifest_and_files(&linux_baselines, Some("linux-x86_64"))
        .unwrap_or_else(|e| unreachable!("committed linux-x86_64 baseline integrity failed: {e}"));

    // Two clean independent subprocess runs must produce byte-identical PNGs.
    let run_a = TempDir::new("run-a").unwrap_or_else(|e| unreachable!("{e}"));
    let run_b = TempDir::new("run-b").unwrap_or_else(|e| unreachable!("{e}"));
    for (label, dir) in [("run_a", run_a.path()), ("run_b", run_b.path())] {
        let out = run_generate_candidates(dir).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            out.status.success(),
            "{label} candidate generation failed ({}):\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let _ = validate_manifest_and_files(run_a.path(), None)
        .unwrap_or_else(|e| unreachable!("run_a manifest invalid: {e}"));
    let _ = validate_manifest_and_files(run_b.path(), None)
        .unwrap_or_else(|e| unreachable!("run_b manifest invalid: {e}"));

    for &(case_id, width, height) in EXPECTED_CASES {
        let file = format!("{case_id}.png");
        let path_a = run_a.path().join(&file);
        let path_b = run_b.path().join(&file);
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
    // expected/actual/diff PNGs and summary.txt into SPLOT_STUDIO_VISUAL_ARTIFACTS.
    let active_baseline_dir = std::env::var_os("SPLOT_STUDIO_VISUAL_BASELINE_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            cfg!(all(target_os = "linux", target_arch = "x86_64"))
                .then_some(linux_baselines.clone())
        });

    if let Some(baseline_dir) = active_baseline_dir {
        let artifact_dir = std::env::var_os("SPLOT_STUDIO_VISUAL_ARTIFACTS").map_or_else(
            || {
                workspace_root()
                    .join("target")
                    .join("visual-regression-failures")
            },
            PathBuf::from,
        );
        let _ = fs::remove_dir_all(&artifact_dir);
        if let Err(diff) = compare_suite(&baseline_dir, run_a.path(), &artifact_dir) {
            unreachable!("{}", diff.report);
        }
    }

    // Confirm visible focus rings appear in both gallery and modal confirm surfaces.
    for (case_id, expected_color) in [
        ("gallery-light", LIGHT_FOCUS_RING),
        ("confirm-light", LIGHT_FOCUS_RING),
        ("gallery-dark", DARK_FOCUS_RING),
        ("confirm-dark", DARK_FOCUS_RING),
    ] {
        let img = read_png(&run_a.path().join(format!("{case_id}.png")))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(
            count_rgb(&img, expected_color) > 0,
            "expected visible focus ring {expected_color:?} in {case_id}.png"
        );
    }

    // Verify all 5 comparator / failure modes on isolated scratch directories.
    verify_comparator_failure_modes(run_a.path())
        .unwrap_or_else(|e| unreachable!("comparator self-check failed: {e}"));

    // Tests must never mutate committed golden baselines.
    let post_hashes = directory_sha256_map(&linux_baselines)
        .unwrap_or_else(|e| unreachable!("cannot re-hash committed baselines: {e}"));
    assert_eq!(
        pre_hashes, post_hashes,
        "visual regression tests must never mutate committed baselines"
    );
}
