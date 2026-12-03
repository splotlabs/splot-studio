// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::cell::Cell;

use sha2::{Digest, Sha256};

use super::*;
use crate::artifact::hex;
use crate::picture::Samples;

const ORACLE: &str = include_str!("../../../../../tests/inspect/fixtures/c03-ms-ssim/goldens.txt");
const TOLERANCE: f64 = 2e-10;

#[test]
fn native_planes_match_all_five_independent_terms_and_the_product()
-> Result<(), Box<dyn std::error::Error>> {
    let mut scratch = MsSsim::default();
    let mut lines = ORACLE.lines();
    while let Some(row) = lines.next() {
        let hashes = lines.next().ok_or("Missing fixture hashes.")?;
        check_fixture(&mut scratch, row, hashes)?;
    }
    Ok(())
}

fn check_fixture(
    scratch: &mut MsSsim,
    row: &str,
    hashes: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let fields = row.split_whitespace().collect::<Vec<_>>();
    let [depth, case, width, height, terms @ .., score] = fields.as_slice() else {
        return Err("Missing oracle fields.".into());
    };
    assert_eq!(terms.len(), SCALES);
    let depth = depth.parse::<u8>()?;
    let (width, height) = (width.parse::<usize>()?, height.parse::<usize>()?);
    let peak = (1 << depth) - 1;
    let (mut a, mut b) = (Vec::new(), Vec::new());
    for y in 0..height {
        for x in 0..width {
            let (left, right) = fixture(case, x, y, width, height, peak)?;
            a.push(u16::try_from(left)?);
            b.push(u16::try_from(right)?);
        }
    }

    let (bytes_a, bytes_b);
    let (a, b) = if depth == 8 {
        let bytes = |plane: &[u16]| {
            plane
                .iter()
                .map(|&v| u8::try_from(v))
                .collect::<Result<Vec<_>, _>>()
        };
        bytes_a = bytes(&a)?;
        bytes_b = bytes(&b)?;
        (Samples::Narrow(&bytes_a), Samples::Narrow(&bytes_b))
    } else {
        (Samples::Wide(&a), Samples::Wide(&b))
    };
    let digests = [a, b].map(|samples| match samples {
        Samples::Narrow(bytes) => hex(&Sha256::digest(bytes)),
        Samples::Wide(words) => {
            let bytes: Vec<_> = words.iter().flat_map(|value| value.to_le_bytes()).collect();
            hex(&Sha256::digest(&bytes))
        }
    });
    let expected_hashes = hashes.split_whitespace().collect::<Vec<_>>();
    assert_eq!(digests.as_slice(), expected_hashes, "{depth}-bit {case}");
    let plane =
        |samples| Plane::new(samples, 0, width, width, height).ok_or("Invalid fixture plane.");
    let actual = scratch
        .terms(&plane(a)?, &plane(b)?, depth, &|| false)
        .map_err(|error| error.message)?;
    let score_actual = pool(actual).map_err(|error| error.message)?;
    for (index, (got, expected)) in actual
        .into_iter()
        .chain([score_actual])
        .zip(terms.iter().chain([score]))
        .enumerate()
    {
        let expected = expected.parse::<f64>()?;
        let label = format!("{depth}-bit {case}, result {}", index + 1);
        if *case == "ramp" {
            assert_eq!(got.to_bits(), 1.0_f64.to_bits(), "{label}");
        }
        if *case == "inverted" && index == SCALES {
            assert_eq!(got.to_bits(), 0.0_f64.to_bits(), "{label}");
        }
        assert!(
            (got - expected).abs() <= TOLERANCE,
            "{label}: {got} vs {expected}"
        );
    }
    Ok(())
}

fn fixture(
    case: &str,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    peak: usize,
) -> Result<(usize, usize), &'static str> {
    Ok(match case {
        "flat" => (peak / 4, peak * 5 / 8),
        "ramp" => {
            let value = (13 * x + 7 * y) % (peak + 1);
            (value, value)
        }
        "checker" | "inverted" => {
            let (cell_w, cell_h) = if case == "inverted" { (24, 32) } else { (3, 5) };
            let value = peak * ((x / cell_w + y / cell_h) % 2);
            let invert = case == "inverted" || 4 * x >= 3 * width;
            (value, if invert { peak - value } else { value })
        }
        "blur" => {
            let edge = width / 2 + y / 8 - 10;
            let sample = |x| if x < edge { peak / 8 } else { peak * 7 / 8 };
            let blurred = (x..=x + 6)
                .map(|pos| {
                    if pos < edge + 3 {
                        peak / 8
                    } else {
                        peak * 7 / 8
                    }
                })
                .sum::<usize>();
            (sample(x), blurred / 7)
        }
        "odd_edge" => {
            let center = peak / 2;
            let right = if x == width - 1 || y == height - 1 {
                peak
            } else {
                center
            };
            (center, right)
        }
        _ => return Err("Unknown fixture case."),
    })
}

#[test]
fn geometry_and_scratch_limits_refuse_unsupported_inputs() -> Result<(), &'static str> {
    let mut scratch = MsSsim::default();
    let samples = vec![0; 176 * 176];
    for (width, height) in [(175, 176), (176, 175)] {
        let plane = Plane::packed(&samples, width, height).ok_or("Invalid test geometry.")?;
        let result = scratch.compute(&plane, &plane, 8, &|| false);
        assert_eq!(
            result.err().map(|error| error.code),
            Some(AnalysisFailure::Unsupported)
        );
    }
    assert!(box_buffer_length(8192, 8192).is_ok());
    for (width, height) in [(8194, 8192), (usize::MAX, usize::MAX)] {
        assert_eq!(
            box_buffer_length(width, height)
                .err()
                .map(|error| error.code),
            Some(AnalysisFailure::LimitReached),
        );
    }
    Ok(())
}

#[test]
fn stop_during_box_filter_then_reuse_the_scratch() -> Result<(), String> {
    let samples = vec![131; 176 * 176];
    let plane = Plane::packed(&samples, 176, 176).ok_or("Invalid test plane.")?;
    let calls = Cell::new(0);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 1
    };
    let mut scratch = MsSsim::default();
    let expected = 88 * 88;
    let stopped = scratch.load_box_sums(&plane, &plane, expected, &cancelled);
    assert_eq!(
        stopped.err().map(|error| error.code),
        Some(AnalysisFailure::Cancelled)
    );
    assert_eq!(scratch.box_sums.len(), 88);
    scratch
        .load_box_sums(&plane, &plane, expected, &|| false)
        .map_err(|error| error.message)?;
    calls.set(0);
    let stopped = scratch.compact_box_sums(88, 88, &cancelled);
    assert_eq!(
        stopped.err().map(|error| error.code),
        Some(AnalysisFailure::Cancelled)
    );
    let score = scratch
        .compute(&plane, &plane, 8, &|| false)
        .map_err(|error| error.message)?;
    assert_eq!(score.to_bits(), 1.0_f64.to_bits());
    Ok(())
}

#[test]
fn a_negative_scale_gives_zero_and_cannot_hide_a_nonfinite_scale() -> Result<(), String> {
    let mut terms = [1.0; SCALES];
    terms[SCALES - 1] = -0.5;
    let score = pool(terms).map_err(|error| error.message)?;
    assert_eq!(score.to_bits(), 0.0_f64.to_bits());
    for nonfinite in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        terms[0] = nonfinite;
        assert_eq!(
            pool(terms).err().map(|error| error.code),
            Some(AnalysisFailure::Unsupported)
        );
    }
    Ok(())
}
