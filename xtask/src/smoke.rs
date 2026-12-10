// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `cargo xtask smoke [ARCHIVE]`: the package, unpacked and run the way a
//! user's machine would run it.
//!
//! The archive is checked against its `.sha256`, unpacked into a new
//! temporary directory with a non-ASCII name, and checked against
//! `BUILD.json`. Every program then runs with an emptied environment: only
//! the operating system's own directories on `PATH`, a fresh home, no
//! `SPLOT_STUDIO_SYSTEM_FFMPEG`, no Cargo or Rust variables and no library
//! path overrides. The engine must report the bundled `FFmpeg` and this
//! build's protocol, encode an 8-bit and a 10-bit Y4M and an MP4 to IVF and
//! OBU and verify each, and refuse the MP4 until its audio track is
//! acknowledged. The app must report its identity without a display. The
//! start-up libraries of all four executables must be the system's own.
//!
//! A placeholder package (`--ffmpeg-dir`) still runs every step, but its
//! `ffmpeg`/`ffprobe` libraries are reported, not judged.
//!
//! What it does not prove: a clean machine (this one has development tools
//! installed even though the programs cannot see them), a window opening,
//! or another processor or OS version.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::inspect;
use crate::package::{self, Layout, Os, Target};
use crate::run::root;
use crate::sha256;

/// Runs the smoke test on `archive`, or on the one package in
/// `target/package/` for the host target.
pub fn run(archive: Option<PathBuf>) -> Result<(), String> {
    let target = package::host()?;
    let archive = match archive {
        Some(path) => path,
        None => find_archive(target)?,
    };
    println!("\n==> smoke test of {}", archive.display());
    check_checksum(&archive)?;
    let base = std::env::temp_dir().join(format!("splot-studio-smoke-ü-{}", std::process::id()));
    if base.exists() {
        fs::remove_dir_all(&base).map_err(|e| format!("cannot clear {}: {e}", base.display()))?;
    }
    for dir in ["unpacked", "home/tmp", "media ä"] {
        fs::create_dir_all(base.join(dir))
            .map_err(|e| format!("cannot create {}: {e}", base.join(dir).display()))?;
    }
    let result = smoke(target, &archive, &base);
    match &result {
        Ok(()) => {
            let _ = fs::remove_dir_all(&base);
            println!("\nxtask: smoke test passed");
        }
        Err(_) => println!("\nsmoke test files kept in {}", base.display()),
    }
    result
}

fn smoke(target: &Target, archive: &Path, base: &Path) -> Result<(), String> {
    let unpacked = base.join("unpacked");
    unpack(target, archive, &unpacked)?;
    let name = archive
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let folder = unpacked.join(
        name.strip_suffix(&format!(".{}", target.archive_extension()))
            .ok_or("unexpected archive name")?,
    );
    let build = check_files(&folder)?;
    let layout = Layout::of(target, &folder);
    let app = layout.bin.join(target.exe("splot-studio"));
    let engine = layout.bin.join(target.exe("splot-studio-engine"));
    let env = CleanEnv::new(target.os, &base.join("home"));

    identity(target, &env, [&app, &engine], &build, base)?;
    encodes(&env, &engine, base)?;
    vmaf_offline(&env, &engine, Some(&layout), &build, base)?;
    let placeholder = build.pointer("/ffmpeg/placeholder") != Some(&Value::Bool(false));
    binaries(target, &layout, &folder, placeholder)?;
    // After binary/signature checks pass on the intact bundle, mutate the unpacked
    // bundled models in-place (with no env override) to exercise default package lookup failure.
    if build.pointer("/vmaf/available") == Some(&Value::Bool(true)) {
        verify_bundled_vmaf_loss_in_place(&env, &engine, &layout, base)?;
    }
    Ok(())
}

/// Verifies a native installation with the same media and process checks as
/// the archive smoke test. Return output hashes for comparison across builds.
pub fn installed(bin: &Path, manifest: &Path, scratch: &Path, hashes: &Path) -> Result<(), String> {
    let target = package::host()?;
    let absolute = |path: &Path| {
        std::path::absolute(path)
            .map_err(|error| format!("Cannot resolve {}. {error}", path.display()))
    };
    let bin = absolute(bin)?;
    let scratch = absolute(scratch)?;
    fs::create_dir(&scratch).map_err(|e| format!("Cannot create {}: {e}", scratch.display()))?;
    for dir in ["home/tmp", "media ä"] {
        fs::create_dir_all(scratch.join(dir)).map_err(|e| format!("Cannot create {dir}: {e}"))?;
    }
    let build: Value = serde_json::from_slice(
        &fs::read(manifest).map_err(|e| format!("Cannot read {}: {e}", manifest.display()))?,
    )
    .map_err(|e| format!("Cannot parse {}: {e}", manifest.display()))?;
    let app = bin.join(target.exe("splot-studio"));
    let engine = bin.join(target.exe("splot-studio-engine"));
    let env = CleanEnv::new(target.os, &scratch.join("home"));

    identity(target, &env, [&app, &engine], &build, &scratch)?;
    encodes(&env, &engine, &scratch)?;
    vmaf_offline(&env, &engine, None, &build, &scratch)?;
    let mut outputs = std::collections::BTreeMap::new();
    for output in [
        "clip 8-bit ü out.ivf",
        "clip 10-bit ü out.obu",
        "clip ü out.ivf",
        "clip ü out.obu",
    ] {
        outputs.insert(output, sha256::file(&scratch.join("media ä").join(output))?);
    }
    let json = serde_json::to_string_pretty(&outputs).map_err(|e| e.to_string())?;
    fs::write(hashes, json).map_err(|e| format!("Cannot write {}: {e}", hashes.display()))
}

/// Both executables report this build's version, commit and protocol, the
/// engine the bundled `FFmpeg`, and the app a processor that passes.
fn identity(
    target: &Target,
    env: &CleanEnv,
    [app, engine]: [&Path; 2],
    build: &Value,
    base: &Path,
) -> Result<(), String> {
    let field = |key: &str| build.get(key).and_then(Value::as_str).unwrap_or_default();
    let version = field("version").to_owned();
    let commit = format!(
        "{}{}",
        field("commit"),
        if build.get("dirty").and_then(Value::as_bool) == Some(true) {
            "-dirty"
        } else {
            ""
        }
    );
    let protocol = build
        .get("protocol_version")
        .and_then(Value::as_u64)
        .ok_or("BUILD.json has no protocol_version")?;
    let ffmpeg_version = build
        .pointer("/ffmpeg/version")
        .and_then(Value::as_str)
        .ok_or("BUILD.json has no ffmpeg version")?
        .to_owned();
    let shown = env.run(engine, &["--version"], base)?;
    expect(
        &shown,
        &format!("splot-studio-engine {version}\n"),
        "engine version",
    )?;
    expect(
        &shown,
        &format!("protocol version: {protocol}\n"),
        "engine protocol",
    )?;
    expect(
        &shown,
        &format!("media files: FFmpeg {ffmpeg_version} (Bundled, "),
        "engine uses the bundled FFmpeg",
    )?;
    if build.pointer("/vmaf/available") == Some(&Value::Bool(true)) {
        expect(&shown, "vmaf: libvmaf ", "engine links static libvmaf")?;
        expect(
            &shown,
            "4 verified models: vmaf_v0.6.1, vmaf_v0.6.1neg, vmaf_4k_v0.6.1, vmaf_4k_v0.6.1neg",
            "engine verifies all four bundled VMAF models",
        )?;
    } else {
        expect(
            &shown,
            "vmaf: unavailable (",
            "engine truthfully reports unavailable VMAF",
        )?;
    }

    let shown = env.run(app, &["--version"], base)?;
    expect(&shown, &format!("splot-studio {version}\n"), "app version")?;
    expect(&shown, &format!("commit: {commit}\n"), "app commit")?;
    expect(
        &shown,
        &format!("protocol version: {protocol}\n"),
        "app protocol",
    )?;
    if let Some(floor) = target.engine_cpu {
        expect(
            &shown,
            &format!("engine CPU floor: {floor}; checked: "),
            "app CPU floor",
        )?;
        expect(
            &shown,
            "this CPU has all of them",
            "this CPU passes the floor",
        )?;
    }

    Ok(())
}

/// Encodes through the packaged engine: Y4M at both depths and an MP4 to
/// both outputs, after the MP4 is refused without an acknowledgement.
fn encodes(env: &CleanEnv, engine: &Path, base: &Path) -> Result<(), String> {
    let media = base.join("media ä");
    let y4m8 = media.join("clip 8-bit ü.y4m");
    let y4m10 = media.join("clip 10-bit ü.y4m");
    write_y4m(&y4m8, false)?;
    write_y4m(&y4m10, true)?;
    let mp4 = media.join("clip ü.mp4");
    fs::copy(root().join("packaging/smoke/tiny-h264-aac.mp4"), &mp4)
        .map_err(|e| format!("cannot copy the MP4 fixture: {e}"))?;

    let refused = env.output(
        engine,
        &[
            "encode".as_ref(),
            mp4.as_os_str(),
            media.join("refused.ivf").as_os_str(),
        ],
        base,
    )?;
    if refused.0 || !refused.1.contains("failed OmissionsNotAcknowledged") {
        return Err(format!(
            "the MP4 with an audio track was not refused without an acknowledgement:\n{}",
            refused.1
        ));
    }
    println!("ok: MP4 with audio refused until the omission is acknowledged");
    for (source, output, frames, acknowledge) in [
        (&y4m8, "ivf", 4, false),
        (&y4m10, "obu", 4, false),
        (&mp4, "ivf", 6, true),
        (&mp4, "obu", 6, true),
    ] {
        let stem = source
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let destination = media.join(format!("{stem} out.{output}"));
        encode(
            env,
            engine,
            base,
            (source, &destination),
            output,
            frames,
            acknowledge,
        )?;
    }
    let leftovers: Vec<String> = fs::read_dir(&media)
        .map_err(|e| format!("cannot list {}: {e}", media.display()))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.') || n.ends_with(".partial") || n.starts_with("refused"))
        .collect();
    if !leftovers.is_empty() {
        return Err(format!("files left behind: {leftovers:?}"));
    }

    Ok(())
}

/// Offline VMAF qualification under `CleanEnv`: verifies bundled models and
/// notices, runs `measure --metric vmaf --json` with zero dev env vars, and
/// checks corrupt-model refusal while MSE/PSNR and SSIM remain usable.
fn vmaf_offline(
    env: &CleanEnv,
    engine: &Path,
    layout: Option<&Layout>,
    build: &Value,
    base: &Path,
) -> Result<(), String> {
    let clip_a = base.join("media ä").join("clip 8-bit ü out.ivf");
    if build.pointer("/vmaf/available") == Some(&Value::Bool(true)) {
        vmaf_offline_available(env, engine, layout, base, &clip_a)
    } else {
        vmaf_offline_unavailable(env, engine, base, &clip_a)
    }
}

fn vmaf_offline_available(
    env: &CleanEnv,
    engine: &Path,
    layout: Option<&Layout>,
    base: &Path,
    clip_a: &Path,
) -> Result<(), String> {
    if let Some(layout) = layout {
        verify_staged_vmaf_assets(layout)?;
    }
    let (ok, text) = env.output_offline(
        engine,
        &[
            "measure".as_ref(),
            clip_a.as_os_str(),
            clip_a.as_os_str(),
            "--metric".as_ref(),
            "vmaf".as_ref(),
            "--json".as_ref(),
        ],
        base,
    )?;
    if !ok {
        return Err(format!("offline packaged VMAF measure failed:\n{text}"));
    }
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|e| format!("offline packaged VMAF JSON parse failed: {e}\n{text}"))?;
    if parsed.pointer("/status").and_then(Value::as_str) != Some("complete") {
        return Err(format!("offline packaged VMAF did not complete:\n{text}"));
    }
    let sha = parsed
        .pointer("/result/measurement/identity/vmaf_runtime/model_sha256")
        .and_then(Value::as_str);
    if sha != Some("5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3") {
        return Err(format!(
            "offline packaged VMAF model SHA-256 mismatch: {sha:?}"
        ));
    }
    let mean = parsed
        .pointer("/result/measurement/vmaf/mean")
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing pooled VMAF mean in:\n{text}"))?;
    if !(95.0..=100.0).contains(&mean) {
        return Err(format!(
            "unexpected identical-clip VMAF mean {mean} (expected >= 95.0)"
        ));
    }
    println!("ok: offline packaged VMAF v0.6.1 scored {mean:.4} with verified SHA-256");
    verify_reference_vector_vmaf(env, engine, base)?;
    verify_moved_and_corrupt_vmaf_models(env, engine, base, clip_a)
}

fn encode_reference_yuv(
    env: &CleanEnv,
    engine: &Path,
    base: &Path,
    fixtures: &Path,
    yuv: &str,
    bit_depth: u64,
    stem: &str,
) -> Result<PathBuf, String> {
    let raw =
        fs::read(fixtures.join(yuv)).map_err(|e| format!("cannot read fixture {yuv}: {e}"))?;
    let sample_bytes = if bit_depth == 10 { 2 } else { 1 };
    let frame_bytes = 64 * 48 * 3 / 2 * sample_bytes;
    if raw.len() != 4 * frame_bytes {
        return Err(format!("unexpected byte length for {yuv}"));
    }
    let media = base.join("media ä");
    let y4m = media.join(format!("{stem}.y4m"));
    let colour = if bit_depth == 10 {
        "C420p10"
    } else {
        "C420jpeg"
    };
    let mut buf = Vec::with_capacity(64 + raw.len() + 24);
    buf.extend_from_slice(format!("YUV4MPEG2 W64 H48 F24:1 Ip A1:1 {colour}\n").as_bytes());
    for chunk in raw.chunks_exact(frame_bytes) {
        buf.extend_from_slice(b"FRAME\n");
        buf.extend_from_slice(chunk);
    }
    fs::write(&y4m, buf).map_err(|e| format!("cannot write {}: {e}", y4m.display()))?;
    let ivf = media.join(format!("{stem}.ivf"));
    let (ok, out) = env.output_offline(
        engine,
        &[
            "encode".as_ref(),
            y4m.as_os_str(),
            ivf.as_os_str(),
            "--preset".as_ref(),
            "10".as_ref(),
            "--option".as_ref(),
            "rate_control".as_ref(),
            r#"{"mode":"constant_qp","qp":0}"#.as_ref(),
        ],
        base,
    )?;
    if !ok {
        return Err(format!("lossless encode of {yuv} failed:\n{out}"));
    }
    Ok(ivf)
}

const REQUIRED_VMAF_REFERENCE_CASES: &[&str] = &[
    "identity-8bit-vmaf_v0.6.1",
    "identity-8bit-vmaf_v0.6.1neg",
    "blurred-edge-8bit-vmaf_v0.6.1",
    "blurred-edge-8bit-vmaf_v0.6.1neg",
    "ringing-8bit-vmaf_v0.6.1",
    "ringing-8bit-vmaf_v0.6.1neg",
    "one-bad-frame-8bit-vmaf_v0.6.1",
    "one-bad-frame-8bit-vmaf_v0.6.1neg",
    "identity-10bit-vmaf_v0.6.1",
    "identity-10bit-vmaf_v0.6.1neg",
    "blurred-edge-10bit-vmaf_v0.6.1",
    "blurred-edge-10bit-vmaf_v0.6.1neg",
    "ringing-10bit-vmaf_v0.6.1",
    "ringing-10bit-vmaf_v0.6.1neg",
    "one-bad-frame-10bit-vmaf_v0.6.1",
    "one-bad-frame-10bit-vmaf_v0.6.1neg",
];

fn verify_reference_vector_vmaf(env: &CleanEnv, engine: &Path, base: &Path) -> Result<(), String> {
    let fixtures = root().join("tests/fixtures/c04-vmaf-reference");
    let manifest_bytes = fs::read(fixtures.join("manifest.json"))
        .map_err(|e| format!("cannot read c04-vmaf-reference manifest: {e}"))?;
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| format!("cannot parse c04-vmaf-reference manifest: {e}"))?;
    let tol_8 = manifest
        .pointer("/tolerances/cross_isa_simd_8bit_abs_max")
        .and_then(Value::as_f64)
        .ok_or("missing cross_isa_simd_8bit_abs_max in c04-vmaf-reference manifest")?;
    let tol_10 = manifest
        .pointer("/tolerances/cross_isa_simd_10bit_abs_max")
        .and_then(Value::as_f64)
        .ok_or("missing cross_isa_simd_10bit_abs_max in c04-vmaf-reference manifest")?;
    let cases = manifest["reference_cases"]
        .as_array()
        .ok_or("missing reference_cases in c04-vmaf-reference manifest")?;
    for &required_id in REQUIRED_VMAF_REFERENCE_CASES {
        if !cases
            .iter()
            .any(|case| case["id"].as_str() == Some(required_id))
        {
            return Err(format!(
                "c04-vmaf-reference manifest is missing required case {required_id}"
            ));
        }
    }

    let mut encoded: std::collections::BTreeMap<String, PathBuf> =
        std::collections::BTreeMap::new();
    for case in cases {
        let id = case["id"].as_str().ok_or("missing case id")?;
        let bit_depth = case["bit_depth"].as_u64().ok_or("missing bit_depth")?;
        let model = case["model"].as_str().ok_or("missing model")?;
        let expected_sha = case["model_sha256"]
            .as_str()
            .ok_or("missing model_sha256")?;
        let ref_yuv = case["reference"].as_str().ok_or("missing reference")?;
        let dist_yuv = case["distorted"].as_str().ok_or("missing distorted")?;
        for yuv in [ref_yuv, dist_yuv] {
            if !encoded.contains_key(yuv) {
                let stem = format!("c04-{}", yuv.trim_end_matches(".yuv"));
                let ivf =
                    encode_reference_yuv(env, engine, base, &fixtures, yuv, bit_depth, &stem)?;
                encoded.insert(yuv.to_owned(), ivf);
            }
        }
        let tol = if bit_depth == 10 { tol_10 } else { tol_8 };
        verify_reference_case(
            env,
            engine,
            base,
            id,
            model,
            expected_sha,
            (&encoded[ref_yuv], &encoded[dist_yuv]),
            case,
            tol,
        )?;
    }
    let mode = if env.network_isolated() {
        "offline (network-denied)"
    } else {
        "clean-environment (network isolation not enforced by host)"
    };
    println!(
        "ok: {mode} packaged #290 reference suite passed all {} cases (8-bit and 10-bit)",
        cases.len()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_reference_case(
    env: &CleanEnv,
    engine: &Path,
    base: &Path,
    id: &str,
    model: &str,
    expected_sha: &str,
    (ref_ivf, dist_ivf): (&Path, &Path),
    case: &Value,
    tol: f64,
) -> Result<(), String> {
    let (ok, text) = env.output_offline(
        engine,
        &[
            "measure".as_ref(),
            ref_ivf.as_os_str(),
            dist_ivf.as_os_str(),
            "--metric".as_ref(),
            model.as_ref(),
            "--json".as_ref(),
        ],
        base,
    )?;
    if !ok {
        return Err(format!("offline #290 case {id} failed:\n{text}"));
    }
    let parsed: Value = serde_json::from_str(&text)
        .map_err(|e| format!("offline #290 case {id} JSON parse failed: {e}\n{text}"))?;
    let got_sha = parsed
        .pointer("/result/measurement/identity/vmaf_runtime/model_sha256")
        .and_then(Value::as_str);
    if got_sha != Some(expected_sha) {
        return Err(format!(
            "offline #290 case {id} model_sha256 {got_sha:?} != {expected_sha}"
        ));
    }
    for pool in ["mean", "harmonic_mean", "min", "max"] {
        let got = parsed
            .pointer(&format!("/result/measurement/vmaf/{pool}"))
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("missing {pool} in case {id}"))?;
        let want = case
            .pointer(&format!("/scalar_reference/pooled/{pool}"))
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("missing expected {pool} in case {id}"))?;
        if (got - want).abs() > tol {
            return Err(format!(
                "offline #290 case {id} {pool} {got} diverged from {want} (tol {tol})"
            ));
        }
    }
    let got_rows = parsed
        .pointer("/result/rows")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing rows in case {id}"))?;
    let want_frames = case
        .pointer("/scalar_reference/per_frame")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing per_frame in case {id}"))?;
    if got_rows.len() != want_frames.len() {
        return Err(format!(
            "offline #290 case {id} frame count {} != {}",
            got_rows.len(),
            want_frames.len()
        ));
    }
    for (row, exp) in got_rows.iter().zip(want_frames) {
        let got = row["vmaf"]
            .as_f64()
            .ok_or_else(|| format!("missing frame vmaf in case {id}"))?;
        let want = exp
            .as_f64()
            .ok_or_else(|| format!("missing expected frame vmaf in case {id}"))?;
        if (got - want).abs() > tol {
            return Err(format!(
                "offline #290 case {id} frame VMAF {got} diverged from {want} (tol {tol})"
            ));
        }
    }
    Ok(())
}

fn verify_staged_vmaf_assets(layout: &Layout) -> Result<(), String> {
    let vmaf_root = layout.resources.join("vmaf");
    for required in [
        "MANIFEST.json",
        "models/vmaf_v0.6.1.json",
        "models/vmaf_v0.6.1neg.json",
        "models/vmaf_4k_v0.6.1.json",
        "models/vmaf_4k_v0.6.1neg.json",
        "licenses/SOURCE.md",
        "licenses/vmaf/LICENSE",
        "licenses/vmaf/THIRD-PARTY.txt",
    ] {
        let path = vmaf_root.join(required);
        if !path.is_file() {
            return Err(format!("missing staged VMAF asset {}", path.display()));
        }
    }
    println!("ok: staged VMAF models, manifest and notices are complete");
    Ok(())
}

fn verify_vmaf_refusal_output(
    env: &CleanEnv,
    engine: &Path,
    base: &Path,
    clip_a: &Path,
    expected_code: &str,
    expected_diagnostic: &str,
    label: &str,
) -> Result<(), String> {
    let (vmaf_ok, vmaf_out) = env.output_offline(
        engine,
        &[
            "measure".as_ref(),
            clip_a.as_os_str(),
            clip_a.as_os_str(),
            "--metric".as_ref(),
            "vmaf".as_ref(),
            "--json".as_ref(),
        ],
        base,
    )?;
    if vmaf_ok {
        return Err(format!("{label} VMAF model was not refused:\n{vmaf_out}"));
    }
    let json_start = vmaf_out
        .find('{')
        .ok_or_else(|| format!("{label} VMAF refusal produced no JSON:\n{vmaf_out}"))?;
    let json_end = vmaf_out
        .rfind('}')
        .ok_or_else(|| format!("{label} VMAF refusal produced incomplete JSON:\n{vmaf_out}"))?;
    let parsed: Value = serde_json::from_str(&vmaf_out[json_start..=json_end])
        .map_err(|e| format!("{label} VMAF refusal JSON parse failed: {e}\n{vmaf_out}"))?;
    let got_code = parsed
        .pointer("/result/measurement/end/code")
        .and_then(Value::as_str);
    let measured = parsed
        .pointer("/result/measurement/measured")
        .and_then(Value::as_u64);
    if got_code != Some(expected_code)
        || measured != Some(0)
        || !vmaf_out.contains(expected_diagnostic)
    {
        return Err(format!(
            "{label} VMAF refusal had code={got_code:?} measured={measured:?}, want {expected_code:?}/0 with {expected_diagnostic:?}:\n{vmaf_out}"
        ));
    }
    for (name, extra_args) in [("MSE/PSNR", &[][..]), ("SSIM", &["--metric", "ssim"][..])] {
        let mut args: Vec<&std::ffi::OsStr> = vec![
            "measure".as_ref(),
            clip_a.as_os_str(),
            clip_a.as_os_str(),
            "--json".as_ref(),
        ];
        args.extend(extra_args.iter().map(std::ffi::OsStr::new));
        let (ok, out) = env.output_offline(engine, &args, base)?;
        if !ok {
            return Err(format!("{name} failed under {label} VMAF test:\n{out}"));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_vmaf_override_refusal(
    env: &CleanEnv,
    engine: &Path,
    base: &Path,
    clip_a: &Path,
    models_dir: &Path,
    expected_code: &str,
    expected_diagnostic: &str,
    label: &str,
) -> Result<(), String> {
    let mut override_env = env.clone();
    override_env.vars.push((
        "SPLOT_STUDIO_VMAF_MODELS_DIR".to_owned(),
        models_dir.display().to_string(),
    ));
    verify_vmaf_refusal_output(
        &override_env,
        engine,
        base,
        clip_a,
        expected_code,
        expected_diagnostic,
        label,
    )
}

fn verify_bundled_vmaf_loss_in_place(
    env: &CleanEnv,
    engine: &Path,
    layout: &Layout,
    base: &Path,
) -> Result<(), String> {
    let clip_a = base.join("media ä").join("clip 8-bit ü out.ivf");
    let bundled_model = layout.resources.join("vmaf/models/vmaf_v0.6.1.json");
    let relocated = base.join("relocated-vmaf_v0.6.1.json");
    fs::rename(&bundled_model, &relocated)
        .map_err(|e| format!("cannot move bundled model {}: {e}", bundled_model.display()))?;
    verify_vmaf_refusal_output(
        env,
        engine,
        base,
        &clip_a,
        "missing",
        "is missing.",
        "bundled-moved",
    )?;
    fs::write(&bundled_model, b"{\"corrupt\":true}").map_err(|e| {
        format!(
            "cannot corrupt bundled model {}: {e}",
            bundled_model.display()
        )
    })?;
    verify_vmaf_refusal_output(
        env,
        engine,
        base,
        &clip_a,
        "unsupported",
        "failed SHA-256 verification",
        "bundled-corrupt",
    )?;
    println!(
        "ok: default bundled lookup path refused moved and corrupt VMAF models while MSE/PSNR and SSIM remained usable"
    );
    Ok(())
}

fn verify_moved_and_corrupt_vmaf_models(
    env: &CleanEnv,
    engine: &Path,
    base: &Path,
    clip_a: &Path,
) -> Result<(), String> {
    let moved_dir = base.join("moved-vmaf-models");
    fs::create_dir_all(&moved_dir)
        .map_err(|e| format!("cannot create {}: {e}", moved_dir.display()))?;
    verify_vmaf_override_refusal(
        env,
        engine,
        base,
        clip_a,
        &moved_dir,
        "missing",
        "is missing.",
        "moved",
    )?;

    let corrupt_dir = base.join("corrupt-vmaf-models");
    fs::create_dir_all(&corrupt_dir)
        .map_err(|e| format!("cannot create {}: {e}", corrupt_dir.display()))?;
    fs::write(corrupt_dir.join("vmaf_v0.6.1.json"), b"{\"corrupt\":true}")
        .map_err(|e| format!("cannot write corrupt model: {e}"))?;
    verify_vmaf_override_refusal(
        env,
        engine,
        base,
        clip_a,
        &corrupt_dir,
        "unsupported",
        "failed SHA-256 verification",
        "corrupt",
    )?;
    println!(
        "ok: moved and corrupt VMAF models refused with typed diagnostics while MSE/PSNR and SSIM remained usable"
    );
    Ok(())
}

fn vmaf_offline_unavailable(
    env: &CleanEnv,
    engine: &Path,
    base: &Path,
    clip_a: &Path,
) -> Result<(), String> {
    verify_vmaf_refusal_output(
        env,
        engine,
        base,
        clip_a,
        "unsupported",
        "VMAF runtime is not linked",
        "unavailable-lane",
    )?;
    println!(
        "ok: non-VMAF package truthfully refuses VMAF with typed diagnostic while MSE/PSNR and SSIM remain usable"
    );
    Ok(())
}

/// The start-up libraries of all four executables, the Windows subsystems
/// and the macOS signature.
fn binaries(
    target: &Target,
    layout: &Layout,
    folder: &Path,
    placeholder: bool,
) -> Result<(), String> {
    for (dir, name, extra) in [
        (&layout.bin, "splot-studio", &["libfontconfig.so.1"][..]),
        (&layout.bin, "splot-studio-engine", &[]),
        (&layout.tools, "ffmpeg", &[]),
        (&layout.tools, "ffprobe", &[]),
    ] {
        let linked = match inspect::linked(target.os, &dir.join(target.exe(name)), extra) {
            Ok(linked) => linked,
            Err(problem) if placeholder && matches!(name, "ffmpeg" | "ffprobe") => {
                println!("NOT CHECKED (placeholder FFmpeg): {problem}");
                continue;
            }
            Err(problem) => return Err(problem),
        };
        println!(
            "ok: {name} loads only system libraries: {}{}",
            linked.libraries.join(", "),
            linked
                .glibc
                .map_or(String::new(), |v| format!(" (glibc {v} or newer)"))
        );
    }
    match target.os {
        Os::Windows => {
            for (name, want, want_icon, label) in [
                ("splot-studio", 2, true, "window (no console)"),
                ("splot-studio-engine", 3, false, "console"),
            ] {
                let path = layout.bin.join(target.exe(name));
                let bytes =
                    fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
                let got = inspect::pe_subsystem(&bytes);
                if got != Some(want) {
                    return Err(format!(
                        "{name}: PE subsystem {got:?}, want {want} ({label})"
                    ));
                }
                println!("ok: {name} is a {label} program");
                let has_icon = inspect::pe_has_icon(&bytes);
                if has_icon != want_icon {
                    return Err(format!(
                        "{name}: embedded PE icon resource is {has_icon}, want {want_icon}"
                    ));
                }
                if want_icon {
                    println!("ok: {name} embeds an application icon resource");
                }
            }
        }
        Os::Macos => {
            let app = folder.join(package::MAC_APP);
            let icon = app.join("Contents/Resources/AppIcon.icns");
            let icon_bytes =
                fs::read(&icon).map_err(|e| format!("cannot read {}: {e}", icon.display()))?;
            if !icon_bytes.starts_with(b"icns") {
                return Err(format!("{} is not an icns file", icon.display()));
            }
            let plist_path = app.join("Contents/Info.plist");
            let plist = fs::read_to_string(&plist_path)
                .map_err(|e| format!("cannot read {}: {e}", plist_path.display()))?;
            if inspect::plist_string(&plist, "CFBundleIconFile") != Some("AppIcon") {
                return Err(format!(
                    "{} does not declare CFBundleIconFile AppIcon",
                    plist_path.display()
                ));
            }
            println!("ok: the bundle carries AppIcon.icns and declares CFBundleIconFile");
            let status = Command::new("codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&app)
                .status()
                .map_err(|e| format!("cannot run codesign: {e}"))?;
            if !status.success() {
                return Err(format!("codesign --verify failed for {}", app.display()));
            }
            println!("ok: the bundle's ad-hoc signature verifies");
        }
        Os::Linux => {}
    }
    Ok(())
}

/// One encode through the packaged engine, verified.
fn encode(
    env: &CleanEnv,
    engine: &Path,
    cwd: &Path,
    (source, destination): (&Path, &Path),
    output: &str,
    frames: u32,
    acknowledge: bool,
) -> Result<(), String> {
    let mut args = vec![
        "encode".as_ref(),
        source.as_os_str(),
        destination.as_os_str(),
        "--output".as_ref(),
        output.as_ref(),
        "--preset".as_ref(),
        "10".as_ref(),
        "--crf".as_ref(),
        "40".as_ref(),
    ];
    if acknowledge {
        args.push("--acknowledge-omissions".as_ref());
    }
    let (ok, text) = env.output(engine, &args, cwd)?;
    let what = format!(
        "{} -> {output}",
        source.file_name().unwrap_or_default().to_string_lossy()
    );
    if !ok || text.contains("FAILED") {
        return Err(format!("{what} failed:\n{text}"));
    }
    if source.extension().is_some_and(|e| e == "mp4") {
        expect(&text, "(Bundled)", "MP4 decoded by the bundled FFmpeg")?;
    }
    for check in ["check Structure: passed", "check SplotDecode: passed"] {
        expect(&text, check, &what)?;
    }
    let bytes: u64 = text
        .lines()
        .find_map(|l| {
            let rest = l.split("completed frames=").nth(1)?;
            let (got, rest) = rest.split_once(' ')?;
            (got == frames.to_string()).then_some(())?;
            rest.strip_prefix("bytes=")?.split(' ').next()?.parse().ok()
        })
        .ok_or_else(|| format!("{what}: no completion with {frames} frames:\n{text}"))?;
    let written = fs::read(destination)
        .map_err(|e| format!("{what}: cannot read {}: {e}", destination.display()))?;
    if written.len() as u64 != bytes || written.is_empty() {
        return Err(format!(
            "{what}: the file has {} bytes, the engine reported {bytes}",
            written.len()
        ));
    }
    if output == "ivf" && !written.starts_with(b"DKIF") {
        return Err(format!("{what}: not an IVF file"));
    }
    println!("ok: {what}: {frames} frames, {bytes} bytes, structure and Splot decode passed");
    Ok(())
}

fn expect(text: &str, wanted: &str, what: &str) -> Result<(), String> {
    if text.contains(wanted) {
        Ok(())
    } else {
        Err(format!("{what}: expected {wanted:?} in:\n{text}"))
    }
}

fn find_archive(target: &Target) -> Result<PathBuf, String> {
    let dir = root().join("target/package");
    let suffix = format!("-{}.{}", target.name, target.archive_extension());
    let mut found: Vec<PathBuf> = fs::read_dir(&dir)
        .map_err(|e| {
            format!(
                "cannot list {}: {e}; run cargo xtask package",
                dir.display()
            )
        })?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .is_some_and(|n| n.starts_with("splot-studio-") && n.ends_with(&suffix))
        })
        .collect();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!(
            "no package in {}; run cargo xtask package",
            dir.display()
        )),
        _ => Err(format!(
            "several packages in {}; name one: cargo xtask smoke <archive>",
            dir.display()
        )),
    }
}

fn check_checksum(archive: &Path) -> Result<(), String> {
    let mut sums = archive.as_os_str().to_owned();
    sums.push(".sha256");
    let sums = PathBuf::from(sums);
    let text =
        fs::read_to_string(&sums).map_err(|e| format!("cannot read {}: {e}", sums.display()))?;
    let wanted = text.split_whitespace().next().unwrap_or_default();
    let got = sha256::file(archive)?;
    if got == wanted {
        println!("ok: SHA-256 matches {}", sums.display());
        Ok(())
    } else {
        Err(format!(
            "{} has SHA-256 {got}, {} says {wanted}",
            archive.display(),
            sums.display()
        ))
    }
}

fn unpack(target: &Target, archive: &Path, into: &Path) -> Result<(), String> {
    let mut command = match target.os {
        Os::Linux => {
            let mut c = Command::new("tar");
            c.arg("-xzf").arg(archive).arg("-C").arg(into);
            c
        }
        Os::Macos => {
            let mut c = Command::new("ditto");
            c.args(["-x", "-k"]).arg(archive).arg(into);
            c
        }
        Os::Windows => {
            let mut c = Command::new(package::system_tar());
            c.arg("-xf").arg(archive).arg("-C").arg(into);
            c
        }
    };
    let status = command
        .status()
        .map_err(|e| format!("cannot start the unpacker: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("unpacking exited with {status}"))
    }
}

/// Every file `BUILD.json` lists has its recorded hash, and no other file
/// is present.
pub fn check_files(folder: &Path) -> Result<Value, String> {
    let path = folder.join("BUILD.json");
    let text =
        fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let build: Value =
        serde_json::from_str(&text).map_err(|e| format!("BUILD.json is not JSON: {e}"))?;
    let listed = build
        .get("files")
        .and_then(Value::as_object)
        .ok_or("BUILD.json lists no files")?;
    let mut present = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in
            fs::read_dir(&dir).map_err(|e| format!("cannot list {}: {e}", dir.display()))?
        {
            let entry = entry.map_err(|e| format!("cannot list {}: {e}", dir.display()))?;
            if entry.path().is_dir() {
                stack.push(entry.path());
            } else {
                present.push(package::relative(folder, &entry.path()));
            }
        }
    }
    let mut problems = Vec::new();
    for file in &present {
        if file == "BUILD.json" {
            continue;
        }
        match listed.get(file).and_then(Value::as_str) {
            None => problems.push(format!("{file} is not in BUILD.json")),
            Some(hash) if sha256::file(&folder.join(file))? != hash => {
                problems.push(format!("{file} does not match its BUILD.json hash"));
            }
            Some(_) => {}
        }
    }
    for file in listed.keys() {
        if !present.contains(file) {
            problems.push(format!("{file} is missing"));
        }
    }
    if problems.is_empty() {
        println!("ok: {} files match BUILD.json", listed.len());
        Ok(build)
    } else {
        Err(problems.join("; "))
    }
}

/// An environment with nothing from the developer's: the OS's own `PATH`
/// directories, a fresh home and temporary directory, nothing else.
#[derive(Clone)]
pub struct CleanEnv {
    os: Os,
    vars: Vec<(String, String)>,
}

impl CleanEnv {
    pub fn new(os: Os, home: &Path) -> Self {
        let home_text = home.display().to_string();
        let tmp = home.join("tmp").display().to_string();
        let mut vars = vec![("HOME".to_owned(), home_text.clone())];
        match os {
            Os::Linux => {
                vars.push(("PATH".into(), "/usr/bin:/bin".into()));
                vars.push(("TMPDIR".into(), tmp));
                vars.push(("LANG".into(), "C.UTF-8".into()));
            }
            Os::Macos => {
                vars.push(("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into()));
                vars.push(("TMPDIR".into(), tmp));
            }
            Os::Windows => {
                let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                vars.push((
                    "PATH".into(),
                    format!("{system}\\System32;{system};{system}\\System32\\Wbem"),
                ));
                for key in ["SystemRoot", "SystemDrive", "windir", "ComSpec", "PATHEXT"] {
                    if let Ok(value) = std::env::var(key) {
                        vars.push((key.to_owned(), value));
                    }
                }
                vars.push(("TEMP".into(), tmp.clone()));
                vars.push(("TMP".into(), tmp));
                vars.push(("USERPROFILE".into(), home_text.clone()));
                vars.push((
                    "LOCALAPPDATA".into(),
                    format!("{home_text}\\AppData\\Local"),
                ));
                vars.push(("APPDATA".into(), format!("{home_text}\\AppData\\Roaming")));
            }
        }
        Self { os, vars }
    }

    /// Whether this host enforces kernel-level network denial during offline smoke checks.
    fn network_isolated(&self) -> bool {
        self.os == Os::Macos && Path::new("/usr/bin/sandbox-exec").is_file()
    }

    /// Runs `program` with kernel networking denied on macOS (`sandbox-exec`),
    /// and under `CleanEnv` on all targets.
    fn output_offline(
        &self,
        program: &Path,
        args: &[&std::ffi::OsStr],
        cwd: &Path,
    ) -> Result<(bool, String), String> {
        let mut command = if self.network_isolated() {
            let mut c = Command::new("/usr/bin/sandbox-exec");
            c.args(["-p", "(version 1)(allow default)(deny network*)"])
                .arg(program)
                .args(args);
            c
        } else {
            let mut c = Command::new(program);
            c.args(args);
            c
        };
        let output = command
            .env_clear()
            .envs(self.vars.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .output()
            .map_err(|e| format!("cannot start {}: {e}", program.display()))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok((output.status.success(), text))
    }

    /// Runs `program` and returns (success, stdout and stderr).
    fn output(
        &self,
        program: &Path,
        args: &[&std::ffi::OsStr],
        cwd: &Path,
    ) -> Result<(bool, String), String> {
        let output = Command::new(program)
            .args(args)
            .env_clear()
            .envs(self.vars.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .output()
            .map_err(|e| format!("cannot start {}: {e}", program.display()))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok((output.status.success(), text))
    }

    /// Runs `program` and returns its output; failure is an error.
    pub fn run(&self, program: &Path, args: &[&str], cwd: &Path) -> Result<String, String> {
        let args: Vec<&std::ffi::OsStr> = args.iter().map(std::convert::AsRef::as_ref).collect();
        let (ok, text) = self.output(program, &args, cwd)?;
        print!("{text}");
        if ok {
            Ok(text)
        } else {
            Err(format!("{} failed:\n{text}", program.display()))
        }
    }
}

/// A 64x64, four-frame, 30 fps 4:2:0 Y4M with a moving gradient in limited
/// range, 8-bit or 10-bit (little-endian samples).
fn write_y4m(path: &Path, ten_bit: bool) -> Result<(), String> {
    const SIZE: u16 = 64;
    let colour = if ten_bit { "420p10" } else { "420jpeg" };
    let mut data = format!("YUV4MPEG2 W{SIZE} H{SIZE} F30:1 Ip A1:1 C{colour}\n").into_bytes();
    let sample = |data: &mut Vec<u8>, value: u16| {
        if ten_bit {
            data.extend_from_slice(&value.to_le_bytes());
        } else {
            data.push(u8::try_from(value).unwrap_or(u8::MAX));
        }
    };
    for frame in 0..4_u16 {
        data.extend_from_slice(b"FRAME\n");
        for y in 0..SIZE {
            for x in 0..SIZE {
                let ramp = (x + 2 * y + 8 * frame) % 200;
                sample(&mut data, if ten_bit { 64 + ramp * 4 } else { 16 + ramp });
            }
        }
        for _ in 0..2 * (SIZE / 2) * (SIZE / 2) {
            sample(&mut data, if ten_bit { 512 } else { 128 });
        }
    }
    let mut file =
        fs::File::create_new(path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(&data)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}
