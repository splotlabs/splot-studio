// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::cell::Cell;

use sha2::{Digest, Sha256};

use super::*;
use crate::picture::Samples;

const FIXTURE: &[u8] = include_bytes!("c03-ssim.bin");
const SHA256: &str = "fd5c88be5ccd61e9f9fb0b3f6e90da3b600d9a33a540694db5e8b3ae851cc60a";

// The direct 2D decimal oracle in c03-ssim.py gives these per-plane scores.
// The tolerance allows f64 roundoff in the two-pass filter and the mean.
const TOLERANCE: f64 = 1e-12;
const GOLDENS: &[(&str, usize, usize, u8, f64)] = &[
    ("identity-8", 13, 15, 8, 1.0),
    ("identity-10", 17, 13, 10, 1.0),
    ("flat-8", 11, 11, 8, 0.923_114_479_274_227_7),
    ("flat-10", 11, 11, 10, 0.914_145_659_711_553_3),
    ("impulse", 17, 13, 8, 0.955_348_676_509_45),
    ("edge", 13, 11, 10, -0.763_972_114_685_383_6),
    ("tile-edge", 141, 13, 8, 0.935_896_983_505_118_8),
    ("420-y", 23, 25, 10, 1.0),
    ("420-u", 12, 13, 10, 0.851_340_967_233_669_8),
    ("420-v", 12, 13, 10, 1.0),
];

#[test]
fn native_planes_match_the_independent_goldens() -> Result<(), String> {
    assert_eq!(crate::artifact::hex(&Sha256::digest(FIXTURE)), SHA256);
    let mut remaining = FIXTURE;
    for &(name, width, height, depth, expected) in GOLDENS {
        let bytes = width * height * if depth == 8 { 1 } else { 2 };
        let (a, rest) = remaining.split_at(bytes);
        let (b, rest) = rest.split_at(bytes);
        remaining = rest;

        let (wide_a, wide_b);
        let (a, b) = if depth == 8 {
            (
                Plane::new(Samples::Narrow(a), 0, width, width, height),
                Plane::new(Samples::Narrow(b), 0, width, width, height),
            )
        } else {
            let unpack = |data: &[u8]| {
                let (pairs, leftover) = data.as_chunks::<2>();
                assert_eq!(leftover, b"");
                pairs
                    .iter()
                    .copied()
                    .map(u16::from_le_bytes)
                    .collect::<Vec<_>>()
            };
            wide_a = unpack(a);
            wide_b = unpack(b);
            (
                Plane::packed(&wide_a, width, height),
                Plane::packed(&wide_b, width, height),
            )
        };
        let a = a.ok_or(name)?;
        let b = b.ok_or(name)?;
        let score = ssim(&a, &b, depth, &|| false).map_err(|error| error.message)?;
        if expected.to_bits() == 1.0_f64.to_bits() {
            assert_eq!(score.to_bits(), expected.to_bits(), "{name}");
        } else {
            assert!(
                (score - expected).abs() <= TOLERANCE,
                "{name}: {score} vs {expected}"
            );
        }
    }
    assert_eq!(remaining, b"");
    Ok(())
}

#[test]
fn visible_samples_ignore_padding_and_storage_width() -> Result<(), String> {
    let (_, width, height, depth, _) = GOLDENS[0];
    let packed = &FIXTURE[..width * height];
    let stride = width + 3;
    let offset = 2;
    let mut wide = vec![u16::MAX; stride * height];
    for (y, row) in packed.chunks_exact(width).enumerate() {
        let start = offset + y * stride;
        for (sample, &value) in wide[start..start + width].iter_mut().zip(row) {
            *sample = u16::from(value);
        }
    }
    let a = Plane::new(Samples::Wide(&wide), offset, stride, width, height).ok_or("wide")?;
    let b = Plane::new(Samples::Narrow(packed), 0, width, width, height).ok_or("narrow")?;
    let score = ssim(&a, &b, depth, &|| false).map_err(|error| error.message)?;
    assert_eq!(score.to_bits(), 1.0_f64.to_bits());
    Ok(())
}

#[test]
fn unsupported_planes_return_no_score() -> Result<(), &'static str> {
    let legal = [512_u16; 11 * 12];
    let over_range = [1024_u16; 11 * 11];
    let valid = Plane::packed(&legal, 11, 11).ok_or("valid")?;
    let wrong_size = Plane::packed(&legal, 11, 12).ok_or("wrong size")?;
    let tiny = Plane::packed(&legal, 11, 10).ok_or("tiny")?;
    let invalid = Plane::packed(&over_range, 11, 11).ok_or("invalid sample")?;
    assert!(Plane::packed(&[], 0, 0).is_none());
    for (a, b, depth) in [
        (valid, wrong_size, 10),
        (tiny, tiny, 10),
        (valid, valid, 16),
        (valid, invalid, 10),
    ] {
        assert!(matches!(
            ssim(&a, &b, depth, &|| false),
            Err(error) if error.code == AnalysisFailure::Unsupported
        ));
    }
    Ok(())
}

#[test]
fn cancellation_after_a_complete_window_returns_no_score() -> Result<(), &'static str> {
    let raw = [64_u8; 11 * 15];
    let plane = Plane::new(Samples::Narrow(&raw), 0, 11, 11, 15).ok_or("plane")?;
    let checks = Cell::new(0);
    let cancelled = || {
        checks.set(checks.get() + 1);
        checks.get() == 12
    };
    assert!(matches!(
        ssim(&plane, &plane, 8, &cancelled),
        Err(error) if error.code == AnalysisFailure::Cancelled
    ));
    Ok(())
}
