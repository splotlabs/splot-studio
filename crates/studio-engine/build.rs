// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Records the exact encoder revision from the workspace lockfile, optionally
//! links the pinned static `libvmaf` built by `native/vmaf/build.sh`, and
//! limits where Windows looks for the DLLs that the executable imports.

mod splot_source;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, io};

fn main() -> io::Result<()> {
    const LOCKFILE: &str = "../../Cargo.lock";
    println!("cargo:rustc-check-cfg=cfg(vmaf_linked)");

    // The imports resolve from System32 only, not from the folder of the
    // executable or the working directory (#29). `dll_search` in
    // `src/main.rs` does the same for DLLs loaded while the engine runs.
    if env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|target| target == "msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }

    configure_vmaf()?;

    println!("cargo:rerun-if-changed={LOCKFILE}");
    let lock = fs::read_to_string(LOCKFILE)?;
    let mut revisions = lock
        .split("[[package]]")
        .filter(|package| {
            package
                .lines()
                .any(|line| line == r#"name = "splot-encode""#)
        })
        .map(|package| {
            package.lines().find_map(|line| {
                let source = line.strip_prefix("source = \"")?.strip_suffix('"')?;
                splot_source::release(source).map(|(_, commit)| commit)
            })
        });
    let revision = revisions.next().flatten();
    match (revision, revisions.next()) {
        (Some(revision), None) => {
            println!("cargo:rustc-env=SPLOT_CODEC_REVISION={revision}");
            Ok(())
        }
        _ => Err(io::Error::other(
            "Use Cargo.lock with one pinned Splot encoder revision.",
        )),
    }
}

fn target_lane() -> Option<&'static str> {
    let os = env::var("CARGO_CFG_TARGET_OS").ok()?;
    let arch = env::var("CARGO_CFG_TARGET_ARCH").ok()?;
    match (os.as_str(), arch.as_str()) {
        ("linux", "x86_64") => Some("linux-x86_64"),
        ("macos", "aarch64") => Some("macos-arm64"),
        ("windows", "x86_64") => Some("windows-x86_64"),
        _ => None,
    }
}

fn configure_vmaf() -> io::Result<()> {
    println!("cargo:rerun-if-env-changed=SPLOT_STUDIO_VMAF_DIR");
    let Some(lane) = target_lane() else {
        return Ok(());
    };
    println!("cargo:rustc-env=SPLOT_VMAF_TARGET={lane}");

    let root = match env::var_os("SPLOT_STUDIO_VMAF_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            let manifest_dir = env::var("CARGO_MANIFEST_DIR").map_err(io::Error::other)?;
            Path::new(&manifest_dir)
                .join("../../native/vmaf/out")
                .join(lane)
        }
    };
    let root = fs::canonicalize(&root).unwrap_or(root);
    let manifest_path = root.join("MANIFEST.json");
    let lib_dir = root.join("lib");
    println!("cargo:rerun-if-changed={}", manifest_path.display());

    let is_windows = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let crt_static = env::var("CARGO_CFG_TARGET_FEATURE")
        .is_ok_and(|features| features.split(',').any(|f| f == "crt-static"));
    let (lib_file, link_name) = if is_windows {
        if crt_static {
            ("vmaf-mt.lib", "vmaf-mt")
        } else {
            ("vmaf-md.lib", "vmaf-md")
        }
    } else {
        ("libvmaf.a", "vmaf")
    };
    let archive_path = lib_dir.join(lib_file);
    println!("cargo:rerun-if-changed={}", archive_path.display());

    if !manifest_path.is_file() || !archive_path.is_file() {
        return Ok(());
    }

    let manifest = fs::read_to_string(&manifest_path)?;
    let source_tag = extract_json_string(&manifest, "tag").ok_or_else(|| {
        io::Error::other(format!(
            "Cannot read vmaf.tag from {}",
            manifest_path.display()
        ))
    })?;
    let archive_sha256 = extract_json_string(&manifest, "sha256").ok_or_else(|| {
        io::Error::other(format!(
            "Cannot read vmaf.sha256 from {}",
            manifest_path.display()
        ))
    })?;

    println!("cargo:rustc-cfg=vmaf_linked");
    println!("cargo:rustc-env=SPLOT_VMAF_SOURCE_TAG={source_tag}");
    println!("cargo:rustc-env=SPLOT_VMAF_ARCHIVE_SHA256={archive_sha256}");
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static={link_name}");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    match target_os.as_str() {
        "macos" => {
            println!("cargo:rustc-link-lib=dylib=c++");
        }
        "linux" => {
            link_linux_static_libstdcxx();
            println!("cargo:rustc-link-lib=dylib=m");
            println!("cargo:rustc-link-lib=dylib=pthread");
        }
        _ => {}
    }
    Ok(())
}

/// Links `libstdc++.a` statically on Linux so `splot-studio-engine` keeps zero
/// `libstdc++.so.6` / `GLIBCXX` symbol floor in `xtask/src/inspect.rs`.
fn link_linux_static_libstdcxx() {
    let cxx = env::var("CXX").unwrap_or_else(|_| "g++".to_owned());
    let output = Command::new(cxx)
        .arg("-print-file-name=libstdc++.a")
        .output();
    if let Ok(output) = output
        && output.status.success()
    {
        let text = String::from_utf8_lossy(&output.stdout);
        let path = Path::new(text.trim());
        if path.is_file()
            && let Some(dir) = path.parent()
        {
            println!("cargo:rustc-link-search=native={}", dir.display());
            println!("cargo:rustc-link-lib=static=stdc++");
            return;
        }
    }
    println!("cargo:rustc-link-lib=dylib=stdc++");
}

/// Reads the first `"key": "value"` string pair from `MANIFEST.json` inside the
/// `"vmaf": { ... }` object without adding a build-time JSON crate.
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let section = json.split_once("\"vmaf\"")?;
    let needle = format!("\"{key}\": \"");
    let after = section.1.split_once(&needle)?.1;
    let value = after.split_once('"')?.0;
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}
