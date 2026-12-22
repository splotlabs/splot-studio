// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The external reference scenarios of the Compare workspace test. They
//! use the window and the session of the [`Rig`] of the parent test.

use studio_domain::compare::{AlignmentRefusal, Position};
use studio_domain::protocol::Event;

use super::*;

/// The reference import runs through the compiled Compare workspace and its normal worker routes.
#[allow(clippy::too_many_lines)]
pub(super) fn external_reference(rig: &mut Rig, scratch: &Scratch, stream: &Path) {
    let path = scratch.media("reference.yuv");
    let mut bytes = Vec::new();
    for frame in 0_u8..5 {
        for y in 0..36 {
            for x in 0..64 {
                bytes.push((x + 3 * y + 7 * frame) % 200 + 16);
            }
        }
        bytes.extend([128; 32 * 18 * 2]);
    }
    fs::write(&path, &bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let layout = r#"{
        "width": 64, "height": 36,
        "sample_format": { "bit_depth": 8, "chroma": "yuv420" },
        "storage_bits": 8, "endianness": "none",
        "planes": [
            { "name": "y", "width": 64, "height": 36, "row_bytes": 64 },
            { "name": "u", "width": 32, "height": 18, "row_bytes": 32 },
            { "name": "v", "width": 32, "height": 18, "row_bytes": 32 }
        ],
        "frame_bytes": 3456, "frames": 5, "frame_rate": null,
        "primaries": null, "transfer": null, "matrix": null,
        "full_range": false, "chroma_position": null
    }"#;

    initial_reference_with_result(rig, scratch, stream, &bytes, layout);

    // Reach Import Reference with the keyboard. Discard actions from other controls.
    let pick = (0..30).find_map(|_| {
        rig.press(Key::Tab);
        rig.press(Key::Return);
        rig.inputs
            .borrow_mut()
            .drain(..)
            .find(|input| *input == Input::PickReference)
    });
    let pick =
        pick.unwrap_or_else(|| unreachable!("Import Reference must be available by keyboard"));
    rig.picks.push_back(path.clone());
    rig.inputs.borrow_mut().push(pick);
    rig.settle("reference setup", ANSWER_TIMEOUT, |_| true);
    assert!(rig.global().get_reference_setup());
    assert_eq!(rig.global().get_reference_name(), "reference.yuv");
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-reference-setup-light.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        2.0,
        "compare-reference-setup-light-2x.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        1.0,
        "compare-reference-setup-dark.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "compare-reference-setup-dark-2x.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Light,
        1.0,
        460.0,
        "compare-reference-setup-light-min-window.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Dark,
        1.0,
        460.0,
        "compare-reference-setup-dark-min-window.ppm",
    );

    // Capture a valid raw layout at normal and minimum Compare widths.
    rig.press(Key::DownArrow);
    rig.press(Key::DownArrow);
    rig.press(Key::Tab);
    rig.press(Key::DownArrow);
    rig.press(Key::Tab);
    rig.press(layout);
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-reference-raw-layout-light.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        2.0,
        "compare-reference-raw-layout-light-2x.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        1.0,
        "compare-reference-raw-layout-dark.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "compare-reference-raw-layout-dark-2x.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Light,
        1.0,
        716.0,
        "compare-reference-raw-layout-light-min-width.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Light,
        2.0,
        716.0,
        "compare-reference-raw-layout-light-min-width-2x.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Dark,
        1.0,
        716.0,
        "compare-reference-raw-layout-dark-min-width.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Dark,
        2.0,
        716.0,
        "compare-reference-raw-layout-dark-min-width-2x.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Light,
        1.0,
        460.0,
        "compare-reference-raw-layout-light-min-window.ppm",
    );
    rig.snapshot_at_width(
        slint::language::ColorScheme::Dark,
        1.0,
        460.0,
        "compare-reference-raw-layout-dark-min-window.ppm",
    );
    // Keep the initial Format focus before the import starts.
    rig.press(Key::Backtab);
    rig.press(Key::Backtab);

    rig.global().invoke_import_reference(true, 1, "{}".into());
    rig.settle("missing layout fields", ANSWER_TIMEOUT, |_| true);
    assert!(
        rig.global()
            .get_reference_error()
            .contains("Correct the raw layout JSON.")
    );
    assert!(rig.global().get_reference_setup());
    assert_eq!(rig.global().get_state(), CompareState::Empty);

    rig.global().invoke_import_reference(true, 1, layout.into());
    rig.settle("reference awaiting side B", ANSWER_TIMEOUT, |_| true);
    assert!(rig.global().get_reference_setup());
    assert_eq!(rig.global().get_a().name, "reference.yuv");
    stop_initial_reference(rig, stream);
    // Return on the focused Import starts it again with the kept form values.
    rig.press(Key::Return);
    assert_eq!(
        rig.inputs.borrow().as_slice(),
        [Input::ImportReference {
            raw: true,
            grain: GrainPolicy::Skip,
            layout: layout.into(),
        }]
    );
    rig.compared("external reference");
    // The setup closed with the focus on its stop control. The bottom
    // control of the comparison has it now.
    assert!(!rig.global().get_reference_setup());
    assert_eq!(focused_label(rig).as_deref(), Some("Close Comparison"));
    assert_eq!(rig.session().setup.basis, AlignmentBasis::Timestamps);
    assert_eq!(
        rig.session().alignment(),
        Err(AlignmentRefusal::NoTimestamps(Side::A)),
        "raw frame rate was not declared"
    );
    // The policy does not change an imported reference, and the control says so.
    assert_eq!(
        grain_description(rig),
        "Compare side B with the film grain that its stream signals. Clear it to compare side B before grain. This changes side B only. The reference keeps the variant that you imported."
    );
    assert!(!rig.global().get_a_actions().can_analyze);
    assert!(matches!(
        rig.session().compatibility(),
        Compatibility::Exact { .. }
    ));
    rig.global().invoke_choose_basis(1);
    rig.global().invoke_edit_offset(-1);
    rig.pictured(
        "assumed raw reference alignment",
        &[PictureInput::Seek(2), PictureInput::Surface(1)],
    );
    assert_eq!(
        rig.session.compare_position(),
        Some(studio_domain::compare::Position {
            a: Some(2),
            b: Some(1)
        })
    );
    let lines = rig.sample(17, 9);
    assert_eq!(lines[0], "Y luma (17, 9)");
    assert_eq!(lines[1], "A = 74 (8 bits), output 3");

    let before = rig.session().identity();
    rig.pictured("release the reference", &[PictureInput::Sample(None, None)]);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
    // Windows releases the file when the preview worker exits.
    bytes[2 * 3456 + 9 * 64 + 17] = 75;
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    while let Err(e) = fs::write(&path, &bytes) {
        assert!(Instant::now() < deadline, "{e}");
        std::thread::sleep(Duration::from_millis(20));
    }
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.picks.push_back(path.clone());
    rig.global().invoke_pick_reference();
    rig.settle("reference setup for replacement", ANSWER_TIMEOUT, |_| true);
    rig.global().invoke_import_reference(true, 1, layout.into());
    rig.compared("the replaced reference");
    assert_ne!(rig.session().identity(), before);
    // Other bytes at the path: the assumed offset was not set for them.
    assert_eq!(rig.session().setup.basis, AlignmentBasis::Timestamps);
    assert!(
        rig.global()
            .get_notice()
            .contains("The reference is not the reference of the assumed offset."),
        "{}",
        rig.global().get_notice()
    );
    rig.global().invoke_choose_basis(1);
    rig.global().invoke_edit_offset(-1);
    rig.pictured(
        "replacement reference samples",
        &[PictureInput::Seek(2), PictureInput::Surface(1)],
    );
    let lines = rig.sample(17, 9);
    assert_eq!(lines[1], "A = 75 (8 bits), output 3");
    changed_reference_during_import(rig, scratch, layout, &mut bytes);

    // A valid JSON descriptor with an inconsistent stride must fail in the worker.
    let saved = rig.session.compare().saved();
    let position = rig.session.compare_position();
    rig.picks.push_back(path);
    rig.global().invoke_pick_reference();
    rig.settle(
        "reference setup with an invalid stride",
        ANSWER_TIMEOUT,
        |_| true,
    );
    side_b_read_keeps_the_focus_of_the_setup(rig);
    let invalid_layout = layout.replace(r#""row_bytes": 64"#, r#""row_bytes": 63"#);
    let submit = submit_reference_draft_by_keyboard(rig, &invalid_layout);
    let _ = rig.session.compare_input(submit, Instant::now());
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert!(rig.session.comparing() && rig.global().get_reference_setup());
    assert_eq!(stop_controls(rig, "Stop Import"), 1);
    rig.settle("invalid raw reference stride", ANSWER_TIMEOUT, |s| {
        !s.comparing()
    });
    assert_eq!(rig.global().get_state(), CompareState::Ready);
    assert!(
        rig.global()
            .get_reference_error()
            .contains("The engine cannot read side A.")
    );
    assert_eq!(rig.session.compare().saved(), saved);
    assert_eq!(rig.session.compare_position(), position);

    rig.global().invoke_cancel_reference();
    let y4m = scratch.media("reference.y4m");
    write_y4m(&y4m, 5);
    rig.picks.push_back(y4m);
    rig.global().invoke_pick_reference();
    rig.settle("Y4M reference setup", ANSWER_TIMEOUT, |_| true);
    rig.global().invoke_import_reference(false, 1, "".into());
    rig.compared("Y4M reference replacement");
    assert_eq!(rig.session.compare().notice(), None);
    assert_eq!(rig.session().setup.basis, AlignmentBasis::Timestamps);
    assert_eq!(
        rig.session()
            .alignment()
            .map(studio_domain::compare::Mapping::matched),
        Ok(5)
    );
    assert_eq!(rig.global().get_a().name, "reference.y4m");

    // The new alignment keeps output 1 of side B. Its former partner was output 2.
    let selected = Some(Position {
        a: Some(1),
        b: Some(1),
    });
    assert_eq!(rig.session.compare_position(), selected);
    let identity = rig.session().identity();
    let journal = scratch.0.join("data").join(journal::FILE_NAME);
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        if let journal::Loaded::Found(saved) = journal::load(&journal)
            && let Some(comparison) = saved.view.comparison
            && comparison.identity == identity
        {
            assert_eq!(comparison.position, selected);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "The replacement journal was not written."
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    unranged_reference_keeps_side_b(rig);
    mismatched_reference_stays_viewable(rig, scratch, layout, &bytes);
}

/// The Y4M reference declares no color range, so side A has no RGB picture.
/// Side B keeps its picture, and side A shows the reason.
fn unranged_reference_keeps_side_b(rig: &mut Rig) {
    const REASON: &str = "RGB preview requires a declared color range.";
    let modes = pictures::view(rig.session.compare_pictures()).modes;
    let mode = |name: &str| {
        PictureInput::Mode(
            modes
                .iter()
                .position(|m| *m == name)
                .unwrap_or_else(|| unreachable!("{name}")),
        )
    };
    let two = rig.pictured(
        "RGB pictures beside a reference without a range",
        &[mode("Side by Side"), PictureInput::Surface(0)],
    );
    assert!(two.panes[0].pixels.is_none() && two.panes[1].pixels.is_some());
    assert!(
        two.panes[0].label.contains(REASON),
        "{}",
        two.panes[0].label
    );
    assert!(!rig.area().get_has_first() && rig.area().get_has_second());
    assert!(rig.area().get_first_label().contains(REASON));
    let single = rig.pictured(
        "side B alone",
        &[mode("A or B"), PictureInput::Show(Side::B)],
    );
    assert!(single.showing_b && single.panes[0].pixels.is_some());
    assert!(rig.area().get_has_first());
    // Side A shows its reason from the same answer: Studio sends no request.
    let requests = rig.session.compare_pictures().requests();
    let single = rig.pictured("side A alone", &[PictureInput::Show(Side::A)]);
    assert!(!single.showing_b && single.panes[0].label.contains(REASON));
    assert!(!rig.area().get_has_first());
    assert_eq!(rig.session.compare_pictures().requests(), requests);
    // A wipe needs both pictures. It shows side B, with the reason for side A.
    read_row_again_keeps_the_focus(rig);
    let wipe = rig.pictured("a wipe without side A", &[mode("Wipe")]);
    assert!(wipe.panes[0].pixels.is_some() && wipe.panes[1].pixels.is_none());
    assert!(rig.area().get_has_first());
    let label = rig.area().get_first_label();
    assert!(
        label.starts_with("Side B") && label.contains(REASON),
        "{label}"
    );
    rig.pictured(
        "side B again",
        &[mode("A or B"), PictureInput::Show(Side::B)],
    );
}

/// A worker refusal leaves the initial raw form available when B was selected first.
fn initial_reference_with_result(
    rig: &mut Rig,
    scratch: &Scratch,
    stream: &Path,
    bytes: &[u8],
    layout: &str,
) {
    let path = scratch.media("initial-reference.yuv");
    fs::write(&path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let invalid = layout.replace(r#""row_bytes": 64"#, r#""row_bytes": 63"#);
    cancel_in_the_empty_state_returns_the_focus(rig, &path);
    // Choose B while the form is open, before or after submitting the layout.
    for submit_first in [true, false] {
        rig.picks.push_back(path.clone());
        rig.global().invoke_pick_reference();
        rig.settle("reference form without side B", ANSWER_TIMEOUT, |_| true);
        enter_raw_reference(rig, &invalid);
        if submit_first {
            let submit = submit_raw_reference(rig);
            rig.inputs.borrow_mut().push(submit);
            rig.settle(
                "submitted reference awaiting side B",
                ANSWER_TIMEOUT,
                |_| true,
            );
        }
        rig.picks.push_back(stream.to_owned());
        rig.global().invoke_pick(1);
        rig.settle(
            "side B picked with a reference draft",
            ANSWER_TIMEOUT,
            |s| !s.comparing(),
        );
        if !submit_first {
            let submit = submit_raw_reference(rig);
            rig.inputs.borrow_mut().push(submit);
            rig.settle("the initial stride refusal", ANSWER_TIMEOUT, |s| {
                !s.comparing()
            });
        }
        assert!(rig.global().get_reference_setup());
        assert!(rig.global().get_reference_error().contains("stride"));
        assert!(rig.session.compare().saved().is_none());
        assert_eq!(
            submit_raw_reference(rig),
            Input::ImportReference {
                raw: true,
                grain: GrainPolicy::Skip,
                layout: invalid.clone(),
            }
        );
        rig.global().invoke_close();
        rig.settle("clear both picks", ANSWER_TIMEOUT, |_| true);
    }
    rig.picks.push_back(stream.to_owned());
    rig.global().invoke_pick(1);
    rig.settle("side B without a reference", ANSWER_TIMEOUT, |_| true);
    rig.picks.push_back(path.clone());
    rig.global().invoke_pick_reference();
    rig.settle("initial reference setup", ANSWER_TIMEOUT, |_| true);
    let invalid = layout.replace(r#""row_bytes": 64"#, r#""row_bytes": 63"#);
    enter_raw_reference(rig, &invalid);
    let submit = submit_raw_reference(rig);
    rig.inputs.borrow_mut().push(submit);
    rig.settle("the initial stride refusal", ANSWER_TIMEOUT, |s| {
        !s.comparing()
    });
    assert!(rig.global().get_reference_setup());
    assert!(rig.global().get_reference_error().contains("stride"));
    assert!(rig.session.compare().saved().is_none());
    // The same form can submit the previous choices without entering them again.
    rig.press(" ");
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Input::ImportReference {
            raw: true,
            grain: GrainPolicy::Skip,
            layout: invalid,
        }]
    );
    rig.global().invoke_import_reference(true, 1, layout.into());
    rig.compared("the corrected initial reference");
    assert!(!rig.global().get_reference_setup());
    let accepted = rig.session.compare().saved();
    assert!(accepted.is_some());
    rig.picks.push_back(scratch.media("missing-result.obu"));
    rig.global().invoke_pick(1);
    rig.compared("the refused replacement of B");
    assert_eq!(rig.session.compare().saved(), accepted);
    assert!(rig.global().get_notice().contains("side B"));

    let layered = scratch.media("reference-result.obu");
    fs::write(&layered, LAYERED).unwrap_or_else(|e| unreachable!("{e}"));
    rig.picks.push_back(layered);
    rig.global().invoke_pick(1);
    rig.compared("the verified replacement of B");
    assert_eq!(rig.session().outputs(Side::B), 12);
    rig.global().invoke_choose_point(1, 2);
    rig.compared("the verified point change");
    assert_eq!(rig.session().outputs(Side::B), 6);
    let accepted = rig.session.compare().saved();
    let mut changed = bytes.to_owned();
    changed[0] ^= 1;
    fs::write(&path, changed).unwrap_or_else(|e| unreachable!("{e}"));
    rig.global().invoke_choose_point(1, 0);
    rig.compared("the changed reference at the original point");
    assert_eq!(rig.session.compare().saved(), accepted);
    assert!(rig.global().get_notice().contains("changed"));
    rig.global().invoke_close();
    rig.settle("closed initial pair", ANSWER_TIMEOUT, |_| true);
}

/// Cancel closes the reference setup. The empty state has no bottom control,
/// so Import Reference takes the focus of the Cancel control.
fn cancel_in_the_empty_state_returns_the_focus(rig: &mut Rig, reference: &Path) {
    assert_eq!(rig.global().get_state(), CompareState::Empty);
    rig.picks.push_back(reference.to_owned());
    rig.global().invoke_pick_reference();
    rig.settle("reference setup in the empty state", ANSWER_TIMEOUT, |_| {
        true
    });
    assert!(rig.global().get_reference_setup());
    let found = (0..40).any(|_| {
        rig.press(Key::Tab);
        focused_label(rig).as_deref() == Some("Cancel")
    });
    assert!(found, "Cancel must be available by keyboard");
    rig.press(Key::Return);
    rig.settle("cancelled setup in the empty state", ANSWER_TIMEOUT, |_| {
        true
    });
    assert!(!rig.global().get_reference_setup());
    assert_eq!(rig.global().get_state(), CompareState::Empty);
    assert_eq!(focused_label(rig).as_deref(), Some("Import Reference…"));
}

/// A valid raw file with another bit depth remains available for visual inspection.
fn mismatched_reference_stays_viewable(
    rig: &mut Rig,
    scratch: &Scratch,
    layout: &str,
    bytes: &[u8],
) {
    use studio_domain::compare::{RawReferenceLayout, ReferenceEndianness};
    use studio_domain::job::Rational;

    let path = scratch.media("reference-10bit.yuv");
    let samples: Vec<_> = bytes
        .iter()
        .flat_map(|&sample| (u16::from(sample) * 4).to_le_bytes())
        .collect();
    fs::write(&path, samples).unwrap_or_else(|e| unreachable!("{e}"));
    let mut layout: RawReferenceLayout =
        serde_json::from_str(layout).unwrap_or_else(|e| unreachable!("{e}"));
    layout.sample_format.bit_depth = 10;
    layout.storage_bits = 16;
    layout.endianness = ReferenceEndianness::Little;
    layout.frame_bytes *= 2;
    layout.frame_rate = Some(Rational { num: 25, den: 1 });
    for plane in &mut layout.planes {
        plane.row_bytes *= 2;
    }
    let layout = serde_json::to_string(&layout).unwrap_or_else(|e| unreachable!("{e}"));

    rig.picks.push_back(path);
    rig.global().invoke_pick_reference();
    rig.settle("10-bit reference setup", ANSWER_TIMEOUT, |_| true);
    rig.global().invoke_import_reference(true, 1, layout.into());
    rig.compared("10-bit reference with an 8-bit result");
    assert_eq!(
        rig.session().compatibility(),
        Compatibility::Refused {
            reasons: vec![DomainMismatch::Differs(DomainProperty::BitDepth)]
        }
    );

    let view = rig.pictured(
        "side-by-side pictures with different depths",
        &[
            PictureInput::Mode(1),
            PictureInput::Zoom(0),
            PictureInput::Surface(1),
        ],
    );
    assert!(view.panes.iter().all(|pane| pane.pixels.is_some()));
    assert!(!view.modes.contains(&"Difference"));

    studio_app::render_metrics(&rig.window, rig.session.compare(), rig.session.metrics());
    let metrics = rig.window.global::<studio_app::QualityMetrics>();
    assert!(!metrics.get_can_measure());
    rig.session
        .metrics_input(studio_app::metrics::Input::Measure);
    assert!(!rig.session.measuring() && rig.session.metrics().measurement().is_none());
}

/// Stops the first import through its compiled control before delivering worker answers.
fn stop_initial_reference(rig: &mut Rig, stream: &Path) {
    rig.global().invoke_pick(1);
    let inputs: Vec<_> = rig.inputs.borrow_mut().drain(..).collect();
    assert_eq!(inputs, [Input::Pick(Side::B)]);
    let outcome = rig
        .session
        .compare_input(Input::Pick(Side::B), Instant::now());
    assert!(outcome.ui.contains(&UiEffect::ShowCompareDialog));
    rig.session.compare_picked_for(
        rig.session.compare_dialog_generation(),
        Some(stream.to_path_buf()),
    );
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert!(rig.session.comparing());
    assert_eq!(rig.global().get_state(), CompareState::Reading);
    assert_eq!(rig.global().get_stop_label(), "Stop Import");
    assert!(rig.global().get_setup_locked() && rig.global().get_reference_setup());
    assert!(
        rig.session
            .investigation_snapshot()
            .view
            .comparison
            .is_none()
    );

    assert_eq!(focused_label(rig).as_deref(), Some("Stop Import"));
    assert_eq!(
        focused(rig, AccessibleStringProperty::Description).as_deref(),
        Some("Stop the import of the reference reference.yuv. The reference setup stays.")
    );
    rig.press(Key::Return);
    assert_eq!(
        rig.inputs.borrow().as_slice(),
        [Input::Stop],
        "Stop Import has initial focus"
    );
    rig.settle("the stopped initial import", ANSWER_TIMEOUT, |s| {
        !s.comparing()
    });
    assert_eq!(rig.global().get_state(), CompareState::Empty);
    assert_eq!(rig.global().get_stop_label(), "");
    // The stop keeps the reference setup and says in it that the import stopped.
    assert!(rig.global().get_reference_setup());
    assert_eq!(
        rig.global().get_reference_error(),
        "You stopped the import of the reference reference.yuv."
    );
    assert_eq!(rig.global().get_notice(), "");
    assert_eq!(rig.global().get_b().name, "first.ivf");
    assert!(!rig.area().get_available());
    // The error of the setup moves the focus to Import, to start it again.
    assert_eq!(focused_label(rig).as_deref(), Some("Import"));
}

/// The number of separate controls with `label` that Tab reaches.
fn stop_controls(rig: &Rig, label: &str) -> usize {
    let window = WindowInner::from_pub(rig.window.window());
    let mut found = Vec::new();
    for _ in 0..80 {
        rig.press(Key::Tab);
        let Some(item) = window.focus_item.borrow().upgrade() else {
            continue;
        };
        let labelled = item
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|text| text == label);
        if labelled && !found.contains(&item) {
            found.push(item);
        }
    }
    found.len()
}

/// A side B read that starts while a control of the open reference setup
/// has the focus leaves it there. Only an import moves the focus.
fn side_b_read_keeps_the_focus_of_the_setup(rig: &mut Rig) {
    assert!(rig.global().get_reference_setup());
    // The setup gives the focus to its format list, an item without a label.
    let focus = |rig: &Rig| {
        WindowInner::from_pub(rig.window.window())
            .focus_item
            .borrow()
            .upgrade()
    };
    let format = focus(rig).unwrap_or_else(|| unreachable!("the format list has no focus"));
    let b = rig
        .session()
        .setup
        .b
        .path
        .to_path_buf()
        .unwrap_or_else(|e| unreachable!("{e:?}"));
    let outcome = rig
        .session
        .compare_input(Input::Pick(Side::B), Instant::now());
    assert!(outcome.ui.contains(&UiEffect::ShowCompareDialog));
    rig.session
        .compare_picked_for(rig.session.compare_dialog_generation(), Some(b));
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert_eq!(rig.global().get_stop_label(), "Stop Reading Side B");
    assert!(focus(rig).is_some_and(|item| item == format));
    let _ = rig.session.compare_input(Input::Stop, Instant::now());
    rig.settle("the stopped side B read", ANSWER_TIMEOUT, |s| {
        !s.comparing()
    });
    assert_eq!(rig.global().get_stop_label(), "");
    assert!(focus(rig).is_some_and(|item| item == format));
}

/// Changes the candidate after the first read and before the confirmation read.
fn changed_reference_during_import(
    rig: &mut Rig,
    scratch: &Scratch,
    layout: &str,
    bytes: &mut [u8],
) {
    let path = scratch.media("reference-changed-during-import.yuv");
    fs::write(&path, &*bytes).unwrap_or_else(|e| unreachable!("{e}"));
    let modified = fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .unwrap_or_else(|e| unreachable!("{e}"));
    let accepted = rig.session.compare().saved();
    let position = rig.session.compare_position();

    rig.area().set_focus_viewer(true);
    assert!(rig.area().get_focus_viewer());
    rig.picks.push_back(path.clone());
    rig.global().invoke_pick_reference();
    rig.settle("setup for the candidate", ANSWER_TIMEOUT, |_| true);
    assert!(!rig.area().get_focus_viewer());
    assert!(!rig.area().get_focus_viewer_available());
    rig.global().invoke_import_reference(true, 1, layout.into());
    for input in rig.inputs.borrow_mut().drain(..) {
        rig.session.compare_input(input, Instant::now());
    }

    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let (route, delivery) = loop {
        let (route, delivery) = rig
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| unreachable!("The first candidate read did not finish. {e}"));
        // Only an answer of the process of this import is the candidate read.
        let read_candidate = matches!(route, Route::Compare(spawn)
                if rig.session.compare_worker() == Some(spawn))
            && matches!(&delivery, Delivery::Event(event) if matches!(
                &event.body,
                Event::CompareDescribed { facts, .. }
                    if facts.fingerprint.len == bytes.len() as u64
            ));
        if read_candidate {
            break (route, delivery);
        }
        rig.session.deliver(route, delivery, Instant::now());
    };
    assert_eq!(
        rig.session.compare().running().map(|running| running.kind),
        Some(OperationKind::Import)
    );
    assert_eq!(rig.session.compare().saved(), accepted);
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert_eq!(rig.global().get_stop_label(), "Stop Import");
    assert!(!rig.area().get_focus_viewer());
    assert_eq!(rig.global().get_state(), CompareState::Ready);

    // The worker has closed the file. Hold its result until the mutation is
    // complete because delivery can start the confirmation read immediately.
    bytes[0] ^= 1;
    fs::write(&path, &*bytes).unwrap_or_else(|e| unreachable!("{e}"));
    fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_times(fs::FileTimes::new().set_modified(modified)))
        .unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.deliver(route, delivery, Instant::now());
    rig.settle("the candidate changed before commit", ANSWER_TIMEOUT, |s| {
        !s.comparing()
    });
    assert_eq!(rig.global().get_state(), CompareState::Ready);
    assert_eq!(
        rig.global().get_reference_error(),
        "The reference reference-changed-during-import.yuv changed during the import. Select it again."
    );
    assert_eq!(rig.session.compare().saved(), accepted);
    assert_eq!(rig.session.compare_position(), position);
    rig.global().invoke_cancel_reference();
    rig.settle("cancelled reference setup", ANSWER_TIMEOUT, |_| true);
}

/// Submits the reference draft with the keyboard while Focus Viewer is unavailable.
fn submit_reference_draft_by_keyboard(rig: &Rig, layout: &str) -> Input {
    assert!(rig.global().get_reference_setup() && rig.area().get_available());
    assert!(!rig.area().get_focus_viewer());
    assert!(!rig.area().get_focus_viewer_available());
    enter_raw_reference(rig, layout);
    let submit = submit_raw_reference(rig);
    assert_eq!(
        submit,
        Input::ImportReference {
            raw: true,
            grain: GrainPolicy::Skip,
            layout: layout.into(),
        }
    );
    // Traverse the remaining controls, including the disabled Focus Viewer control.
    for _ in 0..30 {
        rig.press(Key::Tab);
        rig.press(" ");
        rig.inputs.borrow_mut().clear();
        assert!(!rig.area().get_focus_viewer());
    }
    assert!(rig.global().get_reference_setup());
    submit
}

fn enter_raw_reference(rig: &Rig, layout: &str) {
    // Setup focuses the format. Select Raw planes and Before film grain.
    rig.press(Key::DownArrow);
    rig.press(Key::DownArrow);
    rig.press(Key::Tab);
    rig.press(Key::DownArrow);
    rig.press(Key::Tab);
    rig.press(layout);
}

fn submit_raw_reference(rig: &Rig) -> Input {
    let window = WindowInner::from_pub(rig.window.window());
    for _ in 0..40 {
        rig.press(Key::Tab);
        let label = window
            .focus_item
            .borrow()
            .upgrade()
            .and_then(|item| item.accessible_string_property(AccessibleStringProperty::Label));
        assert_ne!(label.as_deref(), Some("Focus Viewer"));
        if label.as_deref() == Some("Import") {
            rig.press(Key::Return);
            let inputs = std::mem::take(&mut *rig.inputs.borrow_mut());
            let mut inputs = inputs.into_iter();
            let submit = inputs
                .next()
                .unwrap_or_else(|| unreachable!("Import did not submit"));
            assert!(inputs.next().is_none());
            return submit;
        }
    }
    unreachable!("Import must be available by keyboard");
}

/// Starts an import from the reference setup by keyboard while a read of
/// `running` runs. The import disables the Import button, so its stop
/// control takes the focus. That control stops the import, and the setup
/// stays with its message.
pub(super) fn import_during(rig: &mut Rig, reference: &Path, running: OperationKind) {
    assert_eq!(
        rig.session.compare().running().map(|read| read.kind),
        Some(running)
    );
    let outcome = rig
        .session
        .compare_input(Input::PickReference, Instant::now());
    assert!(outcome.ui.contains(&UiEffect::ShowReferenceDialog));
    rig.session.compare_picked_for(
        rig.session.compare_dialog_generation(),
        Some(reference.to_path_buf()),
    );
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert_eq!(
        rig.session.compare().running().map(|read| read.kind),
        Some(running)
    );
    // Setup focuses the format. Select Y4M and Before film grain.
    rig.press(Key::DownArrow);
    rig.press(Key::Tab);
    rig.press(Key::DownArrow);
    let submit = submit_raw_reference(rig);
    assert_eq!(
        submit,
        Input::ImportReference {
            raw: false,
            grain: GrainPolicy::Skip,
            layout: String::new(),
        }
    );
    let _ = rig.session.compare_input(submit, Instant::now());
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert_eq!(
        rig.session.compare().running().map(|read| read.kind),
        Some(OperationKind::Import)
    );
    assert_eq!(focused_label(rig).as_deref(), Some("Stop Import"));
    rig.press(Key::Return);
    assert_eq!(rig.inputs.borrow().as_slice(), [Input::Stop]);
    rig.settle("the stopped import", ANSWER_TIMEOUT, |s| {
        !s.comparing() && s.compare().running().is_none()
    });
    assert!(
        rig.global()
            .get_reference_error()
            .starts_with("You stopped the import"),
        "{}",
        rig.global().get_reference_error()
    );
    rig.inputs.borrow_mut().push(Input::CancelReference);
    rig.settle("the closed setup", ANSWER_TIMEOUT, |_| true);
    assert!(!rig.global().get_reference_setup());
}
