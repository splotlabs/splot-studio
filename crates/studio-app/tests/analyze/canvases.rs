// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! C15.4 uses the native V-plane oracle at the sequence reset.

use super::{Input, Layers, Rig, Scratch, open, wait_picture};
use slint::{ComponentHandle, Model, platform::Key};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};
use studio_app::{
    Comparison, Investigation, Playback, investigation, preview::Input as PreviewInput,
};
use studio_domain::{compare::Side, preview::PictureSurface};

fn press(rig: &Rig, label: &str) {
    assert!(
        (0..180).any(|_| {
            rig.press(Key::Tab);
            super::super::accessibility::focused(&rig.window, label)
        }),
        "Keyboard focus did not reach {label}"
    );
    rig.press(Key::Return);
}

fn choose(rig: &mut Rig, second: bool) {
    studio_app::render_canvases(&rig.window, &rig.session);
    let pick = Rc::new(Cell::new(None));
    rig.window.global::<Playback>().on_set_canvas({
        let pick = pick.clone();
        move |b| pick.set(Some(b))
    });
    press(rig, if second { "Compare as B" } else { "Set A" });
    assert_eq!(pick.get(), Some(second));
    rig.session.set_canvas(second, Instant::now());
}

fn compared(rig: &mut Rig, expected: &str) {
    rig.settle("both native canvases", |s| !s.canvas_pending());
    studio_app::render_canvases(&rig.window, &rig.session);
    let comparison = rig.window.global::<Comparison>();
    assert_eq!(comparison.get_canvas_status().as_str(), expected);
    assert_eq!(comparison.get_canvas_sides().row_count(), 2);
}

fn bookmark(rig: &mut Rig, scratch: &Scratch, expected: &str, depth: u8) {
    let input = Rc::new(RefCell::new(None));
    studio_app::bind_investigation(&rig.window, {
        let input = input.clone();
        move |i| *input.borrow_mut() = Some(i)
    });
    let deliver = |rig: &mut Rig| {
        let action = input
            .borrow_mut()
            .take()
            .unwrap_or_else(|| unreachable!("Missing bookmark callback"));
        rig.session.investigation_input(action, Instant::now());
    };
    let index =
        i32::try_from(rig.session.investigation().record().bookmarks.len()).unwrap_or_default();
    rig.window.global::<Investigation>().invoke_add_bookmark();
    deliver(rig);
    rig.window
        .global::<Investigation>()
        .invoke_edit_note(index, "Check the sequence change.".into());
    deliver(rig);
    let path = scratch.0.join(format!("canvases-{depth}.json"));
    investigation::save(&path, rig.session.investigation_snapshot(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap_or_default()).unwrap_or_default();
    assert_eq!(json["version"], 17);
    json["version"] = 16.into();
    let wrong = path.with_extension("old.json");
    std::fs::write(&wrong, json.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(investigation::load(&wrong).is_err());
    if depth == 8 {
        relocated(rig, scratch, expected, &path, index, deliver);
    }
    let loaded = investigation::load(&path).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.investigation_opened(loaded, Instant::now());
    assert!(rig.session.canvas_result().is_none());
    assert!(!rig.session.investigation_report().contains(expected));
    rig.window.global::<Investigation>().invoke_go(index);
    deliver(rig);
    compared(rig, expected);
    let text = rig.session.investigation_report();
    assert!(text.contains(expected) && text.contains("Check the sequence change."));
    assert!(
        text.contains("c15-alpha-lifetime") && !text.contains(scratch.0.to_string_lossy().as_ref())
    );
    rig.window.global::<Investigation>().invoke_go(index);
    deliver(rig);
    assert!(rig.session.canvas_pending());
    rig.session.clear_canvases();
    assert!(rig.session.canvas_result().is_none());
    rig.window.global::<Investigation>().invoke_go(index);
    deliver(rig);
    compared(rig, expected);
    rig.window.global::<Investigation>().invoke_remove(index);
    deliver(rig);
}

fn relocated(
    rig: &mut Rig,
    scratch: &Scratch,
    expected: &str,
    path: &std::path::Path,
    index: i32,
    deliver: impl Fn(&mut Rig),
) {
    let directory = scratch.0.join("relocated");
    std::fs::create_dir(&directory).unwrap_or_else(|e| unreachable!("{e}"));
    let replacement = directory.join("comparison-8.obu");
    for missing in [true, false] {
        let mut loaded = investigation::load(path).unwrap_or_else(|e| unreachable!("{e}"));
        if !missing {
            std::fs::write(
                &replacement,
                include_bytes!(
                    "../../../studio-engine/tests/inspect/fixtures/syn-atlas-alpha-paired-10bit.obu"
                ),
            )
            .unwrap_or_else(|e| unreachable!("{e}"));
        }
        loaded.view.documents[loaded.view.shown]
            .path
            .clone_from(&replacement);
        rig.session.investigation_opened(loaded, Instant::now());
        rig.window.global::<Investigation>().invoke_go(index);
        deliver(rig);
        rig.settle("rejection of the relocated source", |s| !s.canvas_pending());
        studio_app::render_canvases(&rig.window, &rig.session);
        let comparison = rig.window.global::<Comparison>();
        assert!(comparison.get_canvas_status().contains("changed or closed"));
        assert_eq!(comparison.get_canvas_sides().row_count(), 0);
        let report = rig.session.investigation_report();
        assert!(report.contains("Check the sequence change.") && !report.contains(expected));
    }
    for bad in [&replacement, &directory] {
        let mut loaded = investigation::load(path).unwrap_or_else(|e| unreachable!("{e}"));
        let mut first = loaded.view.documents[loaded.view.shown].clone();
        first.path.clone_from(bad);
        loaded.view.documents.insert(0, first);
        rig.session.investigation_opened(loaded, Instant::now());
        rig.window.global::<Investigation>().invoke_go(index);
        deliver(rig);
        compared(rig, expected);
    }
    #[cfg(unix)]
    {
        let mut loaded = investigation::load(path).unwrap_or_else(|e| unreachable!("{e}"));
        let alias = directory.join("link.obu");
        let mut first = loaded.view.documents[loaded.view.shown].clone();
        std::os::unix::fs::symlink(&first.path, &alias).unwrap_or_else(|e| unreachable!("{e}"));
        first.path.clone_from(&alias);
        loaded.view.documents.insert(0, first);
        loaded.view.shown = 0;
        loaded.view.workspace = super::super::Workspace::Analyze;
        rig.session.investigation_opened(loaded, Instant::now());
        rig.idle("the original link");
        rig.window.global::<Investigation>().invoke_go(index);
        deliver(rig);
        unreadable_first_copy(rig);
        compared(rig, expected);
        assert!(!rig.session.reports_changed_file(&alias));
        std::fs::remove_file(&alias).unwrap_or_else(|e| unreachable!("{e}"));
        std::os::unix::fs::symlink(&replacement, &alias).unwrap_or_else(|e| unreachable!("{e}"));
        for _ in 0..2 {
            rig.window.global::<Investigation>().invoke_go(index);
            deliver(rig);
            compared(rig, expected);
        }
        closed_copies(rig, path, &directory, index, deliver);
        compared(rig, expected);
    }
}

/// Each copy but the last fails, and the user closes it. The number of open
/// files does not limit how many copies Studio tries.
#[cfg(unix)]
fn closed_copies(
    rig: &mut Rig,
    path: &std::path::Path,
    directory: &std::path::Path,
    index: i32,
    deliver: impl Fn(&mut Rig),
) {
    let mut loaded = investigation::load(path).unwrap_or_else(|e| unreachable!("{e}"));
    let original = loaded.view.documents[loaded.view.shown].clone();
    let mut documents = Vec::new();
    for copy in 0..3 {
        let mut document = original.clone();
        document.path = directory.join(format!("copy-{copy}.obu"));
        std::os::unix::fs::symlink(&original.path, &document.path)
            .unwrap_or_else(|e| unreachable!("{e}"));
        documents.push(document);
    }
    documents.push(original);
    loaded.view.documents = documents;
    loaded.view.shown = 0;
    loaded.view.workspace = super::super::Workspace::Analyze;
    rig.session.investigation_opened(loaded, Instant::now());
    rig.idle("the first copy");
    rig.window.global::<Investigation>().invoke_go(index);
    deliver(rig);
    for copy in 0..3 {
        rig.settle("a check of the next copy", |s| {
            s.canvas_generation().is_some()
        });
        unreadable_first_copy(rig);
        if copy < 2 {
            rig.session.analysis_input(Input::Show(0));
            rig.session.analysis_input(Input::Close);
        }
    }
}

#[cfg(unix)]
fn unreadable_first_copy(rig: &mut Rig) {
    use super::super::{Delivery, Route};
    use studio_domain::preview::PictureFailure;
    use studio_domain::protocol::{Envelope, Event};
    let generation = rig
        .session
        .canvas_generation()
        .unwrap_or_else(|| unreachable!());
    // Inject a permission error without depending on the test user's privileges.
    let event = Event::PictureUnavailable {
        generation,
        code: PictureFailure::Unreadable,
        side: Some(Side::A),
        file: None,
        message: "Cannot read the file.".into(),
    };
    rig.session.deliver(
        Route::Canvases(generation),
        Delivery::Event(Envelope::new(generation, event)),
        Instant::now(),
    );
    assert!(rig.session.canvas_pending());
    assert_ne!(rig.session.canvas_generation(), Some(generation));
}

pub(super) fn check(rig: &mut Rig, scratch: &Scratch) {
    for (depth, bytes, offset, reset, expected) in [
        (
            8,
            include_bytes!(
                "../../../studio-engine/tests/inspect/fixtures/syn-atlas-alpha-paired-8bit.obu"
            )
            .as_slice(),
            37,
            1877,
            "V (41, 19) · A 202 · B 72 · B − A -130",
        ),
        (
            10,
            include_bytes!(
                "../../../studio-engine/tests/inspect/fixtures/syn-atlas-alpha-paired-10bit.obu"
            )
            .as_slice(),
            38,
            5263,
            "V (41, 19) · A 789 · B 871 · B − A +82",
        ),
    ] {
        open(
            rig,
            scratch,
            &format!("comparison-{depth}.obu"),
            bytes,
            offset,
        );
        let (index, _) = super::select_canvas(rig);
        rig.window.global::<Layers>().invoke_show_canvas(index);
        wait_picture(rig);
        rig.session
            .preview_input(PreviewInput::Surface(PictureSurface::V));
        wait_picture(rig);
        rig.session.preview_input(PreviewInput::ReadSample {
            x: Some(41),
            y: Some(19),
        });
        wait_picture(rig);
        choose(rig, false);
        rig.session.analysis_input(Input::GoTo(reset.to_string()));
        rig.global().invoke_evidence_view(3);
        rig.idle("the replacement layout");
        let (index, _) = super::select_canvas(rig);
        rig.window.global::<Layers>().invoke_show_canvas(index);
        wait_picture(rig);
        choose(rig, true);
        compared(rig, expected);
        bookmark(rig, scratch, expected, depth);
        let picked = Rc::new(Cell::new(None));
        rig.window.global::<Comparison>().on_show_canvas({
            let picked = picked.clone();
            move |b, action| picked.set(Some((b, action)))
        });
        press(rig, "Show Canvas A");
        assert_eq!(picked.get(), Some((false, 0)));
        rig.session
            .show_compared_canvas(Side::A, None, Instant::now());
        wait_picture(rig);
        let view = rig.session.preview().view().viewer;
        assert!(view.canvas && view.can_choose_input, "{}", view.sample_text);
        rig.session.follow_canvas_input(true);
        wait_picture(rig);
        assert_eq!(
            rig.session.preview().view().viewer.sample_copy,
            if depth == 8 { "227" } else { "912" }
        );
        rig.session.analysis_input(Input::Back);
        wait_picture(rig);
        assert_eq!(
            rig.session.preview().view().viewer.sample_text,
            view.sample_text
        );
        assert_eq!(super::selected_header(rig), Some(offset));
        rig.session.dispatch(
            super::super::Intent::WorkspaceRequested(super::super::Workspace::Compare),
            Instant::now(),
        );
        rig.settle("Compare after following a layer", |_| true);
        press(rig, "Mask A");
        assert_eq!(picked.get(), Some((false, 2)));
        rig.session
            .show_compared_canvas(Side::A, Some(true), Instant::now());
        wait_picture(rig);
        assert_eq!(
            rig.session.preview().view().viewer.sample_copy,
            if depth == 8 { "227" } else { "912" }
        );
        rig.session.analysis_input(Input::Back);
        wait_picture(rig);
        assert_eq!(
            rig.session.preview().view().viewer.sample_text,
            view.sample_text
        );
        rig.session.clear_canvases();
    }
    operating_point(rig, scratch);
}

fn operation_bookmark(rig: &mut Rig, scratch: &Scratch) {
    use investigation::{Bookmark, Input as Action, Target};
    use studio_domain::layers::{LayerDecodeSelection, LayerScope};
    rig.settle("the first operating point", |s| !s.canvas_pending());
    let (recipe, readings) = rig
        .session
        .canvas_result()
        .unwrap_or_else(|| unreachable!("Missing pair"));
    let layer = readings[0].layers[0];
    let default = LayerDecodeSelection::Default;
    let other = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    // Request a fresh observation on a real coded frame with a different
    // decoder policy. No saved operation result is needed for navigation.
    let op = serde_json::from_value(serde_json::json!({
        "codec": recipe.codec, "protocol": studio_domain::protocol::PROTOCOL_VERSION,
        "build": format!("{} · {}", env!("CARGO_PKG_VERSION"), studio_app::BUILD_COMMIT.unwrap_or("local")),
        "frame": { "coded_offset": layer.coded, "sequence_offset": layer.sequence, "layers": layer.layers },
        "selection": other, "depth": 8, "point": recipe.point, "grain": false,
        "pair": ["prediction", "reconstruction"], "stage": "prediction", "id": "prediction",
        "row": 0, "read": null
    })).unwrap_or_else(|e| unreachable!("{e}"));
    let mark = Bookmark {
        note: String::new(),
        target: Target::Stream {
            name: "atlas-points.obu".into(),
            digest: recipe.sides[0].digest.clone(),
            offset: layer.coded,
            element: "Frame".into(),
            output: None,
            block: None,
            operation: Some(op),
        },
    };
    let index = rig.session.investigation().record().bookmarks.len();
    rig.session.investigation_input(Action::Add, Instant::now());
    let mut snapshot = rig.session.investigation_snapshot();
    snapshot.view.investigation.bookmarks.push(mark);
    let path = scratch.0.join("canvas-operation.json");
    investigation::save(&path, snapshot, None).unwrap_or_else(|e| unreachable!("{e}"));
    let mut loaded = investigation::load(&path).unwrap_or_else(|e| unreachable!("{e}"));
    loaded.view.documents[loaded.view.shown]
        .restore
        .as_mut()
        .unwrap_or_else(|| unreachable!())
        .layer = default;
    rig.session.investigation_opened(loaded, Instant::now());
    let go = |rig: &mut Rig, i| {
        rig.session
            .investigation_input(Action::Go(i), Instant::now());
    };
    go(rig, index);
    rig.settle("a saved selection different from the visible policy", |s| {
        !s.canvas_pending()
    });
    assert!(rig.session.canvas_result().is_some());
    go(rig, index);
    assert!(rig.session.canvas_pending());
    go(rig, index + 1);
    assert!(!rig.session.canvas_pending());
    rig.idle("the decoder operation");
    assert_eq!(
        rig.session
            .analysis()
            .shown()
            .map(studio_app::analysis::Document::layer_decode_selection),
        Some(other)
    );
    assert!(rig.session.canvas_result().is_none());
    rig.session.analysis_input(Input::GoTo("229".into()));
    rig.global().invoke_evidence_view(3);
    rig.idle("the layer controls after operation navigation");
    rig.session
        .analysis_input(Input::Layer(super::LayerInput::DecodeDefault));
    rig.idle("the default operating point");
    go(rig, index);
    for _ in 0..2 {
        rig.session
            .investigation_input(Action::Remove(index), Instant::now());
    }
}

fn operating_point(rig: &mut Rig, scratch: &Scratch) {
    use super::super::{Delivery, Intent, Route, Workspace};
    use super::{LayerInput, POINTS};
    use studio_domain::protocol::Event;
    let eight = include_bytes!(
        "../../../studio-engine/tests/inspect/fixtures/syn-atlas-multistream-side-by-side-8bit.obu"
    );
    let bytes = [&POINTS[..12], &eight[36..57], &POINTS[12..345]].concat();
    open(rig, scratch, "atlas-points.obu", &bytes, 229);
    let point = |rig: &mut Rig, n: u8| {
        let name = format!("Operating-point set 0, point {n}");
        let index = super::record(rig, |row| row.label == name.as_str() && row.can_request);
        rig.session
            .analysis_input(Input::Layer(LayerInput::Decode(index)));
        rig.idle("the operating point of the atlas");
    };
    point(rig, 0);
    let index = super::record(rig, |row| row.can_show_canvas);
    rig.window.global::<Layers>().invoke_show_canvas(index);
    wait_picture(rig);
    rig.session.preview_input(PreviewInput::ReadSample {
        x: Some(0),
        y: Some(0),
    });
    wait_picture(rig);
    rig.session.analysis_input(Input::Back);
    wait_picture(rig);
    choose(rig, false);
    choose(rig, true);
    operation_bookmark(rig, scratch);
    assert!(rig.session.canvas_pending());
    let active = rig
        .session
        .canvas_generation()
        .unwrap_or_else(|| unreachable!("Missing canvas worker"));
    let deadline = Instant::now() + super::super::ANSWER_TIMEOUT;
    // Hold a real response until the user has selected a different policy.
    let (route, answer) = loop {
        let (route, answer) = rig
            .rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| unreachable!("{e}"));
        if matches!(route, Route::Canvases(generation) if generation == active)
            && let Delivery::Event(event) = &answer
            && event.request_id == active
        {
            if let Event::ComparedCanvases { readings, .. } = &event.body {
                assert_eq!(readings[0].value, readings[1].value);
                assert_eq!(readings[0].layers.len(), 2);
                break (route, answer);
            }
            assert!(
                !matches!(event.body, Event::PictureUnavailable { .. }),
                "{:?}",
                event.body
            );
        }
        rig.session.deliver(route, answer, Instant::now());
    };
    rig.session.dispatch(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );
    rig.session.analysis_input(Input::ChooseInspectDetail(3));
    rig.idle("the layer controls");
    rig.global().invoke_layer_filter(1);
    rig.idle("visibility only");
    assert!(rig.session.canvas_pending());
    point(rig, 1);
    assert!(!rig.session.canvas_pending());
    rig.session.deliver(route, answer, Instant::now());
    assert!(rig.session.canvas_result().is_none());
    let (_, row) = super::select_canvas(rig);
    assert!(
        !row.can_show_canvas && row.value.contains('7'),
        "{}",
        row.value
    );
    rig.session.clear_canvases();
}
