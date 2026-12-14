// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Show the recorded terms and precision. Splot supplies each result.

use studio_domain::blocks::{BlockEvidence, DctEvidence, PredictionOperation, SampleOperation};
use studio_domain::protocol::PROTOCOL_VERSION;
use studio_domain::stages::{DecodeStage, StageRegion};

mod filtering;

use super::{Document, StageInspector, StageValue, model};
use crate::analysis::stages::Explanation;

pub(super) fn render(view: &StageInspector<'_>, doc: &Document) {
    let stages = &doc.stages;
    let (label, name, description) = match stages.operation_stage() {
        Some(DecodeStage::Reconstruction) => (
            "Sum",
            "reconstruction",
            "Inspect prediction, residual addition and clipping before loop filters.",
        ),
        Some(DecodeStage::Ccso) => (
            "CCSO",
            "CCSO",
            "Inspect the local filter decision, luma reads and offset before restoration.",
        ),
        Some(DecodeStage::Residual) => (
            "Residual",
            "residual",
            "Inspect the coefficients and inverse transform for this luma sample.",
        ),
        _ => (
            "Prediction",
            "prediction",
            "Inspect the reference samples and rounding for the selected prediction.",
        ),
    };
    view.set_operation_label(label.into());
    view.set_operation_description(description.into());
    view.set_arithmetic("".into());
    view.set_dct_rows(model(Vec::new()));
    view.set_can_explain(doc.can_explain());
    view.set_operands(model(Vec::new()));
    view.set_provenance("".into());
    let text = match &stages.explanation {
        None => String::new(),
        Some(Explanation::Loading) => {
            if stages.stopping {
                "Stopping sample inspection…".into()
            } else {
                format!("Reading {name} operands…")
            }
        }
        Some(Explanation::Failed(message)) => message.clone(),
        Some(Explanation::Ready(evidence, row)) => stages
            .browser
            .as_ref()
            .filter(|_| doc.can_explain())
            .and_then(|b| details(view, evidence, &b.scope, *row))
            .unwrap_or_else(|| "Sample operation unavailable. Select the sample again.".into()),
    };
    view.set_explanation(text.into());
}

fn details(
    view: &StageInspector<'_>,
    evidence: &BlockEvidence,
    scope: &StageRegion,
    row: usize,
) -> Option<String> {
    let id = evidence.operation_id()?;
    let stage = evidence.stages.first()?;
    let region = stage.region?;
    let result = stage.samples.first()?;
    let (name, rounding) = match stage.stage {
        DecodeStage::Reconstruction => ("reconstruction", "Native integers · no rounding"),
        DecodeStage::Ccso => ("CCSO", "Native offset · no rounding"),
        DecodeStage::Prediction => ("prediction", "Round2(s, n) = (s + 2^(n−1)) >> n"),
        DecodeStage::Residual => ("signed residual", "Round2(s, n) = (s + 2^(n−1)) >> n"),
        _ => return None,
    };
    let heading = format!(
        "{:?} ({}, {}) · {}-bit {name} = {result}",
        scope.plane, region.x, region.y, stage.bit_depth
    );
    let operation = match evidence.operation.as_deref()? {
        SampleOperation::Prediction(p) => prediction(view, p, stage.bit_depth),
        SampleOperation::SkippedResidual { block } => format!(
            "Skipped · no inverse transform\nBlock ({}, {}) · {} × {}",
            block.x, block.y, block.width, block.height
        ),
        SampleOperation::Dct(d) => transform(view, d, row),
        SampleOperation::Reconstruction {
            prediction,
            residual,
        } => filtering::reconstruction(*prediction, *residual, stage.bit_depth, *result),
        SampleOperation::Ccso { input, branch } => {
            filtering::ccso(view, *input, *branch, stage.bit_depth, *result)?
        }
    };
    let frame = scope.frame;
    let layers = frame.layers;
    view.set_provenance(format!(
        "{rounding}\nOperation {id}\nCoded byte {} · sequence byte {}\nLayers E/M/T {}/{}/{} · {:?}\nAV2 1.0.0 · Studio {} · protocol {}\nSplot {}\nSHA-256 of {} indexed bytes\n{}",
        frame.coded_offset, frame.sequence_offset, layers.extended, layers.embedded, layers.temporal,
        scope.selection, env!("CARGO_PKG_VERSION"), PROTOCOL_VERSION, scope.codec_revision, scope.digest.bytes, scope.digest.sha256
    ).into());
    Some(format!("{heading}\n{operation}"))
}

fn prediction(
    view: &StageInspector<'_>,
    prediction: &studio_domain::blocks::PredictionEvidence,
    depth: u8,
) -> String {
    let block = prediction.block;
    let (operation, weights) = match &prediction.operation {
        PredictionOperation::DcLeft { shift } | PredictionOperation::DcAbove { shift } => {
            let edge = if matches!(prediction.operation, PredictionOperation::DcLeft { .. }) {
                "left"
            } else {
                "above"
            };
            (
                format!(
                    "DC · {edge} edge · {} equal weights\nRound2(sum, {shift}) · AV2 §7.13.2.10",
                    prediction.operands.len()
                ),
                None,
            )
        }
        PredictionOperation::Horizontal {
            list_index,
            slot,
            vector,
            interpolation,
            origin,
            phase,
            weights,
            shifts: [horizontal, vertical],
        } => {
            let maximum = (1_u16 << depth) - 1;
            (
                format!(
                    "Horizontal · {interpolation} · phase {phase}/16\nList {list_index} · slot {slot} · unscaled\nMotion ({}, {}) in 1/8 luma units\nFirst tap at block origin ({}, {})\nH = Round2(Q7 weighted sum, {horizontal})\nClip Round2(128 × H, {vertical}) to 0…{maximum}.\nAV2 §7.13.3.18 · value × weight",
                    vector.col, vector.row, origin[0], origin[1]
                ),
                Some(weights),
            )
        }
    };
    let rows = prediction
        .operands
        .iter()
        .enumerate()
        .map(|(i, o)| StageValue {
            label: format!("{} · ({}, {})", i + 1, o.x, o.y).into(),
            value: weights
                .map_or_else(
                    || o.value.to_string(),
                    |w| format!("{} × {}", o.value, w[i]),
                )
                .into(),
        })
        .collect();
    view.set_operands(model(rows));
    format!(
        "Block ({}, {}) · {} × {}\n{operation}",
        block.x, block.y, block.width, block.height
    )
}

fn transform(view: &StageInspector<'_>, dct: &DctEvidence, row: usize) -> String {
    let block = dct.block;
    let quant = dct.quantization;
    let [row_shift, column_shift] = dct.shifts;
    let range = 1_i32 << quant.bit_depth;
    let bound = range << 7;
    let tcq = if dct.use_tcq { "on" } else { "off" };
    let scale = if dct.rescale {
        "X = Round2(2896 × D, 12)"
    } else {
        "X = D"
    };
    view.set_dct_rows(model(
        (0..block.height)
            .map(|i| format!("Coefficient row {i}").into())
            .collect(),
    ));
    view.set_selected_row(i32::try_from(row).unwrap_or_default());
    let width = dct.horizontal.len();
    let mut scans = [0; 32];
    for (scan, &offset) in dct.scan.iter().enumerate() {
        let i = usize::from(offset);
        if i / width == row {
            scans[i % width] = scan;
        }
    }
    let mut terms: Vec<_> = dct
        .horizontal
        .iter()
        .enumerate()
        .map(|(x, weight)| {
            let [level, dq] = dct.coefficients[row * width + x];
            StageValue {
                label: format!("{} · ({x}, {row})", scans[x]).into(),
                value: format!("{level} → {dq} · {weight}").into(),
            }
        })
        .collect();
    terms.extend(
        dct.vertical
            .iter()
            .enumerate()
            .map(|(y, [value, weight])| StageValue {
                label: format!("Row {y}").into(),
                value: format!("{value} × {weight}").into(),
            }),
    );
    view.set_operands(model(terms));
    view.set_arithmetic(format!(
        "Inverse quantization · AV2 §7.14.4\nQ index {} · TCQ {tcq} · no matrix\nQ3 scale S · DC {} · AC {}\nM = (|level| × S) mod 2²⁴\nD = sign × floor(Round2(M, 3) / {})\nClip D to −{bound}…{}.\n\nInverse DCT · AV2 §7.15.4.1\n{scale}\nRow = Round2(Σ X × H, {row_shift})\nClip each row to −{bound}…{}.\nResidual = Round2(Σ row × V, {column_shift})\nClip to −{range}…{} before addition.",
        quant.qindex,quant.dc_quant,quant.ac_quant,quant.denominator,bound-1,bound-1,range-1
    ).into());
    format!(
        "Primary DCT × DCT · {} × {}\nOrigin ({}, {}) · EOB {}",
        block.width, block.height, block.x, block.y, dct.eob
    )
}
