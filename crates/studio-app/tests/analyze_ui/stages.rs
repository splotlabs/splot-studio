// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c09-stage-tiles. Expected samples come from the separate full-plane
//! observations in the engine tests, before the worker divides the region.

use super::*;

mod buffer;
mod entropy;
mod navigation;
use slint::private_unstable_api::re_exports::AccessibleRole;
use studio_app::StageInspector;
use studio_app::engine::Delivery;
use studio_app::session::Route;
use studio_domain::protocol::Event;

const EIGHT: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-2tile-zone1-edge-128x64-q192.ivf"
);
const TEN: &[u8] = include_bytes!(
    "../../../studio-engine/tests/preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf"
);

struct Viewer<'a> {
    window: &'a AppWindow,
    session: Session,
    rx: mpsc::Receiver<(Route, Delivery)>,
    inputs: Rc<RefCell<Vec<AnalysisInput>>>,
}

impl Viewer<'_> {
    fn flush(&mut self) {
        for input in self.inputs.borrow_mut().drain(..) {
            self.session.analysis_input(input);
        }
        studio_app::render_analysis(self.window, self.session.analysis());
    }

    fn settle(&mut self) {
        self.flush();
        settle_session(
            &mut self.session,
            &self.rx,
            Instant::now() + Duration::from_secs(30),
            |s| !s.analysis().waiting(),
        );
        studio_app::render_analysis(self.window, self.session.analysis());
    }

    fn open(&mut self, path: PathBuf, offset: &str, plane: i32) {
        self.session.analysis_input(AnalysisInput::Open(vec![path]));
        self.settle();
        self.session
            .analysis_input(AnalysisInput::GoTo(offset.into()));
        self.settle();
        self.session.analysis_input(AnalysisInput::EvidenceView(6));
        self.settle();
        let view = self.window.global::<StageInspector>();
        view.invoke_capture(plane, "0".into(), "0".into(), false);
        self.settle();
        assert!(view.get_has_evidence(), "{}", view.get_status());
    }

    fn hold_tile(&mut self) -> (Route, Delivery) {
        self.hold(|event| matches!(event, Event::AnalysisBlocksReady { .. }))
    }

    fn hold(&mut self, matches: impl Fn(&Event) -> bool) -> (Route, Delivery) {
        self.flush();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (route, delivery) = self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("No inspect reply. {e}"));
            if matches!(route, Route::Inspect(_))
                && let Delivery::Event(reply) = &delivery
                && matches(&reply.body)
            {
                return (route, delivery);
            }
            self.session.deliver(route, delivery, Instant::now());
        }
    }

    fn sample(&mut self, x: i32, y: i32, a: i32, b: i32) {
        let view = self.window.global::<StageInspector>();
        view.invoke_sample(x.to_string().into(), y.to_string().into());
        self.settle();
        let text = view.get_sample_text();
        assert!(
            text.contains(&format!("({x}, {y})\nA {a}\nB {b}")),
            "{text} · {}",
            view.get_status()
        );
    }
}

pub(super) fn inspect(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let scratch = ScratchDir::new("stage-viewer");
    let (tx, rx) = mpsc::channel();
    let mut session = Session::new(
        AppState::default(),
        Ok(engine_binary()),
        Arc::new(move |route, event| {
            let _ = tx.send((route, event));
        }),
        None,
    );
    session.dispatch(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );
    let inputs = Rc::new(RefCell::new(Vec::new()));
    studio_app::bind_analysis(window, {
        let inputs = inputs.clone();
        move |input| inputs.borrow_mut().push(input)
    });
    let mut viewer = Viewer {
        window,
        session,
        rx,
        inputs,
    };
    let ui = window.global::<StageInspector>();
    let path = scratch.0.join("seams.ivf");
    fs::write(&path, EIGHT).unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "60", 0);
    ui.invoke_browse("33".into(), "9".into(), "96".into(), "55".into());
    viewer.settle();
    assert!(!ui.get_browsing() && ui.get_status().contains("inside the plane"));
    ui.invoke_browse("33".into(), "9".into(), "95".into(), "55".into());
    let (route, identity) = viewer.hold(|event| matches!(event, Event::Hello { .. }));
    ui.invoke_stop();
    viewer.flush();
    assert!(!viewer.session.analysis().waiting());
    viewer.session.deliver(route, identity, Instant::now());
    assert!(!viewer.session.analysis().waiting());
    viewer.flush();
    assert!(!ui.get_busy() && ui.get_status().contains("stopped"));
    ui.invoke_browse("33".into(), "9".into(), "95".into(), "55".into());
    viewer.flush();
    assert!(ui.get_busy() && !ui.get_visual_a());
    assert!(ui.get_label_a().contains("Missing samples"));
    viewer.settle();
    let size = ui.get_image_a().size();
    assert_eq!((size.width, size.height), (95, 55));
    for (x, y, a, b) in [
        (65, 9, 127, 65),
        (97, 9, 127, 125),
        (33, 41, 127, 220),
        (65, 41, 68, 58),
        (97, 41, 132, 147),
        (127, 63, 182, 228),
    ] {
        viewer.sample(x, y, a, b);
    }
    ui.invoke_choose_zoom(1);
    ui.invoke_pan(-32, -7);
    viewer.settle();
    assert!(
        ui.get_status().contains("View (48, 29) · 48 × 28"),
        "{}",
        ui.get_status()
    );
    ui.invoke_pick(false, 17, 12, 48, 28);
    viewer.settle();
    assert!(ui.get_sample_text().starts_with("Y (65, 41)\nA 68\nB 58"));
    ui.invoke_choose(false, 1);
    viewer.flush();
    ui.invoke_choose(false, 2);
    ui.invoke_choose(false, 1);
    ui.invoke_choose_mode(1);
    viewer.settle();
    assert!(!ui.get_visual_b());
    assert_eq!(ui.get_sample_text().as_str(), "Y (65, 41)\nA -10\nB 58");
    ui.invoke_choose(true, 1);
    viewer.settle();
    assert!(ui.get_visual_b());
    assert!(ui.get_sample_text().contains("B − A 0"));

    incomplete_tiles(&mut viewer);
    ui.invoke_choose(false, 3);
    let (route, late) = viewer.hold_tile();
    ui.invoke_choose_grain(true);
    viewer.flush();
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(!ui.get_has_evidence() && !ui.get_can_copy());
    assert!(!ui.get_visual_a() && ui.get_sample_text().is_empty());
    viewer.session.analysis_input(AnalysisInput::Close);
    chroma(platform, &mut viewer, &scratch);
    filtering(platform, &mut viewer, &scratch);
    residual(platform, &mut viewer, &scratch);
    intra_prediction(platform, &mut viewer, &scratch);
    navigation::inspect(platform, &mut viewer, &scratch);
    buffer::inspect(platform, &mut viewer, &scratch);
    entropy::inspect(platform, &mut viewer, &scratch);
}

fn intra_prediction(
    platform: &MinimalSoftwareWindow,
    viewer: &mut Viewer<'_>,
    scratch: &ScratchDir,
) {
    use slint::Model;
    use studio_app::engine::Ending;

    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join("dc.ivf");
    fs::write(
        &path,
        include_bytes!(
            "../../../studio-engine/tests/inspect/fixtures/syn-2sb-intra-128x64-q80.ivf"
        ),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "60", 0);
    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_browse("0".into(), "0".into(), "".into(), "".into());
    viewer.settle();
    ui.invoke_explain();
    viewer.settle();
    assert!(
        ui.get_explanation().contains("unavailable"),
        "{}",
        ui.get_explanation()
    );
    assert_eq!(ui.get_operands().row_count(), 0);
    ui.invoke_explain();
    ui.invoke_sample("64".into(), "0".into());
    viewer.settle();
    ui.invoke_explain();
    viewer.settle();
    assert!(ui.get_explanation().contains("prediction = 80"));
    assert!(
        ui.get_explanation()
            .contains("DC · left edge · 64 equal weights")
    );
    assert!(ui.get_explanation().contains("Round2(sum, 6)"));
    assert!(ui.get_provenance().contains("prediction/60/Y/64/0/dc-left"));
    let rows = ui.get_operands();
    assert_eq!(rows.row_count(), 64);
    assert!(rows.iter().all(|row| row.value == "80"));
    scroll_details(platform, viewer.window, "Prediction details", 500.);
    ui.invoke_explain();
    viewer.settle();
    ui.invoke_explain();
    let (route, late) = viewer.hold_tile();
    viewer.session.deliver(
        route,
        Delivery::Ended(Ending {
            error: None,
            exit: "exit status 1".into(),
        }),
        Instant::now(),
    );
    viewer.session.deliver(route, late, Instant::now());
    viewer.flush();
    assert!(!ui.get_has_evidence() && !ui.get_busy());
    assert!(ui.get_explanation().is_empty() && ui.get_operands().row_count() == 0);
}

fn scroll_details(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    label: &str,
    minimum_scroll: f32,
) {
    use slint::private_unstable_api::re_exports::{ItemRc, WindowInner};
    render_once(platform, window);
    let inner = WindowInner::from_pub(window.window());
    let root = ItemRc::new_root(inner.component());
    let panel = accessibility::find_accessible_item(&root, &|_, name| name == label)
        .unwrap_or_else(|| unreachable!("Missing {label}"));
    for _ in 0..96 {
        press(window, Key::Tab);
        slint::platform::update_timers_and_animations();
        if inner
            .focus_item
            .borrow()
            .upgrade()
            .is_some_and(|focus| accessibility::contains_focus(&panel, &focus, None))
        {
            let top = || panel.map_to_window(panel.geometry().origin).y;
            press(window, Key::Home);
            render_once(platform, window);
            let start = top();
            press(window, Key::PageDown);
            render_once(platform, window);
            assert!(top() < start);
            press(window, Key::End);
            render_once(platform, window);
            assert!(
                top() < start - minimum_scroll,
                "{label} scrolled {} px",
                start - top()
            );
            assert!(
                top() + panel.geometry().height()
                    <= window
                        .window()
                        .size()
                        .to_logical(window.window().scale_factor())
                        .height
            );
            press(window, Key::Home);
            render_once(platform, window);
            assert!((top() - start).abs() < 1.);
            return;
        }
    }
    unreachable!("Cannot reach {label} with Tab");
}

fn incomplete_tiles(viewer: &mut Viewer<'_>) {
    use studio_domain::blocks::BlockCoverage;
    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_choose_mode(0);
    ui.invoke_choose(false, 0);
    ui.invoke_choose(true, 8);
    ui.invoke_browse("33".into(), "9".into(), "95".into(), "55".into());
    for obsolete in [true, false] {
        let (route, delivery) = viewer.hold_tile();
        let Delivery::Event(mut reply) = delivery else {
            unreachable!()
        };
        let Event::AnalysisBlocksReady { evidence, .. } = &mut reply.body else {
            unreachable!()
        };
        evidence.coverage = BlockCoverage::Truncated;
        evidence.stages.clear();
        if obsolete {
            ui.invoke_choose(false, 2);
            viewer.flush();
        }
        viewer
            .session
            .deliver(route, Delivery::Event(reply), Instant::now());
        assert!(viewer.session.analysis().waiting());
    }
    viewer.settle();
    assert!(ui.get_label_a().contains("Truncated") && !ui.get_visual_a());
    assert!(ui.get_visual_b());
    assert!(ui.get_sample_text().contains("A Unavailable"));
    ui.invoke_choose(false, 0);
    viewer.settle();
    assert!(ui.get_visual_a() && ui.get_visual_b());
    viewer.sample(65, 41, 68, 58);
}

fn chroma(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let ui = viewer.window.global::<StageInspector>();
    let path = scratch.0.join("chroma.ivf");
    fs::write(&path, TEN).unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "7835", 1);
    ui.invoke_choose(false, 1);
    ui.invoke_browse("0".into(), "0".into(), "".into(), "".into());
    viewer.settle();
    let size = ui.get_image_a().size();
    assert_eq!((size.width, size.height), (67, 69));
    for (x, y, a, b) in [
        (31, 31, 221, 348),
        (32, 31, -126, 437),
        (31, 32, 196, 354),
        (32, 32, -184, 365),
        (63, 63, -233, 298),
        (64, 63, 18, 330),
        (63, 64, -116, 314),
        (64, 64, 0, 332),
        (66, 68, 0, 493),
    ] {
        viewer.sample(x, y, a, b);
    }
    scaled_pick(platform, viewer);
    prediction(platform, viewer);
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join("dense.ivf");
    fs::write(&path, DENSE_8BIT).unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "74", 0);
    large_plane(platform, viewer, scratch);
}

fn stage_export_buttons(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let view = window.global::<StageInspector>();
    assert!(view.get_can_export_a() && view.get_can_export_b());
    let selected = Rc::new(RefCell::new(Vec::new()));
    view.on_export_stage({
        let selected = selected.clone();
        move |right| selected.borrow_mut().push(right)
    });
    for label in ["Export A…", "Export B…"] {
        activate_button(platform, window, label);
    }
    assert_eq!(selected.take(), [false, true]);
}

fn activate_button(platform: &MinimalSoftwareWindow, window: &AppWindow, label: &str) {
    focus_control(platform, window, label, AccessibleRole::Button);
    press(window, Key::Return);
}

fn focus_control(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    label: &str,
    role: AccessibleRole,
) {
    use slint::private_unstable_api::re_exports::{ItemRc, WindowInner};
    let inner = WindowInner::from_pub(window.window());
    let root = ItemRc::new_root(inner.component());
    let control = accessibility::find_accessible_item(&root, &|item, name| {
        name == label && item.accessible_role() == role
    })
    .unwrap_or_else(|| unreachable!("Missing {label}"));
    let mut reached = false;
    for _ in 0..96 {
        press(window, Key::Tab);
        slint::platform::update_timers_and_animations();
        reached = inner
            .focus_item
            .borrow()
            .upgrade()
            .is_some_and(|focus| accessibility::contains_focus(&control, &focus, None));
        if reached {
            render_once(platform, window);
            break;
        }
    }
    assert!(reached, "Cannot reach {label} with Tab");
}

// Click the centre of a native sample on the 67 by 69 chroma plane.
// The inspector can move when the number of lines in its captions changes.
fn click_image(window: &AppWindow, label: &str, x: f32, y: f32) {
    use slint::private_unstable_api::re_exports::{ItemRc, WindowInner};
    let native = window.window();
    let root = ItemRc::new_root(WindowInner::from_pub(native).component());
    let image = accessibility::find_accessible_item(&root, &|item, name| {
        item.accessible_role() == AccessibleRole::Image && name == label
    })
    .unwrap_or_else(|| unreachable!("Missing stage image {label}"));
    let rect = image.geometry();
    let start = image.map_to_window(rect.origin);
    let scale = native.scale_factor();
    let fit = (rect.width() / 67.).min(rect.height() / 69.);
    let position = |origin: f32, side: f32, count: f32, sample: f32| {
        let extent = (count * fit * scale).round();
        let offset = ((side * scale - extent) / 2.).floor();
        origin + (offset + extent * sample / count) / scale
    };
    click_at(
        window,
        LogicalPosition::new(
            position(start.x, rect.width(), 67., x),
            position(start.y, rect.height(), 69., y),
        ),
    );
}

fn scaled_pick(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>) {
    let window = viewer.window;
    let ui = window.global::<StageInspector>();
    for (scale_factor, width, height) in [(1.0, 1320, 840), (2.0, 2640, 1680)] {
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        window.window().set_size(PhysicalSize::new(width, height));
        render_once(platform, window);
        if width == 1320 {
            stage_export_buttons(platform, window);
            render_once(platform, window);
        }
        click_image(window, &ui.get_label_a(), 32.5, 32.5);
        viewer.settle();
        assert_eq!(ui.get_sample_text().as_str(), "U (32, 32)\nA -184\nB 365");
        render_once(platform, window);
        click_image(window, &ui.get_label_b(), 66.5, 68.5);
        viewer.settle();
        assert_eq!(ui.get_sample_text().as_str(), "U (66, 68)\nA 0\nB 493");
    }
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    ui.invoke_choose(false, 0);
    viewer.flush();
    ui.invoke_stop();
    viewer.settle();
    assert!(!ui.get_busy());
    assert!(ui.get_status().contains("stopped"));
    assert!(!ui.get_can_export_a() && !ui.get_can_export_b());
    ui.invoke_sample("32".into(), "32".into());
    viewer.flush();
    assert!(!ui.get_busy() && ui.get_status().contains("stopped"));
    assert!(viewer.inputs.borrow().is_empty());
    ui.invoke_browse("32".into(), "32".into(), "32".into(), "16".into());
    viewer.settle();
    for (zoom, expected) in [(0, (32, 16)), (1, (16, 8)), (2, (8, 4)), (3, (4, 2))] {
        ui.invoke_choose_zoom(zoom);
        viewer.settle();
        let size = ui.get_image_a().size();
        assert_eq!((size.width, size.height), expected);
    }
}

fn large_plane(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let window = viewer.window;
    window.window().set_size(PhysicalSize::new(960, 680));
    let ui = window.global::<StageInspector>();
    ui.invoke_choose(false, 7);
    ui.invoke_choose(true, 7);
    ui.invoke_browse("0".into(), "0".into(), "".into(), "".into());
    viewer.flush();
    ui.invoke_sample("503".into(), "42".into());
    let (route, first) = viewer.hold_tile();
    let Delivery::Event(reply) = &first else {
        unreachable!()
    };
    let Event::AnalysisBlocksReady { evidence, .. } = &reply.body else {
        unreachable!()
    };
    assert_eq!(evidence.stages[0].sample(503, 42), Some(249));
    viewer.session.deliver(route, first, Instant::now());
    viewer.flush();
    assert!(ui.get_busy() && !ui.get_visual_a());
    assert!(ui.get_sample_text().contains("A 249"));
    viewer.settle();
    ui.invoke_browse("0".into(), "0".into(), "513".into(), "256".into());
    viewer.settle();
    assert!(ui.get_browsing() && ui.get_status().contains("inside the plane"));
    ui.invoke_sample("503".into(), "122".into());
    viewer.flush();
    assert!(ui.get_busy() && ui.get_status().contains("Reading tiles"));
    viewer.settle();
    assert!(ui.get_visual_a() && ui.get_visual_b());
    let mut times = Vec::new();
    for x in [9, 106, 206, 306, 406, 503, 9] {
        let start = Instant::now();
        ui.invoke_sample(x.to_string().into(), "122".into());
        viewer.flush();
        render_once(platform, window);
        times.push(start.elapsed());
        // The last jump revisits the first window after more than 48
        // distinct tiles. Its evicted samples must be requested again.
        assert!(ui.get_busy() && !ui.get_visual_a(), "x = {x}");
        viewer.settle();
        assert!(
            ui.get_visual_a() && ui.get_visual_b(),
            "{}",
            ui.get_status()
        );
        let size = ui.get_image_a().size();
        assert_eq!((size.width, size.height), (96, 96));
    }
    eprintln!("Stage selection through software redraw {times:?}");
    viewer.sample(503, 42, 249, 249);
    ui.invoke_choose(false, 9);
    viewer.settle();
    assert!(ui.get_label_a().contains("Grain is off") && !ui.get_visual_a());
    ui.invoke_choose(false, 1);
    let (route, late) = viewer.hold_tile();
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("seams.ivf"), "60", 0);
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(!ui.get_browsing());
    assert!(ui.get_status().contains("Coded byte 60"));
    fatal_reply(viewer, true, false);
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("chroma.ivf"), "7835", 1);
    fatal_reply(viewer, false, false);
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("chroma.ivf"), "7835", 1);
    fatal_reply(viewer, false, true);
}

fn fatal_reply(viewer: &mut Viewer<'_>, identity: bool, explain: bool) {
    use studio_domain::analysis::AnalysisFailure;

    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_browse("0".into(), "0".into(), "".into(), "".into());
    if explain {
        viewer.settle();
        ui.invoke_sample("0".into(), "64".into());
        viewer.settle();
        ui.invoke_explain();
    }
    let (route, pending) = if identity {
        viewer.hold(|event| matches!(event, Event::Hello { .. }))
    } else {
        viewer.hold_tile()
    };
    if explain {
        assert!(ui.get_explanation().contains("Reading prediction"));
    }
    let Delivery::Event(mut reply) = pending else {
        unreachable!()
    };
    let doc = viewer
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!());
    reply.body = Event::AnalysisFailed {
        document: doc.id(),
        code: if identity {
            AnalysisFailure::UnknownDocument
        } else {
            AnalysisFailure::SourceChanged
        },
        file: None,
        message: "The document is no longer available.".into(),
    };
    viewer
        .session
        .deliver(route, Delivery::Event(reply), Instant::now());
    viewer.flush();
    assert!(!viewer.session.analysis().waiting());
    assert!(!ui.get_busy() && !ui.get_browsing() && !ui.get_has_evidence());
    assert!(!ui.get_can_capture() && !ui.get_can_copy());
    assert!(ui.get_explanation().is_empty() && !ui.get_can_explain());
}

fn prediction(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>) {
    use slint::Model;
    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_browse("0".into(), "64".into(), "16".into(), "4".into());
    viewer.settle();
    assert!(ui.get_can_explain(), "{}", ui.get_status());
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Explain Prediction");
    viewer.settle();
    let text = ui.get_explanation();
    assert!(
        text.contains("U (0, 64) · 10-bit prediction = 455"),
        "{text}"
    );
    assert!(text.contains("List 0 · slot 0 · unscaled"));
    assert!(text.contains("phase 8/16"));
    assert!(text.contains("Round2(Q7 weighted sum, 3)"));
    assert!(text.contains("Round2(128 × H, 11)"));
    assert!(ui.get_provenance().contains("Coded byte 7835"));
    assert!(
        ui.get_provenance()
            .contains("prediction/7835/U/0/64/horizontal")
    );
    let rows = ui.get_operands();
    assert_eq!(rows.row_count(), 6);
    for (i, term) in [
        "425 × -2",
        "438 × 14",
        "439 × 52",
        "465 × 52",
        "484 × 14",
        "399 × -2",
    ]
    .into_iter()
    .enumerate()
    {
        let row = rows.row_data(i).unwrap_or_else(|| unreachable!());
        assert!(row.label.ends_with(&format!("({i}, 64)")));
        assert_eq!(row.value.as_str(), term);
    }
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Back to Samples");
    viewer.settle();
    assert!(ui.get_explanation().is_empty() && ui.get_visual_a());
    interrupted_prediction(viewer);
}

fn interrupted_prediction(viewer: &mut Viewer<'_>) {
    use slint::Model;
    let ui = viewer.window.global::<StageInspector>();
    for change in 0..6 {
        ui.invoke_sample("0".into(), "64".into());
        viewer.settle();
        ui.invoke_explain();
        let (route, mut delivery) = viewer.hold_tile();
        assert!(ui.get_busy() && ui.get_operands().row_count() == 0);
        match change {
            0 => ui.invoke_sample("1".into(), "64".into()),
            1 => ui.invoke_stop(),
            _ => {
                let Delivery::Event(reply) = &mut delivery else {
                    unreachable!()
                };
                let Event::AnalysisBlocksReady { evidence, .. } = &mut reply.body else {
                    unreachable!()
                };
                if change == 2 {
                    evidence.stages[0].samples[0] += 1;
                } else if change == 4 {
                    evidence.operation = None;
                } else if change == 5 {
                    evidence.operation = None;
                    evidence.coverage = studio_domain::blocks::BlockCoverage::Truncated;
                    evidence.stages.clear();
                } else {
                    evidence
                        .frame
                        .as_mut()
                        .unwrap_or_else(|| unreachable!())
                        .layers
                        .extended ^= 1;
                }
            }
        }
        viewer.flush();
        if change == 0 {
            assert!(!ui.get_busy() && ui.get_can_explain());
        }
        viewer.session.deliver(route, delivery, Instant::now());
        viewer.settle();
        assert_eq!(ui.get_operands().row_count(), 0);
        assert!(ui.get_provenance().is_empty());
        if change == 0 {
            assert!(ui.get_explanation().is_empty());
        } else {
            assert!(
                ui.get_explanation().contains(match change {
                    1 => "stopped",
                    4 => "invalid decoder evidence",
                    5 => "capture budget",
                    _ => "unavailable",
                }),
                "{}",
                ui.get_explanation()
            );
            let report = viewer
                .session
                .offline_report()
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert!(
                report
                    .text()
                    .contains("Incomplete capture. No operation link.")
            );
            assert_eq!(ui.get_links().row_count(), 0);
            ui.invoke_explain();
            viewer.settle();
        }
    }
}

fn filtering(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    use slint::Model;
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("chroma.ivf"), "7835", 0);
    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_choose(false, 5);
    ui.invoke_browse("0".into(), "0".into(), "".into(), "".into());
    viewer.settle();
    ui.invoke_sample("127".into(), "50".into());
    viewer.settle();
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Explain CCSO");
    viewer.settle();
    let text = ui.get_explanation();
    assert!(
        text.contains("CCSO = 895") && text.contains("Input after CDEF 916"),
        "{text}"
    );
    assert!(text.contains("Applied · changed"));
    let rows = ui.get_operands();
    assert_eq!(rows.row_count(), 3);
    for (row, (y, value)) in rows.iter().zip([(50, "935"), (49, "827"), (51, "939")]) {
        assert!(row.label.ends_with(&format!("Y (127, {y})")));
        assert_eq!(row.value.as_str(), value);
    }
    let math = ui.get_arithmetic();
    for term in [
        "Below -48 → 0",
        "-108 → 0 · 4 → 1",
        "935 >> 9 = 1",
        "(0 × 3 + 1) × 2 + 1 = 3",
        "916 − 21 = 895",
    ] {
        assert!(math.contains(term), "{math}");
    }
    assert!(ui.get_provenance().contains("ccso/7835/Y/127/50/edge"));
    scroll_details(platform, viewer.window, "CCSO details", 100.);
    ui.invoke_explain();
    viewer.settle();
    ui.invoke_explain();
    let (route, late) = viewer.hold_tile();
    ui.invoke_stop();
    viewer.flush();
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(ui.get_operands().row_count() == 0 && ui.get_arithmetic().is_empty());
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("chroma.ivf"), "10422", 0);
    ui.invoke_choose(false, 2);
    ui.invoke_browse("0".into(), "0".into(), "".into(), "".into());
    viewer.settle();
    ui.invoke_sample("63".into(), "50".into());
    viewer.settle();
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Explain Sum");
    viewer.settle();
    let text = ui.get_explanation();
    assert!(
        text.contains("reconstruction = 0") && text.contains("439 − 440 = -1"),
        "{text}"
    );
    assert!(text.contains("Clipped · Clip1(-1, 0…1023) = 0"));
    assert!(!ui.get_provenance().contains("Round2"));
    assert!(
        ui.get_provenance()
            .contains("reconstruction/10422/Y/63/50/add")
    );
}

fn residual(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    use slint::Model;
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join("transform.ivf");
    fs::write(
        &path,
        include_bytes!(
            "../../../studio-engine/tests/preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf"
        ),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "62", 0);
    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_choose(false, 1);
    ui.invoke_browse("64".into(), "56".into(), "3".into(), "11".into());
    viewer.settle();
    ui.invoke_sample("65".into(), "58".into());
    viewer.settle();
    assert!(
        ui.get_can_explain() && ui.get_operation_label() == "Residual",
        "{}",
        ui.get_status()
    );
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Explain Residual");
    viewer.settle();
    let text = ui.get_explanation();
    assert!(
        text.contains("Y (65, 58) · 10-bit signed residual = 3"),
        "{text}"
    );
    assert!(text.contains("Primary DCT × DCT · 4 × 8"));
    assert!(ui.get_provenance().contains("residual/62/Y/65/58/dct-dct"));
    let formula = ui.get_arithmetic();
    for term in [
        "DC 4992 · AC 4992",
        "2896 × D, 12",
        "Σ X × H, 7",
        "Σ row × V, 10",
        "−1024…1023",
    ] {
        assert!(formula.contains(term), "{formula}");
    }
    assert_eq!(ui.get_dct_rows().row_count(), 8);
    let rows = ui.get_operands();
    assert_eq!(rows.row_count(), 12);
    for (i, value) in [(0, "1 → 624 · 64"), (4, "221 × 64"), (5, "-220 × 50")] {
        assert_eq!(
            rows.row_data(i)
                .unwrap_or_else(|| unreachable!())
                .value
                .as_str(),
            value
        );
    }
    render_once(platform, viewer.window);
    focus_control(
        platform,
        viewer.window,
        "Coefficient row",
        AccessibleRole::Combobox,
    );
    press(viewer.window, Key::DownArrow);
    viewer.flush();
    assert!(!ui.get_busy());
    let first = ui
        .get_operands()
        .row_data(0)
        .unwrap_or_else(|| unreachable!());
    assert_eq!(first.label.as_str(), "1 · (0, 1)");
    assert_eq!(first.value.as_str(), "-1 → -624 · 64");
    scroll_details(platform, viewer.window, "Residual details", 500.);
    ui.invoke_sample("66".into(), "58".into());
    viewer.settle();
    assert!(ui.get_dct_rows().row_count() == 0 && ui.get_arithmetic().is_empty());
    assert!(ui.get_explanation().is_empty() && ui.get_provenance().is_empty());
    ui.invoke_sample("65".into(), "58".into());
    viewer.settle();
    ui.invoke_explain();
    let (route, late) = viewer.hold_tile();
    ui.invoke_choose(false, 0);
    viewer.flush();
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(ui.get_explanation().is_empty() && ui.get_operands().row_count() == 0);
}
