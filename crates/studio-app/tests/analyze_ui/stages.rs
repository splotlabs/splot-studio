// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c09-stage-tiles. Expected samples come from the separate full-plane
//! observations in the engine tests, before the worker divides the region.

use super::*;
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
        self.flush();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (route, delivery) = self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("No tile reply. {e}"));
            if let Delivery::Event(reply) = &delivery
                && matches!(reply.body, Event::AnalysisBlocksReady { .. })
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
    viewer.flush();
    ui.invoke_stop();
    viewer.settle();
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
        ui.get_status().contains("View (48, 9)"),
        "{}",
        ui.get_status()
    );
    ui.invoke_pick(false, 17, 32, 48, 48);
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
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join("dense.ivf");
    fs::write(&path, DENSE_8BIT).unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "74", 0);
    large_plane(platform, viewer, scratch);
}

fn scaled_pick(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>) {
    let window = viewer.window;
    let ui = window.global::<StageInspector>();
    for (factor, scale_factor, width, height) in [(1, 1.0, 760, 600), (2, 2.0, 1520, 1200)] {
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        window.window().set_size(PhysicalSize::new(width, height));
        render_once(platform, window);
        ui.invoke_pick(false, 32 * factor, 32 * factor, 67 * factor, 69 * factor);
        viewer.settle();
        assert_eq!(ui.get_sample_text().as_str(), "U (32, 32)\nA -184\nB 365");
        ui.invoke_pick(
            true,
            67 * factor - 1,
            69 * factor - 1,
            67 * factor,
            69 * factor,
        );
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
    assert!(viewer.inputs.borrow().is_empty());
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
}
