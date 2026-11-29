// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Independent AVM check of real encodes (#24).
//!
//! Each fixture goes through the job path, as the worker runs it. AVM, the
//! AV2 reference decoder, decodes the published file with `--verify=fatal`,
//! which checks each picture against the MD5 decoded frame hash that the
//! encoder writes from its own reconstruction. The AVM pictures must then be
//! identical, byte for byte, to Splot's decode of the same file. Lossy output
//! is never compared to the source.
//!
//! CI has no AVM build, so the test is ignored. Run it with an AVM `avmdec`:
//!
//! ```sh
//! SPLOT_STUDIO_AVMDEC=/path/to/avmdec \
//!     cargo test -p studio-engine --test avm -- --ignored --nocapture
//! ```

mod common;

use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::Command;

use common::{Clip, TestResult, decode, run_job, spec};
use sha2::{Digest, Sha256};
use studio_domain::job::{CheckKind, CheckOutcome};
use studio_domain::protocol::Event;
use studio_domain::settings::{Crf, OutputKind, SpeedPreset};

const AVMDEC: &str = "SPLOT_STUDIO_AVMDEC";

/// One encode: a generated clip, its container, its Simple settings and its
/// option overrides as (key, JSON) pairs.
struct Fixture {
    clip: Clip,
    output: OutputKind,
    preset: u8,
    crf: u8,
    options: &'static [(&'static str, &'static str)],
}

const CBR: &str = r#"{"mode":"cbr","bitrate_kbps":32,"buffer_ms":600,"initial_ms":300}"#;
const CAPPED: &str =
    r#"{"mode":"capped_crf","crf":30,"max_bitrate_kbps":64,"buffer_ms":600,"initial_ms":300}"#;

/// Both depths and both containers, odd sizes, three chroma layouts, fast
/// and default presets, every rate-control mode, tiles and repeated key
/// frames. Seventeen frames pass the encoder's lookahead, so hidden and
/// shown-existing frames occur.
const FIXTURES: &[Fixture] = &[
    fixture(Clip::new(67, 35, "420", 17), OutputKind::Ivf, 10, 40, &[]),
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Av2AnnexB,
        6,
        20,
        &[],
    ),
    fixture(Clip::new(67, 35, "420p10", 17), OutputKind::Ivf, 6, 20, &[]),
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[],
    ),
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Ivf,
        10,
        40,
        &[("rate_control", CBR)],
    ),
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[("rate_control", r#"{"mode":"vbr","bitrate_kbps":32}"#)],
    ),
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[("rate_control", r#"{"mode":"constant_qp","qp":120}"#)],
    ),
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Ivf,
        10,
        40,
        &[("rate_control", CAPPED)],
    ),
    fixture(Clip::new(33, 17, "444p10", 9), OutputKind::Ivf, 10, 40, &[]),
    fixture(
        Clip::new(33, 17, "mono", 9),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[],
    ),
    fixture(Clip::new(258, 146, "420", 9), OutputKind::Ivf, 6, 30, &[]),
    fixture(
        Clip::new(258, 146, "420p10", 20),
        OutputKind::Av2AnnexB,
        10,
        30,
        &[
            ("tiles", r#"{"mode":"uniform","cols_log2":1,"rows_log2":0}"#),
            ("keyint", "8"),
        ],
    ),
];

const fn fixture(
    clip: Clip,
    output: OutputKind,
    preset: u8,
    crf: u8,
    options: &'static [(&'static str, &'static str)],
) -> Fixture {
    Fixture {
        clip,
        output,
        preset,
        crf,
        options,
    }
}

impl Fixture {
    /// The clip and every setting, as `encode` arguments would give them.
    fn name(&self) -> String {
        let clip = &self.clip;
        let mut name = format!(
            "{}x{} {} {}f, {}, preset {}, crf {}",
            clip.width,
            clip.height,
            clip.colorspace,
            clip.frames,
            self.output.extension(),
            self.preset,
            self.crf
        );
        for (key, json) in self.options {
            let _ = write!(name, ", `{key}` `{json}`");
        }
        name
    }

    /// Bytes of one raw picture: the visible planes, two bytes per sample
    /// above eight bits.
    fn frame_bytes(&self) -> usize {
        let samples: usize = self.clip.planes().iter().map(|(w, h)| w * h).sum();
        samples * if self.clip.depth() > 8 { 2 } else { 1 }
    }
}

#[test]
#[ignore = "needs an AVM avmdec in SPLOT_STUDIO_AVMDEC"]
fn avm_decodes_studio_output_identically_to_splot() -> TestResult {
    let avmdec = std::env::var_os(AVMDEC)
        .ok_or_else(|| format!("set {AVMDEC} to the path of an AVM avmdec"))?;
    let avmdec = Path::new(&avmdec);
    let version = Command::new(avmdec).arg("--help").output()?;
    let version = String::from_utf8_lossy(&version.stdout);
    let version = version
        .lines()
        .find(|line| line.contains("AV2 Decoder"))
        .unwrap_or("unknown version");
    println!("avmdec: {}", version.trim());
    println!("| Fixture | Stream SHA-256 | Engine checks | Frames (Splot / AVM) | Result |");
    println!("| --- | --- | --- | --- | --- |");
    let mut failures = Vec::new();
    for fixture in FIXTURES {
        let row = check(fixture, avmdec)?;
        println!("| {} | {} |", fixture.name(), row.join(" | "));
        if row.last().is_none_or(|result| result != "match") {
            failures.push(fixture.name());
        }
    }
    assert!(failures.is_empty(), "mismatches: {failures:?}");
    Ok(())
}

/// The table cells after the fixture name, the last one the result.
fn check(fixture: &Fixture, avmdec: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    fixture.clip.write(&src)?;
    let dst = dir
        .path()
        .join(format!("out.{}", fixture.output.extension()));
    let mut job = spec(&src, &dst, fixture.output);
    job.settings.base.preset = SpeedPreset::new(fixture.preset)?;
    job.settings.base.crf = Crf::new(fixture.crf)?;
    job.settings.values.insert(
        "frame_metadata".into(),
        serde_json::from_str(r#"{"decoded_frame_hash":"per_plane"}"#)?,
    );
    for (key, json) in fixture.options {
        job.settings
            .values
            .insert((*key).into(), serde_json::from_str(json)?);
    }
    let (_, end) = run_job(job, |_, _| {});
    let Event::Completed { report } = end else {
        return Ok(vec![
            "-".into(),
            "-".into(),
            "-".into(),
            format!("encode failed: {end:?}"),
        ]);
    };
    let checks: Vec<String> = report
        .checks
        .iter()
        .map(|check| {
            let outcome = match &check.outcome {
                CheckOutcome::Passed => "passed".to_owned(),
                CheckOutcome::NotRun { .. } => "not run".to_owned(),
                CheckOutcome::Failed { detail } => format!("failed ({detail})"),
            };
            format!("{:?} {outcome}", check.kind)
        })
        .collect();
    let engine_passed = report
        .checks
        .iter()
        .all(|check| check.kind == CheckKind::AvmDecode || check.outcome == CheckOutcome::Passed);
    let stream = fs::read(&dst)?;
    let digest = Sha256::digest(&stream)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });

    let splot = decode(&dst)?;
    let raw = dir.path().join("avm.yuv");
    let avm = Command::new(avmdec)
        .args(["--threads=1", "--rawvideo", "--verify=fatal", "-o"])
        .arg(&raw)
        .arg(&dst)
        .output()?;
    let frame = fixture.frame_bytes();
    let frames = |bytes: &[u8]| {
        if bytes.len().is_multiple_of(frame) {
            (bytes.len() / frame).to_string()
        } else {
            format!("{} bytes", bytes.len())
        }
    };
    if !avm.status.success() {
        return Ok(vec![
            digest,
            checks.join(", "),
            format!("{} / -", frames(&splot)),
            format!(
                "AVM failed ({}): {}",
                avm.status,
                String::from_utf8_lossy(&avm.stderr).trim()
            ),
        ]);
    }
    let avm = fs::read(&raw)?;
    let counts = format!("{} / {}", frames(&splot), frames(&avm));
    let result = if !engine_passed {
        "engine verification failed".to_owned()
    } else if avm.len() != fixture.clip.frames * frame {
        format!("AVM output is not {} pictures", fixture.clip.frames)
    } else {
        first_difference(fixture, &splot, &avm).unwrap_or_else(|| "match".into())
    };
    Ok(vec![digest, checks.join(", "), counts, result])
}

/// The first sample where `splot` and `avm` differ, as frame, plane and
/// position; `None` when they are identical.
fn first_difference(fixture: &Fixture, splot: &[u8], avm: &[u8]) -> Option<String> {
    if splot == avm {
        return None;
    }
    let bytes = if fixture.clip.depth() > 8 { 2 } else { 1 };
    let frame = fixture.frame_bytes();
    let lengths = format!("mismatch: lengths {} and {}", splot.len(), avm.len());
    let Some(at) = splot.iter().zip(avm).position(|(a, b)| a != b) else {
        return Some(lengths);
    };
    let (index, mut offset) = (at / frame, at % frame / bytes);
    for (plane, (w, h)) in fixture.clip.planes().into_iter().enumerate() {
        if offset < w * h {
            return Some(format!(
                "mismatch: frame {index}, plane {plane}, x {}, y {}",
                offset % w,
                offset / w
            ));
        }
        offset -= w * h;
    }
    Some(lengths)
}
