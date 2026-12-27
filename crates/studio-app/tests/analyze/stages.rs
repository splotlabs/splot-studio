// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::cell::RefCell;
use std::fs;

use slint::ComponentHandle;
use slint::Model;
use slint::language::ColorScheme;
use slint::platform::Key;
use studio_app::StageInspector;
use studio_app::analysis::Input;
use studio_app::preview::Dirty;

use super::{Rig, Scratch};

const GRAIN: &[u8] = include_bytes!(
    "../../../studio-engine/tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"
);

pub(super) fn inspect(rig: &mut Rig, scratch: &Scratch, clipboard: &RefCell<String>) {
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    let path = scratch.0.join("film grain stages.ivf");
    fs::write(&path, GRAIN).unwrap_or_else(|error| unreachable!("{error}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.idle("the film grain source");
    rig.session.analysis_input(Input::GoTo("2412".into()));
    rig.global().invoke_evidence_view(6);
    rig.idle("the third coded frame");
    studio_app::render_preview(
        &rig.window,
        rig.session.state(),
        rig.session.preview(),
        Dirty {
            picture: true,
            view: true,
            thumbs: false,
        },
    );
    assert!(view(rig).get_available());
    assert!(!view(rig).get_dim(), "read without a click");

    // The advanced tools start closed. The keyboard opens them.
    assert!(!view(rig).get_advanced_open());
    view(rig).invoke_choose_grain(false);
    rig.idle("the steps without grain");
    assert_eq!(view(rig).get_steps().row_count(), 9);
    view(rig).invoke_show_advanced(true);
    rig.idle("the advanced tools");
    activate(rig, "Include the film grain");
    rig.idle("the steps with grain");
    let rows: Vec<_> = view(rig).get_steps().iter().collect();
    assert_eq!(rows.len(), 10);
    assert!(rows.iter().any(|row| row.change == "Not used" && !row.used));
    assert_eq!(rows[9].name, "Film grain");

    view(rig).invoke_choose_pixel("3".into(), "5".into());
    rig.idle("the pixel with grain");
    let rows: Vec<_> = view(rig).get_steps().iter().collect();
    assert_eq!((rows[8].value.as_str(), rows[8].result), ("120", true));
    assert_eq!(
        (rows[9].value.as_str(), rows[9].change.as_str()),
        ("110", "−10")
    );
    // The grain is only for the display, so it is not the selected step.
    assert_ne!(view(rig).get_step(), 9);
    view(rig).invoke_choose(false, 8);
    view(rig).invoke_choose(true, 9);
    view(rig).invoke_choose_mode(1);
    rig.idle("the signed difference");
    assert!(view(rig).get_picture_b().available);
    let values: Vec<_> = view(rig).get_values().iter().map(|row| row.value).collect();
    assert_eq!(values, ["120", "110", "−10"]);
    let before = view(rig).get_picture_b();
    let text = view(rig).get_copy_text();
    view(rig).invoke_choose_gain(2);
    view(rig).invoke_choose_zoom(2);
    rig.idle("the magnified difference");
    let picture = view(rig).get_picture_b();
    assert_eq!((picture.columns, picture.rows), (8, 8));
    assert_ne!(before.source.size(), picture.source.size());
    // The display settings do not change a value.
    assert_eq!(view(rig).get_copy_text(), text);
    copy_values(rig, clipboard, text.as_str());
    rig.snapshot(ColorScheme::Light, 1.0, "stages-light-1x.ppm");
    rig.snapshot(ColorScheme::Dark, 2.0, "stages-dark-2x.ppm");

    view(rig).invoke_choose(false, 1);
    rig.idle("steps with different units");
    assert!(!view(rig).get_picture_b().available);
    assert_eq!(view(rig).get_values().row_count(), 2);

    // Another picture reads the same pixel without a click.
    rig.session.analysis_input(Input::GoTo("2217".into()));
    rig.idle("the second coded frame");
    assert!(!view(rig).get_dim(), "read without a click");
    assert_eq!(view(rig).get_y(), "5");
    view(rig).invoke_choose_pixel("40".into(), "5".into());
    view(rig).invoke_stop();
    rig.idle("the stopped area");
    assert!(!view(rig).get_busy());
    let failure = view(rig).get_failure();
    assert!(failure.contains("stopped"), "{failure}");
    // The values of the last pixel stay on screen.
    assert!(view(rig).get_dim() && view(rig).get_steps().row_count() == 10);
}

/// The copied text has every step of the pixel and the comparison.
fn copy_values(rig: &mut Rig, clipboard: &RefCell<String>, text: &str) {
    assert!(text.starts_with("Y (3, 5)\nPrediction: "), "{text}");
    assert!(
        text.ends_with("Film grain: 110\nA: Final picture: 120\nB: Film grain: 110\nB - A: -10"),
        "{text}"
    );
    activate(rig, "Copy Values");
    assert_eq!(clipboard.borrow().as_str(), text);
}

/// Goes to a control with Tab and presses Return.
fn activate(rig: &mut Rig, label: &str) {
    let reached = (0..64).any(|_| {
        rig.press(Key::Tab);
        rig.animate();
        super::accessibility::focused(&rig.window, label)
    });
    assert!(reached, "Cannot reach {label} with Tab");
    rig.press(Key::Return);
}

fn view(rig: &Rig) -> StageInspector<'_> {
    rig.window.global()
}
