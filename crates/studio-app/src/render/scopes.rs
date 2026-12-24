// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Scopes panel: what the samples are, two plots, and the exact values
//! behind them.

use slint::{ComponentHandle, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer};
use studio_domain::preview::scopes::{ScopeQuery, SignalScope};
use studio_domain::preview::{GrainPolicy, SamplePlane};

use super::picture::fact;
use super::{AppWindow, Preview, model};
use crate::present;
use crate::present::number;
use studio_ui::{Fact, ScopeColumn, Scopes};

/// Wires the drawing of the plots and the text of one count. The callbacks are
/// pure: Slint asks again only when the values or the painted size change.
pub(crate) fn bind_drawing(window: &AppWindow) {
    let ui = window.global::<Scopes>();
    ui.on_draw_counts(|bins, width, height, scale, color| {
        let counts: Vec<f32> = bins.iter().map(root).collect();
        let peak = counts.iter().copied().fold(1.0, f32::max);
        draw((width, height), scale, color, counts.len(), |group| {
            let high = counts[group].iter().copied().fold(0.0, f32::max) / peak;
            (high > 0.0).then_some([0.0, high])
        })
    });
    ui.on_draw_columns(|columns, limit, width, height, scale, color| {
        let columns: Vec<_> = columns.iter().collect();
        draw((width, height), scale, color, columns.len(), |group| {
            let low = columns[group.clone()].iter().map(|c| c.low).min()?;
            let high = columns[group].iter().map(|c| c.high).max()?;
            Some([share(low, limit), share(high, limit)])
        })
    });
    ui.on_describe_count(|bins, code| describe_count(&bins, code).into());
}

/// The height of a count. The square root keeps rare values in sight beside a
/// large peak.
#[allow(clippy::cast_precision_loss)] // Only a height.
fn root(count: i32) -> f32 {
    (count.max(0) as f32).sqrt()
}

#[allow(clippy::cast_precision_loss)] // Codes have at most 10 bits.
fn share(code: i32, limit: i32) -> f32 {
    code as f32 / limit.max(1) as f32
}

/// Draws one bar for each physical pixel column. `span` gives the lowest and
/// the highest share of the height for the entries behind that column.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss
)] // Pixel positions inside a panel.
fn draw(
    (width, height): (f32, f32),
    scale: f32,
    color: slint::Color,
    entries: usize,
    span: impl Fn(std::ops::Range<usize>) -> Option<[f32; 2]>,
) -> slint::Image {
    let pixels = |length: f32| (length * scale).round().clamp(0.0, 8192.0) as u32;
    let (width, height) = (pixels(width), pixels(height));
    if width == 0 || height == 0 || entries == 0 {
        return slint::Image::default();
    }
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let (columns, rows) = (width as usize, height as usize);
    let paint = color.to_argb_u8();
    let canvas = buffer.make_mut_slice();
    for x in 0..columns {
        let first = x * entries / columns;
        let end = ((x + 1) * entries).div_ceil(columns).max(first + 1);
        let Some([low, high]) = span(first..end.min(entries)) else {
            continue;
        };
        // A value that every sample has is still a line.
        let top = ((1.0 - high) * rows as f32).clamp(0.0, rows as f32 - 1.0);
        let bottom = ((1.0 - low) * rows as f32).clamp(top + 1.0, rows as f32);
        for y in top as usize..(bottom.ceil() as usize).min(rows) {
            let cover = bottom.min(y as f32 + 1.0) - top.max(y as f32);
            canvas[y * columns + x] = Rgba8Pixel {
                r: paint.red,
                g: paint.green,
                b: paint.blue,
                a: (f32::from(paint.alpha) * cover.clamp(0.0, 1.0)).round() as u8,
            };
        }
    }
    slint::Image::from_rgba8(buffer)
}

fn describe_count(bins: &ModelRc<i32>, code: i32) -> String {
    let at = |code: i32| {
        usize::try_from(code)
            .ok()
            .and_then(|row| bins.row_data(row))
    };
    let Some(count) = at(code) else {
        return String::new();
    };
    let of = |count: i32| u64::try_from(count).unwrap_or_default();
    let total: u64 = bins.iter().map(of).sum();
    format!("Value {code} · {}", amount(of(count), total))
}

/// "12,345 samples, 0.6%".
#[allow(clippy::cast_precision_loss)] // A share with one decimal.
fn amount(count: u64, total: u64) -> String {
    let unit = if count == 1 { "sample" } else { "samples" };
    let share = 100.0 * count as f64 / total.max(1) as f64;
    let share = match count {
        0 => String::new(),
        _ if share < 0.1 => ", under 0.1%".to_owned(),
        _ => format!(", {share:.1}%"),
    };
    format!("{} {unit}{share}", present::count(count))
}

pub(super) fn render(window: &AppWindow, preview: &Preview) {
    if preview.is_playing() {
        // The panel keeps the values of the picture before playback.
        return;
    }
    let ui = window.global::<Scopes>();
    let result = preview.scope_drawn();
    let query = result
        .and_then(|(_, query, data)| data.is_ok().then_some(*query))
        .or_else(|| preview.scope_query());
    ui.set_available(query.is_some());
    ui.set_running(preview.scope_busy());
    ui.set_whole(preview.scope_whole());
    if let Some(query) = query {
        ui.set_title(values_of(&query).into());
        ui.set_detail(area_of(&query).into());
        ui.set_partial(preview.scope_partial());
        ui.set_identity(identity(&query).into());
    }
    let key = result.map_or_default(|(id, _, _)| id.to_string());
    if ui.get_result_id() == key.as_str() {
        return;
    }
    ui.set_repeated(preview.scope_repeated());
    let (measured, error) = match result {
        Some((_, query, Ok(data))) => (Some((query, data)), ""),
        Some((_, _, Err(error))) => (None, error),
        None => (None, ""),
    };
    ui.set_error(error.into());
    show(&ui, measured);
    ui.set_result_id(key.into());
}

/// The samples of the plane in plain words.
fn values_of(query: &ScopeQuery) -> &'static str {
    let rgb = query.info.color.is_some_and(|color| color.matrix == 0);
    match (query.plane, rgb) {
        (SamplePlane::Y, false) => "Luma values",
        (SamplePlane::U, false) => "Blue difference (U) values",
        (SamplePlane::V, false) => "Red difference (V) values",
        // The identity matrix keeps green, blue and red in the three planes.
        (SamplePlane::Y, true) => "Green values",
        (SamplePlane::U, true) => "Blue values",
        (SamplePlane::V, true) => "Red values",
    }
}

fn area_of(query: &ScopeQuery) -> String {
    let region = query.region;
    let output = number(query.output.ordinal);
    let size = format!("{} × {}", region.width, region.height);
    let whole = crate::preview::plane_rect(query.info, query.plane)
        .is_some_and(|all| (all.width, all.height) == (region.width, region.height));
    if whole {
        format!("Output {output} · Whole picture · {size}")
    } else {
        format!("Output {output} · {size} at ({}, {})", region.x, region.y)
    }
}

pub(crate) fn identity(q: &ScopeQuery) -> String {
    let transfer = match q.info.color.map(|c| c.transfer) {
        None | Some(2) => "Unknown transfer".to_owned(),
        Some(id) => studio_domain::preview::hdr_transfer_name(id)
            .map_or_else(|| format!("Transfer code {id}"), str::to_owned),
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

/// The measurement in four lines.
#[allow(clippy::cast_precision_loss)] // An average with one decimal.
fn facts(query: &ScopeQuery, data: &SignalScope) -> Vec<Fact> {
    let counts = || data.histogram.iter().copied().map(u64::from).enumerate();
    let used = || {
        counts()
            .filter(|&(_, count)| count > 0)
            .map(|(code, _)| code)
    };
    let (Some(low), Some(high)) = (used().next(), used().next_back()) else {
        return Vec::new();
    };
    let total: u64 = counts().map(|(_, count)| count).sum();
    let sum: u64 = counts().map(|(code, count)| code as u64 * count).sum();
    // The first of equal counts.
    let (common, count) = counts()
        .rev()
        .max_by_key(|&(_, count)| count)
        .unwrap_or_default();
    let limit = data.histogram.len() - 1;
    let mut facts = vec![
        fact("Range", format!("{low} to {high}, of 0 to {limit}")),
        fact("Average", format!("{:.1}", sum as f64 / total as f64)),
        fact(
            "Most common",
            format!("{common} · {}", amount(count, total)),
        ),
    ];
    if let Some(range) = query.nominal()
        && let Some([below, above]) = data.outside(range.clone())
    {
        let (start, end) = (range.start(), range.end());
        facts.push(fact(
            "Outside",
            match below + above {
                0 => format!("None, all within {start} to {end}"),
                _ => format!(
                    "{} below {start}, {} above {end}",
                    present::count(below),
                    present::count(above)
                ),
            },
        ));
    }
    facts
}

/// The HDR metadata of the picture, or why there is none.
fn hdr(data: &SignalScope) -> (Vec<Fact>, &'static str) {
    use studio_domain::layers::{HdrField, LayerFact};
    let Some(row) = data.hdr.as_deref() else {
        return (
            Vec::new(),
            "Studio could not find the metadata of this picture.",
        );
    };
    if let LayerFact::Hdr {
        content_light: HdrField::Absent,
        mastering_display: HdrField::Absent,
        ..
    } = &row.fact
    {
        return (Vec::new(), "This picture has no HDR metadata.");
    }
    let facts = crate::analysis::layers::detail_rows(row.clone())
        .into_iter()
        .map(|field| fact(&field.label, field.value))
        .collect();
    (facts, "")
}

fn show(ui: &Scopes<'_>, measured: Option<(&ScopeQuery, &SignalScope)>) {
    let int = |count: u32| i32::try_from(count).unwrap_or(i32::MAX);
    ui.set_measured(measured.is_some());
    ui.set_facts(model(
        measured.map_or_default(|(query, data)| facts(query, data)),
    ));
    let (hdr, hdr_note) = measured.map_or_default(|(_, data)| hdr(data));
    ui.set_hdr(model(hdr));
    ui.set_hdr_note(hdr_note.into());
    ui.set_declarations(
        measured
            .map_or_default(|(_, data)| declarations(data))
            .into(),
    );
    ui.set_first(measured.map_or(0, |(query, _)| int(query.region.x)));
    ui.set_light_scale(measured.is_some_and(|(query, _)| query.plane == SamplePlane::Y));
    ui.set_states_range(measured.is_some_and(|(query, _)| query.nominal().is_some()));
    let bins =
        measured.map_or_default(|(_, data)| data.histogram.iter().copied().map(int).collect());
    ui.set_bins(model(bins));
    let columns = measured.map_or_default(|(_, data)| {
        let column = |&[low, high]: &[u16; 2]| ScopeColumn {
            low: low.into(),
            high: high.into(),
        };
        data.columns.iter().map(column).collect()
    });
    ui.set_columns(model(columns));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(
        size: (f32, f32),
        entries: usize,
        span: impl Fn(std::ops::Range<usize>) -> Option<[f32; 2]>,
    ) -> Vec<Vec<u8>> {
        let color = slint::Color::from_rgb_u8(1, 2, 3);
        let image = draw(size, 1.0, color, entries, span);
        let Some(buffer) = image.to_rgba8() else {
            return Vec::new();
        };
        let width = buffer.width() as usize;
        let rows = buffer.as_slice().chunks(width);
        rows.map(|row| row.iter().map(|pixel| pixel.a).collect())
            .collect()
    }

    #[test]
    fn a_plot_keeps_every_peak_and_shows_flat_values() {
        // Two columns for four entries: the peak of each pair stays.
        let shares = [0.0, 1.0, 0.5, 0.0_f32];
        let peaks = image((2.0, 4.0), 4, |group| {
            Some([0.0, shares[group].iter().copied().fold(0.0, f32::max)])
        });
        assert_eq!(peaks, [[255, 0], [255, 0], [255, 255], [255, 255]]);
        // More columns than entries repeat them, and no gap appears.
        let wide = image((4.0, 1.0), 2, |group| {
            (group.start == 0).then_some([0.0, 1.0])
        });
        assert_eq!(wide, [[255, 255, 0, 0]]);
        // A flat value is one row, at both ends of the scale.
        for (at, row) in [(0.0, 3), (1.0, 0)] {
            let flat = image((1.0, 4.0), 1, |_| Some([at, at]));
            let painted: Vec<_> = (0..4).filter(|&y| flat[y][0] > 0).collect();
            assert_eq!(painted, [row]);
        }
        assert_eq!(image((0.0, 4.0), 4, |_| Some([0.0, 1.0])).len(), 0);
        assert_eq!(image((4.0, 4.0), 0, |_| Some([0.0, 1.0])).len(), 0);
    }

    #[test]
    fn a_count_reads_as_a_sentence() {
        let bins = model(vec![1, 0, 12_345, 7_654]);
        for (code, text) in [
            (0, "Value 0 · 1 sample, under 0.1%"),
            (1, "Value 1 · 0 samples"),
            (2, "Value 2 · 12,345 samples, 61.7%"),
            (4, ""),
            (-1, ""),
        ] {
            assert_eq!(describe_count(&bins, code), text);
        }
    }
}
