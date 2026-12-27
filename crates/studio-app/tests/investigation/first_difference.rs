// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! First-difference evidence from the real Compare and Analyze workers.

use std::cell::Cell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;

use slint::language::ColorScheme;
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, FocusReason, ItemRc, WindowInner,
};
use studio_app::analysis::BlockOverlayInput;
use studio_app::compare::pictures::Input as ComparePictureInput;
use studio_app::compare::{Input as CompareInput, OperationKind, Status};
use studio_app::engine::Delivery;
use studio_app::investigation::offline::{Format, Visit};
use studio_app::jobs::{State, Work};
use studio_app::preview::{Dirty, FilmstripInput, Input as PreviewInput};
use studio_app::session::Route;
use studio_app::{BlockOverlay, ComparePictures, Comparison, FirstDifference, Palette};
use studio_domain::compare::metrics::Coverage;
use studio_domain::compare::scan::{Mismatch, ScanOutcome, ScanResult};
use studio_domain::compare::{Position, Side};
use studio_domain::preview::{GrainPolicy, PictureBox, PictureSurface, SamplePlane, SamplePoint};
use studio_domain::protocol::Event;

use super::{
    ANSWER_TIMEOUT, AppWindow, ComponentHandle, Input, Intent, Key, MinimalSoftwareWindow, Rig,
    Scratch, Target, WindowEvent, Workspace, fs, ok,
};

macro_rules! fixture {
    ($name:literal) => {
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/c01-reference-layout/",
            $name
        ))
    };
}

const POSITION: Position = Position {
    a: Some(2),
    b: Some(2),
};
const COORDINATE: SamplePoint = SamplePoint {
    plane: SamplePlane::Y,
    x: 17,
    y: 9,
};
const FRAME_SAMPLES: usize = 4608;
const COMPARED: u64 = 2 * 4608 + 9 * 64 + 17 + 1;
/// The later event of the manifest of the fixture: output 3, U (5, 4).
const LATER_POSITION: Position = Position {
    a: Some(3),
    b: Some(3),
};
const LATER_COORDINATE: SamplePoint = SamplePoint {
    plane: SamplePlane::U,
    x: 5,
    y: 4,
};
const HANDOFF: &str = "First difference · Side B, Output 3 · Y (17, 9)";

struct Vector {
    depth: u8,
    raw: &'static [u8],
    layout: &'static [u8],
    av2: &'static [u8],
    a: u16,
    /// The value of side A at the later event.
    later_a: u16,
}

const VECTORS: [Vector; 2] = [
    Vector {
        depth: 8,
        raw: fixture!("layout-8bit-a.yuv"),
        layout: fixture!("layout-8bit.json"),
        av2: fixture!("c01-reference-layout-changed-8bit.ivf"),
        a: 74,
        later_a: 128,
    },
    Vector {
        depth: 10,
        raw: fixture!("layout-10bit-le-a.yuv"),
        layout: fixture!("layout-10bit.json"),
        av2: fixture!("c01-reference-layout-changed-10bit.ivf"),
        a: 296,
        later_a: 512,
    },
];

/// The accessibility label names the control that receives the Return key.
fn button(root: &ItemRc, label: &str) -> Option<ItemRc> {
    if !root.is_visible() {
        return None;
    }
    if root
        .accessible_string_property(AccessibleStringProperty::Label)
        .is_some_and(|text| text == label)
    {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(item) = child {
        if let Some(found) = button(&item, label) {
            return Some(found);
        }
        child = item.next_sibling();
    }
    None
}

/// The visible item with the accessible `label`, after the window is drawn.
fn accessible_text(rig: &Rig, label: &str) -> Option<ItemRc> {
    let native = rig.window.window();
    let size = native.size();
    let width = size.width as usize;
    native.request_redraw();
    rig.platform.draw_if_needed(|renderer| {
        let mut pixels = vec![slint::Rgb8Pixel::default(); width * size.height as usize];
        renderer.render(&mut pixels, width);
    });
    button(
        &ItemRc::new_root(WindowInner::from_pub(native).component()),
        label,
    )
}

/// Runs the animations of the window long enough for a smooth scroll to
/// end. A thumbnail that decodes keeps its own animation running.
fn settle_scroll() {
    for _ in 0..40 {
        slint::platform::update_timers_and_animations();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn scroll_inspector(rig: &Rig, delta_y: f32) {
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(785.0, 330.0),
            delta_x: 0.0,
            delta_y,
        });
    settle_scroll();
}

fn accessible_button(rig: &Rig, label: &str) -> ItemRc {
    let native = rig.window.window();
    let size = native.size();
    let width = size.width as usize;
    native.request_redraw();
    rig.platform.draw_if_needed(|renderer| {
        let mut pixels = vec![slint::Rgb8Pixel::default(); width * size.height as usize];
        renderer.render(&mut pixels, width);
    });
    let inner = WindowInner::from_pub(native);
    inner
        .active_popups()
        .iter()
        .rev()
        .find_map(|popup| button(&ItemRc::new_root(popup.component.clone()), label))
        .or_else(|| button(&ItemRc::new_root(inner.component()), label))
        .unwrap_or_else(|| unreachable!("No visible control: {label}"))
}

/// The accessible label of the control that has the keyboard focus.
fn focused_label(rig: &Rig) -> Option<String> {
    WindowInner::from_pub(rig.window.window())
        .focus_item
        .borrow()
        .upgrade()?
        .accessible_string_property(AccessibleStringProperty::Label)
        .map(Into::into)
}

/// Whether `pane` is the selected pane of the compact Inspect layout.
fn compact_pane_selected(rig: &Rig, pane: &str) -> bool {
    let tabs = accessible_button(rig, "Inspect pane");
    button(&tabs, pane)
        .and_then(|tab| tab.accessible_string_property(AccessibleStringProperty::ItemSelected))
        .is_some_and(|selected| selected == "true")
}

fn activate(rig: &Rig, label: &str) {
    let item = accessible_button(rig, label);
    WindowInner::from_pub(rig.window.window()).set_focus_item(
        &item,
        true,
        FocusReason::TabNavigation,
    );
    rig.press(Key::Return);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Start,
    Stop,
    Select,
    AnalyzeB,
    Back,
}

fn render(rig: &Rig) {
    rig.render();
    studio_app::render_compare_actions(&rig.window, &rig.session);
    studio_app::render_compare_pictures(&rig.window, rig.session.compare_pictures());
    studio_app::render_first_difference(&rig.window, &rig.session);
    studio_app::render_preview(
        &rig.window,
        rig.session.state(),
        rig.session.preview(),
        Dirty {
            picture: true,
            view: true,
            thumbs: true,
        },
    );
}

fn send(rig: &mut Rig, input: &Cell<Option<Action>>, action: Action) {
    let label = match action {
        Action::Start => "Find First Difference",
        Action::Stop => "Stop Scan",
        Action::Select => "Select Sample",
        Action::AnalyzeB => "Open B in Analyze",
        Action::Back => "Back to Compare",
    };
    render(rig);
    activate(rig, label);
    assert_eq!(input.take(), Some(action));
    let now = Instant::now();
    match action {
        Action::Start => rig.session.find_first_difference(),
        Action::Stop => rig.session.stop_first_difference(),
        Action::Select => rig.session.jump_to_first_difference(),
        Action::AnalyzeB => rig.session.analyze_mismatch(Side::B, now),
        Action::Back => rig.session.return_to_mismatch_comparison(now),
    };
}

fn bind_actions(window: &AppWindow) -> Rc<Cell<Option<Action>>> {
    let action = Rc::new(Cell::new(None));
    let ui = window.global::<FirstDifference>();
    let bind = |value| {
        let action = action.clone();
        move || action.set(Some(value))
    };
    ui.on_start(bind(Action::Start));
    ui.on_stop(bind(Action::Stop));
    ui.on_jump(bind(Action::Select));
    ui.on_return_to_compare(bind(Action::Back));
    let analyze = bind(Action::AnalyzeB);
    ui.on_analyze(move |side| {
        assert_eq!(side, 1);
        analyze();
    });
    action
}

fn open_pair(rig: &mut Rig, scratch: &Scratch, vector: &Vector, reference: &[u8]) -> PathBuf {
    use studio_app::session::UiEffect;

    let raw = scratch.0.join("reference.yuv");
    let av2 = scratch.0.join("changed.ivf");
    ok(fs::write(&raw, reference));
    ok(fs::write(&av2, vector.av2));
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    let comparison = rig.window.global::<Comparison>();
    let inputs = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    studio_app::bind_compare(&rig.window, {
        let inputs = inputs.clone();
        move |input| inputs.borrow_mut().push(input)
    });
    comparison.invoke_pick_reference();
    let [input]: [CompareInput; 1] = inputs.take().try_into().unwrap_or_else(|_| unreachable!());
    let now = Instant::now();
    let effect = rig.session.compare_input(input, now);
    assert!(effect.ui.contains(&UiEffect::ShowReferenceDialog));
    rig.session
        .compare_picked_for(rig.session.compare_dialog_generation(), Some(raw.clone()));
    render(rig);
    assert!(rig.window.global::<Comparison>().get_reference_setup());

    rig.window.global::<Comparison>().invoke_import_reference(
        true,
        1,
        ok(std::str::from_utf8(vector.layout)).into(),
    );
    let [input]: [CompareInput; 1] = inputs.take().try_into().unwrap_or_else(|_| unreachable!());
    rig.session.compare_input(input, now);
    rig.settle("the reference import", ANSWER_TIMEOUT, |session| {
        !matches!(
            session.compare().running().map(|read| read.kind),
            Some(OperationKind::Import | OperationKind::ReplaceB)
        )
    });
    rig.pick(Side::B, &av2);
    rig.compared("the canonical external reference and AV2 pair");
    rig.window.global::<Comparison>().invoke_set_grain(false);
    let [input]: [CompareInput; 1] = inputs.take().try_into().unwrap_or_else(|_| unreachable!());
    assert_eq!(input, CompareInput::Grain(false));
    rig.session.compare_input(input, now);
    render(rig);
    assert_eq!(rig.window.global::<ComparePictures>().get_rows(), 4);
    assert!(rig.window.global::<FirstDifference>().get_can_start());
    rig.session
        .compare_pictures_input(ComparePictureInput::Resized {
            width: 256,
            height: 128,
            gap: 8,
        });
    raw
}

fn scan_result(rig: &Rig, vector: &Vector) -> ScanResult {
    use studio_domain::compare::AlignmentBasis;

    let result = rig
        .session
        .first_difference()
        .unwrap_or_else(|| unreachable!());
    let Status::Ready(compared) = rig.session.compare().status() else {
        unreachable!("No verified comparison");
    };
    assert_eq!(compared.identity().as_ref(), Some(&result.identity));
    assert_eq!(result.identity.basis, AlignmentBasis::Timestamps);
    assert_eq!(result.identity.grain, GrainPolicy::Skip);
    assert_eq!(result.format.bit_depth, vector.depth);
    assert_eq!(
        result.coverage,
        Coverage {
            rows: 4,
            pairs: 4,
            only_a: 0,
            only_b: 0,
            outside: 0
        }
    );
    assert_eq!(
        (result.scanned_pairs, result.scanned_samples),
        (2, COMPARED)
    );
    assert_eq!(
        result.outcome,
        ScanOutcome::FirstMismatch {
            sample: Mismatch {
                output_a: 2,
                output_b: 2,
                point: COORDINATE,
                a: vector.a,
                b: vector.a + 1,
                delta: 1
            }
        }
    );
    let ui = rig.window.global::<FirstDifference>();
    let message = ui.get_message();
    assert!(
        message.contains(&format!("A {}, B {}, B − A +1", vector.a, vector.a + 1)),
        "{message}"
    );
    assert!(
        message.contains(&format!("2 of 4 pairs in full and {COMPARED} samples")),
        "{message}"
    );
    let details = ui.get_details();
    assert_eq!(details.location, "Y (17, 9)");
    assert_eq!(details.outputs, "Output 3 of A, output 3 of B");
    assert_eq!(details.sample_a, vector.a.to_string());
    assert_eq!(details.sample_b, (vector.a + 1).to_string());
    assert_eq!(details.delta, "+1");
    assert_eq!(
        details.coverage,
        format!("{COMPARED} samples compared · 2 of 4 pairs completed")
    );
    assert!(ui.get_can_analyze_b());
    assert!(!ui.get_can_analyze_a());
    result.clone()
}

fn selected_sample(rig: &mut Rig, vector: &Vector) {
    let b = vector.a + 1;
    let depth = vector.depth;
    let lines = format!(
        "Y luma (17, 9)\nA = {} ({depth} bits), output 3\nB = {b} ({depth} bits), output 3\nB − A = +1",
        vector.a
    );
    rig.settle(
        "the exact values of the selected Compare sample",
        ANSWER_TIMEOUT,
        |session| {
            session.compare_position() == Some(POSITION)
                && studio_app::compare::pictures::view(session.compare_pictures()).sample_copy
                    == lines
        },
    );
    render(rig);
    let pictures = rig.window.global::<ComparePictures>();
    assert_eq!(pictures.get_row(), 2);
    assert_eq!(
        (
            pictures.get_sample_x().as_str(),
            pictures.get_sample_y().as_str()
        ),
        ("17", "9")
    );
    assert_eq!(pictures.get_sample_copy(), lines);
}

fn snapshot(rig: &Rig, vector: &Vector, workspace: &str) {
    let (scale, density) = if vector.depth == 8 {
        (1.0, "1x")
    } else {
        (2.0, "2x")
    };
    render(rig);
    for (scheme, appearance) in [(ColorScheme::Light, "light"), (ColorScheme::Dark, "dark")] {
        rig.snapshot(
            scheme,
            scale,
            &format!("first-difference-{workspace}-{appearance}-{density}.ppm"),
        );
    }
    let (scheme, appearance) = if vector.depth == 8 {
        (ColorScheme::Light, "light")
    } else {
        (ColorScheme::Dark, "dark")
    };
    rig.snapshot_at(
        scheme,
        scale,
        slint::LogicalSize::new(460.0, 680.0),
        &format!("first-difference-{workspace}-narrow-{appearance}-{density}.ppm"),
    );
}

fn check_narrow_toolbar(rig: &Rig) {
    let native = rig.window.window();
    let size = native.size();
    native.set_size(slint::LogicalSize::new(460.0, 680.0));
    let pictures = rig.window.global::<ComparePictures>();
    let zoom = Rc::new(Cell::new(None));
    pictures.on_choose_zoom({
        let zoom = zoom.clone();
        move |index| zoom.set(Some(index))
    });
    for label in ["Fit", "Actual pixels (1:1)", "Focus Viewer"] {
        let item = accessible_button(rig, label);
        let bounds = item.geometry();
        let left = item.map_to_window(bounds.origin).x;
        assert!(left >= 0.0 && left + bounds.size.width <= 460.0, "{label}");
    }
    let zoom_box = accessible_button(rig, "Zoom");
    let zoom_bounds = zoom_box.geometry();
    let zoom_left = zoom_box.map_to_window(zoom_bounds.origin).x;
    assert!(
        zoom_left >= 0.0 && zoom_left + zoom_bounds.size.width <= 460.0,
        "Zoom"
    );

    let tab_from_zoom_in = |steps| {
        let item = accessible_button(rig, "+");
        WindowInner::from_pub(native).set_focus_item(&item, true, FocusReason::TabNavigation);
        for _ in 0..steps {
            rig.press(Key::Tab);
        }
        rig.press(Key::Return);
    };
    tab_from_zoom_in(1);
    assert_eq!(zoom.take(), Some(0), "Fit");
    tab_from_zoom_in(2);
    assert_eq!(zoom.take(), Some(1), "Actual pixels (1:1)");
    tab_from_zoom_in(3);
    assert!(pictures.get_focus_viewer());
    rig.press(Key::Escape);
    assert!(!pictures.get_focus_viewer());
    // Home also selects Fit from the Zoom selector.
    WindowInner::from_pub(native).set_focus_item(&zoom_box, true, FocusReason::TabNavigation);
    rig.press(Key::Home);
    assert_eq!(zoom.take(), Some(0), "Fit via Zoom selector");
    pictures.on_choose_zoom(|_| {});
    native.set_size(size);
}

fn navigate(rig: &mut Rig, inputs: &Cell<Option<Action>>, vector: &Vector) {
    rig.session
        .compare_pictures_input(ComparePictureInput::Zoom(2));
    // Move away before Select Sample proves that the action moves the comparison.
    rig.session
        .compare_pictures_input(ComparePictureInput::Seek(0));
    assert_ne!(rig.session.compare_position(), Some(POSITION));
    send(rig, inputs, Action::Select);
    selected_sample(rig, vector);
    let view = rig.session.compare_pictures().saved_view();
    snapshot(rig, vector, "compare");
    check_narrow_toolbar(rig);
    analyze_owning_block(rig, inputs, vector);
    snapshot(rig, vector, "analyze");
    report_round_trip(rig, vector);

    send(rig, inputs, Action::Back);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    assert_eq!(rig.session.compare_pictures().saved_view(), view);
    selected_sample(rig, vector);
}

/// c06-evidence-report. Run the same file actions synchronously with a chosen destination.
fn report_round_trip(rig: &mut Rig, vector: &Vector) {
    use studio_app::investigation::read_open;

    let doc = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!());
    let source = doc.path().to_owned();
    let plain = source.with_file_name("plain.html");
    let illustrated = source.with_file_name("crop.html");
    rig.window.invoke_show_investigation();
    let approval = Rc::new(Cell::new(None));
    let choice = approval.clone();
    let visit = Rc::new(Cell::new(None));
    let requested = visit.clone();
    studio_app::bind_report_files(
        &rig.window,
        move |format| choice.set(Some(format)),
        move |action| requested.set(Some(action)),
    );
    let preview = |rig: &mut Rig| {
        activate(rig, "Export Investigation Report");
        rig.settle("the report preview", ANSWER_TIMEOUT, |s| {
            s.investigation().report_preview().is_some()
        });
        assert!(rig.global().get_preview_text().contains(&format!(
            "Native {}-bit sample. Output index 2 (from zero), Y (17, 9) = {}",
            vector.depth,
            vector.a + 1
        )));
    };
    preview(rig);
    rig.press(Key::Escape);
    rig.settle("the cancelled preview", ANSWER_TIMEOUT, |s| {
        s.investigation().report_preview().is_none()
    });
    preview(rig);
    approve_crop(rig, vector, &approval, &illustrated);
    rig.render();
    preview(rig);
    activate(rig, "Save HTML…");
    let format = approval.take().unwrap_or_else(|| unreachable!());
    assert_eq!(format, Format::Html { crop: false });
    let report = rig
        .session
        .take_report_preview()
        .unwrap_or_else(|| unreachable!());
    ok(format.save(&report, &plain, None));
    rig.render();
    let html = ok(fs::read_to_string(&plain));
    assert!(!html.contains("<svg") && !html.contains("<img") && !html.contains("RGB8 crop"));
    assert!(!html.contains(source.to_string_lossy().as_ref()));
    rig.session.preview_input(PreviewInput::ReadSample {
        x: Some(0),
        y: Some(0),
    });
    rig.settle("another sample", ANSWER_TIMEOUT, |s| {
        s.preview()
            .view()
            .viewer
            .sample_point
            .is_some_and(|p| p.x == 0 && p.y == 0)
    });
    rig.session
        .investigation_file_opened(ok(read_open(&illustrated)), Instant::now());
    rig.render();
    assert!(rig.global().get_has_report_sample());
    activate(rig, "Sample");
    let action = visit.take().unwrap_or_else(|| unreachable!());
    assert_eq!(action, Visit::Sample);
    assert!(
        ok(rig.session.prepare_report_visit(action, None))
            .run(&|| true)
            .is_err()
    );
    let checked = ok(ok(rig.session.prepare_report_visit(action, None)).run(&|| false));
    rig.session.visit_report(checked, Instant::now());
    rig.settle(
        "the native sample from the offline report",
        ANSWER_TIMEOUT,
        |s| {
            let viewer = s.preview().view().viewer;
            viewer.sample_point == Some(COORDINATE) && code(s) == Some(vector.a + 1)
        },
    );
    rig.press(Key::Escape);
}

fn approve_crop(
    rig: &mut Rig,
    vector: &Vector,
    approval: &Cell<Option<Format>>,
    illustrated: &Path,
) {
    let include = "Include the rendered crop in this HTML file";
    let checkbox = accessible_button(rig, include);
    WindowInner::from_pub(rig.window.window()).set_focus_item(
        &checkbox,
        true,
        FocusReason::TabNavigation,
    );
    rig.press(" ");
    let label = rig.global().get_crop_caption();
    assert!(
        label.contains("Rendered RGB8 crop") && label.contains("32 × 32 px at (1, 0)"),
        "{label}"
    );
    assert!(label.contains("SHA-256") && label.contains("No difference gain"));
    let size = rig.global().get_crop_picture().size();
    assert_eq!((size.width, size.height), (32, 32));
    let (scheme, scale, name) = if vector.depth == 8 {
        (ColorScheme::Light, 1.0, "report-light.ppm")
    } else {
        (ColorScheme::Dark, 2.0, "report-dark.ppm")
    };
    rig.snapshot_at(scheme, scale, slint::LogicalSize::new(960.0, 680.0), name);
    activate(rig, "Save HTML…");
    let format = approval.take().unwrap_or_else(|| unreachable!());
    assert_eq!(format, Format::Html { crop: true });
    let report = rig
        .session
        .take_report_preview()
        .unwrap_or_else(|| unreachable!());
    ok(format.save(&report, illustrated, None));
    let html = ok(fs::read_to_string(illustrated));
    assert_eq!(html.matches("<rect ").count(), 1024);
    assert_eq!(html.matches("fill=\"#").count(), 1024);
    // Compare the entire export against rows of the accepted display surface.
    let picture = rig
        .session
        .preview()
        .view()
        .picture
        .unwrap_or_else(|| unreachable!());
    assert_eq!((picture.header.width, picture.header.height), (64, 48));
    let bytes: Vec<_> = picture
        .rgb()
        .as_bytes()
        .as_chunks::<192>()
        .0
        .iter()
        .take(32)
        .flat_map(|row| row[3..99].iter().copied())
        .collect();
    let hash = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let mut expected = String::new();
    for byte in hash.as_ref() {
        use std::fmt::Write as _;
        ok(write!(expected, "{byte:02x}"));
    }
    assert!(label.ends_with(&expected));
    for (rect, pixel) in html.split("fill=\"#").skip(1).zip(bytes.as_chunks::<3>().0) {
        assert!(rect.starts_with(&format!("{:02x}{:02x}{:02x}", pixel[0], pixel[1], pixel[2])));
    }
    assert!(html.contains(label.as_str()));
    assert!(format.save(&report, illustrated, None).is_err());
    assert_eq!(ok(fs::read_to_string(illustrated)), html);
}

/// The handoff to Analyze moved the keyboard focus to Back to Compare, and
/// the control is a stop of the Tab order in the two directions.
fn handoff_focus(rig: &Rig, inputs: &Cell<Option<Action>>) {
    render(rig);
    // The change handler of the handoff runs with the timers.
    slint::platform::update_timers_and_animations();
    let back = Some("Back to Compare".to_owned());
    assert_eq!(focused_label(rig), back);
    rig.press(Key::Tab);
    assert_ne!(focused_label(rig), back);
    rig.press(Key::Backtab);
    assert_eq!(focused_label(rig), back);
    rig.press(Key::Backtab);
    assert_ne!(focused_label(rig), back);
    rig.press(Key::Tab);
    assert_eq!(focused_label(rig), back);
    rig.press(Key::Return);
    assert_eq!(inputs.take(), Some(Action::Back));
}

/// Opens side B of the mismatch in Analyze. The owning block and the exact
/// sample of the mismatch are selected, in the verified file.
/// The code of the native sample that Analyze shows.
fn code(session: &studio_app::session::Session) -> Option<u16> {
    let (point, color) = session.preview().view().viewer.reading?;
    color.code(point.plane)
}

fn analyze_owning_block(rig: &mut Rig, inputs: &Cell<Option<Action>>, vector: &Vector) {
    analyze_block_of(rig, inputs, 2, COORDINATE, vector.a + 1, None);
    render(rig);
    assert_eq!(
        rig.window.global::<FirstDifference>().get_details().handoff,
        HANDOFF
    );
}

/// Opens side B in Analyze at the mismatch `point` of `output`, where side B
/// has the value `b`. With `at_capture`, the user does it while the block
/// capture of the jump waits for its first evidence.
fn analyze_block_of(
    rig: &mut Rig,
    inputs: &Cell<Option<Action>>,
    output: u64,
    point: SamplePoint,
    b: u16,
    at_capture: Option<fn(&mut Rig)>,
) {
    send(rig, inputs, Action::AnalyzeB);
    assert_eq!(rig.session.state().workspace(), Workspace::Analyze);
    handoff_focus(rig, inputs);
    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(256, 128),
        thumb: PictureBox::clamped(64, 36),
    });
    if let Some(at_capture) = at_capture {
        at_block_capture(rig, at_capture);
    }
    rig.settle(
        "the owning Analyze block and exact sample",
        ANSWER_TIMEOUT,
        |session| {
            let viewer = session.preview().view().viewer;
            session.analysis().selected_block().is_some()
                && viewer.sample_point == Some(point)
                && code(session) == Some(b)
        },
    );
    assert_eq!(rig.output(), Some(output));
    let viewer = rig.session.preview().view().viewer;
    assert_eq!(viewer.sample_point, Some(point));
    assert_eq!(code(&rig.session), Some(b));
    // The block is in luma samples. The fixture is 4:2:0.
    let scale = if point.plane == SamplePlane::Y { 1 } else { 2 };
    let rect = rig
        .session
        .analysis()
        .selected_block_rect()
        .unwrap_or_else(|| unreachable!());
    assert!((rect.x..rect.x + rect.width).contains(&(point.x * scale)));
    assert!((rect.y..rect.y + rect.height).contains(&(point.y * scale)));
    let shown = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!());
    let expected = rig
        .session
        .first_difference()
        .unwrap_or_else(|| unreachable!());
    assert_eq!(shown.digest(), expected.identity.b.digest.as_ref());
}

/// Changes side B while Analyze shows it after a jump. Analyze finds the
/// change, and the verified result is gone from the session, the report and
/// the snapshot. The original file then comes back, and a new scan verifies
/// the same result.
///
/// On Windows the open document holds side B with a handle that denies
/// writes, because Windows gives no change time to detect a write. There the
/// write is refused, and the file and the verified result stay.
fn changed_in_analyze(
    rig: &mut Rig,
    inputs: &Cell<Option<Action>>,
    vector: &Vector,
    av2: &Path,
    result: &ScanResult,
) {
    analyze_owning_block(rig, inputs, vector);
    let modified = ok(ok(fs::metadata(av2)).modified());
    let mut changed = vector.av2.to_vec();
    let last = changed.len() - 1;
    changed[last] ^= 1;
    if cfg!(windows) {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let refused = fs::write(av2, &changed);
        assert!(
            matches!(&refused, Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)),
            "{refused:?}"
        );
        assert_eq!(ok(fs::read(av2)), vector.av2);
        assert!(
            rig.session
                .analysis()
                .shown()
                .is_some_and(|doc| !doc.source_changed())
        );
        assert_eq!(rig.session.first_difference(), Some(result));
        send(rig, inputs, Action::Back);
        assert_eq!(rig.session.state().workspace(), Workspace::Compare);
        assert_eq!(rig.session.first_difference(), Some(result));
        return;
    }
    ok(fs::write(av2, &changed));
    // Another map needs block evidence that the overlay does not hold, so
    // the engine reads the file again.
    rig.session.block_overlay_input(BlockOverlayInput::Mode(2));
    rig.settle("the change that Analyze finds", ANSWER_TIMEOUT, |session| {
        session
            .analysis()
            .shown()
            .is_some_and(|doc| !matches!(doc.phase(), studio_app::analysis::Phase::Open(_)))
    });
    assert!(
        rig.session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::source_changed),
        "{:?}",
        rig.phase()
    );
    assert!(rig.session.first_difference().is_none());
    assert_eq!(rig.session.investigation_snapshot().first_difference, None);
    assert!(
        !rig.session
            .investigation_report()
            .contains("Verified scan compared")
    );
    render(rig);
    assert!(!rig.window.global::<FirstDifference>().get_can_jump());

    let mut original = ok(fs::File::create(av2));
    ok(original.write_all(vector.av2));
    ok(original.set_modified(modified));
    drop(original);
    send(rig, inputs, Action::Back);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    send(rig, inputs, Action::Start);
    rig.settle("the verified result again", ANSWER_TIMEOUT, |session| {
        session.first_difference().is_some()
    });
    assert_eq!(rig.session.first_difference(), Some(result));
    // The Analyze document still shows the change that it found before the
    // file was restored. The scan read the file after that report, so the
    // syncs of the Analyze workspace keep the verified result.
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    assert!(
        rig.session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::source_changed)
    );
    assert_eq!(rig.session.first_difference(), Some(result));
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    assert_eq!(rig.session.first_difference(), Some(result));
}

/// Jumps to Analyze again after Back. The overlay mode is still set and the
/// block evidence is cached, and the jump still selects the owning block.
fn jump_again(rig: &mut Rig, inputs: &Cell<Option<Action>>, vector: &Vector) {
    use studio_app::analysis::StageInput;

    let view = rig.session.compare_pictures().saved_view();
    analyze_owning_block(rig, inputs, vector);
    let request = Rc::new(Cell::new(false));
    rig.window
        .global::<studio_app::StageInspector>()
        .on_explain_sample({
            let request = request.clone();
            move || request.set(true)
        });
    scroll_inspector(rig, -160.0);
    activate(rig, "Explain This Pixel");
    assert!(request.take());
    rig.session
        .analysis_input(studio_app::analysis::Input::Stage(
            StageInput::ExplainSample,
        ));
    rig.settle("reconstruction of first mismatch", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    for input in [StageInput::Step(2), StageInput::Calculation(true)] {
        rig.session
            .analysis_input(studio_app::analysis::Input::Stage(input));
    }
    rig.settle("calculation of first mismatch", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    let stage = rig.window.global::<studio_app::StageInspector>();
    assert_eq!(
        (stage.get_plane(), stage.get_x(), stage.get_y()),
        (0, "17".into(), "9".into())
    );
    let report = ok(rig.session.offline_report());
    if vector.depth == 8 {
        assert!(report.text().contains("Coded byte: 380"));
        assert!(!report.text().contains("reconstruction/380"));
    } else {
        assert_eq!(stage.get_formula(), "288 + 9 = 297");
        assert!(report.text().contains("reconstruction/924/Y/17/9/add"));
    }
    assert!(report.text().contains("Y (17, 9)"));
    assert!(
        report
            .text()
            .contains(&format!("Final picture: {}\n", vector.a + 1)),
        "{}",
        report.text()
    );
    assert!(
        report
            .text()
            .contains(&format!("Bit depth: {}\n", vector.depth))
    );
    send(rig, inputs, Action::Back);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    assert_eq!(rig.session.compare_pictures().saved_view(), view);
    selected_sample(rig, vector);
}

/// Jumps to Analyze while the compact Inspect layout shows another pane than
/// the picture. The handoff selects the picture pane, so the sample is on
/// screen.
fn compact_handoff(rig: &mut Rig, inputs: &Cell<Option<Action>>, vector: &Vector) {
    let window = rig.window.clone_strong();
    let native = window.window();
    let size = native.size().to_logical(native.scale_factor());
    let compact = slint::LogicalSize::new(460.0, 680.0);
    analyze_owning_block(rig, inputs, vector);
    native.set_size(compact);
    assert!(compact_pane_selected(rig, "Picture"));
    assert!(accessible_text(rig, "Focus").is_some());
    let tabs = accessible_button(rig, "Inspect pane");
    WindowInner::from_pub(native).set_focus_item(&tabs, true, FocusReason::TabNavigation);
    rig.press(Key::RightArrow);
    assert!(compact_pane_selected(rig, "Inspector"));
    assert!(accessible_text(rig, "Focus").is_none());
    send(rig, inputs, Action::Back);
    native.set_size(size);

    analyze_owning_block(rig, inputs, vector);
    native.set_size(compact);
    assert!(compact_pane_selected(rig, "Picture"));
    assert!(accessible_text(rig, "Focus").is_some());
    send(rig, inputs, Action::Back);
    native.set_size(size);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    selected_sample(rig, vector);
}

/// Stops the block capture of a jump to Analyze before its evidence arrives.
/// The sample stays selected, no block is selected, the stop is said in the
/// visible and accessible status, and Back restores the Compare view.
fn stopped_block_capture(rig: &mut Rig, inputs: &Cell<Option<Action>>, vector: &Vector) {
    selected_sample(rig, vector);
    let view = rig.session.compare_pictures().saved_view();
    send(rig, inputs, Action::AnalyzeB);
    assert_eq!(rig.session.state().workspace(), Workspace::Analyze);
    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(256, 128),
        thumb: PictureBox::clamped(64, 36),
    });
    at_block_capture(rig, |rig| {
        rig.session.block_overlay_input(BlockOverlayInput::Stop);
    });
    rig.settle(
        "the sample without block evidence",
        ANSWER_TIMEOUT,
        |session| code(session) == Some(vector.a + 1),
    );
    assert_eq!(rig.output(), Some(2));
    assert_eq!(rig.session.analysis().selected_block(), None);
    assert_eq!(rig.session.analysis().selected_block_rect(), None);
    render(rig);
    let stopped = "Block capture stopped. Select a point in the picture to read the frame again.";
    assert_eq!(rig.window.global::<BlockOverlay>().get_status(), stopped);
    // The status is in the Summary inspector below the sample. The wheel
    // scrolls the inspector until the status is on screen.
    let status = (0..30).find_map(|_| {
        let shown = accessible_text(rig, stopped);
        if shown.is_none() {
            scroll_inspector(rig, -60.0);
        }
        shown
    });
    let status = status.unwrap_or_else(|| unreachable!("The stop status is not on screen"));
    assert!(status.geometry().size.width > 0.0 && status.geometry().size.height > 0.0);
    // The panel keeps its place: go back to the sample for the later jumps.
    scroll_inspector(rig, 5000.0);
    assert_eq!(
        rig.window.global::<FirstDifference>().get_details().handoff,
        HANDOFF
    );

    send(rig, inputs, Action::Back);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    assert_eq!(rig.session.compare_pictures().saved_view(), view);
    selected_sample(rig, vector);
}

/// Does `act` while the block capture of a jump waits. The pick sends its
/// capture together with the region capture that it stops, so the first
/// block evidence comes while the capture waits. That evidence answers the
/// stopped region capture or the capture, and `act` runs before it is
/// delivered.
fn at_block_capture(rig: &mut Rig, act: impl FnOnce(&mut Rig)) {
    let mut act = Some(act);
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = ok(rig.rx.recv_timeout(remaining));
        let evidence = matches!(route, Route::Inspect(_))
            && match &delivery {
                Delivery::Blocks { .. } => true,
                Delivery::Event(envelope) => {
                    matches!(envelope.body, Event::AnalysisBlocksReady { .. })
                }
                _ => false,
            };
        if evidence && let Some(act) = act.take() {
            act(rig);
        }
        rig.session.deliver(route, delivery, Instant::now());
        if evidence {
            return;
        }
    }
}

/// Opens side B of the mismatch in Analyze and runs `leave` while the block
/// capture of the jump waits.
fn jump_and_leave(rig: &mut Rig, inputs: &Cell<Option<Action>>, leave: fn(&mut Rig)) {
    send(rig, inputs, Action::AnalyzeB);
    assert_eq!(rig.session.state().workspace(), Workspace::Analyze);
    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(256, 128),
        thumb: PictureBox::clamped(64, 36),
    });
    at_block_capture(rig, leave);
}

/// Waits until `output`, the output of the jump, shows again with nothing
/// asked, and checks that no block is selected. Then goes back to Compare.
fn no_block_back(rig: &mut Rig, inputs: &Cell<Option<Action>>, output: u64) {
    rig.settle("the output of the jump again", ANSWER_TIMEOUT, |session| {
        !session.preview().waiting()
            && session.preview().view().state == studio_app::preview::StageState::Picture
            && session.preview().view().position == output
            && !session.analysis().waiting()
    });
    assert_eq!(rig.output(), Some(output));
    assert_eq!(rig.session.analysis().selected_block(), None);
    // The next jump must read the records of this output again. With the map
    // in memory it selects the block at once and there is no capture.
    rig.session.block_overlay_input(BlockOverlayInput::Mode(0));
    send(rig, inputs, Action::Back);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
}

/// Review of #383: the user leaves the output of a jump while its block
/// capture waits. The pick goes, and a return to the output does not
/// replay it.
fn left_block_capture(rig: &mut Rig, inputs: &Cell<Option<Action>>, vector: &Vector) {
    jump_and_leave(rig, inputs, |rig| {
        rig.session.filmstrip_input(FilmstripInput::Pick(1));
    });
    rig.settle("the other output", ANSWER_TIMEOUT, |session| {
        !session.preview().waiting()
            && session.preview().view().state == studio_app::preview::StageState::Picture
            && !session.analysis().waiting()
    });
    assert_eq!(rig.output(), Some(1));
    rig.session.filmstrip_input(FilmstripInput::Pick(2));
    no_block_back(rig, inputs, 2);
    selected_sample(rig, vector);
}

/// Review of #383: a timeline selection moves the output only when the
/// answer of its locate request comes. The user leaves the output of a
/// jump at `output` that way while its block capture waits, and comes back
/// the same way before the picture of output 2 comes. The pick goes, and
/// the return does not replay it.
///
/// Issue #395: the capture answers before the locate request. The test
/// holds the locate answer to get this order, which a slow runner showed.
/// The pick selects its block on the output of the jump before the output
/// moves. The block goes with the output too.
fn left_by_timeline(rig: &mut Rig, inputs: &Cell<Option<Action>>, output: u64) {
    use studio_app::analysis::Input as AnalysisInput;
    use studio_domain::timeline::TimelineTarget;

    jump_and_leave(rig, inputs, |rig| {
        rig.session
            .analysis_input(AnalysisInput::TimelineSelect(TimelineTarget::Output {
                index: 2,
            }));
    });
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let mut located = Vec::new();
    while rig.session.analysis().selected_block().is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = ok(rig.rx.recv_timeout(remaining));
        if matches!(&delivery, Delivery::Event(envelope)
            if matches!(envelope.body, Event::AnalysisTimelineLocated { .. }))
        {
            located.push((route, delivery));
        } else {
            rig.session.deliver(route, delivery, Instant::now());
        }
    }
    assert_eq!(rig.output(), Some(output));
    for (route, delivery) in located {
        rig.session.deliver(route, delivery, Instant::now());
    }
    // The preview goes to output 2 before its picture comes.
    while rig.session.preview().view().position != 2 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = ok(rig.rx.recv_timeout(remaining));
        rig.session.deliver(route, delivery, Instant::now());
    }
    rig.session
        .analysis_input(AnalysisInput::TimelineSelect(TimelineTarget::Output {
            index: output,
        }));
    // The picture of output 2 waits until the locate answer of the return
    // is in, so the return comes before it.
    let mut held = Vec::new();
    while rig.session.preview().view().position != output {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = ok(rig.rx.recv_timeout(remaining));
        if matches!(route, Route::Inspect(_)) {
            rig.session.deliver(route, delivery, Instant::now());
        } else {
            held.push((route, delivery));
        }
    }
    for (route, delivery) in held {
        rig.session.deliver(route, delivery, Instant::now());
    }
    no_block_back(rig, inputs, output);
}

/// Review of #383: a pick of the current thumbnail does not change the
/// output. The pick of the jump stays and
/// selects its block.
fn kept_block_capture(rig: &mut Rig, inputs: &Cell<Option<Action>>, vector: &Vector) {
    analyze_block_of(
        rig,
        inputs,
        2,
        COORDINATE,
        vector.a + 1,
        Some(|rig| {
            rig.session.filmstrip_input(FilmstripInput::Pick(2));
        }),
    );
    send(rig, inputs, Action::Back);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    selected_sample(rig, vector);
}

fn wait_delivery<T>(rig: &mut Rig, select: impl Fn(Route, &Delivery) -> Option<T>) -> T {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = ok(rig.rx.recv_timeout(remaining));
        let result = select(route, &delivery);
        rig.session.deliver(route, delivery, Instant::now());
        if let Some(result) = result {
            return result;
        }
    }
}

fn release_reference(rig: &mut Rig) {
    // A fresh sample identifies the current preview worker. Older workers can
    // send their exit notices after Compare has started a new preview.
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 0,
        y: 0,
    };
    rig.session
        .compare_pictures_input(ComparePictureInput::Sample(Some(point.x), Some(point.y)));
    let spawn = wait_delivery(rig, |route, delivery| match (route, delivery) {
        (Route::ComparePictures(spawn), Delivery::Event(envelope)) if matches!(&envelope.body, Event::CompareSample { point: read, .. } if *read == point) => {
            Some(spawn)
        }
        _ => None,
    });
    rig.session
        .compare_input(CompareInput::Close, Instant::now());
    assert!(!rig.session.comparing_pictures());
    // Ended follows the OS process wait. Windows releases the file handle by then.
    wait_delivery(rig, |route, delivery| {
        (matches!(route, Route::ComparePictures(id) if id == spawn)
            && matches!(delivery, Delivery::Ended(_)))
        .then_some(())
    });
}

fn save_and_reopen(
    rig: &mut Rig,
    scratch: &Scratch,
    raw: &Path,
    result: &ScanResult,
    vector: &Vector,
) {
    rig.window.invoke_show_investigation();
    render(rig);
    assert_eq!(rig.tab_return(1), [Input::Add]);
    rig.settle("the verified mismatch bookmark", ANSWER_TIMEOUT, |_| true);
    let [bookmark] = rig.session.investigation().record().bookmarks.as_slice() else {
        unreachable!("Expected one bookmark");
    };
    assert!(
        matches!(&bookmark.target, Target::Mismatch { result: saved, .. } if saved.as_ref() == result)
    );
    let verified_row = "changed.ivf \u{b7} first difference \u{b7} Output 3 \u{b7} Y (17, 9)";
    let unverified_row = "changed.ivf \u{b7} first difference";
    assert_eq!(rig.rows()[0].title, verified_row);

    assert_eq!(
        accessible_button(rig, "Go to")
            .accessible_string_property(AccessibleStringProperty::Description)
            .as_deref(),
        Some("Show bookmark 1 in Compare")
    );

    let file = scratch.0.join("mismatch.json");
    ok(rig.save(&file));
    release_reference(rig);
    ok(rig.open_file(&file));
    assert!(rig.session.first_difference().is_none());
    // No scan confirms the saved locator yet. The row does not show it.
    rig.render();
    assert_eq!(rig.rows()[0].title, unverified_row);
    assert!(!rig.rows()[0].usable);
    rig.settle(
        "the verified mismatch after reopening",
        ANSWER_TIMEOUT,
        |session| session.first_difference().is_some(),
    );
    render(rig);
    assert_eq!(&scan_result(rig, vector), result);
    assert_eq!(rig.rows()[0].title, verified_row);
    assert!(rig.rows()[0].usable);
    // Go to shows the bookmark in Compare from another workspace.
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    assert_eq!(rig.session.state().workspace(), Workspace::Analyze);
    assert_eq!(rig.session.first_difference(), Some(result));
    rig.global().invoke_go(0);
    selected_sample(rig, vector);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);

    let report = rig.session.investigation_report();
    for expected in [
        "Output index A 2, B 2 (from zero). Plane Y (17, 9).".to_owned(),
        format!("A {}. B {}. Delta (B minus A) +1.", vector.a, vector.a + 1),
        format!(
            "Verified scan compared {COMPARED} sample pairs and completed 2 of 4 matched output pairs."
        ),
    ] {
        assert!(
            report.contains(&expected),
            "{expected:?} is absent from {report}"
        );
    }

    release_reference(rig);
    let mut changed = vector.raw.to_vec();
    changed[0] += 1;
    let modified = ok(ok(fs::metadata(raw)).modified());
    let mut replacement = ok(fs::File::create(raw));
    ok(replacement.write_all(&changed));
    ok(replacement.set_modified(modified));
    drop(replacement);
    let loaded = ok(rig.open_file(&file));
    // The path remains valid. The worker must read the new content before it rejects the evidence.
    assert_eq!(loaded.refused, 0);
    rig.compared("the replacement reference identity");
    let Status::Ready(compared) = rig.session.compare().status() else {
        unreachable!("The replacement has a valid layout");
    };
    let actual = compared.identity().unwrap_or_else(|| unreachable!());
    let before = result
        .identity
        .a
        .digest
        .as_ref()
        .unwrap_or_else(|| unreachable!());
    let after = actual.a.digest.as_ref().unwrap_or_else(|| unreachable!());
    assert_eq!(result.identity.a.fingerprint, actual.a.fingerprint);
    assert_eq!(before.bytes, after.bytes);
    assert_ne!(before.sha256, after.sha256);
    assert_eq!(result.identity.b.digest, actual.b.digest);
    render(rig);
    assert!(rig.session.first_difference().is_none());
    assert!(!rig.window.global::<FirstDifference>().get_can_jump());
    assert!(!rig.rows()[0].usable);
    assert_eq!(rig.rows()[0].title, unverified_row);
    assert!(
        !rig.session
            .investigation_report()
            .contains("Verified scan compared")
    );
}

/// Makes the first changed sample of the reference equal to side B. The scan
/// then finds the later chroma change. Select Sample shows it in Compare, and
/// Open B in Analyze selects its block and its sample.
fn later_chroma_event(
    platform: &Rc<MinimalSoftwareWindow>,
    window: &AppWindow,
    scratch: &Scratch,
    vector: &Vector,
) {
    let folder = Scratch(scratch.0.join(format!("later-difference-{}", vector.depth)));
    ok(fs::create_dir_all(folder.0.join("data")));
    let mut rig = Rig::open(platform, window, &folder);
    // The layout is packed. Ten-bit samples are little-endian.
    let width = usize::from(vector.depth.div_ceil(8));
    let at = (2 * FRAME_SAMPLES + 9 * 64 + 17) * width;
    let mut reference = vector.raw.to_vec();
    assert_eq!(reference[at..at + width], vector.a.to_le_bytes()[..width]);
    reference[at..at + width].copy_from_slice(&(vector.a + 1).to_le_bytes()[..width]);
    open_pair(&mut rig, &folder, vector, &reference);
    let inputs = bind_actions(window);
    send(&mut rig, &inputs, Action::Start);
    rig.settle("the later first difference", ANSWER_TIMEOUT, |session| {
        session.first_difference().is_some()
    });
    let (a, b) = (vector.later_a, vector.later_a + 1);
    assert_eq!(
        rig.session.first_difference().map(|result| result.outcome),
        Some(ScanOutcome::FirstMismatch {
            sample: Mismatch {
                output_a: 3,
                output_b: 3,
                point: LATER_COORDINATE,
                a,
                b,
                delta: 1
            }
        })
    );

    rig.session
        .compare_pictures_input(ComparePictureInput::Zoom(2));
    rig.session
        .compare_pictures_input(ComparePictureInput::Seek(0));
    assert_ne!(rig.session.compare_position(), Some(LATER_POSITION));
    send(&mut rig, &inputs, Action::Select);
    let depth = vector.depth;
    let lines = format!(
        "U chroma (5, 4)\nA = {a} ({depth} bits), output 4\nB = {b} ({depth} bits), output 4\nB − A = +1"
    );
    rig.settle(
        "the exact values of the later Compare sample",
        ANSWER_TIMEOUT,
        |session| {
            session.compare_position() == Some(LATER_POSITION)
                && studio_app::compare::pictures::view(session.compare_pictures()).sample_copy
                    == lines
        },
    );
    assert_eq!(
        rig.session.compare_pictures().saved_view().surface,
        PictureSurface::U
    );
    render(&rig);
    let ui = rig.window.global::<FirstDifference>();
    assert_eq!(ui.get_details().location, "U (5, 4)");
    assert_eq!(ui.get_details().outputs, "Output 4 of A, output 4 of B");
    let pictures = rig.window.global::<ComparePictures>();
    assert_eq!(pictures.get_row(), 3);
    assert_eq!(
        (
            pictures.get_sample_x().as_str(),
            pictures.get_sample_y().as_str()
        ),
        ("5", "4")
    );
    assert_eq!(pictures.get_sample_copy(), lines);

    left_by_timeline(&mut rig, &inputs, 3);
    // Review of #383: End on the last output does not change the output,
    // so the pick of the jump stays and selects its block.
    analyze_block_of(
        &mut rig,
        &inputs,
        3,
        LATER_COORDINATE,
        b,
        Some(|rig| {
            rig.session.preview_input(PreviewInput::End);
        }),
    );
    render(&rig);
    assert_eq!(
        rig.window.global::<FirstDifference>().get_details().handoff,
        "First difference · Side B, Output 4 · U (5, 4)"
    );
    send(&mut rig, &inputs, Action::Back);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    assert_eq!(rig.session.compare_position(), Some(LATER_POSITION));
}

pub(super) fn exercise(
    platform: &Rc<MinimalSoftwareWindow>,
    window: &AppWindow,
    scratch: &Scratch,
) {
    for vector in VECTORS {
        let folder = Scratch(scratch.0.join(format!("first-difference-{}", vector.depth)));
        ok(fs::create_dir_all(folder.0.join("data")));
        let mut rig = Rig::open(platform, window, &folder);
        let native = window.window();
        let scale = if vector.depth == 8 { 1.0 } else { 2.0 };
        let scheme = if vector.depth == 8 {
            ColorScheme::Light
        } else {
            ColorScheme::Dark
        };
        window.global::<Palette>().set_color_scheme(scheme);
        native.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        native.set_size(slint::LogicalSize::new(960.0, 680.0));
        assert_eq!(
            native.size().width,
            if vector.depth == 8 { 960 } else { 1920 }
        );

        let raw = open_pair(&mut rig, &folder, &vector, vector.raw);
        let action = bind_actions(window);
        if vector.depth == 8 {
            send(&mut rig, &action, Action::Start);
            send(&mut rig, &action, Action::Stop);
            rig.settle("the stopped scan", ANSWER_TIMEOUT, |session| {
                session.jobs().iter().any(|job| {
                    matches!(job.work, Work::Difference(_)) && job.state == State::Cancelled
                })
            });
            assert!(rig.session.first_difference().is_none());
            assert!(
                rig.session
                    .investigation_report()
                    .contains("First difference: no verified result.")
            );
        }
        send(&mut rig, &action, Action::Start);
        rig.settle("the verified first difference", ANSWER_TIMEOUT, |session| {
            session.first_difference().is_some()
        });
        render(&rig);
        let result = scan_result(&rig, &vector);
        stopped_block_capture(&mut rig, &action, &vector);
        left_block_capture(&mut rig, &action, &vector);
        kept_block_capture(&mut rig, &action, &vector);
        // The jump after the stopped capture, then a second jump after Back.
        navigate(&mut rig, &action, &vector);
        jump_again(&mut rig, &action, &vector);
        compact_handoff(&mut rig, &action, &vector);
        changed_in_analyze(
            &mut rig,
            &action,
            &vector,
            &folder.0.join("changed.ivf"),
            &result,
        );
        save_and_reopen(&mut rig, &folder, &raw, &result, &vector);
        rig.press(Key::Escape);
        drop(rig);
        later_chroma_event(platform, window, scratch, &vector);
    }
}
