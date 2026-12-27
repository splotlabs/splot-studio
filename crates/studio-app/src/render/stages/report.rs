// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The values of the pixel as text, and what identifies them.

use studio_domain::protocol::PROTOCOL_VERSION;
use studio_domain::stages::DecodeStage;

use super::{Document, Fact, TAB, after, calculation, fact, label, number, plane_letter, step_row};
use crate::analysis::stages::Explanation;

/// The two compared steps at the pixel, and their difference.
pub(super) fn comparison(doc: &Document) -> Vec<Fact> {
    let Some((area, (x, y), _)) = doc.stage_values() else {
        return Vec::new();
    };
    let stages = doc.stages.compared.map(|at| DecodeStage::ALL[at]);
    let read = stages.map(|stage| after(area, stage, (x, y)));
    let values = read.map(|samples| samples.and_then(|s| s.sample(x, y)).map(i64::from));
    let mut rows: Vec<Fact> = ["A", "B"]
        .into_iter()
        .zip(stages.into_iter().zip(values))
        .map(|(side, (stage, value))| {
            fact(
                &format!("{side}: {}", label(stage)),
                value.map_or_else(|| "Not recorded".to_owned(), number),
            )
        })
        .collect();
    if let ([Some(a), Some(b)], [Some(first), Some(second)]) = (values, read)
        && first.can_compare(second)
    {
        rows.push(fact("B − A", number(b - a)));
    }
    rows
}

/// Every step of the pixel and the comparison, one value on each line.
pub(super) fn values_text(doc: &Document) -> Option<String> {
    let (area, (x, y), current) = doc.stage_values()?;
    let studio_domain::blocks::BlockEvidenceKind::Stages(scope) = area.query.kind else {
        return None;
    };
    if !current {
        return None;
    }
    let mut lines = vec![format!("{} ({x}, {y})", plane_letter(scope.plane))];
    lines.extend(doc.stage_steps().0.iter().map(|step| {
        let row = step_row(step);
        let value = if row.value.is_empty() {
            row.change
        } else {
            row.value
        };
        format!("{}: {value}", row.name)
    }));
    lines.extend(
        comparison(doc)
            .iter()
            .map(|row| format!("{}: {}", row.label, row.value)),
    );
    // Other programs read a number only with a plain minus sign.
    Some(lines.join("\n").replace('−', "-"))
}

/// What identifies the values: the file, the frame and the decoder.
pub(super) fn technical(doc: &Document) -> Vec<Fact> {
    let Some(capture) = doc.stage_selection() else {
        return Vec::new();
    };
    let count = crate::present::count;
    let frame = capture.frame;
    let layers = frame.layers;
    let mut rows = vec![
        fact("Coded byte", count(frame.coded_offset)),
        fact("Sequence byte", count(frame.sequence_offset)),
        fact("Bit depth", capture.bit_depth.to_string()),
        fact("Extended layer", layers.extended.to_string()),
        fact("Embedded layer", layers.embedded.to_string()),
        fact("Temporal layer", layers.temporal.to_string()),
        fact("Operating point", format!("{:?}", capture.selection)),
        fact(
            "Film grain",
            if capture.include_grain { "On" } else { "Off" },
        ),
    ];
    if let Some(output) = doc.coded_timeline().and_then(|s| s.output_ordinal) {
        rows.push(fact("Picture", count(crate::present::number(output))));
    }
    if let Some(id) = doc
        .stage_operation()
        .and_then(|(evidence, _)| evidence.operation_id())
    {
        rows.push(fact("Calculation", id));
    }
    rows.push(fact("Studio", env!("CARGO_PKG_VERSION")));
    let build = crate::BUILD_COMMIT.unwrap_or("Not recorded");
    rows.push(fact("Studio build", build));
    rows.push(fact("Protocol", PROTOCOL_VERSION.to_string()));
    if !capture.codec_revision.is_empty() {
        rows.push(fact("Splot", capture.codec_revision));
    }
    rows.push(fact(
        "File size",
        crate::present::analysis::byte_count(capture.digest.bytes),
    ));
    rows.push(fact("SHA-256", capture.digest.sha256));
    rows
}

pub(crate) fn report_selection(doc: &Document) -> Option<String> {
    if doc.evidence.tab != TAB || doc.layers.shown {
        return None;
    }
    let mut lines = vec!["Stages of one pixel".to_owned(), values_text(doc)?];
    let selected = doc.stage_steps().1;
    if doc.stages.calculation {
        lines.push(format!("\nCalculation of {}", label(selected)));
        if let Some(shown) = calculation::calculation(doc, selected) {
            lines.extend(shown.lines());
        } else {
            if let Some(Explanation::Failed(message)) = &doc.stages.explanation {
                lines.push(message.clone());
            }
            lines.push("This calculation is not complete.".into());
        }
    }
    lines.push(String::new());
    lines.extend(
        technical(doc)
            .iter()
            .map(|row| format!("{}: {}", row.label, row.value)),
    );
    Some(lines.join("\n"))
}
