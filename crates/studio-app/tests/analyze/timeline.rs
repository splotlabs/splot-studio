// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use slint::LogicalPosition;
use slint::language::ColorScheme;
use studio_app::analysis::ChartInput;
use studio_domain::preview::PictureBox;

use super::*;

pub(super) fn controls(rig: &mut Rig, scratch: &Scratch) {
    use studio_app::TimelineUi;
    use studio_domain::timeline::TimelineView;

    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    check_lossless_quantizer(rig, scratch);
    let ivf = scratch.0.join("three timed pictures.ivf");
    fs::write(
        &ivf,
        include_bytes!(
            "../../../studio-engine/tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"
        ),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![ivf]));
    rig.idle("timeline fixture structure");
    rig.session.analysis_input(Input::ChooseTask(2));
    rig.settle("the complete coded timeline", |session| {
        session.analysis().shown().is_some_and(|doc| {
            doc.timeline().page().is_some_and(|page| {
                page.complete && page.verified && page.view == TimelineView::Coded
            })
        })
    });

    let ui = rig.window.global::<TimelineUi>();
    assert_eq!(ui.get_status(), "");
    assert_eq!(bars(rig), 3);
    assert_eq!(ui.get_rows().row_count(), 3);
    assert_eq!(fact(rig, "Frames"), "3");
    assert_eq!(fact(rig, "Key frames"), "1");
    assert_eq!(fact(rig, "Bit rate"), "");
    let report = report(rig);
    for part in ["framing", "Header base quantizer", "continuation OBUs"] {
        assert!(report.contains(part), "{part} is not in {report}");
    }

    let selected = rig.window.global::<TimelineUi>().get_selected_row();
    rig.tab_to(Key::RightArrow, |input| {
        matches!(input, Input::TimelineStep(1))
    });
    rig.inputs
        .borrow_mut()
        .retain(|input| matches!(input, Input::TimelineStep(_)));
    rig.idle("the frame chosen with the keyboard");
    let ui = rig.window.global::<TimelineUi>();
    assert_eq!(ui.get_selected_row(), selected + 1);
    assert!(ui.get_selection_detail().contains(" · Coded "));
    assert!(rig.selected().is_some());
    assert!(rig.global().get_selected_offset().parse::<u64>().is_ok());
    rig.press(Key::LeftArrow);
    rig.idle("the frame before");
    assert_eq!(
        rig.window.global::<TimelineUi>().get_selected_row(),
        selected
    );
    for (scheme, scale, file_name) in [
        (
            ColorScheme::Light,
            1.0,
            "timeline-coded-keyboard-light-1x.ppm",
        ),
        (
            ColorScheme::Dark,
            2.0,
            "timeline-coded-keyboard-dark-2x.ppm",
        ),
    ] {
        rig.snapshot(scheme, scale, file_name);
    }

    check_table(rig);

    check_output_order(rig);
    check_stopped_timeline(rig, scratch);
    gestures(rig, scratch);
    rig.session.analysis_input(Input::ChooseTask(0));
}

/// The bars with a frame. The chart has room for more.
fn bars(rig: &Rig) -> usize {
    let bars = rig
        .window
        .global::<studio_app::TimelineUi>()
        .get_chart()
        .bars;
    bars.iter().filter(|bar| bar.item >= 0).count()
}

fn fact(rig: &Rig, label: &str) -> String {
    let facts = rig.window.global::<studio_app::TimelineUi>().get_facts();
    facts
        .iter()
        .find(|fact| fact.label == label)
        .map_or_default(|fact| fact.value.to_string())
}

fn report(rig: &Rig) -> String {
    rig.session
        .analysis()
        .shown()
        .and_then(studio_app::frame_report)
        .map_or_default(|text| text())
}

/// The chart on screen, in window pixels.
#[derive(Clone, Copy)]
struct Chart {
    left: usize,
    top: usize,
    right: usize,
    bottom: usize,
}

impl Chart {
    /// A point of the plot, from 0 at its left end to 1 at its right end.
    fn at(self, x: f32) -> LogicalPosition {
        self.point(x, usize::midpoint(self.top, self.bottom))
    }

    fn scrollbar(self, x: f32) -> LogicalPosition {
        self.point(x, self.bottom - 11)
    }

    #[allow(clippy::cast_precision_loss)]
    fn point(self, x: f32, y: usize) -> LogicalPosition {
        LogicalPosition::new(
            self.left as f32 + x * (self.right - self.left) as f32,
            y as f32,
        )
    }

    fn scroll(self, rig: &Rig, delta_x: f32, delta_y: f32) {
        rig.window
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: self.at(0.5),
                delta_x,
                delta_y,
            });
    }

    /// The pixels above the chart, where the tip is.
    fn above(self, rig: &Rig) -> Vec<Rgb8Pixel> {
        let width = SIZE.0 as usize;
        rig.animate()[(self.top - 30) * width..(self.top - 4) * width].to_vec()
    }
}

/// Presses at the first point, moves through the others and releases.
fn drag(rig: &Rig, points: &[LogicalPosition]) {
    let button = PointerEventButton::Left;
    let window = rig.window.window();
    let (Some(&first), Some(&last)) = (points.first(), points.last()) else {
        return;
    };
    window.dispatch_event(WindowEvent::PointerMoved { position: first });
    window.dispatch_event(WindowEvent::PointerPressed {
        position: first,
        button,
    });
    for &position in &points[1..] {
        window.dispatch_event(WindowEvent::PointerMoved { position });
    }
    window.dispatch_event(WindowEvent::PointerReleased {
        position: last,
        button,
    });
}

/// The start and the size of the view, and the selected row.
fn place(rig: &Rig) -> (f32, f32, i32) {
    let ui = rig.window.global::<studio_app::TimelineUi>();
    (
        ui.get_chart().view_start,
        ui.get_chart().view_size,
        ui.get_selected_row(),
    )
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.01
}

/// The pointer and the keys on the chart of a stream of 600 frames.
fn gestures(rig: &mut Rig, scratch: &Scratch) {
    const CLIP: &[u8] = include_bytes!(
        "../../../studio-engine/tests/inspect/fixtures/syn-2frame-sameref-compound-64x32-10bit-q150.ivf"
    );
    let mut bytes = CLIP[..32].to_vec();
    bytes[24..28].copy_from_slice(&600_u32.to_le_bytes());
    bytes.extend(CLIP[32..].repeat(300));
    let path = scratch.0.join("long timeline.ivf");
    fs::write(&path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.session.analysis_input(Input::ChooseTask(2));
    rig.idle("the frames of the long stream");
    assert_eq!(fact(rig, "Frames"), "600");
    rig.tab_to(Key::End, |input| {
        matches!(input, Input::TimelineStep(i32::MAX))
    });
    rig.inputs.borrow_mut().clear();
    let (left, top, right, bottom) = rig.ring();
    let chart = Chart {
        left,
        top,
        right,
        bottom,
    };
    assert_eq!(place(rig), (0.0, 1.0, 0));
    check_wheel(rig, chart);
    check_drag_and_tip(rig, chart);
    check_click_and_keys(rig, chart);
    rig.session.analysis_input(Input::Close);
}

fn check_wheel(rig: &mut Rig, chart: Chart) {
    // Two notches up zoom in around the pointer.
    chart.scroll(rig, 0.0, 300.0);
    rig.idle("the zoom of the wheel");
    let (start, size, _) = place(rig);
    assert!(
        near(size, 0.25) && start > 0.3 && start < 0.45,
        "{start} {size}"
    );
    // To the side and with Shift the chart moves, without a zoom.
    chart.scroll(rig, -90.0, 8.0);
    rig.idle("the scroll of the trackpad");
    let moved = place(rig);
    assert!(near(moved.1, size) && moved.0 > start, "{moved:?}");
    let window = rig.window.window();
    let text = slint::SharedString::from(Key::Shift);
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    chart.scroll(rig, 0.0, 90.0);
    window.dispatch_event(WindowEvent::KeyReleased { text });
    rig.idle("the scroll with Shift");
    assert!(near(place(rig).0, start) && near(place(rig).1, size));
}

fn check_drag_and_tip(rig: &mut Rig, chart: Chart) {
    let (start, size, _) = place(rig);
    drag(rig, &[chart.at(0.5), chart.at(0.45), chart.at(0.3)]);
    assert!(
        rig.inputs
            .borrow()
            .iter()
            .all(|input| matches!(input, Input::Chart(ChartInput::Scroll(_)))),
        "{:?}",
        rig.inputs.borrow()
    );
    rig.idle("the drag");
    let dragged = place(rig);
    assert!(dragged.0 > start && near(dragged.1, size) && dragged.2 == 0);

    // The tip is above the chart while the pointer is on a bar.
    let with_tip = chart.above(rig);
    for (scheme, name) in [
        (ColorScheme::Light, "timeline-tip-light-1x.ppm"),
        (ColorScheme::Dark, "timeline-tip-dark-1x.ppm"),
    ] {
        rig.snapshot(scheme, 1.0, name);
    }
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerExited);
    assert_ne!(chart.above(rig), with_tip, "no tip above the chart");
}

fn check_click_and_keys(rig: &mut Rig, chart: Chart) {
    // A click selects a frame in view and never zooms.
    let (start, size, _) = place(rig);
    let middle = usize::midpoint(chart.top, chart.bottom);
    rig.click((usize::midpoint(chart.left, chart.right), middle));
    rig.idle("the clicked frame");
    let clicked = place(rig);
    assert_eq!((clicked.0, clicked.1), (start, size));
    let bars = rig
        .window
        .global::<studio_app::TimelineUi>()
        .get_chart()
        .bars;
    let bar = bars.iter().find(|bar| bar.selected);
    assert_eq!(bar.map(|bar| bar.item), Some(clicked.2));
    assert!(clicked.2 > 0);

    // A drag of the scrollbar shows the end, and the keys the rest.
    drag(rig, &[chart.scrollbar(0.5), chart.scrollbar(0.99)]);
    rig.idle("the end of the scrollbar");
    let end = place(rig);
    assert!(end.0 + end.1 > 0.99 && near(end.1, size), "{end:?}");
    rig.press(Key::Home);
    rig.idle("the first frame");
    assert_eq!((place(rig).0, place(rig).2), (0.0, 0));
    rig.press(Key::PageDown);
    rig.idle("the next frames");
    assert!(near(place(rig).0, 0.9 * size) && place(rig).2 == 0);
    rig.press("-");
    rig.idle("the zoom of the keyboard");
    assert!(near(place(rig).1, 2.0 * size));
    rig.window
        .global::<studio_app::TimelineUi>()
        .invoke_move_chart(studio_app::ChartMove::All, 0.0, 0.0);
    rig.idle("all frames");
    assert_eq!(place(rig), (0.0, 1.0, 0));

    for _ in 0..2 {
        rig.click((chart.left + 200, middle));
    }
    rig.idle("the frame in Inspect");
    assert_eq!(rig.global().get_task(), 0);
    assert!(place(rig).2 > 0);
}

fn check_stopped_timeline(rig: &mut Rig, scratch: &Scratch) {
    use studio_app::TimelineUi;

    // The words about one file do not stay for the next one.
    rig.window
        .global::<TimelineUi>()
        .set_export_status("Copied.".into());
    rig.session.analysis_input(Input::Close);
    let source = scratch.0.join("partial IVF record.ivf");
    let mut bytes = include_bytes!(
        "../../../studio-engine/tests/preview/fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf"
    )
    .to_vec();
    bytes.push(1);
    fs::write(&source, bytes).unwrap_or_else(|error| unreachable!("{error}"));
    rig.session.analysis_input(Input::Open(vec![source]));
    rig.idle("the source with an incomplete last record");
    rig.window.global::<TimelineUi>().invoke_build();
    rig.idle("the retained timeline after a scan error");

    let reason = "The IVF file ends inside a record.";
    assert_eq!(bars(rig), 1);
    assert_eq!(rig.window.global::<TimelineUi>().get_export_status(), "");
    let status = rig.window.global::<TimelineUi>().get_status();
    assert!(status.contains(reason), "{status}");
    assert!(report(rig).contains(reason));
}

fn check_lossless_quantizer(rig: &mut Rig, scratch: &Scratch) {
    use studio_app::TimelineUi;

    let source = scratch.0.join("lossless monochrome.ivf");
    fs::write(
        &source,
        include_bytes!(
            "../../../studio-engine/tests/preview/fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf"
        ),
    )
    .unwrap_or_else(|error| unreachable!("{error}"));
    rig.session.analysis_input(Input::Open(vec![source]));
    rig.idle("the lossless source structure");
    rig.window.global::<TimelineUi>().invoke_build();
    rig.idle("the lossless source timeline");
    assert_eq!(bars(rig), 1);
    assert!(report(rig).contains("Header base quantizer 0 (signaled)"));
    rig.session.analysis_input(Input::Close);
}

fn check_table(rig: &mut Rig) {
    use studio_app::TimelineUi;

    // The table is one Tab stop, and the arrow keys select its rows.
    let selected = |rig: &Rig| rig.window.global::<TimelineUi>().get_selected_row();
    let reached = (0..40).any(|_| {
        rig.press(Key::Tab);
        super::accessibility::focused(&rig.window, "Frames")
    });
    assert!(reached, "Tab does not reach the table");
    let before = selected(rig);
    rig.inputs.borrow_mut().clear();
    rig.press(Key::DownArrow);
    assert!(matches!(
        rig.inputs.borrow().as_slice(),
        [Input::TimelineStep(1)]
    ));
    rig.idle("an exact row selected from the table");
    assert_eq!(selected(rig), before + 1);
    rig.snapshot(
        ColorScheme::Light,
        1.0,
        "timeline-table-keyboard-light-1x.ppm",
    );
    rig.press(Key::UpArrow);
    rig.idle("the row above selected from the table");
    assert_eq!(selected(rig), before);
}

fn check_output_order(rig: &mut Rig) {
    use studio_app::TimelineUi;

    rig.window.global::<TimelineUi>().invoke_reorder(1);
    rig.idle("the complete output timeline");
    assert_eq!(rig.window.global::<TimelineUi>().get_rows_order(), 1);
    assert_eq!(bars(rig), 3);
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 0);
    assert!(report(rig).contains("display OBU once"));
    assert!(fact(rig, "Bit rate").ends_with("bps"));
    assert!(rig.window.global::<TimelineUi>().get_has_times());
    let size = PictureBox::clamped(320, 180);
    rig.session
        .preview_input(studio_app::preview::Input::Resized {
            stage: size,
            thumb: size,
        });
    rig.window
        .global::<TimelineUi>()
        .invoke_go_to("1/100".into());
    rig.idle("a picture selected from exact time");
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 1);
    check_picture_and_byte(rig, 1);
    assert!(
        rig.window
            .global::<TimelineUi>()
            .get_selection_detail()
            .contains("Display OBU byte")
    );
    rig.window.global::<TimelineUi>().invoke_findings();
    rig.idle("the linked findings tab");
    assert_eq!(rig.global().get_evidence_tab(), 2);

    rig.global().invoke_back();
    rig.idle("the previous linked selection");
    check_picture_and_byte(rig, 0);
    rig.global().invoke_forward();
    rig.idle("the restored linked selection");
    check_picture_and_byte(rig, 1);
}

fn check_picture_and_byte(rig: &mut Rig, expected: u64) {
    rig.settle("the linked picture", |session| {
        let view = session.preview().view();
        view.picture.is_some() && view.output.is_some_and(|output| output.ordinal == expected)
    });
    let doc = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!("the open source"));
    let selection = doc
        .timeline()
        .selection()
        .unwrap_or_else(|| unreachable!("the linked row"));
    let offset = selection.showing_offset.unwrap_or(selection.coded_offset);
    assert_eq!(selection.output_ordinal, Some(expected));
    assert_eq!(doc.bytes().cursor, offset);
    assert!(rig.byte(usize::try_from(offset).unwrap_or(0)).2);
}
