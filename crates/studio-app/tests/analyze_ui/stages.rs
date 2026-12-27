// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Stages panel on real files. Expected samples come from the separate
//! full-plane observations in the engine tests.

use std::path::Path;

use slint::Model;

use super::*;

mod buffer;
mod entropy;
mod navigation;
use slint::private_unstable_api::re_exports::AccessibleRole;
use studio_app::StageInspector;
use studio_app::engine::Delivery;
use studio_app::session::Route;
use studio_domain::blocks::BlockEvidenceKind;
use studio_domain::preview::{PictureSurface, SamplePlane};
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
            |s| !s.analysis().waiting() && !s.preview().waiting(),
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
        view.invoke_choose_plane(plane);
        self.settle();
        assert!(view.get_available() && !view.get_dim());
        assert_eq!(view.get_failure(), "");
    }

    fn hold_tile(&mut self) -> (Route, Delivery) {
        self.hold(|event| matches!(event, Event::AnalysisBlocksReady { .. }))
    }

    /// Holds the next answer that the reader thread already made ready to show.
    fn hold_list(&mut self) -> (Route, Delivery) {
        self.hold_delivery(|delivery| matches!(delivery, Delivery::Blocks { .. }))
    }

    fn hold(&mut self, matches: impl Fn(&Event) -> bool) -> (Route, Delivery) {
        self.hold_delivery(
            |delivery| matches!(delivery, Delivery::Event(reply) if matches(&reply.body)),
        )
    }

    fn hold_delivery(&mut self, matches: impl Fn(&Delivery) -> bool) -> (Route, Delivery) {
        self.flush();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (route, delivery) = self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|e| unreachable!("No inspect reply. {e}"));
            if matches!(route, Route::Inspect(_)) && matches(&delivery) {
                return (route, delivery);
            }
            self.session.deliver(route, delivery, Instant::now());
        }
    }

    fn choose(&mut self, x: u32, y: u32) {
        let view = self.window.global::<StageInspector>();
        view.invoke_choose_pixel(x.to_string().into(), y.to_string().into());
    }

    /// Selects a pixel and reads its values.
    fn pixel(&mut self, x: u32, y: u32) {
        self.choose(x, y);
        self.settle();
        let view = self.window.global::<StageInspector>();
        assert_eq!(view.get_failure(), "");
        assert!(!view.get_dim());
        assert_eq!(
            (view.get_x().as_str(), view.get_y().as_str()),
            (x.to_string().as_str(), y.to_string().as_str())
        );
    }

    /// The value and the change of a step, as the list shows them.
    fn row(&self, name: &str) -> (String, String) {
        self.window
            .global::<StageInspector>()
            .get_steps()
            .iter()
            .find(|step| step.name == name)
            .map_or_else(
                || unreachable!("Missing {name}"),
                |step| (step.value.into(), step.change.into()),
            )
    }

    fn values(&self, first: &str, last: &str, expected: (i32, i32)) {
        let shown = [first, last].map(|name| match self.row(name) {
            // A residual that the decoder did not use adds nothing.
            (_, change) if change == "Not used" => "0".to_owned(),
            (value, _) => value.replace('−', "-").replace('+', ""),
        });
        assert_eq!(shown, [expected.0.to_string(), expected.1.to_string()]);
    }

    fn facts(&self) -> String {
        let view = self.window.global::<StageInspector>();
        view.get_facts()
            .iter()
            .map(|fact| format!("{}: {}", fact.label, fact.value))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The identity of the operation on screen, from the technical details.
    fn operation(&mut self) -> Option<String> {
        let view = self.window.global::<StageInspector>();
        view.invoke_show_advanced(true);
        self.settle();
        let id = view
            .get_technical()
            .iter()
            .find(|fact| fact.label == "Calculation")
            .map(|fact| fact.value.into());
        view.invoke_show_advanced(false);
        self.flush();
        id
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
    // The picture gives the panel the size of each plane.
    session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(128, 128),
        thumb: PictureBox::clamped(64, 36),
    });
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
    steps(platform, &mut viewer, &scratch);
    follows_the_main_picture(&mut viewer);
    chroma(platform, &mut viewer, &scratch);
    filtering(platform, &mut viewer, &scratch);
    residual(platform, &mut viewer, &scratch);
    intra_prediction(platform, &mut viewer, &scratch);
    region(&mut viewer, &scratch);
    navigation::inspect(platform, &mut viewer, &scratch);
    buffer::inspect(platform, &mut viewer, &scratch);
    entropy::inspect(platform, &mut viewer, &scratch);
}

/// The values of a pixel at two steps, with and without a request.
fn steps(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let ui = viewer.window.global::<StageInspector>();
    let path = scratch.0.join("seams.ivf");
    fs::write(&path, EIGHT).unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path.clone(), "60", 0);
    assert!(ui.get_hint().contains("Click the picture"));
    for (x, y, prediction, last) in [
        (65, 9, 127, 65),
        (97, 9, 127, 125),
        (33, 41, 127, 220),
        (65, 41, 68, 58),
        (97, 41, 132, 147),
        (127, 63, 182, 228),
    ] {
        viewer.pixel(x, y);
        viewer.values("Prediction", "Final picture", (prediction, last));
        assert_eq!(ui.get_hint(), "");
    }
    // Every area of these pixels is in memory.
    viewer.choose(65, 41);
    viewer.flush();
    assert!(!viewer.session.analysis().waiting() && !ui.get_dim());
    viewer.values("Residual (added)", "Reconstruction", (-10, 58));
    assert_eq!(viewer.row("Reconstruction").1, "−10");
    assert_eq!(viewer.row("Final picture").1, "");

    // A calculation of a step that the decoder did not use needs no wait.
    ui.invoke_choose_step(5);
    ui.invoke_show_calculation(true);
    viewer.settle();
    assert_eq!(viewer.row("CCSO").1, "Not used");
    assert!(!ui.get_calculating());
    assert!(ui.get_formula_note().contains("off for this plane"));
    ui.invoke_show_calculation(false);

    incomplete_area(platform, viewer, &path);
    viewer.choose(65, 64);
    viewer.flush();
    assert!(ui.get_invalid() && ui.get_hint().contains("Y from 0 to 63"));
    assert_eq!(ui.get_y(), "41");
}

/// A click on the main picture moves the panel, and a choice in the panel
/// moves the mark on the main picture.
fn follows_the_main_picture(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<StageInspector>();
    let place = |ui: &StageInspector<'_>| (ui.get_plane(), ui.get_x(), ui.get_y());
    viewer
        .session
        .preview_input(PreviewInput::Surface(PictureSurface::Y));
    viewer.settle();
    viewer.session.preview_input(PreviewInput::PickSample {
        x: 97,
        y: 9,
        width: 128,
        height: 64,
    });
    viewer.settle();
    assert_eq!(place(&ui), (0, "97".into(), "9".into()));
    viewer.values("Prediction", "Final picture", (127, 125));
    let marked = |viewer: &Viewer<'_>| {
        viewer
            .session
            .preview()
            .view()
            .viewer
            .reading
            .map(|(point, color)| (point.x, point.y, color.codes[0]))
    };
    viewer.pixel(33, 41);
    assert_eq!(marked(viewer), Some((33, 41, Some(220))));

    // With an overlay on, the click also selects a block.
    viewer
        .session
        .block_overlay_input(BlockOverlayInput::Mode(1));
    // The overlay menu opens Summary.
    viewer
        .session
        .analysis_input(AnalysisInput::EvidenceView(6));
    viewer.settle();
    viewer.session.block_overlay_input(BlockOverlayInput::Pick {
        x: 65,
        y: 41,
        width: 128,
        height: 64,
    });
    viewer.settle();
    assert_eq!(place(&ui), (0, "65".into(), "41".into()));
    viewer.values("Prediction", "Final picture", (68, 58));
    assert_eq!(marked(viewer), Some((65, 41, Some(58))));
    viewer
        .session
        .block_overlay_input(BlockOverlayInput::Mode(0));

    // The button of the Summary panel shows the same pixel.
    viewer
        .session
        .analysis_input(AnalysisInput::EvidenceView(0));
    viewer.session.preview_input(PreviewInput::PickSample {
        x: 97,
        y: 41,
        width: 128,
        height: 64,
    });
    viewer.settle();
    ui.invoke_explain_sample();
    viewer.settle();
    assert_eq!(place(&ui), (0, "97".into(), "41".into()));
    viewer.values("Prediction", "Final picture", (132, 147));
    assert!(!ui.get_dim() && !ui.get_calculation_open());
}

/// A stop and a failure show their text and keep the values.
fn incomplete_area(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, path: &Path) {
    use studio_domain::blocks::BlockCoverage;
    let ui = viewer.window.global::<StageInspector>();
    for (coverage, message, (x, y), values) in [
        (BlockCoverage::Truncated, "more memory", (65, 9), (127, 65)),
        (
            BlockCoverage::DecodeFailed,
            "found an error",
            (97, 9),
            (127, 125),
        ),
        (BlockCoverage::Cancelled, "stopped", (65, 41), (68, 58)),
    ] {
        viewer.session.analysis_input(AnalysisInput::Close);
        viewer.open(path.to_owned(), "60", 0);
        viewer.pixel(x, y);
        // The area in memory is of the other grain setting.
        ui.invoke_choose_grain(!ui.get_include_grain());
        let (route, delivery) = viewer.hold_tile();
        assert!(ui.get_can_stop());
        if coverage == BlockCoverage::Cancelled {
            render_once(platform, viewer.window);
            activate_button(platform, viewer.window, "Stop");
            viewer.flush();
            assert!(ui.get_busy() && !ui.get_can_stop());
        }
        let Delivery::Event(mut reply) = delivery else {
            unreachable!()
        };
        let Event::AnalysisBlocksReady { evidence, .. } = &mut reply.body else {
            unreachable!()
        };
        evidence.coverage = coverage;
        evidence.stages.clear();
        viewer
            .session
            .deliver(route, Delivery::Event(reply), Instant::now());
        viewer.settle();
        assert!(!ui.get_busy());
        assert!(ui.get_failure().contains(message), "{}", ui.get_failure());
        assert!(ui.get_dim());
        viewer.values("Prediction", "Final picture", values);
        render_once(platform, viewer.window);
        activate_button(platform, viewer.window, "Try Again");
        viewer.settle();
        assert!(!ui.get_dim() && ui.get_failure().is_empty());
    }
}

fn intra_prediction(
    platform: &MinimalSoftwareWindow,
    viewer: &mut Viewer<'_>,
    scratch: &ScratchDir,
) {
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
    ui.invoke_choose_step(0);
    ui.invoke_show_calculation(true);
    viewer.pixel(0, 0);
    let problem = ui.get_calculation_problem();
    assert!(problem.contains("cannot show"), "{problem}");
    assert_eq!(ui.get_inputs().row_count(), 0);
    viewer.pixel(64, 0);
    assert_eq!(ui.get_formula(), "5120 ÷ 64 = 80");
    assert!(
        ui.get_formula_note()
            .contains("64 pixels along the left edge")
    );
    assert_eq!(
        viewer.operation().as_deref(),
        Some("prediction/60/Y/64/0/dc-left")
    );
    let rows = ui.get_inputs();
    assert_eq!(rows.row_count(), 64);
    assert!(rows.iter().all(|row| row.value == "80" && row.pixel));
    // An edge pixel is a pixel of this picture. Return chooses it.
    render_once(platform, viewer.window);
    focus_control(platform, viewer.window, "Pixels that the decoder read");
    press(viewer.window, Key::DownArrow);
    viewer.flush();
    assert_eq!(ui.get_input_row(), 1);
    press(viewer.window, Key::Return);
    viewer.settle();
    assert_eq!((ui.get_x().as_str(), ui.get_y().as_str()), ("63", "1"));
    assert!(ui.get_calculation_open());

    viewer.choose(64, 0);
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
    assert!(!ui.get_available() && !ui.get_busy());
    assert!(ui.get_formula().is_empty() && ui.get_inputs().row_count() == 0);
}

fn chroma(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join("chroma.ivf");
    fs::write(&path, TEN).unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "7835", 1);
    for (x, y, residual, last) in [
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
        viewer.pixel(x, y);
        viewer.values("Residual (added)", "Final picture", (residual, last));
    }
    assert_eq!(
        viewer.row("Detail filter (GDF)"),
        (String::new(), "Not used".into())
    );
    only_the_last_choice(viewer);
    pictures(platform, viewer);
    prediction(platform, viewer);
}

/// The pictures of a step, and a click that chooses a pixel in them.
/// Each plane and the grain need another decode. A quick series of choices
/// reads the last one only.
fn only_the_last_choice(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<StageInspector>();
    let grain = ui.get_include_grain();
    ui.invoke_choose_plane(2);
    let (route, late) = viewer.hold_tile();
    ui.invoke_choose_grain(!grain);
    ui.invoke_choose_plane(1);
    viewer.flush();
    // The new place shows at once with the last values.
    assert!(ui.get_busy() && ui.get_dim());
    assert_eq!((ui.get_x().as_str(), ui.get_y().as_str()), ("66", "68"));
    viewer.values("Residual (added)", "Final picture", (0, 493));
    viewer.session.deliver(route, late, Instant::now());
    let (route, last) = viewer.hold_tile();
    let Delivery::Event(reply) = &last else {
        unreachable!()
    };
    let Event::AnalysisBlocksReady { evidence, .. } = &reply.body else {
        unreachable!()
    };
    // The V plane with the other grain setting was only on the way.
    let BlockEvidenceKind::Stages(scope) = evidence.query.kind else {
        unreachable!()
    };
    assert_eq!((scope.plane, scope.include_grain), (SamplePlane::U, !grain));
    viewer.session.deliver(route, last, Instant::now());
    viewer.flush();
    assert!(!viewer.session.analysis().waiting() && !ui.get_dim() && !ui.get_busy());
    ui.invoke_choose_grain(grain);
    viewer.settle();
}

fn pictures(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>) {
    let window = viewer.window;
    let ui = window.global::<StageInspector>();
    viewer.pixel(32, 32);
    render_once(platform, window);
    focus_control(platform, window, "Steps of the decoder");
    press(window, Key::Home);
    viewer.flush();
    assert_eq!((ui.get_step(), ui.get_name().as_str()), (0, "Prediction"));
    assert!(!ui.get_before().available && !ui.get_can_difference());
    press(window, Key::DownArrow);
    press(window, Key::DownArrow);
    viewer.flush();
    assert_eq!(ui.get_name(), "Reconstruction");
    let plain = ui.get_after();
    assert_eq!((plain.columns, plain.rows), (32, 32));
    assert_eq!((plain.column, plain.row), (0, 0));
    activate_button(platform, window, "Show the difference");
    viewer.flush();
    assert!(ui.get_after().name.starts_with("Difference"));
    activate_button(platform, window, "Show the difference");
    viewer.flush();
    assert_eq!(ui.get_after().name, "After");
    for (scale_factor, width, height) in [(1.0, 1320, 840), (2.0, 2640, 1680)] {
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        window.window().set_size(PhysicalSize::new(width, height));
        viewer.pixel(32, 32);
        // The control below the pictures brings them into view.
        focus_control(platform, window, "Advanced");
        click_picture(window, "Before", 5.5, 3.5);
        viewer.flush();
        assert!(!viewer.session.analysis().waiting() && !ui.get_dim());
        assert_eq!((ui.get_x().as_str(), ui.get_y().as_str()), ("37", "35"));
        click_picture(window, "After", 0.5, 7.5);
        viewer.flush();
        assert_eq!((ui.get_x().as_str(), ui.get_y().as_str()), ("32", "39"));
    }
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.window().set_size(PhysicalSize::new(1320, 840));
    ui.invoke_show_advanced(true);
    viewer.settle();
    for (zoom, side) in [(1, 16), (2, 8), (3, 4), (0, 32)] {
        ui.invoke_choose_zoom(zoom);
        viewer.flush();
        let picture = ui.get_picture_a();
        assert_eq!((picture.columns, picture.rows), (side, side));
    }
    ui.invoke_choose(false, 1);
    ui.invoke_choose_mode(1);
    viewer.flush();
    assert!(!ui.get_picture_b().available);
    assert!(ui.get_picture_b().message.contains("different units"));
    ui.invoke_choose(false, 0);
    viewer.flush();
    assert!(ui.get_picture_b().available);
    ui.invoke_show_advanced(false);
    viewer.flush();
}

// Clicks the centre of a cell of a picture of 32 by 32 pixels. The inspector
// scrolls smoothly to a control that takes the focus.
fn click_picture(window: &AppWindow, label: &str, x: f32, y: f32) {
    use slint::private_unstable_api::re_exports::{ItemRc, WindowInner};
    for _ in 0..40 {
        slint::platform::update_timers_and_animations();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    let image = accessibility::find_accessible_item(&root, &|item, name| {
        item.accessible_role() == AccessibleRole::Image && name == label
    })
    .unwrap_or_else(|| unreachable!("Missing picture {label}"));
    let rect = image.geometry();
    let start = image.map_to_window(rect.origin);
    click_at(
        window,
        LogicalPosition::new(
            start.x + rect.width() * x / 32.,
            start.y + rect.height() * y / 32.,
        ),
    );
}

fn activate_button(platform: &MinimalSoftwareWindow, window: &AppWindow, label: &str) {
    focus_control(platform, window, label);
    press(window, Key::Return);
}

/// Tabs to the control `label`. A control below the fold scrolls into view.
fn focus_control(platform: &MinimalSoftwareWindow, window: &AppWindow, label: &str) {
    let reached = (0..96).any(|_| {
        press(window, Key::Tab);
        slint::platform::update_timers_and_animations();
        accessibility::focused(window, label)
    });
    assert!(reached, "Cannot reach {label} with Tab");
    render_once(platform, window);
}

fn prediction(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<StageInspector>();
    viewer.pixel(0, 64);
    ui.invoke_choose_step(0);
    viewer.flush();
    // The numbers cost a decode, so they wait for the user.
    assert!(!viewer.session.analysis().waiting() && ui.get_formula().is_empty());
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Calculation");
    viewer.flush();
    assert!(ui.get_calculating() && !ui.get_dim());
    viewer.settle();
    assert_eq!(ui.get_formula(), "58268 ÷ 128 ≈ 455");
    let facts = viewer.facts();
    for fact in [
        "Reference: List 0, slot 0",
        "phase 8 of 16",
        "Rounding: ÷ 2^3, then × 128 ÷ 2^11",
    ] {
        assert!(facts.contains(fact), "{facts}");
    }
    assert_eq!(
        viewer.operation().as_deref(),
        Some("prediction/7835/U/0/64/horizontal")
    );
    let rows = ui.get_inputs();
    assert_eq!(rows.row_count(), 6);
    for (i, (row, term)) in rows
        .iter()
        .zip([
            "425 × −2",
            "438 × 14",
            "439 × 52",
            "465 × 52",
            "484 × 14",
            "399 × −2",
        ])
        .enumerate()
    {
        assert!(row.label.ends_with(&format!("({i}, 64)")));
        assert_eq!(row.value.as_str(), term);
        // It is a pixel of an earlier picture.
        assert!(!row.pixel);
    }
    interrupted_prediction(viewer);
}

fn interrupted_prediction(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<StageInspector>();
    for change in 0..6 {
        ui.invoke_show_calculation(false);
        viewer.pixel(0, 64);
        // Another step drops the numbers of this one.
        ui.invoke_choose_step(1);
        ui.invoke_choose_step(0);
        ui.invoke_show_calculation(true);
        let (route, mut delivery) = viewer.hold_tile();
        assert!(ui.get_calculating() && ui.get_inputs().row_count() == 0);
        match change {
            0 => viewer.choose(1, 64),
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
        assert!(!ui.get_dim());
        viewer.session.deliver(route, delivery, Instant::now());
        viewer.settle();
        if change == 0 {
            // The answer for the pixel that the user left is not on screen.
            assert_eq!(
                viewer.operation().as_deref(),
                Some("prediction/7835/U/1/64/horizontal")
            );
            continue;
        }
        assert_eq!(ui.get_inputs().row_count(), 0);
        assert_eq!(viewer.operation(), None);
        let problem = ui.get_calculation_problem();
        assert!(
            problem.contains(match change {
                1 => "stopped",
                4 => "invalid",
                5 => "more memory",
                _ => "does not match",
            }),
            "{change}: {problem}"
        );
        // The values of the steps stay.
        viewer.values("Prediction", "Reconstruction", (455, 360));
        let report = viewer
            .session
            .offline_report()
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(report.text().contains("This calculation is not complete."));
        assert!(!report.text().contains("prediction/7835"));
        ui.invoke_retry();
        viewer.settle();
        assert_eq!(ui.get_inputs().row_count(), 6);
    }
}

fn filtering(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("chroma.ivf"), "7835", 0);
    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_choose_step(5);
    ui.invoke_show_calculation(true);
    viewer.pixel(127, 50);
    assert_eq!(ui.get_formula(), "916 − 21 = 895");
    assert_eq!(viewer.row("CCSO"), ("895".into(), "−21".into()));
    let rows = ui.get_inputs();
    assert_eq!(rows.row_count(), 3);
    for (row, (y, value)) in rows.iter().zip([(50, "935"), (49, "827"), (51, "939")]) {
        assert!(row.label.ends_with(&format!("Y (127, {y})")));
        assert_eq!(row.value.as_str(), value);
    }
    let facts = viewer.facts();
    for fact in [
        "First difference: −108, class 0",
        "Second difference: +4, class 1",
        "Class limits: −48 and 48",
        "935 ÷ 512 = 1",
        "(0 × 3 + 1) × 2 + 1 = 3",
    ] {
        assert!(facts.contains(fact), "{facts}");
    }
    assert_eq!(
        viewer.operation().as_deref(),
        Some("ccso/7835/Y/127/50/edge")
    );
    ui.invoke_follow_input(1);
    let (route, late) = viewer.hold_tile();
    assert_eq!((ui.get_x().as_str(), ui.get_y().as_str()), ("127", "49"));
    ui.invoke_stop();
    viewer.flush();
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(ui.get_inputs().row_count() == 0 && ui.get_facts().row_count() == 0);
    assert!(ui.get_calculation_problem().contains("stopped"));

    // The sum is on screen, so it needs no decode. A chroma sum neither.
    ui.invoke_choose_step(2);
    viewer.flush();
    assert!(ui.get_formula().contains('=') && !ui.get_calculating());
    ui.invoke_choose_plane(1);
    viewer.pixel(0, 64);
    assert_eq!(ui.get_formula(), "455 − 95 = 360");
    render_once(platform, viewer.window);
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("chroma.ivf"), "10422", 0);
    ui.invoke_choose_step(2);
    ui.invoke_show_calculation(true);
    viewer.pixel(63, 50);
    assert_eq!(ui.get_formula(), "439 − 440 = −1, limited to 0");
    assert_eq!(
        viewer.operation().as_deref(),
        Some("reconstruction/10422/Y/63/50/add")
    );
}

fn residual(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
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
    ui.invoke_choose_step(1);
    ui.invoke_show_calculation(true);
    viewer.pixel(65, 58);
    assert_eq!(ui.get_formula(), "3144 ÷ 1024 ≈ 3");
    assert_eq!(
        viewer.operation().as_deref(),
        Some("residual/62/Y/65/58/dct-dct")
    );
    let facts = viewer.facts();
    for fact in [
        "Block: 4 × 8 at (64, 56)",
        "4992 for DC, 4992 for AC",
        "× 2896 ÷ 4096, then ÷ 128",
        "Residual range: −1024 to 1023",
    ] {
        assert!(facts.contains(fact), "{facts}");
    }
    let rows: Vec<_> = ui.get_inputs().iter().map(|row| row.value).collect();
    assert_eq!(rows.len(), 8);
    assert_eq!(
        (rows[0].as_str(), rows[1].as_str()),
        ("221 × 64", "−220 × 50")
    );
    let coefficient = || ui.get_coefficients().row_data(0).map(|fact| fact.value);
    assert_eq!(coefficient().as_deref(), Some("1 → 624 × 64"));
    render_once(platform, viewer.window);
    focus_control(
        platform,
        viewer.window,
        "Rows of the transform and their weights",
    );
    press(viewer.window, Key::DownArrow);
    viewer.flush();
    assert!(!ui.get_busy());
    assert_eq!(ui.get_input_row(), 1);
    assert_eq!(coefficient().as_deref(), Some("−1 → −624 × 64"));
    ui.invoke_show_calculation(false);
    viewer.pixel(66, 58);
    assert!(ui.get_formula().is_empty() && ui.get_coefficients().row_count() == 0);
}

/// The region to export, and the answers that end the document.
fn region(viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let ui = viewer.window.global::<StageInspector>();
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join("dense.ivf");
    fs::write(&path, DENSE_8BIT).unwrap_or_else(|e| unreachable!("{e}"));
    viewer.open(path, "74", 0);
    ui.invoke_choose_step(7);
    ui.invoke_show_advanced(true);
    viewer.pixel(503, 42);
    assert_eq!(viewer.row("Detail filter (GDF)").0, "249");
    let bounds = || {
        [
            ui.get_region_x(),
            ui.get_region_y(),
            ui.get_region_width(),
            ui.get_region_height(),
        ]
        .map(|text| text.parse::<u32>().unwrap_or_default())
    };
    let accepted = || !ui.get_region_invalid() && ui.get_can_export();
    assert!(accepted());
    assert_eq!(bounds(), [480, 32, 32, 32]);
    assert!(ui.get_export_note().contains("private folder"));
    ui.invoke_choose_region("0".into(), "0".into(), "513".into(), "256".into());
    viewer.flush();
    // The fields and the export never disagree: the typed region stays, and
    // nothing exports until it is valid.
    assert!(ui.get_region_invalid() && ui.get_export_note().contains("inside the plane"));
    assert!(!ui.get_can_export() && !ui.get_invalid());
    assert_eq!(bounds(), [0, 0, 513, 256]);
    ui.invoke_choose_gain(1);
    viewer.flush();
    assert!(!accepted());
    ui.invoke_choose_region("0".into(), "8".into(), "33".into(), "32".into());
    viewer.flush();
    assert!(accepted());
    assert_eq!(bounds(), [0, 8, 33, 32]);
    ui.invoke_choose_region("".into(), "8".into(), "33".into(), "32".into());
    viewer.flush();
    assert!(!accepted());
    ui.invoke_choose_whole_plane();
    viewer.flush();
    assert!(accepted());
    assert_eq!(bounds(), [0, 0, 512, 256]);
    assert!(!viewer.session.analysis().waiting());
    ui.invoke_show_advanced(false);

    ui.invoke_choose_grain(!ui.get_include_grain());
    let (route, late) = viewer.hold_tile();
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer.open(scratch.0.join("seams.ivf"), "60", 0);
    viewer.session.deliver(route, late, Instant::now());
    viewer.pixel(65, 41);
    viewer.values("Prediction", "Final picture", (68, 58));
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
    if identity || explain {
        viewer.pixel(0, 63);
        ui.invoke_choose_step(0);
        ui.invoke_show_calculation(true);
    } else {
        ui.invoke_choose_grain(!ui.get_include_grain());
    }
    let (route, pending) = if identity {
        viewer.hold(|event| matches!(event, Event::Hello { .. }))
    } else {
        viewer.hold_tile()
    };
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
    assert!(!ui.get_busy() && !ui.get_available() && !ui.get_can_export());
}
