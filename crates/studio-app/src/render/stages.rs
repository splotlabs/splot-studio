// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! How the decoder made one pixel: its value after each step, the picture
//! before and after a step, and the calculation of that step.

mod calculation;
mod report;
pub(crate) use report::report_selection;

use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer, SharedString};
use studio_domain::blocks::BlockEvidence;
use studio_domain::preview::{SamplePlane, SampleRect};
use studio_domain::stages::{DecodeStage, StageRegion, StageSamples};

use super::model;
use super::picture::fact;
use crate::analysis::stages::{Change, Step, TAB, after, before, plane_index};
use crate::analysis::{Analysis, Document, Input, StageInput};
use studio_ui::{AppWindow, Fact, StageInspector, StagePicture, StageStep};

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let view = window.global::<StageInspector>();
    let submit = move |input| send(Input::Stage(input));
    macro_rules! wire {
        ($on:ident, ($($arg:ident),*) => $input:expr) => {
            view.$on({
                let submit = submit.clone();
                move |$($arg),*| submit($input)
            });
        };
    }
    wire!(on_explain_sample, () => StageInput::ExplainSample);
    wire!(on_choose_plane, (index) => StageInput::Plane(index));
    wire!(on_choose_pixel, (x, y) => StageInput::Pixel(
        x.into(),
        y.into()
    ));
    wire!(on_pick, (zoomed, x, y) => StageInput::Pick(zoomed, x, y));
    wire!(on_choose_step, (row) => StageInput::Step(row));
    wire!(on_move_step, (by) => StageInput::MoveStep(by));
    wire!(on_show_difference, (on) => StageInput::Difference(on));
    wire!(on_show_calculation, (open) => StageInput::Calculation(open));
    wire!(on_choose_input, (row) => StageInput::Row(row));
    wire!(on_move_input, (by) => StageInput::MoveRow(by));
    wire!(on_follow_input, (row) => StageInput::Read(row));
    wire!(on_show_advanced, (open) => StageInput::Advanced(open));
    wire!(on_choose, (second, index) => StageInput::Choose(second, index));
    wire!(on_choose_mode, (index) => StageInput::Mode(index));
    wire!(on_choose_zoom, (index) => StageInput::Zoom(index));
    wire!(on_choose_gain, (index) => StageInput::Gain(index));
    wire!(on_choose_grain, (on) => StageInput::Grain(on));
    wire!(on_choose_region, (x, y, w, h) => StageInput::Region([
        x.into(),
        y.into(),
        w.into(),
        h.into()
    ]));
    wire!(on_choose_whole_plane, () => StageInput::WholePlane);
    wire!(on_stop, () => StageInput::Cancel);
    wire!(on_retry, () => StageInput::Retry);
}

pub(super) fn render(window: &AppWindow, analysis: &Analysis) {
    let view = window.global::<StageInspector>();
    let Some(doc) = analysis
        .shown()
        .filter(|doc| doc.evidence.tab == TAB && !doc.layers.shown)
    else {
        view.set_available(false);
        view.set_can_export(false);
        return;
    };
    let stages = &doc.stages;
    let settling = doc.selection_pending() || doc.timeline().resolving();
    let values = doc.stage_values();
    view.set_available(doc.block_query_ready() || settling);
    view.set_busy(stages.busy() || settling);
    view.set_can_stop(stages.busy() && !stages.stopping);
    view.set_dim(!values.is_some_and(|(_, _, current)| current));
    view.set_failure(doc.stage_failure().unwrap_or_default().into());
    let has_chroma = stages.info.is_none_or(|info| info.u.is_some());
    let planes: &[&str] = if has_chroma { &["Y", "U", "V"] } else { &["Y"] };
    view.set_planes(model(planes.iter().map(|name| (*name).into()).collect()));
    view.set_plane(plane_index(stages.plane));
    view.set_x(stages.pixel.0.to_string().into());
    view.set_y(stages.pixel.1.to_string().into());
    view.set_invalid(stages.input_error.is_some());
    view.set_hint(match &stages.input_error {
        Some(error) => error.into(),
        None if stages.chosen => SharedString::default(),
        None => "Click the picture to choose a pixel.".into(),
    });

    let (steps, selected) = doc.stage_steps();
    let row = steps.iter().position(|step| step.stage == selected);
    view.set_step(row.and_then(|row| i32::try_from(row).ok()).unwrap_or(-1));
    view.set_name(label(selected).into());
    view.set_about(about(selected).into());
    view.set_steps(model(steps.iter().map(step_row).collect()));
    view.set_difference(stages.difference);
    view.set_can_difference(!matches!(
        selected,
        DecodeStage::Prediction | DecodeStage::Residual
    ));
    let [left, right] = values.map_or_else(Default::default, |(area, pixel, _)| {
        pictures(doc, area, pixel, selected)
    });
    view.set_before(left);
    view.set_after(right);
    calculation::render(&view, doc, selected);
    view.set_include_grain(stages.include_grain);
    view.set_advanced_open(stages.advanced);
    if stages.advanced {
        advanced(&view, doc, selected);
    } else {
        view.set_can_export(false);
    }
}

fn step_row(step: &Step) -> StageStep {
    let value = match step.value {
        Some(value) if step.stage.is_residual() => signed(value.into()),
        Some(value) => number(value.into()),
        None => String::new(),
    };
    StageStep {
        name: label(step.stage).into(),
        value: value.into(),
        change: match step.change {
            // The last filter already gave this value.
            Change::By(0) if step.stage == DecodeStage::Reference => String::new(),
            other => change(other),
        }
        .into(),
        used: !matches!(step.change, Change::NotUsed | Change::Missing),
        result: step.stage == DecodeStage::Reference,
    }
}

fn change(change: Change) -> String {
    match change {
        Change::None => String::new(),
        Change::By(0) => "No change".into(),
        Change::By(by) => signed(by.into()),
        Change::NotUsed => "Not used".into(),
        Change::Missing => "Not recorded".into(),
    }
}

/// A number with a minus sign that has the width of a digit.
fn number(value: i64) -> String {
    if value < 0 {
        format!("−{}", value.unsigned_abs())
    } else {
        value.to_string()
    }
}

fn signed(value: i64) -> String {
    if value > 0 {
        format!("+{value}")
    } else {
        number(value)
    }
}

const fn plane_letter(plane: SamplePlane) -> &'static str {
    match plane {
        SamplePlane::Y => "Y",
        SamplePlane::U => "U",
        SamplePlane::V => "V",
    }
}

const fn label(stage: DecodeStage) -> &'static str {
    match stage {
        DecodeStage::Prediction => "Prediction",
        DecodeStage::Residual => "Residual (added)",
        DecodeStage::Reconstruction => "Reconstruction",
        DecodeStage::Deblock => "Deblocking",
        DecodeStage::Cdef => "CDEF",
        DecodeStage::Ccso => "CCSO",
        DecodeStage::Restoration => "Loop restoration",
        DecodeStage::Gdf => "Detail filter (GDF)",
        DecodeStage::Reference => "Final picture",
        DecodeStage::Grain => "Film grain",
    }
}

const fn about(stage: DecodeStage) -> &'static str {
    match stage {
        DecodeStage::Prediction => {
            "The decoder guesses this block from pixels near by or from an earlier picture."
        }
        DecodeStage::Residual => {
            "The file stores how the source differs from the prediction. This is that difference."
        }
        DecodeStage::Reconstruction => "The decoder adds the residual to the prediction.",
        DecodeStage::Deblock => "This filter makes the edges between blocks smooth.",
        DecodeStage::Cdef => {
            "This filter removes ringing near edges. It follows the direction of each edge."
        }
        DecodeStage::Ccso => {
            "This filter adds a small offset. The luma pixels around this one select it."
        }
        DecodeStage::Restoration => {
            "This filter brings the picture closer to the source. The file stores its weights."
        }
        DecodeStage::Gdf => "This filter corrects small errors in areas with much detail.",
        DecodeStage::Reference => {
            "This is the decoded picture. Later pictures can predict from it."
        }
        DecodeStage::Grain => {
            "The decoder adds grain only for the display. Later pictures do not use it."
        }
    }
}

/// What the picture of a step shows.
#[derive(Clone, Copy)]
enum Shade<'a> {
    Plain,
    /// The change from another step, with a gain. `None` fits the largest one.
    Signed(&'a StageSamples, Option<i64>),
    Absolute(&'a StageSamples, i64),
}

/// The picture before and after a step.
fn pictures(
    doc: &Document,
    area: &BlockEvidence,
    pixel: (u32, u32),
    stage: DecodeStage,
) -> [StagePicture; 2] {
    let paint = |samples: Option<&StageSamples>, shade: Shade<'_>, name: &str, none: &str| {
        picture(doc, samples, pixel, false, shade).map_or_else(
            || StagePicture {
                name: name.into(),
                message: none.into(),
                ..StagePicture::default()
            },
            |picture| StagePicture {
                name: name.into(),
                ..picture
            },
        )
    };
    let first = before(area, stage, pixel);
    let read = after(area, stage, pixel);
    if stage.is_residual() {
        return [
            paint(first, Shade::Plain, "Prediction", "Not recorded"),
            paint(read, Shade::Plain, "Residual, 0 is gray", "No residual"),
        ];
    }
    let difference = first
        .filter(|_| doc.stages.difference)
        .filter(|first| read.is_some_and(|read| read.can_compare(first)));
    let result = if let Some(first) = difference {
        paint(
            read,
            Shade::Signed(first, None),
            "Difference, 0 is gray",
            "",
        )
    } else {
        paint(read, Shade::Plain, "After", "Not recorded")
    };
    let none = if stage == DecodeStage::Prediction {
        "This is the first step"
    } else {
        "Not recorded"
    };
    [paint(first, Shade::Plain, "Before", none), result]
}

fn picture(
    doc: &Document,
    samples: Option<&StageSamples>,
    pixel: (u32, u32),
    zoomed: bool,
    shade: Shade<'_>,
) -> Option<StagePicture> {
    let samples = samples?;
    let crop = doc.stages.crop(samples.region?, pixel, zoomed);
    let int = |value: u32| i32::try_from(value).unwrap_or_default();
    Some(StagePicture {
        available: true,
        source: image(samples, crop, shade)?,
        columns: int(crop.width),
        rows: int(crop.height),
        column: int(pixel.0.checked_sub(crop.x)?),
        row: int(pixel.1.checked_sub(crop.y)?),
        ..StagePicture::default()
    })
}

fn image(samples: &StageSamples, crop: SampleRect, shade: Shade<'_>) -> Option<Image> {
    let mut values = Vec::with_capacity((crop.width * crop.height) as usize);
    for y in crop.y..crop.y + crop.height {
        for x in crop.x..crop.x + crop.width {
            let value = i64::from(samples.sample(x, y)?);
            values.push(match shade {
                Shade::Plain => value,
                Shade::Signed(first, _) | Shade::Absolute(first, _) => {
                    value - i64::from(first.sample(x, y)?)
                }
            });
        }
    }
    let full = (1_i64 << samples.bit_depth) - 1;
    let largest = values.iter().map(|value| value.abs()).max()?.max(1);
    let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(crop.width, crop.height);
    for (pixel, value) in buffer.make_mut_slice().iter_mut().zip(values) {
        let shown = match shade {
            Shade::Plain if samples.stage.is_residual() => 128 + value * 127 / largest,
            Shade::Plain => value * 255 / full,
            Shade::Signed(_, None) => 128 + value * 127 / largest,
            Shade::Signed(_, Some(gain)) => 128 + value * gain * 127 / full,
            Shade::Absolute(_, gain) => value.abs() * gain * 255 / full,
        };
        let gray = u8::try_from(shown.clamp(0, 255)).ok()?;
        *pixel = Rgb8Pixel {
            r: gray,
            g: gray,
            b: gray,
        };
    }
    Some(Image::from_rgb8(buffer))
}

/// The comparison of two steps, the export and the technical details.
fn advanced(view: &StageInspector<'_>, doc: &Document, selected: DecodeStage) {
    let stages = &doc.stages;
    let names = DecodeStage::ALL.map(|stage| SharedString::from(label(stage)));
    view.set_choices(model(names.into()));
    view.set_first(i32::try_from(stages.compared[0]).unwrap_or_default());
    view.set_second(i32::try_from(stages.compared[1]).unwrap_or_default());
    view.set_mode(stages.mode);
    view.set_gain(stages.gain);
    view.set_zoom(stages.zoom);
    let [a, b] = compared(doc);
    view.set_picture_a(a);
    view.set_picture_b(b);
    view.set_values(model(report::comparison(doc)));
    view.set_copy_text(report::values_text(doc).unwrap_or_default().into());

    let capture = doc.stage_selection();
    let refused = stages
        .region
        .as_ref()
        .and_then(|region| region.as_ref().err());
    let [x, y, width, height] = match (refused, &capture) {
        (Some(typed), _) => typed.clone(),
        (None, Some(StageRegion { region: r, .. })) => {
            [r.x, r.y, r.width, r.height].map(|part| part.to_string())
        }
        (None, None) => Default::default(),
    };
    view.set_region_x(x.into());
    view.set_region_y(y.into());
    view.set_region_width(width.into());
    view.set_region_height(height.into());
    view.set_region_invalid(refused.is_some());
    view.set_export_name(label(selected).into());
    view.set_can_export(doc.stage_export().is_some());
    view.set_export_note(export_note(doc, capture.as_ref()).into());
    view.set_technical(model(report::technical(doc)));
}

fn export_note(doc: &Document, capture: Option<&StageRegion>) -> String {
    let Some(capture) = capture else {
        return "This step has no samples to export.".into();
    };
    if matches!(doc.stages.region, Some(Err(_))) {
        let r = capture.extent;
        return format!(
            "Enter a region inside the plane: {} × {} pixels from ({}, {}).",
            r.width, r.height, r.x, r.y
        );
    }
    if doc
        .summary()
        .is_some_and(|summary| summary.fingerprint.len != capture.digest.bytes)
    {
        return "Read the complete file before you export a step.".into();
    }
    "Choose a private folder, because the temporary files contain samples.".into()
}

fn compared(doc: &Document) -> [StagePicture; 2] {
    let Some((area, pixel, _)) = doc.stage_values() else {
        return Default::default();
    };
    let stages = &doc.stages;
    let gain = 1_i64 << (2 * stages.gain);
    let [a, b] = stages
        .compared
        .map(|at| after(area, DecodeStage::ALL[at], pixel));
    let shade = match (a, stages.mode) {
        (Some(a), 1) => Shade::Signed(a, Some(gain)),
        (Some(a), 2) => Shade::Absolute(a, gain),
        _ => Shade::Plain,
    };
    let comparable = stages.mode == 0 || a.zip(b).is_some_and(|(a, b)| a.can_compare(b));
    let none = |message: &str| StagePicture {
        message: message.into(),
        ..StagePicture::default()
    };
    [
        picture(doc, a, pixel, true, Shade::Plain).unwrap_or_else(|| none("No picture")),
        picture(doc, b.filter(|_| comparable), pixel, true, shade).unwrap_or_else(|| {
            none(if comparable {
                "No picture"
            } else {
                "These steps have different units"
            })
        }),
    ]
}
