// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::{Details, fact};
use studio_domain::blocks::{CcsoBranch, ResidualInput};

fn addition(input: u16, delta: i32, depth: u8, result: i32) -> String {
    let sum = i64::from(input) + i64::from(delta);
    let maximum = (1_u16 << depth) - 1;
    let sign = if delta < 0 { '−' } else { '+' };
    let clip = if sum == i64::from(result) {
        "In range"
    } else {
        "Clipped"
    };
    format!(
        "{input} {sign} {} = {sum}\n{clip} · Clip1({sum}, 0…{maximum}) = {result}",
        delta.unsigned_abs()
    )
}

pub(super) fn reconstruction(
    prediction: u16,
    residual: ResidualInput,
    depth: u8,
    result: i32,
) -> String {
    let operation = match residual {
        ResidualInput::Skipped => {
            format!("Residual skipped\nPrediction {prediction} passes through unchanged.")
        }
        ResidualInput::Applied { value } => format!(
            "Prediction + signed residual\n{}",
            addition(prediction, value, depth, result)
        ),
    };
    format!("Before loop filters · AV2 §7.14.3\n{operation}")
}

pub(super) fn ccso(
    view: &mut Details,
    input: u16,
    branch: CcsoBranch,
    depth: u8,
    result: i32,
) -> Option<String> {
    let path = match branch {
        CcsoBranch::PlaneDisabled => "Skipped · plane disabled".to_owned(),
        CcsoBranch::UnitDisabled => "Skipped · unit disabled on active plane".to_owned(),
        CcsoBranch::Applied(t) => {
            let ([first, second], band) = t.classes()?;
            let [center, a, b] = t.luma;
            let difference = |tap: u16| i32::from(tap) - i32::from(center.value);
            let rows = ["Center", "Tap 1", "Tap 2"]
                .into_iter()
                .zip(t.luma)
                .map(|(name, sample)| {
                    fact(
                        &format!("{name} · Y ({}, {})", sample.x, sample.y),
                        sample.value.to_string(),
                    )
                })
                .collect();
            view.operands = rows;
            let threshold = t.quant_step;
            let upper = if t.intervals == 3 {
                format!("Above {threshold} → 2\n")
            } else {
                String::new()
            };
            let lower = -threshold;
            let sum = addition(input, i32::from(t.offset), depth, result);
            view.arithmetic = format!(
                "Tap − center · {} classes\nBelow {lower} → 0\n{upper}Otherwise → 1\n{} → {first} · {} → {second}\nBand {} >> {} = {band}\nIndex ({first} × {} + {second}) × {} + {band} = {}\nScaled offset {:+}\n{sum}",
                t.intervals,
                difference(a.value),
                difference(b.value),
                center.value,
                t.band_shift,
                t.intervals,
                t.bands,
                t.index,
                t.offset
            );
            let effect = if i32::from(input) == result {
                "unchanged"
            } else {
                "changed"
            };
            format!("Applied · {effect}\nDeblocked luma before CDEF")
        }
    };
    Some(format!(
        "Before restoration · AV2 §7.19.1\nInput after CDEF {input}\n{path}"
    ))
}
