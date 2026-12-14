// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The free space of the output folder in the experiment preview, in the
//! real compiled window with the real engine and a real source: the value
//! that the check reads from the disk, a warning when the storage estimate
//! is larger than the free space, and a check that failed. Neither blocks
//! Queue.
//!
//! The warning and the failure come from answers that the test gives on
//! the route of a real check, as a small or a broken disk would give them.
//! Runs headless on Slint's software renderer. Build the engine first
//! (`cargo build -p studio-engine`, same profile).

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleRole, AccessibleStringProperty, ItemRc, WindowInner,
};
use slint::{
    ComponentHandle, LogicalPosition, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
    VecModel,
};
use studio_app::compare::Status;
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::investigation::{Loaded, load, save};
use studio_app::queue::ItemState;
use studio_app::session::{ExperimentInput, Route, Session};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::{AppWindow, Experiment, Opening, Palette, TrialRow};
use studio_domain::compare::metrics::{MetricEnd, StructuralMetric};
use studio_domain::protocol::BuildIdentity;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 680);

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// The value of `result`. An error panics at the line of the caller; a
/// closure in this body would report its own line.
#[track_caller]
fn ok<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => unreachable!("{error}"),
    }
}

fn engine() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "build studio-engine first (`cargo build -p studio-engine`, same profile): no engine \
         at {}",
        path.display()
    );
    path
}

/// A fresh directory, removed afterwards.
struct Scratch(PathBuf);

impl Scratch {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "studio-app-experiment-{test}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        ok(fs::create_dir_all(dir.join("data")));
        Self(dir)
    }

    fn startup(&self) -> Startup {
        match studio_app::prepare(Ok(self.0.join("data"))) {
            Opening::Owner(prepared) => prepared.startup,
            Opening::AlreadyOpen(dir) => unreachable!("{} is locked", dir.display()),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A progressive 8-bit 4:2:0 Y4M of `frames` grey pictures.
fn write_y4m(path: &Path, (width, height): (usize, usize), frames: usize) {
    let mut bytes = format!("YUV4MPEG2 W{width} H{height} F25:1 Ip A1:1 C420jpeg\n").into_bytes();
    for _ in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.resize(bytes.len() + width * height * 3 / 2, 128);
    }
    ok(fs::write(path, bytes));
}

/// Delivers the answers of the session's workers until `done` holds.
/// `replace` can give another answer on the route of a free-space check.
fn settle(
    session: &mut Session,
    rx: &Receiver<(Route, Delivery)>,
    what: &str,
    replace: Option<&Result<u64, String>>,
    done: impl Fn(&Session) -> bool,
) {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    while !done(session) {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "waiting for {what}");
        if let Ok((route, delivery)) = rx.recv_timeout(Duration::from_millis(20)) {
            let delivery = match (route, replace) {
                (Route::ExperimentSpace(_), Some(answer)) => Delivery::FreeSpace(answer.clone()),
                _ => delivery,
            };
            let _ = session.deliver(route, delivery, Instant::now());
        }
    }
}

/// Shows the panel, waits for the answer of its free-space check, and
/// draws the window. Returns the free-space line, whether it is a warning,
/// and whether Queue is available.
fn preview(
    session: &mut Session,
    rx: &Receiver<(Route, Delivery)>,
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
    replace: Option<&Result<u64, String>>,
) -> (String, bool, bool) {
    let _ = session.experiment_input(ExperimentInput::Close, Instant::now());
    let _ = session.experiment_input(ExperimentInput::Show, Instant::now());
    settle(session, rx, "the free space", replace, |s| {
        s.experiment().space().is_some()
    });
    studio_app::render(window, session.state(), Instant::now());
    studio_app::render_experiment(window, session);
    let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
    platform.request_redraw();
    assert!(platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, SIZE.0 as usize);
    }));
    let panel = window.global::<Experiment>();
    assert!(panel.get_shown());
    (
        panel.get_space().to_string(),
        panel.get_space_problem(),
        panel.get_can_queue(),
    )
}

fn setup(
    scratch: &Scratch,
    source: PathBuf,
) -> (
    Rc<MinimalSoftwareWindow>,
    AppWindow,
    Session,
    Receiver<(Route, Delivery)>,
) {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    ok(slint::platform::set_platform(Box::new(Headless(
        platform.clone(),
    ))));
    let window = ok(studio_app::new_window());
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    ok(window.show());

    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let mut session = Session::new(AppState::new(scratch.startup()), Ok(engine()), post, None);
    let client = BuildIdentity {
        name: "studio-app-experiment-space-test".into(),
        version: "0".into(),
    };
    session.start_hello(client, Instant::now());
    settle(&mut session, &rx, "the engine", None, |s| {
        s.state().capabilities().is_some()
    });
    let _ = session.dispatch(Intent::FilesOpened(vec![source]), Instant::now());
    settle(&mut session, &rx, "the source check", None, |s| {
        s.state()
            .items()
            .iter()
            .all(|i| i.state() != ItemState::Probing)
    });
    (platform, window, session, rx)
}

#[test]
fn the_preview_shows_the_free_space_and_warns_without_blocking_queue() {
    let scratch = Scratch::new("space");
    let source = scratch.0.join("clip.y4m");
    write_y4m(&source, (64, 36), 2);
    let (platform, window, mut session, rx) = setup(&scratch, source);
    let plan = session.experiment_plan();
    let estimate = plan.as_ref().ok().and_then(|p| p.estimate);
    assert!(estimate.is_some_and(|bytes| bytes > 1), "{plan:?}");

    // The real disk has more free space than the outputs of two pictures.
    let (space, warning, queue) = preview(&mut session, &rx, &window, &platform, None);
    assert!(
        space.starts_with("Free space in the output folder: "),
        "{space}"
    );
    assert!(!warning && queue, "{space}");

    // A disk with 1 byte free: the warning, and Queue stays available.
    let (space, warning, queue) = preview(&mut session, &rx, &window, &platform, Some(&Ok(1)));
    assert!(
        space.starts_with("Warning: the storage estimate is larger than the free space"),
        "{space}"
    );
    assert!(space.contains("output folder, 1 bytes."), "{space}");
    assert!(warning && queue, "{space}");

    // A check that failed says so, and Queue stays available.
    let broken = Err("The device is not ready. (os error 21)".to_owned());
    let (space, warning, queue) = preview(&mut session, &rx, &window, &platform, Some(&broken));
    assert_eq!(
        space,
        "Studio could not read the free space of the output folder. The device is not \
         ready. (os error 21). You can still queue the trials."
    );
    assert!(warning && queue, "{space}");

    click_cut_trial_table_keeps_scroll(&window, &platform);
    check_experiment_header_close_icon_button(&window, &platform);
}

#[test]
fn structural_trials_keep_their_policy_scores_and_refusals() {
    let scratch = Scratch::new("structure");
    let small = scratch.0.join("small.y4m");
    let large = scratch.0.join("large.y4m");
    write_y4m(&small, (64, 36), 2);
    write_y4m(&large, (352, 352), 2);
    let (platform, window, mut session, rx) = setup(&scratch, large);
    let inputs: Rc<RefCell<Vec<ExperimentInput>>> = Rc::default();
    studio_app::bind_experiment(&window, {
        let inputs = inputs.clone();
        move |input| inputs.borrow_mut().push(input)
    });
    let _ = session.experiment_input(ExperimentInput::Show, Instant::now());
    let _ = session.experiment_input(
        ExperimentInput::Typed("35, 45".into(), "10".into()),
        Instant::now(),
    );
    studio_app::render_experiment(&window, &session);
    animate(&window, &platform);

    // Focus starts in the rate factors. Tab twice to select SSIM with Down Arrow.
    let ssim = StructuralMetric::SsimWang2004Gaussian11V1;
    let ms_ssim = StructuralMetric::MsSsimWang2003Gaussian11V1;
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, Key::DownArrow);
    let got = inputs.take();
    assert_eq!(got, [ExperimentInput::ChooseMetricIndex(1)]);
    let _ = session.experiment_input(got[0].clone(), Instant::now());
    measure_trials(&mut session, &rx);
    check_structure(&session, ssim);

    // Select MS-SSIM while the previous experiment exists. Its policy stays fixed.
    press(&window, Key::DownArrow);
    let got = inputs.take();
    assert_eq!(got, [ExperimentInput::ChooseMetricIndex(2)]);
    let _ = session.experiment_input(got[0].clone(), Instant::now());
    check_structure(&session, ssim);
    measure_trials(&mut session, &rx);
    check_structure(&session, ms_ssim);
    studio_app::render_experiment(&window, &session);
    let panel = window.global::<Experiment>();
    let rows = panel.get_rows();
    assert_eq!(panel.get_policy_name(), ms_ssim.name());
    assert!(panel.get_plot_caption().contains("MS-SSIM"));
    assert!(
        panel
            .get_policy()
            .iter()
            .any(|line| line.contains(ms_ssim.id()))
    );

    let loaded = save_experiment(&session, &scratch.0);
    let expected = loaded.view.experiment.clone();
    let trials = &expected.as_ref().unwrap_or_else(|| unreachable!()).trials;
    for (row, trial) in rows.iter().zip(trials) {
        let score = trial
            .metrics
            .as_ref()
            .and_then(|metrics| metrics.structural)
            .unwrap_or_else(|| unreachable!())
            .all
            .value();
        assert!(row.ranked);
        assert_eq!(row.quality, format!("{score:.6}").as_str());
    }

    let _ = session.dispatch(Intent::FilesOpened(vec![small]), Instant::now());
    settle(&mut session, &rx, "the small source check", None, |s| {
        s.state()
            .items()
            .iter()
            .all(|i| i.state() != ItemState::Probing)
    });
    let at = i32::try_from(session.state().items().len() - 1).unwrap_or_default();
    let _ = session.dispatch(Intent::RowSelected(at), Instant::now());
    let _ = session.experiment_input(
        ExperimentInput::Typed("35".into(), "10".into()),
        Instant::now(),
    );
    measure_trials(&mut session, &rx);
    studio_app::render_experiment(&window, &session);
    let row = panel
        .get_rows()
        .row_data(0)
        .unwrap_or_else(|| unreachable!());
    assert!(!row.ranked);
    assert!(row.rank.contains("plane"), "{}", row.rank);
    assert_eq!(row.coverage, "Unavailable");
    assert_eq!(row.quality, "—");
    assert!(panel.get_plot_commands().is_empty());

    let _ = session.investigation_opened(loaded, Instant::now());
    assert_eq!(session.experiment().experiment(), expected.as_ref());
    studio_app::render_experiment(&window, &session);
    assert_eq!(panel.get_metric_choice(), 2);
    let reopened = panel.get_rows();
    assert_eq!(
        reopened.iter().collect::<Vec<_>>(),
        rows.iter().collect::<Vec<_>>()
    );
    check_reopened_trial(&mut session, &rx);
    check_vmaf_experiment(&mut session, &window, &rx, &scratch);
}

fn check_vmaf_experiment(
    session: &mut Session,
    window: &AppWindow,
    rx: &Receiver<(Route, Delivery)>,
    scratch: &Scratch,
) {
    use studio_app::metrics::MetricChoice;
    use studio_domain::compare::metrics::{VmafModel, VmafRequest};

    let Some(cap) = session.metrics().vmaf_capability().cloned() else {
        return;
    };
    if !cap.available || !cap.available_models.contains(&VmafModel::VmafV061) {
        return;
    }

    // Wrap #290's pinned 64x48 8-bit reference stream as Y4M and run a 2-trial VMAF experiment.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/c04-vmaf-reference/ref-8bit.yuv");
    let raw = fs::read(&fixture).unwrap_or_else(|e| unreachable!("{e}"));
    let frame_bytes = 64 * 48 * 3 / 2;
    assert_eq!(raw.len(), 4 * frame_bytes);
    let ref_y4m = scratch.0.join("c04-ref8.y4m");
    let mut y4m = Vec::with_capacity(64 + raw.len() + 24);
    y4m.extend_from_slice(b"YUV4MPEG2 W64 H48 F24:1 Ip A1:1 C420jpeg\n");
    for chunk in raw.chunks_exact(frame_bytes) {
        y4m.extend_from_slice(b"FRAME\n");
        y4m.extend_from_slice(chunk);
    }
    fs::write(&ref_y4m, y4m).unwrap_or_else(|e| unreachable!("{e}"));

    let _ = session.dispatch(Intent::FilesOpened(vec![ref_y4m]), Instant::now());
    settle(session, rx, "the #290 VMAF source check", None, |s| {
        s.state()
            .items()
            .iter()
            .all(|i| i.state() != ItemState::Probing)
    });
    let at = i32::try_from(session.state().items().len() - 1).unwrap_or_default();
    let _ = session.dispatch(Intent::RowSelected(at), Instant::now());
    let _ = session.experiment_input(
        ExperimentInput::ChooseMetric(MetricChoice::Vmaf(VmafRequest::new(VmafModel::VmafV061))),
        Instant::now(),
    );
    let _ = session.experiment_input(
        ExperimentInput::Typed("15, 50".into(), "10".into()),
        Instant::now(),
    );
    measure_trials(session, rx);
    studio_app::render_experiment(window, session);

    let panel = window.global::<Experiment>();
    assert_eq!(panel.get_quality_name(), "VMAF 0.6.1");
    assert_eq!(panel.get_policy_name(), VmafModel::VmafV061.name());
    assert!(panel.get_plot_caption().contains("VMAF 0.6.1 (luma Y)"));
    assert!(
        panel
            .get_policy()
            .iter()
            .any(|line| line.contains(VmafModel::VmafV061.sha256()))
    );
    let experiment = session
        .experiment()
        .experiment()
        .unwrap_or_else(|| unreachable!("VMAF experiment"));
    assert_eq!(experiment.vmaf, Some(VmafRequest::new(VmafModel::VmafV061)));
    let rows = experiment.rows(studio_app::experiment::Sort::Quality);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].rank.is_ok() && rows[1].rank.is_ok());
    // CRF 15 (trial 0) must score higher VMAF than CRF 50 (trial 1).
    let q0 = rows[0]
        .rank
        .as_ref()
        .unwrap_or_else(|e| unreachable!("{e}"))
        .quality;
    let q1 = rows[1]
        .rank
        .as_ref()
        .unwrap_or_else(|e| unreachable!("{e}"))
        .quality;
    assert!(q0 >= q1, "expected higher VMAF ranked first: {q0} vs {q1}");
    assert_eq!(rows[0].index, 0);
    for trial in &experiment.trials {
        let saved = trial.metrics.as_ref().unwrap_or_else(|| unreachable!());
        let rt = saved
            .vmaf_runtime
            .as_ref()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(rt.model, VmafModel::VmafV061);
        assert_eq!(rt.model_sha256, VmafModel::VmafV061.sha256());
    }
    let inv_path = scratch.0.join("vmaf-experiment.json");
    studio_app::investigation::save(&inv_path, session.investigation_snapshot(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let loaded = studio_app::investigation::load(&inv_path).unwrap_or_else(|e| unreachable!("{e}"));
    let mut expected_experiment = experiment.clone();
    for trial in &mut expected_experiment.trials {
        trial.item = None;
    }
    assert_eq!(loaded.view.experiment.as_ref(), Some(&expected_experiment));
}

fn check_reopened_trial(session: &mut Session, rx: &Receiver<(Route, Delivery)>) {
    let trial = session
        .experiment()
        .experiment()
        .unwrap_or_else(|| unreachable!())
        .trials[0]
        .clone();
    let _ = session.experiment_input(ExperimentInput::Select(0), Instant::now());
    let _ = session.experiment_input(ExperimentInput::Compare, Instant::now());
    settle(session, rx, "Compare for the reopened trial", None, |s| {
        matches!(s.compare().status(), Status::Ready(_))
    });
    assert_eq!(session.metrics().saved(), trial.metrics.as_ref());
    assert_eq!(session.compare_position(), trial.lowest);
}

fn save_experiment(session: &Session, directory: &Path) -> Loaded {
    let path = directory.join("saved.json");
    let snapshot = session.investigation_snapshot();
    let mut expected = snapshot
        .view
        .experiment
        .clone()
        .unwrap_or_else(|| unreachable!());
    for trial in &mut expected.trials {
        trial.item = None;
    }
    ok(save(&path, snapshot, None));
    let saved = ok(fs::read(&path));
    assert!(save(&path, session.investigation_snapshot(), None).is_err());
    assert_eq!(ok(fs::read(&path)), saved);
    let loaded = ok(load(&path));
    assert_eq!(loaded.view.experiment.as_ref(), Some(&expected));

    loaded
}

fn measure_trials(session: &mut Session, rx: &Receiver<(Route, Delivery)>) {
    assert!(
        session.experiment_plan().is_ok(),
        "{:?}",
        session.experiment_plan()
    );
    let _ = session.experiment_input(ExperimentInput::Queue, Instant::now());
    settle(session, rx, "the trial measurements", None, |s| {
        s.experiment().experiment().is_some_and(|e| {
            e.ended()
                && e.trials
                    .iter()
                    .all(|t| t.metrics.is_some() || t.unmeasured.is_some())
        })
    });
}

fn check_structure(session: &Session, metric: StructuralMetric) {
    let experiment = session
        .experiment()
        .experiment()
        .unwrap_or_else(|| unreachable!());
    assert_eq!(experiment.structural, Some(metric));
    for trial in &experiment.trials {
        let metrics = trial
            .metrics
            .as_ref()
            .unwrap_or_else(|| unreachable!("{:?}", trial.unmeasured));
        assert_eq!(metrics.request.structural, Some(metric));
        assert_eq!(metrics.end, MetricEnd::Complete);
        assert_eq!(metrics.measured, 2);
        assert_eq!(metrics.request.coverage.pairs, 2);
        assert_eq!(metrics.structural.map(|score| score.metric), Some(metric));
        assert!(trial.lowest.is_some());
    }
}

const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);

fn pixels(window: &AppWindow, platform: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, SIZE.0 as usize);
    });
    buffer
}

fn animate(window: &AppWindow, platform: &MinimalSoftwareWindow) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        slint::platform::update_timers_and_animations();
        let _ = pixels(window, platform);
        if !window.window().has_active_animations() {
            return;
        }
        assert!(Instant::now() < deadline, "the animations did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn press(window: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    let native = window.window();
    native.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    native.dispatch_event(WindowEvent::KeyReleased { text });
}

fn ring(window: &AppWindow, platform: &MinimalSoftwareWindow) -> (usize, usize, usize, usize) {
    let width = SIZE.0 as usize;
    let spots: Vec<(usize, usize)> = pixels(window, platform)
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == RING)
        .map(|(at, _)| (at % width, at / width))
        .collect();
    let left = spots.iter().map(|s| s.0).min();
    let top = spots.iter().map(|s| s.1).min();
    let right = spots.iter().map(|s| s.0).max();
    let bottom = spots.iter().map(|s| s.1).max();
    match (left, top, right, bottom) {
        (Some(left), Some(top), Some(right), Some(bottom)) => (left, top, right, bottom),
        _ => unreachable!("no focus ring"),
    }
}

fn sample_trial_rows() -> Vec<TrialRow> {
    (0..16)
        .map(|i| TrialRow {
            index: i,
            trial: format!("{}", i + 1).into(),
            crf: format!("{}", 20 + i).into(),
            preset: "10".into(),
            status: "Done".into(),
            size: "12 KB".into(),
            quality: "42.10".into(),
            coverage: "4 / 4".into(),
            timing: "0.2 s".into(),
            rank: "".into(),
            ranked: true,
            label: format!("Trial {}", i + 1).into(),
        })
        .collect()
}

/// Clicking a trial row while `ExperimentPanel`'s `ScrollView` cuts the table
/// focuses the table without scrolling the panel (#223).
fn click_cut_trial_table_keeps_scroll(window: &AppWindow, platform: &MinimalSoftwareWindow) {
    window
        .global::<Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    let panel = window.global::<Experiment>();
    panel.set_shown(true);
    panel.set_summary("16 trials measured".into());
    panel.set_rows(Rc::new(VecModel::from(sample_trial_rows())).into());
    panel.set_selected(0);

    let events: Rc<RefCell<Vec<(&'static str, i32)>>> = Rc::default();
    panel.on_select({
        let events = events.clone();
        move |idx| events.borrow_mut().push(("select", idx))
    });
    panel.on_step({
        let events = events.clone();
        move |delta| events.borrow_mut().push(("step", delta))
    });
    animate(window, platform);

    let mut found = false;
    for _ in 0..32 {
        press(window, Key::Tab);
        press(window, Key::DownArrow);
        if events
            .borrow_mut()
            .drain(..)
            .any(|(kind, delta)| kind == "step" && delta == 1)
        {
            found = true;
            break;
        }
    }
    assert!(found, "could not Tab to ExperimentPanel table");
    animate(window, platform);

    // Tabbing brought the full table into view; scroll upward (positive delta_y)
    // so the bottom edge of ExperimentPanel's ScrollView cuts the table.
    let full = ring(window, platform);
    let at = |v: usize| i32::try_from(v).unwrap_or(i32::MAX);
    let native = window.window();
    let scroll_x = full.0 + 40;
    let wheel = |delta: i32| {
        #[allow(clippy::cast_precision_loss)]
        native.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(scroll_x as f32, (full.1 + 30) as f32),
            delta_x: 0.0,
            delta_y: delta as f32,
        });
    };
    // Push content down so only the top ~40 px of the table stays above the scroll bottom.
    let target_bottom = at(full.3) - 10;
    let point = at(full.1) + 3 + 12;
    wheel(target_bottom - point);
    let cut = ring(window, platform);
    let moved = at(cut.1) - at(full.1);
    let y = point + moved;
    assert!(
        (cut.0, cut.2) == (full.0, full.2)
            && at(cut.1) < y
            && y < at(cut.3)
            && at(cut.3) < at(full.3) + moved,
        "ExperimentPanel ScrollView did not cut the table: {full:?} moved by {moved} is {cut:?}"
    );
    wheel(-moved);
    press(window, Key::Backtab);
    animate(window, platform);
    wheel(moved);
    animate(window, platform);

    events.borrow_mut().clear();
    #[allow(clippy::cast_precision_loss)]
    let position = LogicalPosition::new((full.0 + 3 + 40) as f32, y as f32);
    native.dispatch_event(WindowEvent::PointerMoved { position });
    let before_press = pixels(window, platform);
    native.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    animate(window, platform);
    let width = SIZE.0 as usize;
    assert_eq!(
        pixels(window, platform)[cut.1 * width..cut.3 * width],
        before_press[cut.1 * width..cut.3 * width],
        "ExperimentPanel scrolled on press"
    );
    press(window, Key::DownArrow);
    assert_eq!(
        ring(window, platform),
        cut,
        "ExperimentPanel scrolled on press"
    );
    let got: Vec<_> = events.borrow_mut().drain(..).collect();
    assert!(
        got.contains(&("select", 0)) && got.contains(&("step", 1)),
        "expected select(0) and step(1) after click + DownArrow, got {got:?}"
    );
}

fn find_popup_close_button(window: &AppWindow) -> Option<(f32, f32, f32, f32, String)> {
    fn visit(item: &ItemRc) -> Option<(f32, f32, f32, f32, String)> {
        if !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some("Close")
            && item.accessible_role() == AccessibleRole::Button
        {
            let rect = item.geometry();
            let start = item.map_to_native_window(rect.origin);
            let end = item.map_to_native_window(rect.max());
            if end.x > start.x && end.y > start.y {
                let description = item
                    .accessible_string_property(AccessibleStringProperty::Description)
                    .map_or_else(String::new, |s| s.to_string());
                return Some((start.x, start.y, end.x, end.y, description));
            }
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    let inner = WindowInner::from_pub(window.window());
    for popup in inner.active_popups().iter() {
        let root = ItemRc::new_root(popup.component.clone());
        if let Some(found) = visit(&root) {
            return Some(found);
        }
    }
    None
}

fn check_experiment_header_close_icon_button(window: &AppWindow, platform: &MinimalSoftwareWindow) {
    let panel = window.global::<Experiment>();
    let closed = Rc::new(RefCell::new(0_usize));
    panel.on_close({
        let weak = window.as_weak();
        let closed = closed.clone();
        move || {
            *closed.borrow_mut() += 1;
            if let Some(w) = weak.upgrade() {
                w.global::<Experiment>().set_shown(false);
            }
        }
    });
    panel.set_shown(true);
    animate(window, platform);

    let (x0, y0, x1, y1, description) = find_popup_close_button(window)
        .unwrap_or_else(|| unreachable!("ExperimentPanel must expose header Close IconButton"));
    assert_eq!(description, "Close the panel. The trials go on.");
    #[allow(clippy::cast_precision_loss)]
    let half_w = (SIZE.0 as f32) / 2.0;
    assert!(
        x0 > half_w && y0 < 100.0 && (x1 - x0) <= 36.0 && (y1 - y0) <= 36.0,
        "ExperimentPanel Close IconButton must sit in the top-right header as a compact icon button, got x=[{x0}, {x1}] y=[{y0}, {y1}]"
    );

    let center = LogicalPosition::new(f32::midpoint(x0, x1), f32::midpoint(y0, y1));
    let native = window.window();
    native.dispatch_event(WindowEvent::PointerMoved { position: center });
    native.dispatch_event(WindowEvent::PointerPressed {
        position: center,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: center,
        button: PointerEventButton::Left,
    });
    assert_eq!(
        *closed.borrow(),
        1,
        "clicking ExperimentPanel header × IconButton must invoke close"
    );
    assert!(
        !panel.get_shown(),
        "ExperimentPanel must close when header × IconButton is clicked"
    );
}
