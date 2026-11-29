// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `cargo xtask engine-identity`: the release engine built for the target's
//! CPU floor and the same engine built portable must write the same bytes.
//!
//! Both engines are built the way `cargo xtask package` builds them (the
//! floor build is the packaged one). Each encodes the same generated Y4M
//! sources (every planar layout at 8 and 10 bits, and an odd size) at two
//! speed presets; every pair of outputs must have one SHA-256. Only x86-64
//! targets have a floor, and the processor must have it.

use std::fs;
use std::path::Path;
use std::process::Command;

use crate::package::{self, Target};
use crate::run::{capture, root};
use crate::sha256;

/// The presets each source is encoded at: the fastest and the default.
const PRESETS: [&str; 2] = ["10", "6"];

/// (Y4M colour tag, width, height, frames)
const SOURCES: [(&str, u16, u16, u16); 10] = [
    ("420", 176, 144, 8),
    ("422", 176, 144, 8),
    ("444", 176, 144, 8),
    ("mono", 176, 144, 8),
    ("420p10", 176, 144, 8),
    ("422p10", 176, 144, 8),
    ("444p10", 176, 144, 8),
    ("mono10", 176, 144, 8),
    ("420", 97, 55, 4),
    ("420p10", 97, 55, 4),
];

/// Builds both engines, encodes every source with each and compares.
pub fn run() -> Result<(), String> {
    let target = package::host()?;
    let floor = target.engine_cpu.ok_or_else(|| {
        format!(
            "the {} engine is built portable; there is no second build to compare",
            target.name
        )
    })?;
    check_processor()?;
    let commit = capture("git", &["rev-parse", "HEAD"])?.trim().to_owned();
    let portable_engine = engine(target, None, &commit)?;
    let floor_engine = engine(target, Some(floor), &commit)?;
    let dir = root().join("target/package/engine-identity");
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("cannot clear {}: {e}", dir.display()))?;
    }
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;

    println!("\nsource                     preset  bytes    SHA-256 (portable = {floor})");
    let mut differ = Vec::new();
    for &(colour, width, height, frames) in &SOURCES {
        let name = format!("{colour}-{width}x{height}");
        let source = dir.join(format!("{name}.y4m"));
        fs::write(&source, y4m(colour, width, height, frames))
            .map_err(|e| format!("cannot write {}: {e}", source.display()))?;
        for preset in PRESETS {
            let encoded = |flavour: &str, exe: &Path| -> Result<(String, u64), String> {
                let out = dir.join(format!("{name}-p{preset}-{flavour}.ivf"));
                encode(exe, &source, &out, preset)?;
                Ok((
                    sha256::file(&out)?,
                    fs::metadata(&out).map_or(0, |m| m.len()),
                ))
            };
            let (portable, bytes) = encoded("portable", &portable_engine)?;
            let (floored, _) = encoded(floor, &floor_engine)?;
            if portable == floored {
                println!("{name:<26} {preset:<7} {bytes:<8} {portable}");
            } else {
                println!("{name:<26} {preset:<7} {bytes:<8} {portable} != {floored}");
                differ.push(format!("{name} preset {preset}"));
            }
        }
    }
    if differ.is_empty() {
        println!(
            "\nxtask: engine-identity passed: {} encodes, portable and {floor} identical",
            SOURCES.len() * PRESETS.len()
        );
        Ok(())
    } else {
        Err(format!(
            "the portable and {floor} engines wrote different bytes for: {}; files in {}",
            differ.join(", "),
            dir.display()
        ))
    }
}

fn engine(target: &Target, cpu: Option<&str>, commit: &str) -> Result<std::path::PathBuf, String> {
    package::build(target, "studio-engine", "splot-studio-engine", cpu, commit)
}

/// One encode to IVF with the default rate factor; the engine verifies it.
fn encode(engine: &Path, source: &Path, out: &Path, preset: &str) -> Result<(), String> {
    let output = Command::new(engine)
        .arg("encode")
        .arg(source)
        .arg(out)
        .args(["--output", "ivf", "--preset", preset])
        .output()
        .map_err(|e| format!("cannot start {}: {e}", engine.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if output.status.success() && !text.contains("FAILED") && out.is_file() {
        Ok(())
    } else {
        Err(format!(
            "{} encode {} (preset {preset}) failed ({}):\n{text}",
            engine.display(),
            source.display(),
            output.status
        ))
    }
}

/// The x86-64-v3 features beyond the x86-64 baseline: a floor engine on a
/// processor without them crashes, which would not be a comparison.
#[cfg(target_arch = "x86_64")]
fn check_processor() -> Result<(), String> {
    let features = [
        ("avx", std::arch::is_x86_feature_detected!("avx")),
        ("avx2", std::arch::is_x86_feature_detected!("avx2")),
        ("bmi1", std::arch::is_x86_feature_detected!("bmi1")),
        ("bmi2", std::arch::is_x86_feature_detected!("bmi2")),
        ("f16c", std::arch::is_x86_feature_detected!("f16c")),
        ("fma", std::arch::is_x86_feature_detected!("fma")),
        ("lzcnt", std::arch::is_x86_feature_detected!("lzcnt")),
        ("movbe", std::arch::is_x86_feature_detected!("movbe")),
        ("xsave", std::arch::is_x86_feature_detected!("xsave")),
        (
            "cmpxchg16b",
            std::arch::is_x86_feature_detected!("cmpxchg16b"),
        ),
        ("popcnt", std::arch::is_x86_feature_detected!("popcnt")),
        ("sse4.2", std::arch::is_x86_feature_detected!("sse4.2")),
    ];
    let missing: Vec<&str> = features.iter().filter(|f| !f.1).map(|f| f.0).collect();
    if missing.is_empty() {
        let names: Vec<&str> = features.iter().map(|f| f.0).collect();
        println!("ok: this processor has {}", names.join(", "));
        Ok(())
    } else {
        Err(format!("this processor lacks {}", missing.join(", ")))
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn check_processor() -> Result<(), String> {
    Err("only an x86-64 processor can run the floor engine".into())
}

/// A limited-range Y4M at 30 fps: a gradient that moves a little each
/// frame, plus fixed pseudo-random detail, so that motion search, transforms
/// and filters all have work. 10-bit samples are little-endian.
fn y4m(colour: &str, width: u16, height: u16, frames: u16) -> Vec<u8> {
    let ten_bit = colour.ends_with("10");
    let (cw, ch) = match &colour[..colour.len().min(3)] {
        "420" => (width.div_ceil(2), height.div_ceil(2)),
        "422" => (width.div_ceil(2), height),
        "444" => (width, height),
        _ => (0, 0),
    };
    let mut data = format!("YUV4MPEG2 W{width} H{height} F30:1 Ip A1:1 C{colour}\n").into_bytes();
    let push = |data: &mut Vec<u8>, value: u32| {
        if ten_bit {
            data.extend_from_slice(&u16::try_from(value).unwrap_or(0).to_le_bytes());
        } else {
            data.push(u8::try_from(value).unwrap_or(0));
        }
    };
    for frame in 0..u32::from(frames) {
        data.extend_from_slice(b"FRAME\n");
        for (plane, w, h) in [(0, width, height), (1, cw, ch), (2, cw, ch)] {
            for y in 0..u32::from(h) {
                for x in 0..u32::from(w) {
                    // Limited range: luma 16..235, chroma 16..240 at 8 bits.
                    let ramp = (x * 3 + y * 2 + frame * 5 + plane * 40) % 160;
                    let detail = (x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 27;
                    let value = 24 + ramp + detail;
                    push(&mut data, if ten_bit { value * 4 + (x & 3) } else { value });
                }
            }
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Header plus, per frame, the marker and every plane's samples.
    #[test]
    fn y4m_sizes() {
        let header = |c: &str| format!("YUV4MPEG2 W97 H55 F30:1 Ip A1:1 C{c}\n").len();
        let frame = |samples: usize, bytes: usize| 6 + samples * bytes;
        assert_eq!(
            y4m("420", 97, 55, 2).len(),
            header("420") + 2 * frame(97 * 55 + 2 * 49 * 28, 1)
        );
        assert_eq!(
            y4m("422p10", 97, 55, 1).len(),
            header("422p10") + frame(97 * 55 + 2 * 49 * 55, 2)
        );
        assert_eq!(
            y4m("444", 97, 55, 1).len(),
            header("444") + frame(3 * 97 * 55, 1)
        );
        assert_eq!(
            y4m("mono10", 97, 55, 1).len(),
            header("mono10") + frame(97 * 55, 2)
        );
    }

    /// Samples stay in limited range at both depths.
    #[test]
    fn y4m_is_limited_range() {
        for (colour, bytes, low, high) in [("444", 1, 16, 240), ("444p10", 2, 64, 960)] {
            let data = y4m(colour, 64, 32, 3);
            let start = data.iter().position(|&b| b == b'\n').unwrap_or(0) + 1;
            for frame in data[start..].chunks(6 + 3 * 64 * 32 * bytes) {
                assert!(frame.starts_with(b"FRAME\n"));
                for sample in frame[6..].chunks(bytes) {
                    let s = if bytes == 2 {
                        u16::from_le_bytes([sample[0], sample[1]])
                    } else {
                        u16::from(sample[0])
                    };
                    assert!((low..=high).contains(&s), "{colour}: {s}");
                }
            }
        }
    }
}
