// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Splot Studio development automation: `cargo xtask ci [--fast]`, `cargo xtask doctor`,
//! `cargo xtask run [--release]`, `cargo xtask package`, `cargo xtask smoke` and
//! `cargo xtask engine-identity`.
//!
//! Every step runs a real command, stops at the first failure, and says which
//! command failed. Nothing here downloads or modifies the machine.

mod checks;
mod doctor;
mod identity;
mod inspect;
mod managed_package;
mod notices;
mod package;
mod release;
#[path = "../../packaging/release_contract.rs"]
mod release_contract;
mod release_inputs;
mod run;
mod sha256;
mod smoke;
mod ui_guard;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
usage:
    cargo xtask ci            full gate: fmt, repo checks, clippy, all tests, doc tests
    cargo xtask ci --fast     fmt, repo/UI checks, clippy, unit tests + fast UI behavioral & visual regression tests
    cargo xtask doctor        check the toolchain and native build prerequisites
    cargo xtask run           build the app and its engine together, then start the app
    cargo xtask run --release the same, optimized (encoding is far faster)
    cargo xtask package [--ffmpeg-dir DIR] [--smoke]
                              unsigned test package for this machine's target in
                              target/package/; FFmpeg from native/ffmpeg/out/<target>/,
                              or DIR for a placeholder package that must not be shipped;
                              --smoke runs the smoke test on it afterwards
    cargo xtask managed-package [--stage DIR] [--signed]
                              build and verify a native managed package and feed;
                              DIR is an unpacked raw package for this checkout;
                              use --signed only in the protected release job
    cargo xtask managed-package --stage DIR --release
                              build with production update verification keys
                              without a platform certificate
    cargo xtask release-contract [--lane NAME | --target TRIPLE | --all-targets]
                              [--tag TAG [--previous-stable TAG]]
                              check the stable version and print the release contract
                              --lane checks this host. --target selects any supported target.
                              --all-targets prints a JSON array of release lanes.
    cargo xtask release-inputs [--check]
                              update or check the committed product input manifest
    cargo xtask smoke [ARCHIVE] unpack a package and run it with a clean environment
    cargo xtask installed-smoke BIN_DIR BUILD_JSON SCRATCH HASHES_JSON
                               test an installed app and engine against BUILD.json
    cargo xtask engine-identity build the engine portable and at the release CPU floor
                              (x86-64 only), encode the same sources with both and
                              require identical output
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["ci"] => ci(false),
        ["ci", "--fast"] => ci(true),
        ["doctor"] => doctor::run(),
        ["run"] => run_app(false),
        ["run", "--release"] => run_app(true),
        ["package", rest @ ..] => {
            let Some((ffmpeg_dir, smoke)) = package_options(rest) else {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            };
            package::run(ffmpeg_dir).and_then(|built| {
                if smoke {
                    smoke::run(Some(built.archive))
                } else {
                    Ok(())
                }
            })
        }
        ["managed-package", rest @ ..] => managed_package::run(rest),
        ["release-contract", rest @ ..] => release::run(rest),
        ["release-inputs"] => release_inputs::generate(),
        ["release-inputs", "--check"] => {
            run::cargo_metadata().and_then(|metadata| release_inputs::check(&metadata))
        }
        ["smoke"] => smoke::run(None),
        ["smoke", archive] => smoke::run(Some(PathBuf::from(archive))),
        ["installed-smoke", bin, manifest, scratch, hashes] => smoke::installed(
            &PathBuf::from(bin),
            &PathBuf::from(manifest),
            &PathBuf::from(scratch),
            &PathBuf::from(hashes),
        ),
        ["engine-identity"] => identity::run(),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("\nxtask: FAILED: {message}");
            ExitCode::FAILURE
        }
    }
}

/// `package` flags in any order: `--ffmpeg-dir DIR` and `--smoke`.
fn package_options(args: &[&str]) -> Option<(Option<PathBuf>, bool)> {
    let (mut dir, mut smoke) = (None, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "--smoke" if !smoke => smoke = true,
            "--ffmpeg-dir" if dir.is_none() => dir = Some(PathBuf::from(args.next()?)),
            _ => return None,
        }
    }
    Some((dir, smoke))
}

/// The CI gate. `fast` runs unit tests, playback and thumbnail protocol
/// checks, plus fast headless UI behavioral and
/// visual regression tests (`coding_tools`, `compare_seek`, `gallery`, `sheet`,
/// `shell`, `encode_advanced_ui`, `analyze_ui`, `compare_ui`,
/// `visual_regression`). It skips the remaining integration, process and doc
/// tests. All other steps apply.
fn ci(fast: bool) -> Result<(), String> {
    run::cargo(&["fmt", "--all", "--", "--check"])?;
    checks::headers()?;
    checks::design_contract()?;
    ui_guard::check()?;
    let metadata = run::cargo_metadata()?;
    checks::dependency_direction(&metadata)?;
    release_inputs::check(&metadata)?;
    run::cargo(&[
        "clippy",
        "--workspace",
        "--all-targets",
        "--locked",
        "--",
        "-D",
        "warnings",
    ])?;
    run::cargo(&["build", "--locked", "-p", "studio-engine"])?;
    run::cargo(&[
        "build",
        "--locked",
        "-p",
        "studio-app",
        "--example",
        "snapshot",
    ])?;
    if fast {
        // Test each workspace crate with its own feature set so `xtask` (`i-slint-compiler`)
        // and `studio-app` (`slint`) do not invalidate `studio-engine`'s prebuilt `splot-*` artifacts.
        for pkg in ["studio-domain", "studio-ipc", "studio-engine", "studio-app"] {
            run::cargo(&["test", "--locked", "-p", pkg, "--lib", "--bins"])?;
        }
        // Exercise both workers against the same filmstrip cache and check
        // the planar payload and RGB fallback with real 8/10-bit fixtures.
        run::cargo(&[
            "test",
            "--locked",
            "-p",
            "studio-engine",
            "--test",
            "preview",
            "--test",
            "inspect",
            "--",
            "filmstrip",
            "thumbnail",
            "planar_playback",
        ])?;
        run::cargo(&["test", "--locked", "-p", "xtask", "--bins"])?;
        run::cargo(&[
            "test",
            "--locked",
            "-p",
            "studio-app",
            "--test",
            "coding_tools",
            "--test",
            "compare_seek",
            "--test",
            "gallery",
            "--test",
            "sheet",
            "--test",
            "shell",
            "--test",
            "encode_advanced_ui",
            "--test",
            "analyze_ui",
            "--test",
            "compare_ui",
            "--test",
            "visual_regression",
        ])?;
    } else {
        let mut tests = vec!["test", "--workspace", "--all-targets", "--locked"];
        // Keep each qualification record with its test, even when tests run in parallel.
        if std::env::var_os("SPLOT_STUDIO_QUALIFICATION").is_some() {
            tests.extend(["--", "--show-output", "--color", "never"]);
        }
        run::cargo(&tests)?;
        run::cargo(&["test", "--workspace", "--doc", "--locked"])?;
    }
    println!("\nxtask: ci{} passed", if fast { " --fast" } else { "" });
    Ok(())
}

/// Builds the app and the engine in one profile, then starts the app.
///
/// `cargo run -p studio-app` alone rebuilds only the app, so it can start an
/// engine left over from an older build that speaks another protocol version.
fn run_app(release: bool) -> Result<(), String> {
    let profile: &[&str] = if release { &["--release"] } else { &[] };
    let packages = ["-p", "studio-app", "-p", "studio-engine", "--locked"];
    run::cargo(&[&["build"], &packages[..], profile].concat())?;
    run::cargo(&[&["run", "-p", "studio-app", "--locked"], profile].concat())
}
