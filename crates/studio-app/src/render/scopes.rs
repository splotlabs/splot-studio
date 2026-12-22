// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Plot summaries preserve peaks. Numeric access uses the complete measurement.

use slint::ComponentHandle;
use studio_domain::preview::GrainPolicy;
use studio_domain::preview::scopes::{ScopeQuery, SignalScope};

use super::{AppWindow, Preview, model};
use crate::present;
use crate::present::number;
use crate::ui::{ScopeBar, ScopeColumn, Scopes};

const GROUPS: usize = 128;

pub(super) fn render(window: &AppWindow, preview: &Preview) {
    let ui = window.global::<Scopes>();
    let query = preview.scope_query();
    ui.set_available(query.is_some());
    ui.set_running(preview.scope_running());
    if let Some(q) = query {
        let r = q.region;
        let area = preview
            .scope_result()
            .and_then(|(_, query, data)| data.ok().map(|_| query.region))
            .unwrap_or(r);
        ui.set_columns(i32::try_from(area.width).unwrap_or_default());
        ui.set_rows(i32::try_from(area.height).unwrap_or_default());
        ui.set_first(i32::try_from(area.x).unwrap_or_default());
        ui.set_start_row(i32::try_from(area.y).unwrap_or_default());
        ui.set_display(format!("Output {}", number(q.output.ordinal)).into());
        ui.set_partial(preview.scope_partial());
        ui.set_identity(identity(&q).into());
    }
    let Some((id, query, result)) = preview.scope_result() else {
        if !ui.get_result_id().is_empty() {
            ui.set_result_id("".into());
            ui.set_repeated(false);
            ui.set_declarations("".into());
            ui.set_showing_byte("".into());
            ui.set_range_note("".into());
            ui.set_title("".into());
            ui.set_summary("".into());
            ui.set_error("".into());
            ui.set_bins(model(Vec::new()));
            ui.set_extrema(model(Vec::new()));
            ui.set_histogram(model(Vec::new()));
            ui.set_waveform(model(Vec::new()));
        }
        return;
    };
    let key = id.to_string();
    if ui.get_result_id() == key.as_str() {
        return;
    }
    ui.set_title("".into());
    ui.set_summary("".into());
    ui.set_error("".into());
    match result {
        Ok(data) => show(&ui, query, data),
        Err(error) => ui.set_error(error.into()),
    }
    ui.set_repeated(preview.scope_repeated());
    ui.set_result_id(key.into());
}

pub(crate) fn identity(q: &ScopeQuery) -> String {
    let transfer = match q.info.color.map(|c| c.transfer) {
        Some(16) => "PQ".to_owned(),
        Some(18) => "HLG".to_owned(),
        None | Some(2) => "Unknown transfer".to_owned(),
        Some(id) => format!("Transfer code {id}"),
    };
    let grain = match q.grain {
        GrainPolicy::Apply => "Grain enabled",
        GrainPolicy::Skip => "Before grain",
    };
    let area = crate::preview::plane_rect(q.info, q.plane).unwrap_or(q.region);
    let output = q.output;
    let layer = format!(
        "Extended layer {}, embedded {}, temporal {}",
        output.extended_layer, output.embedded_layer, output.temporal_layer
    );
    let showing = output.showing_offset.map_or_else(
        || "Display byte unknown".to_owned(),
        |b| format!("Display byte {b}"),
    );
    format!(
        "Output {} · {:?} {} × {} · {}-bit · {transfer} · {grain}\n{layer} · {showing}",
        number(output.ordinal),
        q.plane,
        area.width,
        area.height,
        q.info.bit_depth
    )
}

pub(crate) fn declarations(data: &SignalScope) -> String {
    use std::fmt::Write as _;
    let Some(row) = data.hdr.as_deref() else {
        return "Unavailable. Studio could not verify the display unit and layer.".into();
    };
    let mut text = String::new();
    for field in crate::analysis::layers::detail_rows(row.clone()) {
        if !text.is_empty() {
            text.push('\n');
        }
        let _ = write!(text, "{} · {}", field.label, field.value);
        if let Some(byte) = field.origin {
            let _ = write!(text, " · OBU at byte {byte}");
        }
        let _ = write!(text, "\n{}", field.context);
    }
    text
}

pub(crate) fn measurement(query: &ScopeQuery, data: &SignalScope) -> (String, String, String) {
    let r = query.region;
    let count = u64::from(r.width) * u64::from(r.height);
    let low = data
        .histogram
        .iter()
        .position(|&n| n > 0)
        .unwrap_or_default();
    let high = data
        .histogram
        .iter()
        .rposition(|&n| n > 0)
        .unwrap_or_default();
    let title = if low == high {
        format!("Every value is {low}")
    } else {
        format!("Values from {low} to {high}")
    };
    let samples = if count == 1 { "sample" } else { "samples" };
    let summary = format!(
        "{} {:?} {samples}, {} × {} at ({}, {}). Codes go from 0 to {}.",
        present::count(count),
        query.plane,
        r.width,
        r.height,
        r.x,
        r.y,
        data.histogram.len() - 1
    );
    let note = query
        .nominal()
        .and_then(|range| {
            let [below, above] = data.outside(range.clone())?;
            Some(format!(
                "Nominal range {}–{}: {} below, {} above.",
                range.start(),
                range.end(),
                present::count(below),
                present::count(above)
            ))
        })
        .unwrap_or_else(|| "The stream does not state its nominal range.".into());
    (title, summary, note)
}

fn show(ui: &Scopes<'_>, query: &ScopeQuery, data: &SignalScope) {
    let (title, summary, note) = measurement(query, data);
    ui.set_title(title.into());
    ui.set_summary(summary.into());
    ui.set_declarations(declarations(data).into());
    ui.set_showing_byte(
        query
            .output
            .showing_offset
            .map_or_default(|v| v.to_string())
            .into(),
    );
    ui.set_range_note(note.into());
    ui.set_bins(model(
        data.histogram
            .iter()
            .map(|&v| i32::try_from(v).unwrap_or_default())
            .collect(),
    ));
    ui.set_extrema(model(
        data.columns
            .iter()
            .map(|&[lo, hi]| ScopeColumn {
                low: lo.into(),
                high: hi.into(),
            })
            .collect(),
    ));
    plot(ui, data);
}

#[allow(clippy::cast_precision_loss)] // Only normalized plot heights use floats.
fn plot(ui: &Scopes<'_>, data: &SignalScope) {
    let last = data.histogram.len() - 1;
    let codes = data.histogram.len().div_ceil(GROUPS);
    let groups: Vec<u64> = data
        .histogram
        .chunks(codes)
        .map(|g| g.iter().copied().map(u64::from).sum())
        .collect();
    let peak = groups.iter().copied().max().unwrap_or(1);
    ui.set_histogram(model(
        groups
            .into_iter()
            .map(|v| ScopeBar {
                low: 0.,
                high: if v == 0 { -1. } else { v as f32 / peak as f32 },
            })
            .collect(),
    ));
    ui.set_histogram_note(
        format!(
            "0–{last} · {codes} codes per bar · Peak {} samples",
            present::count(peak)
        )
        .into(),
    );
    let width = data.columns.len().div_ceil(GROUPS);
    let columns = data
        .columns
        .chunks(width)
        .map(|group| {
            let [lo, hi] = group
                .iter()
                .fold([u16::MAX, 0], |[a, b], &[l, h]| [a.min(l), b.max(h)]);
            ScopeBar {
                low: f32::from(lo) / last as f32,
                high: f32::from(hi) / last as f32,
            }
        })
        .collect();
    ui.set_waveform(model(columns));
    let grouping = if width == 1 {
        "Each column".into()
    } else {
        format!("Up to {width} columns per bar")
    };
    ui.set_waveform_note(format!("{grouping} · Min to max · 0–{last} bottom to top").into());
}
