// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! BT.2100 reference display light. Only the probe tests run these equations.

use studio_domain::preview::PictureColor;

fn pq(encoded: f64) -> f64 {
    let v = encoded.powf(32.0 / 2523.0);
    let scaled = (v - 3424.0 / 4096.0).max(0.0) / (2413.0 / 128.0 - 2392.0 / 128.0 * v);
    10_000.0 * scaled.powf(16_384.0 / 2610.0)
}

fn hlg_scene(encoded: f64) -> f64 {
    const A: f64 = 0.178_832_77;
    if encoded <= 0.5 {
        return encoded * encoded / 3.0;
    }
    let c = 0.5 - A * (4.0 * A).ln();
    (((encoded - c) / A).exp() + 1.0 - 4.0 * A) / 12.0
}

fn reference(words: [u16; 3], color: Option<PictureColor>) -> Option<[f64; 3]> {
    let color = color?;
    if color.primaries != 9 || color.matrix != 9 || words.iter().any(|&v| v > 1023) {
        return None;
    }
    let [y, u, v] = words.map(f64::from);
    let (y, span) = if color.full_range {
        (y / 1023.0, 1023.0)
    } else {
        ((y - 64.0) / 876.0, 896.0)
    };
    let r = y + 1.4746 * (v - 512.0) / span;
    let b = y + 1.8814 * (u - 512.0) / span;
    let g = (y - 0.2627 * r - 0.0593 * b) / 0.6780;
    let rgb = [r, g, b];
    if rgb.iter().any(|v| !(0.0..=1.0).contains(v)) {
        return None;
    }
    match color.transfer {
        16 => Some(rgb.map(pq)),
        18 => {
            // HLG uses the scene luminance for the gain of all three channels.
            let scene = rgb.map(hlg_scene);
            let luma = 0.2627 * scene[0] + 0.6780 * scene[1] + 0.0593 * scene[2];
            Some(scene.map(|v| 1000.0 * luma.powf(0.2) * v))
        }
        _ => None,
    }
}

const PQ: PictureColor = PictureColor {
    primaries: 9,
    matrix: 9,
    transfer: 16,
    full_range: false,
};

#[test]
fn c20_display_contract() -> Result<(), Box<dyn std::error::Error>> {
    type Patch = ([u16; 3], [f64; 3], [f64; 3]);
    #[derive(serde::Deserialize)]
    struct Chart {
        limited: [Patch; 17],
        full: [Patch; 7],
    }
    let chart: Chart = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/c20-display-contract.json"
    ))?;
    for (full_range, patches) in [(false, &chart.limited[..]), (true, &chart.full[..])] {
        for &(words, expected_pq, expected_hlg) in patches {
            for (transfer, expected) in [(16, expected_pq), (18, expected_hlg)] {
                let color = PictureColor {
                    full_range,
                    transfer,
                    ..PQ
                };
                let actual = reference(words, Some(color)).ok_or("Unsupported test patch")?;
                for (value, wanted) in actual.into_iter().zip(expected) {
                    assert!(
                        (value - wanted).abs() < 1e-8,
                        "{color:?} {words:?}: {actual:?} vs {expected:?}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn no_inferred_color_or_silent_clipping() {
    for color in [
        None,
        Some(PictureColor { transfer: 2, ..PQ }),
        Some(PictureColor { primaries: 1, ..PQ }),
        Some(PictureColor { matrix: 10, ..PQ }),
    ] {
        assert_eq!(reference([502, 512, 512], color), None);
    }
    for words in [
        [63, 512, 512],
        [941, 512, 512],
        [64, 64, 64],
        [1024, 512, 512],
    ] {
        assert_eq!(reference(words, Some(PQ)), None);
    }
}
