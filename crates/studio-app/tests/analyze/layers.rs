// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Layers and provenance in the real window, using the real inspection process.

use std::fs;

use slint::platform::Key;
use slint::{ComponentHandle, Model};
use studio_app::analysis::{Input, LayerInput};
use studio_app::{LayerDetail, Layers};
use studio_domain::analysis::Element;
use studio_domain::layers::{LayerDecodeSelection, LayerScope};
use studio_domain::preview::PictureBox;
use studio_domain::timeline::TimelineTarget;

use super::{Rig, Scratch};

const CONTENT: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/syn-output-ci-2frame-64x64.ivf");
const DEFAULT_PRIORITY: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/syn-ci-default-priority.obu");
const POINTS: &[u8] =
    include_bytes!("../../../studio-engine/tests/preview/fixtures/syn-msdo-ops-random-access.obu");

#[path = "canvases.rs"]
mod canvases;

pub(super) fn inspect(rig: &mut Rig, scratch: &Scratch) {
    effective_metadata_and_origin(rig, scratch);
    inherited_unspecified_metadata(rig, scratch);
    hdr_sources_and_findings(rig, scratch);
    native_scopes(rig, scratch);
    hdr_scope_report(rig, scratch);
    atlas_outputs(rig, scratch);
    alpha_inputs(rig, scratch);
    canvases::check(rig, scratch);
    requested_selection_and_visible_filter(rig, scratch);
}

fn alpha_inputs(rig: &mut Rig, scratch: &Scratch) {
    use std::{cell::Cell, rc::Rc};
    use studio_app::{Playback, preview::Input as PreviewInput};
    use studio_domain::preview::{PictureSurface, SamplePlane, SamplePoint};
    let eight = include_bytes!(
        "../../../studio-engine/tests/inspect/fixtures/syn-atlas-alpha-paired-8bit.obu"
    );
    let ten = include_bytes!(
        "../../../studio-engine/tests/inspect/fixtures/syn-atlas-alpha-paired-10bit.obu"
    );
    let choice = Rc::new(Cell::new(None));
    rig.window.global::<Playback>().on_follow_canvas_input({
        let choice = choice.clone();
        move |mask| choice.set(Some(mask))
    });
    for (bytes, offset, blend, mask, texture) in [
        (eight.as_slice(), 37, 202, (3, 227), (7, 212)),
        (ten.as_slice(), 38, 789, (2, 912), (9, 823)),
    ] {
        open(rig, scratch, &format!("alpha-{offset}.obu"), bytes, offset);
        let (index, _) = select_canvas(rig);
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
        let sample = rig.session.preview().view().viewer;
        assert!(sample.can_choose_input, "{}", sample.sample_text);
        assert_eq!(code(rig), Some(blend));
        assert!(sample.sample_text.contains("Background"));
        for (label, is_mask, (layer, value), plane, x, y) in [
            ("Show Mask", true, mask, SamplePlane::Y, 62, 40),
            ("Show Texture", false, texture, SamplePlane::V, 28, 18),
        ] {
            assert!(
                (0..110).any(|_| {
                    rig.press(Key::Tab);
                    super::accessibility::focused(&rig.window, label)
                }),
                "Keyboard focus did not reach {label}"
            );
            rig.press(Key::Return);
            assert_eq!(choice.take(), Some(is_mask));
            rig.session.follow_canvas_input(is_mask);
            wait_picture(rig);
            let source = rig.session.preview().view();
            assert_eq!(source.output.map(|o| o.extended_layer), Some(layer));
            assert_eq!(
                source.viewer.sample_point,
                Some(SamplePoint { plane, x, y })
            );
            assert_eq!(code(rig), Some(value));
            let (_, color) = source.viewer.reading.unwrap_or_else(|| unreachable!());
            assert_eq!(color.rgb.is_some(), is_mask, "the whole pixel is read");
            assert!(!source.viewer.can_choose_input);
            rig.session.analysis_input(Input::Back);
            wait_picture(rig);
            let back = rig.session.preview().view().viewer;
            assert!(back.canvas && back.can_choose_input);
            assert_eq!(back.sample_text, sample.sample_text);
            assert_eq!(back.reading, sample.reading);
            assert_eq!(back.sample_point, sample.sample_point);
        }
    }
    open(rig, scratch, "missing-texture.obu", &eight[..620], 37);
    let (_, row) = select_canvas(rig);
    assert!(
        !row.can_show_canvas && row.value.contains('7'),
        "{}",
        row.value
    );
    rig.session.follow_canvas_input(true);
    assert!(!rig.session.preview().view().viewer.can_choose_input);
}

fn atlas_outputs(rig: &mut Rig, scratch: &Scratch) {
    for (bytes, offset, depth, lcr) in [
        (include_bytes!("../../../studio-engine/tests/inspect/fixtures/syn-atlas-multistream-side-by-side-8bit.obu").as_slice(), 37, 8, 12),
        (include_bytes!("../../../studio-engine/tests/inspect/fixtures/syn-atlas-multistream-side-by-side-10bit.obu").as_slice(), 38, 10, 13),
    ] {
        open(rig, scratch, &format!("mosaic-{depth}.obu"), bytes, offset);
        let (_, canvas) = select_canvas(rig);
        assert_eq!(canvas.label, "Atlas 5 · Canvas check");
        assert!(canvas.value.contains(&format!("Verified · 144 × 64 · {depth}-bit")));
        assert!(canvas.context.contains("Global scope"));
        assert!(canvas.can_show_canvas);
        follow_canvas(rig, depth);
        rig.session.analysis_input(Input::ChooseInspectDetail(3));
        rig.idle("the layer evidence after the canvas visit");
        let label = format!("Show OBU at byte {lcr}");
        let index = record(rig, |row| row.origin == label);
        rig.window.global::<Layers>().invoke_select(index);
        rig.idle("the selected layer configuration");
        assert!((0..80).any(|_| {
            rig.press(Key::Tab);
            super::accessibility::focused(&rig.window, &label)
        }), "Keyboard focus did not reach {label}");
        rig.press(Key::Return);
        rig.idle("the layer configuration of the first output");
        assert_eq!(selected_header(rig), Some(lcr));
        assert_eq!(rig.global().get_evidence_tab(), 1);
    }
}

/// The code on screen in the plane of its coordinate.
fn code(rig: &Rig) -> Option<u16> {
    let (point, color) = rig.session.preview().view().viewer.reading?;
    color.code(point.plane)
}

fn wait_picture(rig: &mut Rig) {
    rig.settle("the selected picture", |s| {
        !s.analysis().waiting() && !s.preview().waiting()
    });
    let view = rig.session.preview().view();
    assert!(
        view.picture.is_some(),
        "{} {}",
        view.message,
        view.decode_work
    );
    studio_app::render_preview(
        &rig.window,
        rig.session.state(),
        rig.session.preview(),
        studio_app::preview::Dirty {
            picture: true,
            view: true,
            thumbs: false,
        },
    );
}

/// Zooms until these samples fill the stage. The Scopes panel measures them.
fn look_at(rig: &mut Rig, [x, y, width, height]: [u16; 4]) {
    use studio_app::preview::Input as PreviewInput;
    let size = PictureBox::clamped(16 * u32::from(width), 16 * u32::from(height));
    rig.session.preview_input(PreviewInput::Resized {
        stage: size,
        thumb: size,
    });
    rig.session.preview_input(PreviewInput::Zoom(0));
    wait_picture(rig);
    rig.session.preview_input(PreviewInput::ZoomRegion(
        [x, y, width, height].map(i32::from),
    ));
    wait_picture(rig);
    let at = format!("{width} × {height} at ({x}, {y})");
    let ui = rig.window.global::<studio_app::Scopes>();
    assert!(ui.get_detail().ends_with(&at), "{}", ui.get_detail());
}

fn select_canvas_origin(rig: &mut Rig) {
    use std::{cell::RefCell, rc::Rc};
    use studio_app::preview::Input as PreviewInput;
    let sample = Rc::new(RefCell::new(None));
    rig.window.global::<studio_app::Playback>().on_read_sample({
        let sample = sample.clone();
        move |x, y| {
            *sample.borrow_mut() = Some(PreviewInput::ReadSample {
                x: x.parse().ok(),
                y: y.parse().ok(),
            });
        }
    });
    assert!(
        (0..100).any(|_| {
            rig.press(Key::Tab);
            super::accessibility::focused(&rig.window, "Pixel column X")
        }),
        "The keyboard did not reach the canvas sample action."
    );
    rig.press(Key::Return);
    let input = sample
        .borrow_mut()
        .take()
        .unwrap_or_else(|| unreachable!("Missing sample request"));
    rig.session.preview_input(input);
}

fn follow_canvas(rig: &mut Rig, depth: u8) {
    use studio_app::preview::Input as PreviewInput;
    use studio_domain::preview::{GrainPolicy, PictureOrigin, SamplePlane, SamplePoint};

    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(320, 192),
        thumb: PictureBox::clamped(64, 36),
    });
    assert!(
        (0..100).any(|_| {
            rig.press(Key::Tab);
            super::accessibility::focused(&rig.window, "Show Canvas")
        }),
        "The keyboard did not reach Show Canvas."
    );
    rig.press(Key::Return);
    wait_picture(rig);
    let canvas = rig.session.preview().view();
    assert!(canvas.output.is_none() && canvas.viewer.can_sample && !canvas.can_play);
    let picture = canvas.picture.unwrap_or_else(|| unreachable!());
    assert!(matches!(picture.header.origin, PictureOrigin::Canvas(key) if key.id == 5));
    assert_eq!(picture.header.options.grain, GrainPolicy::Skip);
    assert_eq!(
        (picture.header.frame_width, picture.header.frame_height),
        (144, 64)
    );
    assert_eq!(
        picture.header.document_info.as_ref().map(|i| i.bit_depth),
        Some(depth)
    );

    select_canvas_origin(rig);
    wait_picture(rig);
    let source = rig.session.preview().view();
    assert_eq!(
        source.output.map(|o| o.extended_layer),
        Some(if depth == 8 { 3 } else { 2 })
    );
    assert_eq!(
        source.viewer.sample_point,
        Some(SamplePoint {
            plane: SamplePlane::Y,
            x: 0,
            y: 0
        })
    );
    assert!(source.viewer.sample_text.contains("Segment 0"));
    rig.session.analysis_input(Input::Back);
    wait_picture(rig);
    assert_eq!(
        rig.session.preview().view().viewer.sample_text,
        source.viewer.sample_text
    );
    rig.session.preview_input(PreviewInput::Zoom(2));
    wait_picture(rig);
    assert_eq!(
        rig.session.preview().view().viewer.sample_point,
        source.viewer.sample_point
    );
    rig.session.preview_input(PreviewInput::PickSample {
        x: 128,
        y: 0,
        width: 288,
        height: 128,
    });
    wait_picture(rig);
    let source = rig.session.preview().view();
    assert_eq!(
        source.output.map(|o| o.extended_layer),
        Some(if depth == 8 { 7 } else { 9 })
    );
    assert!(source.viewer.sample_text.contains("Segment 1"));
    assert_eq!(
        source.viewer.sample_point,
        Some(SamplePoint {
            plane: SamplePlane::Y,
            x: 0,
            y: 0
        })
    );
    rig.session.analysis_input(Input::Back);
    wait_picture(rig);
    let restored = rig.session.preview().view();
    assert!(restored.viewer.canvas);
    assert_eq!(restored.viewer.magnification, 2);
    assert_eq!(
        restored.viewer.sample_point,
        Some(SamplePoint {
            plane: SamplePlane::Y,
            x: 64,
            y: 0
        })
    );
    rig.session.analysis_input(Input::Forward);
    wait_picture(rig);
    assert_eq!(rig.session.preview().view().output, source.output);
}

fn effective_metadata_and_origin(rig: &mut Rig, scratch: &Scratch) {
    open(rig, scratch, "content interpretation.ivf", CONTENT, 83);
    assert!(
        rig.window
            .global::<Layers>()
            .get_status()
            .contains("Temporal unit 1")
    );
    let ci = record(rig, |row| row.label == "Effective content interpretation");
    let layer = rig.window.global::<Layers>();
    let effective = layer
        .get_rows()
        .row_data(usize::try_from(ci).unwrap_or(usize::MAX))
        .unwrap_or_else(|| unreachable!("expected effective metadata"));
    assert_eq!(effective.origin, "Show OBU at byte 71");
    assert_eq!(effective.context, "Extended layer 0, embedded 0");
    assert_eq!(effective.value, "Signaled for this layer");

    assert!(layer.get_rows().iter().any(|row| {
        row.label == "Aspect ratio and timing"
            && row.value == "Sample aspect ratio unspecified · Display tick 1/30 s"
    }));

    // Exercise the actual focus traversal and a source-record button.
    let tabs = rig.tab_to(Key::Return, |input| {
        matches!(input, Input::Layer(LayerInput::Origin(_)))
    });
    assert!(tabs < 30);
    let keyboard_origin = {
        let mut queued = rig.inputs.borrow_mut();
        let action = queued
            .iter()
            .find(|input| matches!(input, Input::Layer(LayerInput::Origin(_))))
            .cloned();
        queued.clear();
        action
    };
    let Some(Input::Layer(LayerInput::Origin(index))) = keyboard_origin else {
        unreachable!("expected a keyboard source link");
    };
    let origin = rig
        .window
        .global::<Layers>()
        .get_rows()
        .row_data(usize::try_from(index).unwrap_or(usize::MAX))
        .and_then(|row| {
            row.origin
                .strip_prefix("Show OBU at byte ")?
                .parse::<u64>()
                .ok()
        });
    rig.session
        .analysis_input(Input::Layer(LayerInput::Origin(index)));
    rig.idle("the keyboard source link");
    assert_eq!(selected_header(rig), origin);
    assert_eq!(rig.global().get_evidence_tab(), 1);

    rig.session.analysis_input(Input::GoTo("83".into()));
    rig.global().invoke_evidence_view(3);
    rig.idle("the selected metadata context again");
    let ci = record(rig, |row| row.label == "Effective content interpretation");
    rig.window.global::<Layers>().invoke_open_origin(ci);
    rig.idle("the exact content-interpretation OBU");
    assert_eq!(selected_header(rig), Some(71));
    assert_eq!(rig.global().get_evidence_tab(), 1);
    rig.global()
        .invoke_evidence_search("ci_scan_type_idc".into());
    rig.idle("the native content-interpretation syntax field");
    assert!(
        rig.global()
            .get_evidence_rows()
            .iter()
            .any(|row| row.label == "ci_scan_type_idc")
    );
}

fn inherited_unspecified_metadata(rig: &mut Rig, scratch: &Scratch) {
    open(
        rig,
        scratch,
        "default CI priority.obu",
        DEFAULT_PRIORITY,
        504,
    );
    let inherited = record(rig, |row| {
        row.label == "Effective content interpretation"
            && row.context == "Extended layer 0, embedded 2"
            && row.value == "Unspecified · Inherited from embedded layer 1"
            && row.origin == "Show OBU at byte 504"
    });
    rig.window.global::<Layers>().invoke_open_origin(inherited);
    rig.idle("the random-access reset for inherited defaults");
    assert_eq!(selected_header(rig), Some(504));
    assert_eq!(rig.global().get_evidence_tab(), 1);
}

fn requested_selection_and_visible_filter(rig: &mut Rig, scratch: &Scratch) {
    open(rig, scratch, "operating points.obu", POINTS, 208);
    let index = record(rig, |row| {
        row.label == "Operating-point set 0, point 1"
            && row.context == "Global scope"
            && row.can_request
    });
    rig.window.global::<Layers>().invoke_select(index);
    rig.idle("the selected operating point");
    let request = Input::Layer(LayerInput::Decode(index));
    let _ = rig.tab_to(Key::Return, |input| input == &request);
    rig.inputs.borrow_mut().clear();
    rig.session.analysis_input(Input::TimelineBuild);
    // Close playback before selecting the operating point so the pending
    // decode-status state is observed prior to TimelineSelect reopening playback.
    rig.session.analysis_input(Input::TogglePlayback);
    rig.session.analysis_input(request);
    rig.idle("the keyboard-selected operating point");
    let expected = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    let selected = |rig: &Rig| {
        rig.session
            .analysis()
            .shown()
            .map(studio_app::analysis::Document::layer_decode_selection)
    };
    assert_eq!(selected(rig), Some(expected));
    assert_eq!(
        rig.window.global::<Layers>().get_request(),
        "Requested playback point · Global scope · Set 0, point 1"
    );
    assert!(
        rig.window
            .global::<Layers>()
            .get_decode()
            .contains("yet to produce")
    );

    let timeline = |rig: &Rig| {
        rig.session
            .analysis()
            .shown()
            .map(studio_app::analysis::Document::timeline)
            .and_then(studio_app::analysis::Timeline::scan)
    };
    assert_eq!(timeline(rig), None);
    rig.session.analysis_input(Input::TimelineBuild);
    rig.idle("the timeline for the requested operating point");
    let scan = timeline(rig);
    assert!(scan.is_some());
    let page = rig
        .session
        .analysis()
        .shown()
        .and_then(|doc| doc.timeline().page())
        .unwrap_or_else(|| unreachable!("expected a policy-specific timeline"));
    assert_eq!(page.decode_selection, expected);
    assert!(page.complete && page.verified);

    let size = PictureBox::clamped(320, 180);
    rig.session
        .preview_input(studio_app::preview::Input::Resized {
            stage: size,
            thumb: size,
        });
    rig.session
        .analysis_input(Input::TimelineSelect(TimelineTarget::Output { index: 0 }));
    rig.settle("playback of the selected timeline generation", |session| {
        let preview = session.preview().view();
        preview.output.is_some_and(|output| output.ordinal == 0) && !session.analysis().waiting()
    });
    let output = rig
        .session
        .preview()
        .view()
        .output
        .unwrap_or_else(|| unreachable!("expected the selected output picture"));
    assert_eq!(output.extended_layer, 3);
    assert_eq!(
        rig.window.global::<Layers>().get_decode(),
        "Playback produced a picture for this request."
    );
    let anchor = selected_header(rig);
    assert_eq!(anchor, output.showing_offset.or(output.coded_offset));
    assert!(anchor.is_some());

    rig.global().invoke_layer_filter(1);
    rig.idle("the independent visibility filter");
    assert!(rig.global().get_filtered());
    assert_eq!(selected(rig), Some(expected));
    assert_eq!(selected_header(rig), anchor);
    assert_eq!(timeline(rig), scan);

    rig.window.global::<Layers>().invoke_reset_point();
    rig.idle("the default operating point");
    assert_eq!(selected(rig), Some(LayerDecodeSelection::Default));
    assert_eq!(timeline(rig), None);
    assert!(rig.global().get_filtered());
}

fn open(rig: &mut Rig, scratch: &Scratch, name: &str, bytes: &[u8], offset: u64) {
    rig.session.analysis_input(Input::Close);
    let path = scratch.0.join(name);
    fs::write(&path, bytes).unwrap_or_else(|error| unreachable!("{error}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.idle("the AV2 layer fixture");
    rig.session.analysis_input(Input::GoTo(offset.to_string()));
    rig.global().invoke_evidence_view(3);
    rig.idle("the layer inspector");
    assert!(rig.window.global::<Layers>().get_shown());
    assert_eq!(selected_header(rig), Some(offset));
}

/// Selects the record of the canvas check.
fn select_canvas(rig: &mut Rig) -> (i32, LayerDetail) {
    let index = record(rig, |row| row.label.contains("Canvas check"));
    let layers = rig.window.global::<Layers>();
    layers.invoke_select(index);
    let row = usize::try_from(index).ok();
    let row = row.and_then(|row| layers.get_rows().row_data(row));
    rig.idle("the selected canvas record");
    (index, row.unwrap_or_default())
}

fn record(rig: &Rig, predicate: impl Fn(&LayerDetail) -> bool) -> i32 {
    let layers = rig.window.global::<Layers>();
    let index = layers.get_rows().iter().position(|row| predicate(&row));
    let index = index.and_then(|index| i32::try_from(index).ok());
    index.unwrap_or_else(|| unreachable!("no such record. {}", layers.get_status()))
}

fn selected_header(rig: &Rig) -> Option<u64> {
    let document = rig.session.analysis().shown()?;
    let Element::Obu { obu } = &document.selected()?.row.element else {
        return None;
    };
    Some(obu.header.offset)
}

fn hdr_sources_and_findings(rig: &mut Rig, scratch: &Scratch) {
    let bytes =
        include_bytes!("../../../studio-engine/tests/inspect/fixtures/c19-hdr-metadata.obu");
    open(rig, scratch, "HDR metadata.obu", bytes, 1421);
    let index = record(rig, |row| {
        row.label == "Content light · Declared"
            && row.context.contains("Inherited from embedded layer 0")
            && row.value.contains("MaxCLL 900 cd/m²")
            && row.origin == "Show OBU at byte 817"
    });
    let panel = rig.window.global::<Layers>();
    assert!(
        panel
            .get_rows()
            .iter()
            .any(|r| r.label == "Mastering display · Declared"
                && r.value.contains("0.0050 cd/m²")
                && r.origin == "Show OBU at byte 47")
    );
    assert!(panel.get_rows().iter().any(|row| row.value.contains('\n')));
    assert!(panel.get_rows().iter().all(|row| !row.line.contains('\n')));
    rig.snapshot(slint::language::ColorScheme::Dark, 2.0, "hdr-layers.ppm");
    assert!(panel.get_has_hdr());
    let other = scratch.0.join("SDR beside HDR.ivf");
    fs::write(&other, CONTENT).unwrap_or_else(|error| unreachable!("{error}"));
    rig.session.analysis_input(Input::Open(vec![other]));
    rig.idle("the layers of the second document");
    let panel = rig.window.global::<Layers>();
    assert_eq!(rig.global().get_inspect_detail(), 3);
    assert!(panel.get_shown());
    assert!(!panel.get_has_hdr());
    assert!(panel.get_rows().iter().all(|row| {
        !row.label.contains("Mastering display") && !row.context.contains("embedded layer 1")
    }));
    rig.session.analysis_input(Input::Close);
    rig.idle("the first document with HDR metadata");
    let panel = rig.window.global::<Layers>();
    assert_eq!(rig.global().get_inspect_detail(), 3);
    assert!(panel.get_has_hdr());
    panel.invoke_open_origin(index);
    rig.idle("the conflicting content light declaration");
    assert_eq!(selected_header(rig), Some(817));
    assert_eq!(rig.global().get_evidence_tab(), 1);
    rig.global().invoke_evidence_view(3);
    rig.idle("the HDR declarations");
    rig.tab_to(Key::Return, |input| {
        matches!(input, Input::Layer(LayerInput::MetadataFindings))
    });
    rig.idle("metadata validation from Layers");
    assert_eq!(rig.global().get_evidence_tab(), 2);
    assert_eq!(rig.global().get_evidence_rows().row_count(), 1);
    rig.global().invoke_evidence_pick(0);
    rig.idle("the HDR conflict location");
    assert_eq!(selected_header(rig), Some(817));
    rig.session.analysis_input(Input::GoTo("2843".into()));
    rig.global().invoke_evidence_view(3);
    rig.idle("the sequence after the HDR reset");
    assert!(
        !rig.window
            .global::<Layers>()
            .get_rows()
            .iter()
            .any(|r| r.value.contains("MaxCLL 900"))
    );

    let mut enhanced = bytes.to_vec();
    enhanced[818] = 0x23;
    open(rig, scratch, "Enhanced update.obu", &enhanced, 1421);
    record(rig, |row| {
        row.label == "Content light · Unresolved"
            && row.value.contains("Enhanced update")
            && row.origin == "Show OBU at byte 817"
    });
    open(rig, scratch, "New source.ivf", CONTENT, 83);
    assert!(!rig.window.global::<Layers>().get_has_hdr());
    rig.global().invoke_evidence_view(2);
    rig.idle("the new source without HDR findings");
    assert_eq!(rig.global().get_evidence_rows().row_count(), 0);
}

fn native_scopes(rig: &mut Rig, scratch: &Scratch) {
    use studio_app::{Scopes, preview::Input as PreviewInput};
    use studio_domain::preview::PictureSurface;
    let path = scratch.0.join("PQ.ivf");
    fs::write(
        &path,
        include_bytes!("../../../studio-engine/tests/preview/fixtures/syn-pq-420-10bit-64x64.ivf"),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Close);
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.idle("PQ header");
    rig.session.analysis_input(Input::ChooseInspectDetail(0));
    let size = PictureBox::clamped(320, 180);
    rig.session.preview_input(PreviewInput::Resized {
        stage: size,
        thumb: size,
    });
    rig.session
        .preview_input(PreviewInput::Surface(PictureSurface::Y));
    rig.settle("native sample access", |s| {
        s.preview().view().viewer.can_sample
    });
    wait_picture(rig);
    assert_eq!(rig.global().get_inspect_detail(), 0);
    assert!(rig.window.global::<Scopes>().get_available());
    rig.animate();
    assert!(
        (0..120).any(|_| {
            rig.press(Key::Tab);
            super::accessibility::focused(&rig.window, "Contextual inspector")
        }),
        "The inspector tabs must be reachable by keyboard"
    );
    rig.press(Key::RightArrow);
    rig.idle("native scope inspector");
    assert_eq!(rig.global().get_inspect_detail(), 8);
    wait_picture(rig);
    let whole = rig.window.global::<Scopes>();
    assert_eq!(whole.get_bins().row_count(), 1024, "read without a click");
    assert_eq!(whole.get_columns().row_count(), 64);
    assert_eq!(whole.get_title(), "Luma values");
    assert_eq!(whole.get_detail(), "Output 1 · Whole picture · 64 × 64");
    look_at(rig, [2, 4, 2, 2]);
    rig.session.preview_input(PreviewInput::ScopeWhole(true));
    let jobs = rig.session.jobs();
    let index = jobs.len() - 1;
    assert!(jobs[index].can_cancel());
    rig.session.cancel_job(index, std::time::Instant::now());
    assert!(!rig.session.preview().waiting());
    rig.session.preview_input(PreviewInput::ScopeWhole(false));
    wait_picture(rig);
    let ui = rig.window.global::<Scopes>();
    assert!(ui.get_identity().contains("PQ"));
    assert_eq!(ui.get_bins().row_count(), 1024);
    assert_eq!(ui.get_bins().iter().sum::<i32>(), 4);
    let facts: Vec<_> = ui.get_facts().iter().collect();
    assert!(
        facts
            .iter()
            .any(|fact| fact.label == "Outside" && fact.value.contains("64 to 940")),
        "{facts:?}"
    );
    // The sample at column 3 and row 5 is 433.
    assert!(ui.get_bins().row_data(433).is_some_and(|count| count > 0));
    assert!(
        ui.get_columns()
            .row_data(1)
            .is_some_and(|column| (column.low..=column.high).contains(&433))
    );
    rig.snapshot(slint::language::ColorScheme::Dark, 2.0, "native-scopes.ppm");
    rig.session
        .preview_input(PreviewInput::Surface(PictureSurface::U));
    wait_picture(rig);
    let ui = rig.window.global::<Scopes>();
    assert_eq!(ui.get_title(), "Blue difference (U) values");
    rig.session.preview_input(PreviewInput::ScopeWhole(true));
    wait_picture(rig);
    let ui = rig.window.global::<Scopes>();
    assert_eq!(ui.get_columns().row_count(), 32, "the whole chroma plane");
    rig.session.preview_input(PreviewInput::ScopeWhole(false));
    rig.session.preview_input(PreviewInput::Zoom(0));
    rig.session.analysis_input(Input::ChooseInspectDetail(0));
    rig.session
        .preview_input(PreviewInput::Surface(PictureSurface::Rgb));
}

fn hdr_scope_report(rig: &mut Rig, scratch: &Scratch) {
    use std::time::Instant;
    use studio_app::investigation::{offline::Visit, read_open};
    use studio_app::{Scopes, preview::Input as PreviewInput};
    use studio_domain::preview::PictureSurface;
    let bytes =
        include_bytes!("../../../studio-engine/tests/inspect/fixtures/c19-hdr-metadata.obu");
    open(rig, scratch, "HDR report.obu", bytes, 1421);
    record(rig, |row| {
        row.value.contains("MaxCLL 900") && row.origin == "Show OBU at byte 817"
    });
    rig.session
        .preview_input(PreviewInput::Surface(PictureSurface::Y));
    wait_picture(rig);
    rig.session.preview_input(PreviewInput::SeekOutput(4));
    wait_picture(rig);
    rig.session.analysis_input(Input::ChooseInspectDetail(8));
    rig.idle("the HDR output scopes");
    look_at(rig, [38, 4, 4, 5]);
    check_hdr_scope(rig, false);

    let file = scratch.0.join("scope.html");
    super::export_finding(rig, &file);
    let html = fs::read_to_string(&file).unwrap_or_else(|e| unreachable!("{e}"));
    check_scope_html(scratch, &html);
    check_cancelled_measurement(rig);
    let rejected = scratch.0.join("rejected.html");
    super::export_finding(rig, &rejected);
    rig.session.preview_input(PreviewInput::ScopeWhole(false));
    rig.session.preview_input(PreviewInput::SeekOutput(8));
    wait_picture(rig);
    let reset = rig.window.global::<Scopes>();
    assert_eq!(reset.get_detail(), "Output 8 · 4 × 5 at (38, 4)");
    assert_eq!(reset.get_bins().row_count(), 1024);
    assert_eq!(reset.get_hdr().row_count(), 0);
    assert_eq!(reset.get_hdr_note(), "This picture has no HDR metadata.");
    assert!(!reset.get_repeated());
    let declarations = reset.get_declarations();
    assert!(
        declarations.matches("No applicable declaration").count() == 2
            && !declarations.contains("900"),
        "{declarations}"
    );
    let second = scratch.0.join("reset.html");
    let visit = super::export_finding(rig, &second);
    check_replaced_report(rig, &file, &second, &rejected);
    rig.window.invoke_show_investigation();
    let opened = read_open(&file).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session
        .investigation_file_opened(opened, Instant::now());
    let wrong = scratch.0.join("wrong.obu");
    let mut changed = bytes.to_vec();
    changed[818] ^= 1;
    fs::write(&wrong, changed).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(super::check_report(rig, Visit::Relink, Some(wrong)).is_err());
    super::press_report_button(rig, "Repeat Scopes");
    assert_eq!(visit.take(), Some(Visit::Scope));
    let checked =
        super::check_report(rig, Visit::Scope, None).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    rig.press(Key::Escape);
    wait_picture(rig);
    check_hdr_scope(rig, true);
    focus_plot(rig, "How common each value is");
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "repeated-scopes.ppm",
    );
    rig.session.analysis_input(Input::ChooseInspectDetail(3));
    rig.idle("the layers of the measured picture");
    assert_eq!(selected_header(rig), Some(1421));
    assert!(rig.window.global::<Layers>().get_shown());
    record(rig, |r| {
        r.value.contains("MaxCLL 900") && r.origin == "Show OBU at byte 817"
    });
    rig.session.analysis_input(Input::ChooseInspectDetail(0));
    rig.session
        .preview_input(PreviewInput::Surface(PictureSurface::Rgb));
}

fn check_cancelled_measurement(rig: &mut Rig) {
    use studio_app::{Scopes, preview::Input};
    rig.session.preview_input(Input::ScopeWhole(true));
    rig.session.preview_input(Input::CancelScope);
    wait_picture(rig);
    let ui = rig.window.global::<Scopes>();
    assert!(!ui.get_measured() && !ui.get_running());
    assert_eq!(ui.get_error(), "");
    assert!(ui.get_declarations().is_empty() && ui.get_hdr_note().is_empty());
    assert_eq!(ui.get_facts().row_count(), 0);
    assert_eq!(ui.get_hdr().row_count(), 0);
    assert_eq!(ui.get_bins().row_count(), 0);
    assert_eq!(ui.get_columns().row_count(), 0);
}

fn focus_plot(rig: &mut Rig, label: &str) {
    rig.animate();
    assert!(
        (0..120).any(|_| {
            rig.press(Key::Tab);
            super::accessibility::focused(&rig.window, label)
        }),
        "The keyboard must reach {label}"
    );
    rig.animate();
    let (_, top, _, bottom) = rig.ring();
    // The plot is 88 px high. The ring extends 3 px on each side.
    assert!(
        bottom + 1 - top >= 94,
        "Clipped focus ring at {top}..{bottom}"
    );
}

fn check_replaced_report(
    rig: &mut Rig,
    first: &std::path::Path,
    second: &std::path::Path,
    rejected: &std::path::Path,
) {
    use std::time::Instant;
    use studio_app::investigation::{offline::Visit, read_open};

    let open = |rig: &mut Rig, path| {
        let opened = read_open(path).unwrap_or_else(|e| unreachable!("{e}"));
        rig.session
            .investigation_file_opened(opened, Instant::now());
    };
    open(rig, first);
    let element =
        super::check_report(rig, Visit::Element, None).unwrap_or_else(|e| unreachable!("{e}"));
    let request = rig
        .session
        .prepare_report_visit(Visit::Scope, None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let source = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!("source"));
    let copy = second.with_extension("obu");
    fs::copy(source.path(), &copy).unwrap_or_else(|e| unreachable!("{e}"));
    let relink = super::check_report(rig, Visit::Relink, Some(copy.clone()))
        .unwrap_or_else(|e| unreachable!("{e}"));
    // Both reports use the same local stream and codec but refer to different outputs.
    open(rig, second);
    let checked = request
        .run(&|| false)
        .unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    assert!(
        rig.session
            .investigation()
            .status()
            .is_some_and(|(why, problem)| problem && why.contains("report selection changed"))
    );
    wait_picture(rig);
    let ui = rig.window.global::<studio_app::Scopes>();
    assert!(ui.get_detail().starts_with("Output 8 "));
    assert!(!ui.get_repeated());

    // A cancelled measurement leaves the report but keeps the selected element.
    let html = fs::read_to_string(rejected).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(html.contains(r#""schema":1"#) && !html.contains("MaxCLL 900"));
    open(rig, rejected);
    rig.session.visit_report(element, Instant::now());
    let status = rig.session.investigation().status();
    assert!(status.is_some_and(|(_, problem)| !problem), "{status:?}");
    rig.idle("the unchanged element in both reports");
    assert_eq!(selected_header(rig), Some(1421));

    // Relink verifies the entire stream and does not apply the old coordinates.
    rig.session.visit_report(relink, Instant::now());
    rig.idle("the verified copy of the shared source");
    assert_eq!(
        rig.session
            .analysis()
            .shown()
            .map(studio_app::analysis::Document::path),
        Some(copy.as_path())
    );
}

fn check_scope_html(scratch: &Scratch, html: &str) {
    use studio_app::investigation::{OpenFile, read_open};
    for expected in [
        r#""schema":3"#,
        "176915163ee7f9473c872a8de9daf0ff91b2c11a41be524cdeb7dcb05d42772a",
        "3faee86f77478493dc912532e80fb6c58d0abef2b58e1278a71002d9082f1ccf",
        "Output 4",
        "MaxCLL 900",
        "OBU at byte 817",
        "20 Y samples, 4 × 5 at (38, 4)",
        "Values from 16 to 1004",
        "1 below, 7 above",
    ] {
        assert!(html.contains(expected), "missing {expected}");
    }
    assert!(!html.contains("<img") && !html.contains(scratch.0.to_string_lossy().as_ref()));
    let copy = scratch.0.join("schema.html");
    let change = |schema: u32| {
        let changed = html.replace(r#""schema":3"#, &format!(r#""schema":{schema}"#));
        fs::write(&copy, changed).unwrap_or_else(|e| unreachable!("{e}"));
        read_open(&copy)
    };
    assert!(change(2).is_err());
    let Ok(OpenFile::Offline(unknown)) = change(4) else {
        unreachable!("future report")
    };
    assert!(unknown.source().is_none());
    assert!(unknown.for_source(None, None).is_err());
}

fn check_hdr_scope(rig: &Rig, repeated: bool) {
    assert_eq!(rig.global().get_inspect_detail(), 8);
    let ui = rig.window.global::<studio_app::Scopes>();
    assert_eq!(ui.get_error(), "");
    assert!(
        ui.get_identity().contains("Output 4") && ui.get_identity().contains("PQ"),
        "{}",
        ui.get_identity()
    );
    assert_eq!(ui.get_repeated(), repeated);
    if repeated {
        rig.snapshot(
            slint::language::ColorScheme::Light,
            1.0,
            "scope-match-light.ppm",
        );
        rig.snapshot(
            slint::language::ColorScheme::Dark,
            2.0,
            "scope-match-dark.ppm",
        );
    }
    assert_eq!(ui.get_title(), "Luma values");
    assert_eq!(ui.get_detail(), "Output 4 · 4 × 5 at (38, 4)");
    let fact = |label| {
        let fact = ui.get_facts().iter().find(|fact| fact.label == label);
        fact.unwrap_or_default().value
    };
    assert_eq!(fact("Range"), "16 to 1004, of 0 to 1023");
    assert_eq!(fact("Outside"), "1 below 64, 7 above 940");
    assert!(
        ui.get_hdr()
            .iter()
            .any(|fact| fact.value.contains("MaxCLL 900")),
        "{:?}",
        ui.get_hdr().iter().collect::<Vec<_>>()
    );
    assert!(
        ui.get_declarations().contains("MaxCLL 900")
            && ui.get_declarations().contains("OBU at byte 817"),
        "{}",
        ui.get_declarations()
    );
    assert_eq!(ui.get_bins().row_data(940), Some(1));
    assert_eq!(ui.get_bins().row_data(952), Some(2));
    assert_eq!(
        ui.get_columns()
            .iter()
            .map(|c| [c.low, c.high])
            .collect::<Vec<_>>(),
        [[815, 951], [798, 954], [797, 1004], [16, 801]]
    );
}
