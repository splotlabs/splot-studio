// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the picture area of Compare into the window's `ComparePictures`
//! global.

use slint::{ComponentHandle, Image, ModelRc, SharedString};

use super::refill;
use crate::compare::pictures::{Arrangement, Pane, Pictures, Stage, view};
use studio_ui::{AppWindow, CompareArrangement, ComparePictures, StageState};

// Keep an open selector attached to the same model across frame updates.
fn labels<T: AsRef<str>>(
    current: &ModelRc<SharedString>,
    values: &[T],
    replace: impl FnOnce(ModelRc<SharedString>),
) {
    let rows = values.iter().map(|value| value.as_ref().into()).collect();
    if let Some(rows) = refill(current, rows) {
        replace(rows);
    }
}

fn int(value: u64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn image(pane: &Pane) -> Image {
    pane.pixels
        .clone()
        .map_or_else(Image::default, Image::from_rgb8)
}

/// Pushes the whole picture area of Compare.
///
/// Public so renderer snapshots and UI tests can show a state.
pub fn render_compare_pictures(window: &AppWindow, pictures: &Pictures) {
    let view = view(pictures);
    let global = window.global::<ComparePictures>();
    global.set_available(view.available);
    if !view.available {
        global.set_focus_viewer(false);
    }
    global.set_state(match view.stage {
        Stage::Unavailable => StageState::Unavailable,
        Stage::Loading => StageState::Loading,
        Stage::Picture => StageState::Picture,
    });
    global.set_message(view.message.into());
    global.set_arrangement(match view.arrangement {
        Arrangement::One => CompareArrangement::One,
        Arrangement::Two => CompareArrangement::Two,
        Arrangement::Wipe => CompareArrangement::Wipe,
    });
    let [first, second] = &view.panes;
    global.set_first(image(first));
    global.set_second(image(second));
    global.set_has_first(first.pixels.is_some());
    global.set_has_second(second.pixels.is_some());
    global.set_first_label(first.label.as_str().into());
    global.set_second_label(second.label.as_str().into());
    let (columns, rows) = pictures.sample_grid();
    global.set_grid_width(int(u64::from(columns)));
    global.set_grid_height(int(u64::from(rows)));
    global.set_magnification(view.magnification);
    labels(&global.get_mode_labels(), &view.modes, |rows| {
        global.set_mode_labels(rows);
    });
    global.set_mode_index(int(view.mode as u64));
    global.set_single(view.single);
    global.set_showing_b(view.showing_b);
    global.set_difference(view.difference);
    labels(&global.get_surface_labels(), &view.surfaces, |rows| {
        global.set_surface_labels(rows);
    });
    global.set_surface_index(int(view.surface as u64));
    labels(&global.get_zoom_labels(), &view.zooms, |rows| {
        global.set_zoom_labels(rows);
    });
    global.set_zoom_index(int(view.zoom as u64));
    global.set_tool(view.tool);
    global.set_can_zoom_out(view.can_zoom_out);
    global.set_can_zoom_in(view.can_zoom_in);
    global.set_shared(view.shared);
    global.set_signed(view.signed);
    labels(&global.get_gain_labels(), &view.gains, |rows| {
        global.set_gain_labels(rows);
    });
    global.set_gain_index(int(view.gain as u64));
    global.set_wipe(view.wipe);
    global.set_row(int(view.row));
    global.set_rows(int(view.rows));
    global.set_can_play(view.can_play);
    global.set_playing(view.playing);
    global.set_buffering(view.buffering);
    global.set_playback_status(view.playback_status.into());
    global.set_playback_problem(view.playback_problem);
    global.set_row_text(view.row_text.into());
    global.set_row_status(view.row_status.into());
    global.set_row_unmatched(view.row_unmatched);
    labels(&global.get_notes(), &view.notes, |rows| {
        global.set_notes(rows);
    });
    global.set_sample_x(view.sample_x.into());
    global.set_sample_y(view.sample_y.into());
    labels(&global.get_sample_lines(), &view.sample_lines, |rows| {
        global.set_sample_lines(rows);
    });
    global.set_sample_problem(view.sample_problem);
    global.set_sample_copy(view.sample_copy.into());
    global.set_marker(view.marker.is_some());
    let (x, y) = view.marker.unwrap_or_default();
    global.set_marker_x(x);
    global.set_marker_y(y);
    global.set_spoken(view.spoken.into());
    global.set_can_retry(view.can_retry);
    global.set_can_assume(view.can_assume);
}
