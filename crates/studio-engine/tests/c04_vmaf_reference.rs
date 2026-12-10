// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Verification of the C04.1 `c04-vmaf-reference` qualification fixture (#290).
//!
//! Checks that the committed synthetic streams, layout descriptors, negative
//! model fixtures and pinned oracle metadata stay intact and consistent.
//! This test runs without any VMAF runtime dependency.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};
use studio_domain::compare::RawReferenceLayout;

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

fn load_manifest(dir: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let text = fs::read_to_string(dir.join("manifest.json"))?;
    Ok(serde_json::from_str(&text)?)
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
fn oracle_cases_cover_all_required_pairs_and_failure_modes()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = fixture_dir();
    let manifest = load_manifest(&dir)?;

    let oracle = &manifest["provenance"]["oracle"];
    assert_eq!(oracle["tag"], "v3.2.1");
    assert_eq!(oracle["license"], "BSD-2-Clause-Patent");
    assert_eq!(
        oracle["archive_sha256"].as_str().map(str::len),
        Some(64),
        "archive sha256 must be a full hex digest"
    );

    let cases = manifest["reference_cases"]
        .as_array()
        .ok_or("reference_cases is not an array")?;
    assert_eq!(cases.len(), 16);

    let mut seen_ids = BTreeSet::new();
    let mut ringing_std_8: Option<f64> = None;
    let mut ringing_neg_8: Option<f64> = None;

    for case in cases {
        let id = case["id"].as_str().ok_or("missing case id")?;
        assert!(seen_ids.insert(id.to_owned()), "duplicate case id {id}");

        let per_frame = case["scalar_reference"]["per_frame"]
            .as_array()
            .ok_or("missing scalar per_frame")?;
        assert_eq!(per_frame.len(), 4, "{id}");
        for value in per_frame {
            let score = value.as_f64().ok_or("non-numeric per-frame score")?;
            assert!(
                (0.0..=100.0).contains(&score),
                "{id} score out of range: {score}"
            );
        }

        let pooled = &case["scalar_reference"]["pooled"];
        let mean = pooled["mean"].as_f64().ok_or("missing mean")?;
        let hmean = pooled["harmonic_mean"]
            .as_f64()
            .ok_or("missing harmonic_mean")?;
        let min = pooled["min"].as_f64().ok_or("missing min")?;
        let max = pooled["max"].as_f64().ok_or("missing max")?;
        assert!(min <= hmean && hmean <= mean && mean <= max, "{id}");

        // Identity frame 0 must reflect the real oracle value (< 100), not a guessed 100.0.
        if case["case"] == "identity" {
            let f0 = per_frame[0].as_f64().ok_or("missing frame 0")?;
            assert!(f0 < 99.0 && f0 > 95.0, "{id} frame 0 was {f0}");
        }
        if case["case"] == "one-bad-frame" {
            assert!(
                mean - hmean > 40.0,
                "{id} should separate arithmetic and harmonic means"
            );
        }
        if id == "ringing-8bit-vmaf_v0.6.1" {
            ringing_std_8 = per_frame[0].as_f64();
        }
        if id == "ringing-8bit-vmaf_v0.6.1neg" {
            ringing_neg_8 = per_frame[0].as_f64();
        }
    }

    let std_score = ringing_std_8.ok_or("missing ringing-8bit-vmaf_v0.6.1")?;
    let neg_score = ringing_neg_8.ok_or("missing ringing-8bit-vmaf_v0.6.1neg")?;
    assert!(
        neg_score + 2.0 < std_score,
        "NEG model must penalize ringing relative to standard VMAF ({neg_score} vs {std_score})"
    );

    let failures = manifest["failure_cases"]
        .as_array()
        .ok_or("failure_cases is not an array")?;
    let failure_ids: BTreeSet<&str> = failures
        .iter()
        .filter_map(|item| item["id"].as_str())
        .collect();
    for required in [
        "missing-model",
        "corrupt-model",
        "wrong-model",
        "wrong-bit-depth",
        "geometry-mismatch",
        "too-small-geometry",
        "hdr-pq-domain",
        "hdr-hlg-domain",
    ] {
        assert!(
            failure_ids.contains(required),
            "missing required failure case {required}"
        );
    }
    Ok(())
}
