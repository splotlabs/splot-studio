// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Verification of the C04.1 `c04-vmaf-reference` qualification fixture (#290).
//!
//! Checks that the committed synthetic streams, layout descriptors, negative
//! model fixtures and pinned oracle metadata stay intact and consistent.
//! This test runs without any VMAF runtime dependency.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};
use studio_domain::compare::RawReferenceLayout;

const EXPECTED_ARCHIVE_SHA256: &str =
    "5df7386911bc15fd1ca783132528748d219768ae4fc5f8e0b61184f041648092";
const EXPECTED_SCALAR_CPUMASK: u64 = 63;

const EXPECTED_MODELS: [(&str, &str); 4] = [
    (
        "vmaf_v0.6.1",
        "5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3",
    ),
    (
        "vmaf_v0.6.1neg",
        "1fcda193aaa2a3136471b7516b3c5dc344546c05fcde2d58609f8c60a2387392",
    ),
    (
        "vmaf_4k_v0.6.1",
        "73b187001309703c89d57cf58baab01660bd11e4ea6fac62bc064c5f5da6dac8",
    ),
    (
        "vmaf_4k_v0.6.1neg",
        "f92048bf94401a5b915f551eb248709275c61df5f20d062a3ae010dcf4d4e8fc",
    ),
];

struct ExpectedCase {
    id: &'static str,
    frames: [f64; 4],
    min: f64,
    max: f64,
    mean: f64,
    harmonic_mean: f64,
}

const fn expected(
    id: &'static str,
    frames: [f64; 4],
    min: f64,
    max: f64,
    mean: f64,
    harmonic_mean: f64,
) -> ExpectedCase {
    ExpectedCase {
        id,
        frames,
        min,
        max,
        mean,
        harmonic_mean,
    }
}

/// Expected scalar reference values (`cpumask = 63`) from pinned Netflix/vmaf v3.2.1.
const EXPECTED_SCALAR_CASES: [ExpectedCase; 16] = [
    expected(
        "identity-8bit-vmaf_v0.6.1",
        [97.428_443, 100.0, 100.0, 100.0],
        97.428_443,
        100.0,
        99.357_111,
        99.344_595,
    ),
    expected(
        "identity-8bit-vmaf_v0.6.1neg",
        [97.425_79, 100.0, 100.0, 100.0],
        97.425_79,
        100.0,
        99.356_447,
        99.343_906,
    ),
    expected(
        "blurred-edge-8bit-vmaf_v0.6.1",
        [51.317_15, 56.889_911, 53.103_129, 49.857_35],
        49.857_35,
        56.889_911,
        52.791_885,
        52.666_481,
    ),
    expected(
        "blurred-edge-8bit-vmaf_v0.6.1neg",
        [51.130_704, 56.463_381, 52.532_283, 48.678_984],
        48.678_984,
        56.463_381,
        52.201_338,
        52.054_273,
    ),
    expected(
        "ringing-8bit-vmaf_v0.6.1",
        [98.079_657, 100.0, 100.0, 100.0],
        98.079_657,
        100.0,
        99.519_914,
        99.512_969,
    ),
    expected(
        "ringing-8bit-vmaf_v0.6.1neg",
        [94.340_217, 100.0, 100.0, 100.0],
        94.340_217,
        100.0,
        98.585_054,
        98.522_978,
    ),
    expected(
        "one-bad-frame-8bit-vmaf_v0.6.1",
        [97.428_443, 100.0, 6.498_809, 100.0],
        6.498_809,
        100.0,
        75.981_813,
        23.492_372,
    ),
    expected(
        "one-bad-frame-8bit-vmaf_v0.6.1neg",
        [97.425_79, 100.0, 6.498_809, 100.0],
        6.498_809,
        100.0,
        75.981_15,
        23.492_331,
    ),
    expected(
        "identity-10bit-vmaf_v0.6.1",
        [97.428_443, 100.0, 100.0, 100.0],
        97.428_443,
        100.0,
        99.357_111,
        99.344_595,
    ),
    expected(
        "identity-10bit-vmaf_v0.6.1neg",
        [97.425_79, 100.0, 100.0, 100.0],
        97.425_79,
        100.0,
        99.356_447,
        99.343_906,
    ),
    expected(
        "blurred-edge-10bit-vmaf_v0.6.1",
        [51.335_124, 56.909_276, 53.118_612, 49.867_564],
        49.867_564,
        56.909_276,
        52.807_644,
        52.682_022,
    ),
    expected(
        "blurred-edge-10bit-vmaf_v0.6.1neg",
        [51.147_117, 56.464_289, 52.550_462, 48.676_616],
        48.676_616,
        56.464_289,
        52.209_621,
        52.062_504,
    ),
    expected(
        "ringing-10bit-vmaf_v0.6.1",
        [98.148_972, 100.0, 100.0, 100.0],
        98.148_972,
        100.0,
        99.537_243,
        99.530_794,
    ),
    expected(
        "ringing-10bit-vmaf_v0.6.1neg",
        [94.381_728, 100.0, 100.0, 100.0],
        94.381_728,
        100.0,
        98.595_432,
        98.534_282,
    ),
    expected(
        "one-bad-frame-10bit-vmaf_v0.6.1",
        [97.428_443, 100.0, 6.498_809, 100.0],
        6.498_809,
        100.0,
        75.981_813,
        23.492_372,
    ),
    expected(
        "one-bad-frame-10bit-vmaf_v0.6.1neg",
        [97.425_79, 100.0, 6.498_809, 100.0],
        6.498_809,
        100.0,
        75.981_15,
        23.492_331,
    ),
];

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/c04-vmaf-reference")
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn load_manifest(dir: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let text = fs::read_to_string(dir.join("manifest.json"))?;
    Ok(serde_json::from_str(&text)?)
}

fn assert_approx(actual: f64, expected: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= 1e-9,
        "{label}: actual {actual} != expected {expected}"
    );
}

#[test]
fn fixture_files_and_generator_match_manifest_hashes() -> Result<(), Box<dyn std::error::Error>> {
    let dir = fixture_dir();
    let manifest = load_manifest(&dir)?;
    assert_eq!(manifest["vector"], "c04-vmaf-reference");
    assert_eq!(manifest["recipe_version"], 1);

    let generator = fs::read(dir.join("generate.py"))?;
    assert_eq!(
        manifest["provenance"]["generator_sha256"].as_str(),
        Some(sha256_hex(&generator).as_str())
    );

    let files = manifest["files"]
        .as_array()
        .ok_or("manifest files is not an array")?;
    assert_eq!(files.len(), 14);
    for entry in files {
        let name = entry["file"].as_str().ok_or("missing file name")?;
        let expected_bytes = entry["bytes"].as_u64().ok_or("missing bytes")?;
        let expected_sha = entry["sha256"].as_str().ok_or("missing sha256")?;
        let data = fs::read(dir.join(name))?;
        assert_eq!(data.len() as u64, expected_bytes, "{name} byte length");
        assert_eq!(sha256_hex(&data), expected_sha, "{name} sha256");
    }

    // No host path may leak into the committed manifest.
    let raw_manifest = fs::read_to_string(dir.join("manifest.json"))?;
    assert!(!raw_manifest.contains("/Users/"));
    assert!(!raw_manifest.contains("/home/"));
    Ok(())
}

#[test]
fn layout_descriptors_parse_as_studio_raw_references() -> Result<(), Box<dyn std::error::Error>> {
    let dir = fixture_dir();
    for (file, depth, transfer) in [
        ("layout-8bit.json", 8_u8, Some(1_u8)),
        ("layout-10bit.json", 10_u8, Some(1_u8)),
        ("layout-hdr-pq-10bit.json", 10_u8, Some(16_u8)),
        ("layout-hdr-hlg-10bit.json", 10_u8, Some(18_u8)),
    ] {
        let text = fs::read_to_string(dir.join(file))?;
        let layout: RawReferenceLayout = serde_json::from_str(&text)?;
        assert_eq!(layout.width, 64, "{file}");
        assert_eq!(layout.height, 48, "{file}");
        assert_eq!(layout.frames, 4, "{file}");
        assert_eq!(layout.sample_format.bit_depth, depth, "{file}");
        assert_eq!(layout.transfer, transfer, "{file}");
    }
    Ok(())
}

#[test]
fn oracle_cases_match_pinned_scalar_values() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = load_manifest(&fixture_dir())?;

    let oracle = &manifest["provenance"]["oracle"];
    assert_eq!(oracle["tag"], "v3.2.1");
    assert_eq!(oracle["license"], "BSD-2-Clause-Patent");
    let archive_sha = oracle["archive_sha256"]
        .as_str()
        .ok_or("missing archive_sha256")?;
    assert!(is_sha256_hex(archive_sha), "invalid hex archive digest");
    assert_eq!(archive_sha, EXPECTED_ARCHIVE_SHA256);
    assert_eq!(
        manifest["tolerances"]["scalar_cpumask"].as_u64(),
        Some(EXPECTED_SCALAR_CPUMASK)
    );

    let pinned_models = manifest["pinned_models"]
        .as_object()
        .ok_or("missing pinned_models")?;
    for (model_id, expected_sha) in EXPECTED_MODELS {
        let actual_sha = pinned_models
            .get(model_id)
            .and_then(|entry| entry["sha256"].as_str())
            .ok_or_else(|| format!("missing pinned model {model_id}"))?;
        assert!(is_sha256_hex(actual_sha), "{model_id} invalid hex digest");
        assert_eq!(actual_sha, expected_sha, "{model_id} sha256");
    }

    let cases = manifest["reference_cases"]
        .as_array()
        .ok_or("reference_cases is not an array")?;
    assert_eq!(cases.len(), EXPECTED_SCALAR_CASES.len());

    let mut by_id = BTreeMap::new();
    for case in cases {
        let id = case["id"].as_str().ok_or("missing case id")?;
        assert!(by_id.insert(id, case).is_none(), "duplicate case id {id}");
    }

    for want in &EXPECTED_SCALAR_CASES {
        let case = *by_id
            .get(want.id)
            .ok_or_else(|| format!("missing required reference case {}", want.id))?;
        let scalar = &case["scalar_reference"];
        assert_eq!(
            scalar["cpumask"].as_u64(),
            Some(EXPECTED_SCALAR_CPUMASK),
            "{} cpumask",
            want.id
        );
        let per_frame = scalar["per_frame"]
            .as_array()
            .ok_or("missing scalar per_frame")?;
        assert_eq!(per_frame.len(), 4, "{}", want.id);
        for (idx, expected_val) in want.frames.into_iter().enumerate() {
            let actual = per_frame[idx].as_f64().ok_or("non-numeric score")?;
            assert_approx(actual, expected_val, &format!("{} frame {idx}", want.id));
        }
        let pooled = &scalar["pooled"];
        assert_approx(
            pooled["min"].as_f64().ok_or("missing min")?,
            want.min,
            &format!("{} min", want.id),
        );
        assert_approx(
            pooled["max"].as_f64().ok_or("missing max")?,
            want.max,
            &format!("{} max", want.id),
        );
        assert_approx(
            pooled["mean"].as_f64().ok_or("missing mean")?,
            want.mean,
            &format!("{} mean", want.id),
        );
        assert_approx(
            pooled["harmonic_mean"]
                .as_f64()
                .ok_or("missing harmonic_mean")?,
            want.harmonic_mean,
            &format!("{} harmonic_mean", want.id),
        );
    }

    let distinct = &manifest["distinct_model_check"];
    assert_eq!(distinct["model"], "vmaf_4k_v0.6.1");
    assert_eq!(
        distinct["scalar_reference"]["cpumask"].as_u64(),
        Some(EXPECTED_SCALAR_CPUMASK)
    );
    assert_approx(
        distinct["scalar_reference"]["pooled"]["mean"]
            .as_f64()
            .ok_or("missing 4k mean")?,
        68.815_517,
        "4k blurred-edge mean",
    );
    Ok(())
}

#[test]
fn failure_cases_cover_all_required_probes_and_domains() -> Result<(), Box<dyn std::error::Error>> {
    let manifest = load_manifest(&fixture_dir())?;
    let failures = manifest["failure_cases"]
        .as_array()
        .ok_or("failure_cases is not an array")?;
    let mut failure_map = BTreeMap::new();
    for item in failures {
        let id = item["id"].as_str().ok_or("missing failure id")?;
        assert!(
            failure_map.insert(id, item).is_none(),
            "duplicate failure id {id}"
        );
    }

    for model_failure in ["missing-model", "corrupt-model", "wrong-model"] {
        let entry = *failure_map
            .get(model_failure)
            .ok_or_else(|| format!("missing failure case {model_failure}"))?;
        let probe = &entry["oracle_probe"];
        let exit_code = probe["exit_code"]
            .as_i64()
            .ok_or("missing probe exit_code")?;
        assert_ne!(exit_code, 0, "{model_failure} exit code must be non-zero");
        assert_eq!(
            probe["output_created"].as_bool(),
            Some(false),
            "{model_failure} must not create output"
        );
        let stderr = probe["stderr_first_line"]
            .as_str()
            .ok_or("missing probe stderr")?;
        assert!(
            stderr.contains("could not read model"),
            "{model_failure} unexpected stderr: {stderr}"
        );
    }

    let required_domain_failures = BTreeSet::from([
        ("wrong-bit-depth", "incompatible_domain"),
        ("geometry-mismatch", "incompatible_domain"),
        ("too-small-geometry", "unsupported_geometry"),
        ("hdr-pq-domain", "unsupported_hdr"),
        ("hdr-hlg-domain", "unsupported_hdr"),
    ]);
    for (id, expected_category) in required_domain_failures {
        let entry = *failure_map
            .get(id)
            .ok_or_else(|| format!("missing failure case {id}"))?;
        assert_eq!(
            entry["category"].as_str(),
            Some(expected_category),
            "{id} category"
        );
        assert!(
            entry["expected"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{id} expected description"
        );
    }
    Ok(())
}
