// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Records the exact encoder revision from the workspace lockfile, optionally
//! links the pinned static `libvmaf` built by `native/vmaf/build.sh` after
//! verifying its archive digest, and limits where Windows looks for DLLs.

mod splot_source;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fs, io};

/// The folder of `build.sh`, relative to this package.
const VMAF_FOLDER: &str = "../../native/vmaf";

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

    let rustc = env::var_os("RUSTC").ok_or_else(|| io::Error::other("Missing RUSTC."))?;
    let version = Command::new(rustc).arg("-V").output()?;
    if !version.status.success() {
        return Err(io::Error::other("Cannot identify the Rust compiler."));
    }
    println!(
        "cargo:rustc-env=STUDIO_RUSTC={}",
        String::from_utf8_lossy(&version.stdout).trim()
    );
    for name in ["TARGET", "PROFILE", "OPT_LEVEL"] {
        let value = env::var(name).map_err(io::Error::other)?;
        println!("cargo:rustc-env=STUDIO_{name}={value}");
    }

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

    let chosen = env::var_os("SPLOT_STUDIO_VMAF_DIR").filter(|dir| !dir.is_empty());
    let default_root = chosen.is_none();
    let root = if let Some(dir) = chosen {
        PathBuf::from(dir)
    } else {
        let manifest_dir = env::var("CARGO_MANIFEST_DIR").map_err(io::Error::other)?;
        Path::new(&manifest_dir)
            .join(VMAF_FOLDER)
            .join("out")
            .join(lane)
    };
    let root = fs::canonicalize(&root).unwrap_or(root);
    let manifest_path = root.join("MANIFEST.json");
    let lib_dir = root.join("lib");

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
    let available = manifest_path.is_file() && archive_path.is_file();
    if available || !default_root {
        println!("cargo:rerun-if-changed={}", manifest_path.display());
        println!("cargo:rerun-if-changed={}", archive_path.display());
    } else {
        // Cargo rebuilds the engine on every build while a watched file is
        // missing. Watch the folder where `build.sh` puts the files.
        println!("cargo:rerun-if-changed={VMAF_FOLDER}");
    }
    if !available {
        return Ok(());
    }

    let manifest = fs::read_to_string(&manifest_path)?;
    let source_tag = extract_section_string(&manifest, "\"vmaf\"", "tag")
        .filter(|value| is_safe_tag(value))
        .ok_or_else(|| {
            io::Error::other(format!(
                "Invalid or missing vmaf.tag in {}",
                manifest_path.display()
            ))
        })?;
    let archive_sha256 = extract_section_string(&manifest, "\"vmaf\"", "sha256")
        .filter(|value| is_sha256_hex(value))
        .ok_or_else(|| {
            io::Error::other(format!(
                "Invalid or missing vmaf.sha256 in {}",
                manifest_path.display()
            ))
        })?;
    let expected_lib_sha256 = extract_library_sha256(&manifest, lib_file)
        .filter(|value| is_sha256_hex(value))
        .ok_or_else(|| {
            io::Error::other(format!(
                "Invalid or missing libraries.{lib_file}.sha256 in {}",
                manifest_path.display()
            ))
        })?;

    let actual_lib_sha256 = sha256_file(&archive_path)?;
    if actual_lib_sha256 != expected_lib_sha256 {
        return Err(io::Error::other(format!(
            "Static library {} SHA-256 is {actual_lib_sha256}, but {} records {expected_lib_sha256}. Rebuild with native/vmaf/build.sh.",
            archive_path.display(),
            manifest_path.display()
        )));
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "linux" {
        link_linux_static_libstdcxx()?;
    }

    println!("cargo:rustc-cfg=vmaf_linked");
    println!("cargo:rustc-env=SPLOT_VMAF_SOURCE_TAG={source_tag}");
    println!("cargo:rustc-env=SPLOT_VMAF_ARCHIVE_SHA256={archive_sha256}");
    println!("cargo:rustc-env=SPLOT_VMAF_LIBRARY_SHA256={actual_lib_sha256}");
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib=static={link_name}");

    match target_os.as_str() {
        "macos" => {
            println!("cargo:rustc-link-lib=dylib=c++");
        }
        "linux" => {
            println!("cargo:rustc-link-lib=dylib=m");
            println!("cargo:rustc-link-lib=dylib=pthread");
        }
        _ => {}
    }
    Ok(())
}

/// Requires `libstdc++.a` statically on Linux so `splot-studio-engine` never
/// gains a `libstdc++.so.6` / `GLIBCXX` floor.
fn link_linux_static_libstdcxx() -> io::Result<()> {
    let cxx = env::var("CXX").unwrap_or_else(|_| "g++".to_owned());
    let output = Command::new(&cxx)
        .arg("-print-file-name=libstdc++.a")
        .output()
        .map_err(|error| {
            io::Error::other(format!(
                "Cannot locate static libstdc++.a via {cxx}: {error}"
            ))
        })?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{cxx} -print-file-name=libstdc++.a exited with {}",
            output.status
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let path = Path::new(text.trim());
    let Some(dir) = path.parent().filter(|_| path.is_file()) else {
        return Err(io::Error::other(format!(
            "Static libstdc++.a is required to link libvmaf on Linux (got {:?}). Install libstdc++-static or g++.",
            text.trim()
        )));
    };
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=stdc++");
    Ok(())
}

fn is_safe_tag(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn extract_object_body<'a>(json: &'a str, section_key: &str) -> Option<&'a str> {
    let after_key = json.split_once(section_key)?.1;
    let open = after_key.find('{')?;
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, byte) in after_key[open..].bytes().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&after_key[open..=open + idx]);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_section_string(json: &str, section_key: &str, key: &str) -> Option<String> {
    let object = extract_object_body(json, section_key)?;
    let needle = format!("\"{key}\": \"");
    let after = object.split_once(&needle)?.1;
    let value = after.split_once('"')?.0;
    if value.is_empty() || value.contains(['\n', '\r', '\\']) {
        None
    } else {
        Some(value.to_owned())
    }
}

fn extract_library_sha256(json: &str, lib_file: &str) -> Option<String> {
    let libs = extract_object_body(json, "\"libraries\"")?;
    let lib_key = format!("\"{lib_file}\"");
    extract_section_string(libs, &lib_key, "sha256")
}

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Minimal FIPS 180-4 SHA-256 for build-time archive verification without extra build-deps.
fn sha256_file(path: &Path) -> io::Result<String> {
    let mut data = fs::read(path)?;
    let bit_len = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while (data.len() % 64) != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let (blocks, _) = data.as_chunks::<64>();
    for block in blocks {
        sha256_compress(&mut state, block);
    }
    let mut hex = String::with_capacity(64);
    for word in state {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{word:08x}");
    }
    Ok(hex)
}

#[allow(clippy::many_single_char_names)] // Standard FIPS 180-4 working variables a..h.
fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut schedule = [0_u32; 64];
    let (words, _) = block.as_chunks::<4>();
    for (idx, word) in words.iter().enumerate() {
        schedule[idx] = u32::from_be_bytes(*word);
    }
    for idx in 16..64 {
        let s0 = schedule[idx - 15].rotate_right(7)
            ^ schedule[idx - 15].rotate_right(18)
            ^ (schedule[idx - 15] >> 3);
        let s1 = schedule[idx - 2].rotate_right(17)
            ^ schedule[idx - 2].rotate_right(19)
            ^ (schedule[idx - 2] >> 10);
        schedule[idx] = schedule[idx - 16]
            .wrapping_add(s0)
            .wrapping_add(schedule[idx - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for idx in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[idx])
            .wrapping_add(schedule[idx]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (slot, delta) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *slot = slot.wrapping_add(delta);
    }
}
