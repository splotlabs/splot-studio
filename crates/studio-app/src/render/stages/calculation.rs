// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The numbers of one step for one pixel. Splot supplies each result.

use studio_domain::blocks::{
    BlockEvidence, CcsoBranch, CcsoLookup, DctEvidence, PredictionEvidence, PredictionOperation,
    SampleOperation, operation_budget,
};
use studio_domain::preview::SampleRect;
use studio_domain::stages::{DecodeStage, StageStatus};
use studio_ui::{StageInspector, StageRead};

use super::{Document, Fact, fact, model, number, signed};
use crate::analysis::stages::{Explanation, samples};

/// A calculation: the formula first, then what goes into it.
#[derive(Default)]
pub(super) struct Calculation {
    pub(super) formula: String,
    note: String,
    /// What the rows of the list are.
    heading: &'static str,
    inputs: Vec<StageRead>,
    /// The coefficients of the selected row of a transform.
    coefficients: Vec<Fact>,
    facts: Vec<Fact>,
}

impl Calculation {
    /// Each value on its own line, for a report.
    pub(super) fn lines(&self) -> impl Iterator<Item = String> + '_ {
        let inputs = self.inputs.iter().map(|input| (&input.label, &input.value));
        let facts = self.coefficients.iter().chain(&self.facts);
        [&self.formula, &self.note]
            .into_iter()
            .filter(|line| !line.is_empty())
            .cloned()
            .chain(
                inputs
                    .chain(facts.map(|fact| (&fact.label, &fact.value)))
                    .map(|(label, value)| format!("{label}: {value}")),
            )
    }
}

/// The calculation of the step on screen, as far as its numbers are known.
pub(super) fn calculation(doc: &Document, stage: DecodeStage) -> Option<Calculation> {
    if stage == DecodeStage::Reconstruction {
        return sum(doc);
    }
    let (evidence, row) = doc.stage_operation()?;
    operation(doc, evidence, row)
}

pub(super) fn render(view: &StageInspector<'_>, doc: &Document, stage: DecodeStage) {
    let stages = &doc.stages;
    let shown = calculation(doc, stage);
    let current = doc.stage_values().is_some_and(|(_, _, current)| current);
    let known = shown.is_some();
    // A step that the decoder did not record has nothing to calculate.
    let offered = stages.can_explain() || !current;
    view.set_can_calculate(known || (offered && operation_budget(stage, stages.plane) > 0));
    view.set_calculation_open(stages.calculation);
    let (loading, problem) = match &stages.explanation {
        // Also beside a sum: a saved one can be different.
        Some(Explanation::Failed(message)) => (false, message.as_str()),
        _ if known => (false, ""),
        Some(Explanation::Ready(..)) => (false, "Studio cannot show this calculation."),
        Some(Explanation::Loading) => (true, ""),
        None => (stages.can_explain() || stages.busy(), ""),
    };
    view.set_calculating(loading);
    view.set_calculation_problem(problem.into());
    let shown = shown.unwrap_or_default();
    view.set_formula(shown.formula.into());
    view.set_formula_note(shown.note.into());
    view.set_inputs_heading(shown.heading.into());
    let row = doc.stage_operation().map_or(0, |(_, row)| row);
    view.set_input_row(i32::try_from(row).unwrap_or_default());
    view.set_inputs(model(shown.inputs));
    view.set_coefficients(model(shown.coefficients));
    view.set_facts(model(shown.facts));
}

fn operation(doc: &Document, evidence: &BlockEvidence, row: usize) -> Option<Calculation> {
    let read = evidence.stages.first()?;
    let result = *read.samples.first()?;
    let mut shown = match evidence.operation.as_deref()? {
        SampleOperation::Prediction(p) => prediction(p, read.bit_depth, result)?,
        SampleOperation::SkippedResidual { block } => Calculation {
            note: "This block has no residual, so the decoder adds nothing.".into(),
            facts: vec![fact("Block", place(*block))],
            ..Calculation::default()
        },
        SampleOperation::Dct(dct) => transform(dct, row, result),
        SampleOperation::Reconstruction { .. } => return sum(doc),
        SampleOperation::Ccso { input, branch } => ccso(*input, *branch, result)?,
    };
    for (index, input) in shown.inputs.iter_mut().enumerate() {
        input.pixel = doc.read_pixel(index).is_some();
    }
    Some(shown)
}

/// The prediction plus the residual. Both are on screen in the list of steps.
fn sum(doc: &Document) -> Option<Calculation> {
    let (area, (x, y), _) = doc.stage_values()?;
    let read = |stage| samples(area, stage).and_then(|s| s.sample(x, y));
    let prediction = read(DecodeStage::Prediction)?;
    let result = read(DecodeStage::Reconstruction)?;
    let residual = match samples(area, DecodeStage::Residual)? {
        skipped if skipped.status == StageStatus::Skipped => None,
        applied => Some(applied.sample(x, y)?),
    };
    let added = residual.unwrap_or_default();
    let most = (1_i32 << samples(area, DecodeStage::Reconstruction)?.bit_depth) - 1;
    // Some blocks change the prediction before the sum, so this is not a sum.
    if (prediction + added).clamp(0, most) != result {
        return None;
    }
    Some(Calculation {
        formula: addition(prediction.into(), added.into(), result),
        note: if residual.is_some() {
            "The prediction plus the residual."
        } else {
            "This block has no residual, so the prediction stays the same."
        }
        .into(),
        facts: vec![
            fact("Prediction", prediction.to_string()),
            fact(
                "Residual",
                residual.map_or_else(|| "None".to_owned(), |value| signed(value.into())),
            ),
            fact("Range", format!("0 to {most}")),
            fact("Specification", "AV2 §7.14.3"),
        ],
        ..Calculation::default()
    })
}

/// The rounded quotient of a sum, and the result of the decoder.
fn quotient(total: i64, divisor: i64, value: i64, result: i32) -> String {
    let equals = equals(value, result);
    if total % divisor == 0 {
        format!("{} ÷ {divisor} {equals}", number(total))
    } else {
        format!(
            "{} ÷ {divisor} {}",
            number(total),
            equals.replacen('=', "≈", 1)
        )
    }
}

/// "= 895", or the limit that the decoder applied to a result out of range.
fn equals(value: i64, result: i32) -> String {
    if value == i64::from(result) {
        format!("= {}", number(value))
    } else {
        format!("= {}, limited to {}", number(value), number(result.into()))
    }
}

fn addition(input: i64, added: i64, result: i32) -> String {
    let sign = if added < 0 { '−' } else { '+' };
    format!(
        "{input} {sign} {} {}",
        added.unsigned_abs(),
        equals(input + added, result)
    )
}

fn place(block: SampleRect) -> String {
    format!(
        "{} × {} at ({}, {})",
        block.width, block.height, block.x, block.y
    )
}

fn input(label: String, value: String) -> StageRead {
    StageRead {
        label: label.into(),
        value: value.into(),
        pixel: false,
    }
}

/// Divides by a power of two and rounds half up, as the decoder does.
const fn round(value: i64, shift: u32) -> i64 {
    if shift == 0 {
        value
    } else {
        (value + (1 << (shift - 1))) >> shift
    }
}

fn prediction(prediction: &PredictionEvidence, depth: u8, result: i32) -> Option<Calculation> {
    let block = fact("Block", place(prediction.block));
    let count = prediction.operands.len();
    match &prediction.operation {
        PredictionOperation::DcLeft { shift } | PredictionOperation::DcAbove { shift } => {
            let edge = if matches!(prediction.operation, PredictionOperation::DcLeft { .. }) {
                "left"
            } else {
                "top"
            };
            let shift = u32::from(*shift);
            let total: i64 = prediction.operands.iter().map(|o| i64::from(o.value)).sum();
            let inputs = prediction
                .operands
                .iter()
                .enumerate()
                .map(|(i, read)| {
                    let label = format!("Edge pixel {} ({}, {})", i + 1, read.x, read.y);
                    input(label, read.value.to_string())
                })
                .collect();
            Some(Calculation {
                formula: quotient(total, 1 << shift, round(total, shift), result),
                note: format!(
                    "The average of {count} pixels along the {edge} edge of the block. The left number is their sum."
                ),
                heading: "Pixels that the decoder read",
                inputs,
                facts: vec![block, fact("Specification", "AV2 §7.13.2.10")],
                ..Calculation::default()
            })
        }
        PredictionOperation::Horizontal {
            list_index,
            slot,
            vector,
            interpolation,
            origin,
            phase,
            weights,
            shifts: [first, second],
        } => {
            let total: i64 = prediction
                .operands
                .iter()
                .zip(weights)
                .map(|(read, weight)| i64::from(read.value) * i64::from(*weight))
                .sum();
            let inputs = prediction
                .operands
                .iter()
                .zip(weights)
                .enumerate()
                .map(|(i, (read, weight))| {
                    let label = format!("Pixel {} ({}, {})", i + 1, read.x, read.y);
                    let value = format!("{} × {}", read.value, number(i64::from(*weight)));
                    input(label, value)
                })
                .collect();
            let divisor = 1_i64 << (first + second).checked_sub(7)?;
            Some(Calculation {
                formula: quotient(
                    total,
                    divisor,
                    round(128 * round(total, *first), *second),
                    result,
                ),
                note: format!(
                    "The block moves between two pixels of an earlier picture, so the decoder mixes {count} pixels. The left number is the sum of each pixel times its weight."
                ),
                heading: "Pixels of the earlier picture and their weights",
                inputs,
                facts: vec![
                    block,
                    fact(
                        "Motion",
                        format!(
                            "{}, {} in 1/8 luma pixels",
                            number(vector.col.into()),
                            number(vector.row.into())
                        ),
                    ),
                    fact("Filter", format!("{interpolation}, phase {phase} of 16")),
                    fact("Reference", format!("List {list_index}, slot {slot}")),
                    fact(
                        "First pixel read",
                        format!("({}, {})", origin[0], origin[1]),
                    ),
                    fact("Rounding", format!("÷ 2^{first}, then × 128 ÷ 2^{second}")),
                    fact("Range", format!("0 to {}", (1_u32 << depth) - 1)),
                    fact("Specification", "AV2 §7.13.3.18"),
                ],
                ..Calculation::default()
            })
        }
    }
}

fn transform(dct: &DctEvidence, row: usize, result: i32) -> Calculation {
    let quant = dct.quantization;
    let [row_shift, column_shift] = dct.shifts.map(u32::from);
    let range = 1_i64 << quant.bit_depth;
    let total: i64 = dct
        .vertical
        .iter()
        .map(|[value, weight]| i64::from(*value) * i64::from(*weight))
        .sum();
    let inputs = dct
        .vertical
        .iter()
        .enumerate()
        .map(|(y, [value, weight])| {
            input(
                format!("Row {y}"),
                format!("{} × {}", number((*value).into()), number((*weight).into())),
            )
        })
        .collect();
    let width = dct.horizontal.len();
    let coefficients = dct
        .horizontal
        .iter()
        .enumerate()
        .filter_map(|(x, weight)| {
            let [level, value] = dct.coefficients.get(row * width + x)?;
            Some(fact(
                &format!("Column {x}"),
                format!(
                    "{} → {} × {}",
                    number((*level).into()),
                    number((*value).into()),
                    number((*weight).into())
                ),
            ))
        })
        .collect();
    let bound = range << 7;
    Calculation {
        formula: quotient(
            total,
            1 << column_shift,
            round(total, column_shift),
            result,
        ),
        note: "The inverse DCT. The left number is the sum of each row times its weight. Select a row to see its coefficients."
            .into(),
        heading: "Rows of the transform and their weights",
        inputs,
        coefficients,
        facts: vec![
            fact("Block", place(dct.block)),
            fact("Coefficients", format!("{} in the file", dct.eob)),
            fact("Quantizer index", quant.qindex.to_string()),
            fact(
                "Quantizer steps",
                format!(
                    "{} for DC, {} for AC, ÷ {}",
                    quant.dc_quant, quant.ac_quant, 8 * i64::from(quant.denominator)
                ),
            ),
            fact(
                "Trellis quantization",
                if dct.use_tcq { "On" } else { "Off" },
            ),
            fact(
                "Row rounding",
                if dct.rescale {
                    format!("× 2896 ÷ 4096, then ÷ {}", 1_i64 << row_shift)
                } else {
                    format!("÷ {}", 1_i64 << row_shift)
                },
            ),
            fact("Row range", format!("−{bound} to {}", bound - 1)),
            fact("Residual range", format!("−{range} to {}", range - 1)),
            fact("Specification", "AV2 §7.14.4 and §7.15.4.1"),
        ],
    }
}

fn ccso(input_value: u16, branch: CcsoBranch, result: i32) -> Option<Calculation> {
    let off = |note: &str| Calculation {
        note: note.into(),
        facts: vec![fact("Value after CDEF", input_value.to_string())],
        ..Calculation::default()
    };
    match branch {
        CcsoBranch::PlaneDisabled => Some(off("The filter is off for this plane.")),
        CcsoBranch::UnitDisabled => Some(off("The filter is off for this part of the picture.")),
        CcsoBranch::Applied(lookup) => applied(input_value, lookup, result),
    }
}

fn applied(input_value: u16, lookup: CcsoLookup, result: i32) -> Option<Calculation> {
    let ([first, second], band) = lookup.classes()?;
    let [center, a, b] = lookup.luma;
    let class = |tap: u16, class: u8| {
        let difference = i64::from(tap) - i64::from(center.value);
        format!("{}, class {class}", signed(difference))
    };
    let inputs = ["This place", "First neighbor", "Second neighbor"]
        .into_iter()
        .zip(lookup.luma)
        .map(|(name, read)| {
            input(
                format!("{name} Y ({}, {})", read.x, read.y),
                read.value.to_string(),
            )
        })
        .collect();
    Some(Calculation {
        formula: addition(input_value.into(), lookup.offset.into(), result),
        note: format!(
            "The value after CDEF plus an offset. Three luma pixels select the offset {} from a table.",
            signed(lookup.offset.into())
        ),
        heading: "Luma pixels that select the offset",
        inputs,
        facts: vec![
            fact("Luma values", "Before CDEF"),
            fact("First difference", class(a.value, first)),
            fact("Second difference", class(b.value, second)),
            fact(
                "Class limits",
                format!(
                    "−{0} and {0}, {1} classes",
                    lookup.quant_step, lookup.intervals
                ),
            ),
            fact(
                "Brightness band",
                format!("{} ÷ {} = {band}", center.value, 1_u32 << lookup.band_shift),
            ),
            fact(
                "Table index",
                format!(
                    "({first} × {} + {second}) × {} + {band} = {}",
                    lookup.intervals, lookup.bands, lookup.index
                ),
            ),
            fact("Specification", "AV2 §7.19.1"),
        ],
        ..Calculation::default()
    })
}
