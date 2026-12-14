// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Show the recorded terms and precision. Only the decoder produces a prediction.

use studio_domain::blocks::{BlockEvidence, PredictionOperation};
use studio_domain::protocol::PROTOCOL_VERSION;
use studio_domain::stages::StageRegion;

use super::{Document, StageInspector, StageValue, model};
use crate::analysis::stages::Explanation;

pub(super) fn render(view: &StageInspector<'_>, doc: &Document) {
    let stages = &doc.stages;
    view.set_can_explain(doc.can_explain());
    view.set_operands(model(Vec::new()));
    view.set_provenance("".into());
    let text = match &stages.explanation {
        None => String::new(),
        Some(Explanation::Loading) => if stages.stopping {
            "Stopping prediction inspection…"
        } else {
            "Reading prediction operands…"
        }
        .into(),
        Some(Explanation::Failed(message)) => message.clone(),
        Some(Explanation::Ready(evidence)) => stages
            .browser
            .as_ref()
            .filter(|_| doc.can_explain())
            .and_then(|b| details(view, evidence, &b.scope))
            .unwrap_or_else(|| "Prediction unavailable. Select the sample again.".into()),
    };
    view.set_explanation(text.into());
}

fn details(
    view: &StageInspector<'_>,
    evidence: &BlockEvidence,
    scope: &StageRegion,
) -> Option<String> {
    let id = evidence.prediction_id()?;
    let prediction = evidence.prediction.as_ref()?;
    let stage = evidence.stages.first()?;
    let region = stage.region?;
    let result = stage.samples.first()?;
    let block = prediction.block;
    let heading = format!(
        "{:?} ({}, {}) · {}-bit prediction = {result}\nBlock ({}, {}) · {} × {}",
        scope.plane,
        region.x,
        region.y,
        stage.bit_depth,
        block.x,
        block.y,
        block.width,
        block.height
    );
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
            let maximum = (1_u16 << stage.bit_depth) - 1;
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
    let frame = scope.frame;
    let layers = frame.layers;
    view.set_provenance(format!(
        "Round2(s, n) = (s + 2^(n−1)) >> n\nOperation {id}\nCoded byte {} · sequence byte {}\nLayers E/M/T {}/{}/{} · {:?}\nAV2 1.0.0 · Studio {} · protocol {}\nSplot {}\nSHA-256 of {} indexed bytes\n{}",
        frame.coded_offset, frame.sequence_offset, layers.extended, layers.embedded, layers.temporal,
        scope.selection, env!("CARGO_PKG_VERSION"), PROTOCOL_VERSION, scope.codec_revision, scope.digest.bytes, scope.digest.sha256
    ).into());
    Some(format!("{heading}\n{operation}"))
}
