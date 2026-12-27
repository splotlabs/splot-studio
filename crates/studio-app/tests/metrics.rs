// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The quality metrics of Compare in the real compiled window, with the real
//! engine and real files: an encode is measured against its source, the
//! table, the graph and the reports show the same values and select the
//! same aligned pictures, a changed policy drops the measurement, and a
//! pair that cannot be compared is not measured.
//!
//! Runs headless on Slint's software renderer: one test function, because a
//! process has one Slint platform. The engine is looked up next to the app
//! binary; build it first (`cargo build -p studio-engine`). Set
//! `SPLOT_STUDIO_TEST_SNAPSHOTS` to a folder to keep renders of the states.

#[path = "metrics/structural.rs"]
mod structural;
#[path = "metrics/vmaf.rs"]
mod vmaf;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::WindowInner;
use slint::{
    ComponentHandle, LogicalPosition, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
};
use studio_app::compare::{Input as CompareInput, Status};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::jobs::{self, Work};
use studio_app::metrics::{Input, Phase};
use studio_app::queue::ItemState;
use studio_app::session::{Route, Session, UiEffect};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, CompareState, Comparison, Opening, QualityMetrics};
use studio_app::{investigation, journal, present};
use studio_domain::compare::metrics::{MetricEnd, MetricReportFormat};
use studio_domain::compare::{Position, Side};
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::BuildIdentity;

/// Long enough for a debug-build encode of a tiny clip.
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 680);

/// An AV2 conformance stream of the engine tests: four 64 x 64 pictures, no encode job.
const FOREIGN: &[u8] =
    include_bytes!("../../studio-engine/tests/inspect/fixtures/syn-lcr-64x64.ivf");

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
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

/// A fresh directory, removed afterwards: `media/` and the app's `data/`.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("studio-app-metrics-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["media", "data", "reports"] {
            fs::create_dir_all(dir.join(sub)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        Self(dir)
    }

    fn media(&self, name: &str) -> PathBuf {
        self.0.join("media").join(name)
    }

    fn report(&self, name: &str) -> PathBuf {
        self.0.join("reports").join(name)
    }

    fn startup(&self) -> (Startup, PathBuf) {
        match studio_app::prepare(Ok(self.0.join("data"))) {
            Opening::Owner(prepared) => (
                prepared.startup,
                self.0.join("data").join(journal::FILE_NAME),
            ),
            Opening::AlreadyOpen(dir) => unreachable!("{} is locked", dir.display()),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A progressive 8-bit 4:2:0 Y4M with a moving pattern, at 25 frames per second.
fn write_y4m(path: &Path, frames: usize) {
    let (width, height) = (64_usize, 36_usize);
    let mut bytes = format!("YUV4MPEG2 W{width} H{height} F25:1 Ip A1:1 C420jpeg\n").into_bytes();
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    for f in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        for (w, h, offset) in [(width, height, 0), (cw, ch, 60), (cw, ch, 130)] {
            for y in 0..h {
                for x in 0..w {
                    bytes.push(u8::try_from((x * 7 + y * 3 + f * 5 + offset) % 256).unwrap_or(0));
                }
            }
        }
    }
    fs::write(path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
}

/// What the window sent.
#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Compare(CompareInput),
    Metrics(Input),
}

/// The window, the session behind it, the inputs the window sent and the
/// files the next dialogs answer with.
struct Rig {
    platform: Rc<MinimalSoftwareWindow>,
    window: AppWindow,
    session: Session,
    rx: Receiver<(Route, Delivery)>,
    inputs: Rc<RefCell<Vec<Sent>>>,
    picks: VecDeque<PathBuf>,
    /// Where the next Save dialogs of a report answer. `None` cancels.
    saves: VecDeque<Option<PathBuf>>,
}

impl Rig {
    fn open(platform: &Rc<MinimalSoftwareWindow>, window: &AppWindow, scratch: &Scratch) -> Self {
        let (tx, rx) = mpsc::channel();
        let post = Arc::new(move |route, delivery| {
            let _ = tx.send((route, delivery));
        });
        let (startup, journal) = scratch.startup();
        let writer =
            journal::Writer::spawn(journal, |_| {}).unwrap_or_else(|e| unreachable!("{e}"));
        let session = Session::new(AppState::new(startup), Ok(engine()), post, Some(writer));
        let inputs: Rc<RefCell<Vec<Sent>>> = Rc::default();
        studio_app::bind_compare(window, {
            let inputs = inputs.clone();
            move |input| inputs.borrow_mut().push(Sent::Compare(input))
        });
        studio_app::bind_metrics(window, {
            let inputs = inputs.clone();
            move |input| inputs.borrow_mut().push(Sent::Metrics(input))
        });
        let mut rig = Self {
            platform: platform.clone(),
            window: window.clone_strong(),
            session,
            rx,
            inputs,
            picks: VecDeque::new(),
            saves: VecDeque::new(),
        };
        let client = BuildIdentity {
            name: "studio-app-metrics-test".into(),
            version: "0".into(),
        };
        rig.session.start_hello(client, Instant::now());
        rig.settle("the engine answered", ANSWER_TIMEOUT, |s| {
            s.state().capabilities().is_some()
        });
        rig
    }

    /// Hands the window's inputs to the session, answers its dialogs and
    /// delivers the engine's answers until `done` holds. Then redraws.
    fn settle(&mut self, what: &str, timeout: Duration, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            let inputs: Vec<Sent> = self.inputs.borrow_mut().drain(..).collect();
            for input in inputs {
                let outcome = match input {
                    Sent::Compare(input) => self.session.compare_input(input, Instant::now()),
                    Sent::Metrics(input) => self.session.metrics_input(input),
                };
                for effect in outcome.ui {
                    match effect {
                        UiEffect::ShowCompareDialog => {
                            let picked = self.picks.pop_front();
                            self.session.compare_picked_for(
                                self.session.compare_dialog_generation(),
                                picked,
                            );
                        }
                        UiEffect::ShowMetricsSaveDialog { file_name, format } => {
                            let extension = match format {
                                MetricReportFormat::Json => ".json",
                                MetricReportFormat::Csv => ".csv",
                            };
                            assert!(file_name.ends_with(extension), "{file_name}");
                            let destination = self.saves.pop_front().flatten();
                            self.session.metrics_export_picked(destination.as_deref());
                        }
                        other => unreachable!("{other:?}"),
                    }
                }
            }
            while let Ok((route, delivery)) = self.rx.try_recv() {
                self.session.deliver(route, delivery, Instant::now());
            }
            if done(&self.session) && self.inputs.borrow().is_empty() {
                self.draw();
                // The table reports the rows that fit before the next frame.
                WindowInner::from_pub(self.window.window()).ensure_tree_instantiated();
                if self.inputs.borrow().is_empty() {
                    break;
                }
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "waiting for {what}");
            if let Ok((route, delivery)) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.session.deliver(route, delivery, Instant::now());
            }
        }
    }

    fn draw(&self) {
        studio_app::render(&self.window, self.session.state(), Instant::now());
        studio_app::render_compare(&self.window, self.session.compare());
        studio_app::render_metrics(&self.window, self.session.compare(), self.session.metrics());
    }

    /// Dispatches `intent`, then delivers worker answers while a destination
    /// check is awaited, as the window goes on between frames.
    fn dispatch(&mut self, intent: Intent) {
        self.session.dispatch(intent, Instant::now());
        self.settle("the destination check", ANSWER_TIMEOUT, |s| {
            !s.state().checks_destinations()
        });
    }

    /// Converts `source` with the current settings and returns its row.
    fn convert(&mut self, source: &Path) -> usize {
        self.dispatch(Intent::FilesOpened(vec![source.to_path_buf()]));
        self.settle("the file read", ANSWER_TIMEOUT, |s| {
            s.state()
                .items()
                .iter()
                .all(|i| i.state() != ItemState::Probing)
        });
        self.dispatch(Intent::ConvertRequested);
        self.settle("the encode", JOB_TIMEOUT, |s| !s.state().running());
        let row = self.session.state().items().len() - 1;
        assert_eq!(
            self.session.state().items()[row].state(),
            ItemState::Completed
        );
        row
    }

    /// Waits until the comparison is read or refused.
    fn compared(&mut self, what: &str) {
        // A new side B keeps the accepted pair shown until its read ends.
        self.settle(what, ANSWER_TIMEOUT, |s| {
            s.compare().running().is_none()
                && matches!(
                    s.compare().status(),
                    Status::Ready(_) | Status::Failed { .. }
                )
        });
    }

    /// Sends `inputs` and waits until no measurement runs.
    fn measured(&mut self, what: &str, inputs: &[Input]) {
        self.inputs
            .borrow_mut()
            .extend(inputs.iter().map(|input| Sent::Metrics(*input)));
        self.settle(what, ANSWER_TIMEOUT, |s| {
            s.metrics().measurement().is_none_or(|m| !m.active())
        });
    }

    fn send(&mut self, what: &str, input: Input) {
        self.inputs.borrow_mut().push(Sent::Metrics(input));
        self.settle(what, ANSWER_TIMEOUT, |_| true);
    }

    /// Asks for a report at `destination` and waits for the answer of the engine.
    fn export(&mut self, format: MetricReportFormat, destination: &Path) -> String {
        self.saves.push_back(Some(destination.to_path_buf()));
        self.inputs
            .borrow_mut()
            .push(Sent::Metrics(Input::Export(format)));
        self.settle("the report", ANSWER_TIMEOUT, |s| {
            s.metrics().notice().is_some() && s.metrics().can_export()
        });
        self.metrics().get_notice().to_string()
    }

    fn metrics(&self) -> QualityMetrics<'_> {
        self.window.global::<QualityMetrics>()
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    /// Moves the keyboard focus one stop back, presses `probe` there and
    /// returns what the window sent. The inputs are not sent to the session.
    fn back(&self, probe: impl Into<SharedString>) -> Vec<Sent> {
        self.press(Key::Backtab);
        self.press(probe);
        self.inputs.borrow_mut().drain(..).collect()
    }

    fn snapshot(&self, scheme: slint::language::ColorScheme, scale: f32, file_name: &str) {
        use std::io::Write;
        let Some(folder) = std::env::var_os("SPLOT_STUDIO_TEST_SNAPSHOTS").map(PathBuf::from)
        else {
            return;
        };
        fs::create_dir_all(&folder).unwrap_or_else(|e| unreachable!("{e}"));
        let native = self.window.window();
        let size = native.size();
        let palette = self.window.global::<studio_app::Palette>();
        palette.set_color_scheme(scheme);
        native.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        native.set_size(slint::LogicalSize::new(800.0, 1500.0));
        native.request_redraw();
        let (width, height) = (native.size().width, native.size().height);
        let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
        assert!(self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        }));
        let mut out =
            fs::File::create(folder.join(file_name)).unwrap_or_else(|e| unreachable!("{e}"));
        write!(out, "P6\n{width} {height}\n255\n").unwrap_or_else(|e| unreachable!("{e}"));
        let rgb: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        out.write_all(&rgb).unwrap_or_else(|e| unreachable!("{e}"));
        native.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        native.set_size(size);
        palette.set_color_scheme(slint::language::ColorScheme::Light);
    }
}

/// A finite value of a report as the table shows it.
/// The row of the alignment that pairs these outputs.
const fn pair(a: u64, b: u64) -> Position {
    Position {
        a: Some(a),
        b: Some(b),
    }
}

fn two_decimals(value: &serde_json::Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "∞".to_owned(), |value| format!("{value:.2}"))
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_pair_is_measured_selected_and_reported_in_the_running_window() {
    let scratch = Scratch::new();
    let (first, second) = (scratch.media("first.y4m"), scratch.media("second.y4m"));
    write_y4m(&first, 5);
    write_y4m(&second, 7);
    let foreign = scratch.media("foreign.ivf");
    fs::write(&foreign, FOREIGN).unwrap_or_else(|e| unreachable!("{e}"));

    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless {
        window: platform.clone(),
    }))
    .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    let mut rig = Rig::open(&platform, &window, &scratch);
    rig.dispatch(Intent::PresetEdited(10));
    rig.dispatch(Intent::CrfEdited(40));
    let first_row = rig.convert(&first);
    // A finished file shows its own settings. The next file takes new ones.
    rig.dispatch(Intent::FilesOpened(vec![second.clone()]));
    rig.dispatch(Intent::CrfEdited(50));
    rig.convert(&second);
    let (first_ivf, second_ivf) = (scratch.media("first.ivf"), scratch.media("second.ivf"));

    // No pair: the section has nothing to say and nothing to start.
    assert_eq!(rig.metrics().get_status(), "");
    assert!(!rig.metrics().get_can_measure());

    // The encode and the source its job read.
    rig.dispatch(Intent::RowSelected(i32::try_from(first_row).unwrap_or(0)));
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::PairResult));
    rig.compared("the encode pair");
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    assert_eq!(
        window.global::<Comparison>().get_state(),
        CompareState::Ready
    );
    assert_eq!(
        rig.metrics().get_status(),
        "Not measured. A measurement decodes both sides and compares 5 pairs."
    );
    assert!(rig.metrics().get_can_measure() && !rig.metrics().get_can_export());
    assert!(!rig.session.measuring());

    // Keyboard only, from the last control back: Close Comparison, Copy
    // Summary, then Measure.
    rig.back(Key::Home);
    rig.back(Key::Home);
    assert_eq!(rig.back(Key::Return), [Sent::Metrics(Input::Measure)]);
    rig.measured("the measurement", &[Input::Measure]);
    let measurement = rig
        .session
        .metrics()
        .measurement()
        .unwrap_or_else(|| unreachable!("a measurement"));
    assert_eq!(measurement.end(), Some(&MetricEnd::Complete));
    let rows = measurement.rows().to_vec();
    assert_eq!(rows.len(), 5);
    assert!(
        rows.iter()
            .zip(0..)
            .all(|(row, n)| (row.a, row.b) == (n, n))
    );
    // A lossy encode: the error is not zero.
    assert!(rows.iter().all(|row| row.sse[0] > 0), "{rows:?}");
    // The process stays for the report. It is one process.
    assert!(rig.session.measuring());

    let metrics = rig.metrics();
    assert_eq!(metrics.get_status(), "Measured 5 pairs.");
    assert_eq!(
        metrics.get_scope(),
        "These values cover all 5 pictures of both sides."
    );
    assert!(!metrics.get_partial() && !metrics.get_running() && metrics.get_can_export());
    let planes: Vec<String> = metrics
        .get_aggregate()
        .iter()
        .map(|value| value.plane.to_string())
        .collect();
    assert_eq!(planes, ["Y", "U", "V", "All planes"]);
    assert_eq!(metrics.get_frames().row_count(), 5);
    assert_eq!((metrics.get_total(), metrics.get_first_frame()), (5, 0));
    assert_eq!(metrics.get_selected(), -1);
    // One point of the graph for each pair.
    assert_eq!(metrics.get_graph_commands().matches(['M', 'L']).count(), 5);
    assert!(metrics.get_graph_caption().contains("in dB"));
    assert!(
        metrics
            .get_policy()
            .iter()
            .any(|line| line.contains("the peak is 255"))
    );
    // Jobs lists the measurement.
    let job = rig
        .session
        .jobs()
        .into_iter()
        .find_map(|job| match job.work {
            Work::Measure(_) => Some((job.state, present::jobs::line(&job).name)),
            _ => None,
        });
    assert_eq!(
        job,
        Some((jobs::State::Completed, "first.y4m and first.ivf".to_owned()))
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "metrics-measured-light.ppm",
    );

    // Keyboard only, forward from Measure Again: Export JSON, Export CSV,
    // then the table. End selects the last pair.
    rig.press(Key::Tab);
    rig.press(Key::Return);
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Sent::Metrics(Input::Export(MetricReportFormat::Json))]
    );
    rig.press(Key::Tab);
    rig.press(" ");
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Sent::Metrics(Input::Export(MetricReportFormat::Csv))]
    );
    rig.press(Key::Tab);
    rig.press(Key::End);
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Sent::Metrics(Input::Move(i32::MAX))]
    );
    rig.press(Key::UpArrow);
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Sent::Metrics(Input::Move(-1))]
    );
    rig.send("the last pair", Input::Move(i32::MAX));
    assert_eq!(rig.metrics().get_selected(), 4);
    assert!(
        rig.metrics()
            .get_selection()
            .starts_with("Selected pair 5 of 5. Picture 5 of side A and picture 5 of side B."),
        "{}",
        rig.metrics().get_selection()
    );
    // A point of the graph selects the same pair as its row of the table.
    rig.metrics().invoke_select_at(0.5);
    assert_eq!(
        rig.inputs.borrow().as_slice(),
        [Sent::Metrics(Input::SelectAt(0.5))]
    );
    rig.settle("the graph point", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.metrics().get_selected(), 2);
    assert_eq!(rig.session.metrics().selected(), Some(2));
    assert!((rig.metrics().get_graph_marker() - 0.5).abs() < 1e-6);
    let by_graph = rig.metrics().get_selection();
    rig.send("the first row", Input::Select(0));
    rig.metrics().invoke_select(2);
    rig.settle("the table row", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.metrics().get_selection(), by_graph);
    assert!(by_graph.contains("Picture 3 of side A and picture 3 of side B."));
    // The picture views show the same aligned pair.
    assert_eq!(rig.session.compare_position(), Some(pair(2, 2)));
    press_focus_keeps_compare_scroll(&mut rig);
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "metrics-selected-dark-2x.ppm",
    );

    // Compare with Source again, then Cancel of the check in Jobs: only the
    // check stops. The pair, its row and its measurement stay.
    let now = Instant::now();
    rig.session.compare_input(CompareInput::PairResult, now);
    assert!(rig.session.compare().running().is_some() && rig.session.comparing());
    let check = rig
        .session
        .jobs()
        .iter()
        .position(|job| matches!(job.work, Work::Compare(_)) && job.can_cancel())
        .unwrap_or_else(|| unreachable!("Jobs offers Cancel of the check"));
    rig.session.cancel_job(check, now);
    assert!(rig.session.compare().running().is_none() && !rig.session.comparing());
    assert!(matches!(rig.session.compare().status(), Status::Ready(_)));
    assert!(
        rig.session
            .compare()
            .outcome()
            .is_some_and(|outcome| outcome.ends_with(" again. You stopped the check.")),
        "{:?}",
        rig.session.compare().outcome()
    );
    assert_eq!(rig.session.compare_position(), Some(pair(2, 2)));
    let kept = rig.session.metrics().measurement();
    assert_eq!(kept.map(|m| m.rows().to_vec()), Some(rows.clone()));
    assert_eq!(kept.and_then(|m| m.end()), Some(&MetricEnd::Complete));
    assert!(rig.session.measuring());
    rig.settle("the stopped check", ANSWER_TIMEOUT, |s| {
        s.compare().running().is_none() && !s.comparing()
    });
    assert_eq!(rig.metrics().get_selected(), 2);
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "metrics-check-stopped-light.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "metrics-check-stopped-dark-2x.ppm",
    );

    // The reports hold the values of the table and of the aggregate.
    let (json, csv) = (
        scratch.report("metrics.json"),
        scratch.report("metrics.csv"),
    );
    // A cancelled dialog writes nothing.
    rig.saves.push_back(None);
    rig.send(
        "a cancelled dialog",
        Input::Export(MetricReportFormat::Json),
    );
    assert!(!json.exists() && rig.session.metrics().notice().is_none());
    let notice = rig.export(MetricReportFormat::Json, &json);
    assert!(
        notice.starts_with("The report was exported: metrics.json, "),
        "{notice}"
    );
    let text = fs::read_to_string(&json).unwrap_or_else(|e| unreachable!("{e}"));
    let report: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
    let metadata = &report["metadata"];
    assert_eq!(metadata["coverage"]["scope"], "whole_streams");
    assert_eq!(metadata["coverage"]["measured"], 5);
    assert_eq!(metadata["comparison"]["side_a"]["name"], "first.y4m");
    assert_eq!(metadata["comparison"]["side_b"]["name"], "first.ivf");
    assert_eq!(metadata["comparison"]["alignment"]["kind"], "provenance");
    assert_eq!(metadata["metric"]["policy"]["peak"], 255);
    let frames = report["frames"]
        .as_array()
        .unwrap_or_else(|| unreachable!("frames"));
    let table: Vec<_> = rig.metrics().get_frames().iter().collect();
    assert_eq!(frames.len(), table.len());
    for ((frame, shown), row) in frames.iter().zip(&table).zip(&rows) {
        assert_eq!((&frame["a"], &frame["b"]), (&row.a.into(), &row.b.into()));
        assert_eq!(shown.a, (row.a + 1).to_string());
        assert_eq!(frame["y"]["sse"], row.sse[0]);
        assert_eq!(shown.y, two_decimals(&frame["y"]["psnr_db"]));
        assert_eq!(shown.u, two_decimals(&frame["u"]["psnr_db"]));
        assert_eq!(shown.v, two_decimals(&frame["v"]["psnr_db"]));
        assert_eq!(shown.all, two_decimals(&frame["all"]["psnr_db"]));
    }
    for (value, plane) in rig
        .metrics()
        .get_aggregate()
        .iter()
        .zip(["y", "u", "v", "all"])
    {
        assert_eq!(
            value.psnr,
            two_decimals(&metadata["aggregate"][plane]["psnr_db"])
        );
    }
    let notice = rig.export(MetricReportFormat::Csv, &csv);
    assert!(
        notice.starts_with("The report was exported: metrics.csv, "),
        "{notice}"
    );
    let csv_text = fs::read_to_string(&csv).unwrap_or_else(|e| unreachable!("{e}"));
    let table_text = csv_text.split_once("\n\n").map_or("", |(_, table)| table);
    assert_eq!(table_text.lines().count(), 6);
    for (line, row) in table_text.lines().skip(1).zip(&rows) {
        assert!(
            line.starts_with(&format!("{},{},{},", row.a, row.b, row.sse[0])),
            "{line}"
        );
    }
    // A report names files. It holds no folder of this machine.
    let folder = scratch.0.display().to_string();
    assert!(!text.contains(&folder) && !csv_text.contains(&folder));
    // An existing file is not replaced, and no temporary file stays.
    let notice = rig.export(MetricReportFormat::Csv, &json);
    assert!(
        notice.starts_with("The report was not exported."),
        "{notice}"
    );
    assert_eq!(fs::read_to_string(&json).ok(), Some(text));
    let reports = fs::read_dir(scratch.0.join("reports")).map_or(0, Iterator::count);
    assert_eq!(reports, 2);
    // A journal that cannot be written costs no report: a folder takes the
    // name of the temporary file that replaces the journal. The notice
    // shows the caution of the app-process report writers.
    let blocker = scratch
        .0
        .join("data")
        .join(format!("{}.tmp", journal::FILE_NAME));
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    // The writer can still be removing the previous report's staging record.
    while let Err(error) = fs::create_dir(&blocker) {
        assert!(
            error.kind() == std::io::ErrorKind::AlreadyExists && Instant::now() < deadline,
            "cannot block the journal write: {error}",
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let unrecorded = scratch.report("unrecorded.csv");
    let notice = rig.export(MetricReportFormat::Csv, &unrecorded);
    assert!(
        notice.starts_with("The report was exported: unrecorded.csv, ")
            && notice.contains(" bytes. Studio cannot record the temporary file in its journal (")
            && notice.ends_with("a temporary file can stay next to the saved file."),
        "{notice}"
    );
    assert_eq!(fs::read_to_string(&unrecorded).ok(), Some(csv_text));
    fs::remove_dir(&blocker).unwrap_or_else(|e| unreachable!("{e}"));
    fs::remove_file(&unrecorded).unwrap_or_else(|e| unreachable!("{e}"));

    // Another film grain policy is another comparison: the measurement goes.
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Grain(false)));
    rig.settle("the changed policy", ANSWER_TIMEOUT, |_| true);
    assert!(rig.session.metrics().measurement().is_none());
    assert!(!rig.session.measuring());
    assert_eq!(
        rig.metrics().get_notice(),
        "The comparison changed. The earlier measurement does not apply. Measure again."
    );
    assert!(rig.metrics().get_status().starts_with("Not measured."));
    assert_eq!(rig.metrics().get_frames().row_count(), 0);
    assert_eq!(rig.metrics().get_graph_commands(), "");
    assert!(!rig.metrics().get_can_export());

    // A stop right after the start. The result is complete or it is partial.
    rig.measured("the stopped measurement", &[Input::Measure, Input::Stop]);
    let measurement = rig
        .session
        .metrics()
        .measurement()
        .unwrap_or_else(|| unreachable!("a measurement"));
    match measurement.phase() {
        Phase::Ended(MetricEnd::Complete) => assert!(!rig.metrics().get_partial()),
        Phase::Ended(MetricEnd::Cancelled) => {
            assert!(rig.metrics().get_status().starts_with("Stopped after "));
            assert!(rig.metrics().get_partial() || measurement.rows().is_empty());
        }
        other => unreachable!("{other:?}"),
    }

    // Two results of unequal length: the two pictures without a match are named.
    rig.picks.extend([first_ivf, second_ivf]);
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Pick(Side::A)));
    // The accepted pair and its measurement stay until the new pair is read.
    rig.compared("side A with the earlier side B");
    assert!(rig.session.metrics().measurement().is_none() && !rig.session.measuring());
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Pick(Side::B)));
    rig.compared("the result pair");
    rig.measured("the result pair measured", &[Input::Measure]);
    assert_eq!(rig.metrics().get_status(), "Measured 5 pairs.");
    // A row of side B only is not a pair. The pictures move there, and a
    // pick of a measured row brings them back to that pair.
    let tail = Position {
        a: None,
        b: Some(6),
    };
    assert!(rig.session.seek_comparison(tail).pictures);
    assert_eq!(rig.session.compare_position(), Some(tail));
    rig.send("the last pair", Input::Move(i32::MAX));
    assert_eq!(rig.session.compare_position(), Some(pair(4, 4)));
    rig.session.seek_comparison(tail);
    rig.send("the same pair again", Input::Select(4));
    assert_eq!(rig.session.compare_position(), Some(pair(4, 4)));
    assert_eq!(
        rig.metrics().get_scope(),
        "These values cover the matched pictures only: 5 pairs. Not measured, because they have \
         no match: 0 of side A, 2 of side B."
    );
    let report = scratch.report("results.json");
    rig.export(MetricReportFormat::Json, &report);
    let text = fs::read_to_string(&report).unwrap_or_else(|e| unreachable!("{e}"));
    let data: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(data["metadata"]["coverage"]["scope"], "matched_pairs");
    assert_eq!(data["metadata"]["coverage"]["only_b"], 2);

    // An investigation file keeps the measurement without its rows. It
    // applies again only to a comparison of the same identity.
    let aggregate: Vec<_> = rig.metrics().get_aggregate().iter().collect();
    let saved = rig
        .session
        .metrics()
        .saved()
        .cloned()
        .unwrap_or_else(|| unreachable!("an ended measurement is saved"));
    let file = scratch.report("work.splot-investigation.json");
    investigation::save(&file, rig.session.investigation_snapshot(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let text = fs::read_to_string(&file).unwrap_or_else(|e| unreachable!("{e}"));
    let kept: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
    let fields: Vec<&String> = kept["view"]["metrics"]
        .as_object()
        .map_or_else(Vec::new, |fields| fields.keys().collect());
    // No row: the summed error of each plane only.
    assert_eq!(fields, ["end", "measured", "request", "sse"]);
    let loaded = investigation::load(&file).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(loaded.view.metrics.as_ref(), Some(&saved));
    rig.session.investigation_opened(loaded, Instant::now());
    assert!(rig.session.metrics().measurement().is_none() && !rig.session.measuring());
    rig.compared("the reopened pair");
    assert_eq!(
        rig.metrics().get_status(),
        "Saved measurement. Measured 5 pairs. Measure again to see each pair or to export a \
         report."
    );
    assert!(!rig.metrics().get_problem() && !rig.metrics().get_can_export());
    assert_eq!(
        rig.metrics().get_aggregate().iter().collect::<Vec<_>>(),
        aggregate
    );
    assert_eq!(rig.metrics().get_frames().row_count(), 0);
    // Another film grain policy is another identity: the saved values are
    // not shown. They are kept for their identity and come back with it.
    let applied = saved.request.identity.grain == GrainPolicy::Apply;
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Grain(!applied)));
    rig.compared("the changed policy of the reopened pair");
    assert!(
        rig.metrics().get_status().starts_with("Not measured."),
        "{}",
        rig.metrics().get_status()
    );
    assert!(!rig.metrics().get_problem() && rig.metrics().get_can_measure());
    assert_eq!(rig.metrics().get_aggregate().row_count(), 0);
    assert_eq!(rig.session.metrics().saved(), None);
    assert_eq!(rig.session.metrics().earlier().last(), Some(&saved));
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Grain(applied)));
    rig.compared("the policy of the saved measurement again");
    assert_eq!(rig.session.metrics().saved(), Some(&saved));
    assert_eq!(
        rig.metrics().get_aggregate().iter().collect::<Vec<_>>(),
        aggregate
    );

    // A stream of another picture size: nothing is measured.
    rig.picks.push_back(foreign);
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Pick(Side::B)));
    rig.compared("the foreign pair");
    assert!(rig.session.metrics().measurement().is_none());
    assert_eq!(
        rig.metrics().get_status(),
        "Quality metrics are not available. The sample values of the two sides cannot be \
         compared. Studio applies no conversion."
    );
    assert!(rig.metrics().get_problem() && !rig.metrics().get_can_measure());
    rig.measured("the refused measurement", &[Input::Measure]);
    assert!(rig.session.metrics().measurement().is_none() && !rig.session.measuring());
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "metrics-unavailable-light.ppm",
    );

    structural::check(&mut rig, &scratch);
    vmaf::check(&mut rig, &scratch);

    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Close));
    rig.settle("the closed comparison", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.metrics().get_status(), "");
    assert!(!rig.session.measuring());
}

const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);
const ACCENT: Rgb8Pixel = Rgb8Pixel::new(0x63, 0x42, 0xD6);

fn render_pixels(rig: &Rig) -> Vec<Rgb8Pixel> {
    rig.window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
    rig.platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, SIZE.0 as usize);
    });
    buffer
}

fn animate_window(rig: &Rig) -> Vec<Rgb8Pixel> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        slint::platform::update_timers_and_animations();
        let frame = render_pixels(rig);
        if !rig.window.window().has_active_animations() {
            return frame;
        }
        assert!(Instant::now() < deadline, "the animations did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn ring_box(rig: &Rig) -> Option<(usize, usize, usize, usize)> {
    let width = SIZE.0 as usize;
    let spots: Vec<(usize, usize)> = render_pixels(rig)
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == RING)
        .map(|(at, _)| (at % width, at / width))
        .collect();
    Some((
        spots.iter().map(|s| s.0).min()?,
        spots.iter().map(|s| s.1).min()?,
        spots.iter().map(|s| s.0).max()?,
        spots.iter().map(|s| s.1).max()?,
    ))
}

/// Clicking a cut metrics table row or clicking the PSNR graph above an
/// off-screen table focuses the table without scrolling `CompareView` (#223).
fn press_focus_keeps_compare_scroll(rig: &mut Rig) {
    rig.window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    let _ = animate_window(rig);

    // Tab until MetricsSection's table answers DownArrow, settling smooth
    // scroll after each Tab so an earlier stop's animation cannot outlive it.
    let mut found = false;
    for _ in 0..48 {
        rig.press(Key::Tab);
        let _ = animate_window(rig);
        rig.press(Key::DownArrow);
        if rig
            .inputs
            .borrow_mut()
            .drain(..)
            .any(|sent| sent == Sent::Metrics(Input::Move(1)))
        {
            found = true;
            break;
        }
    }
    assert!(found, "could not Tab to MetricsSection table");
    rig.press(Key::Backtab);
    let _ = animate_window(rig);
    rig.press(Key::Tab);
    let _ = animate_window(rig);

    click_cut_metrics_table(rig);
    click_psnr_graph_above_table(rig);
}

fn wheel_compare(rig: &Rig, delta: i32) {
    #[allow(clippy::cast_precision_loss)]
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(20.0, 300.0),
            delta_x: 0.0,
            delta_y: delta as f32,
        });
}

fn click_cut_metrics_table(rig: &mut Rig) {
    let full = ring_box(rig).unwrap_or_else(|| unreachable!("MetricsSection table focus ring"));
    let full_h = full.3.saturating_sub(full.1);
    let at = |v: usize| i32::try_from(v).unwrap_or(i32::MAX);
    let width = SIZE.0 as usize;

    // Cut the metrics table at the bottom edge of CompareView and click row 0.
    let mut cut = full;
    let mut total_wheel = 0_i32;
    for _ in 0..80 {
        wheel_compare(rig, 12);
        total_wheel += 12;
        let Some(now) = ring_box(rig) else {
            break;
        };
        let moved = at(now.1) - at(full.1);
        let y = at(full.1) + 3 + 12 + moved;
        if (now.0, now.2) == (full.0, full.2)
            && at(now.1) < y
            && y < at(now.3)
            && now.3.saturating_sub(now.1) <= full_h.saturating_sub(8)
        {
            cut = now;
            break;
        }
    }
    let moved = at(cut.1) - at(full.1);
    let y = at(full.1) + 3 + 12 + moved;
    assert!(
        (cut.0, cut.2) == (full.0, full.2)
            && at(cut.1) < y
            && y < at(cut.3)
            && cut.3.saturating_sub(cut.1) <= full_h.saturating_sub(8),
        "CompareView did not cut the metrics table: {full:?} moved by {moved} is {cut:?}"
    );
    wheel_compare(rig, -total_wheel);
    let _ = animate_window(rig);
    rig.press(Key::Backtab);
    let _ = animate_window(rig);
    wheel_compare(rig, total_wheel);
    let _ = animate_window(rig);

    rig.inputs.borrow_mut().clear();
    let native = rig.window.window();
    #[allow(clippy::cast_precision_loss)]
    let row_pos = LogicalPosition::new((full.0 + 3 + 40) as f32, y as f32);
    native.dispatch_event(WindowEvent::PointerMoved { position: row_pos });
    let before_press = render_pixels(rig);
    native.dispatch_event(WindowEvent::PointerPressed {
        position: row_pos,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: row_pos,
        button: PointerEventButton::Left,
    });
    let after_press = animate_window(rig);
    assert_eq!(
        after_press[cut.1 * width..cut.3 * width],
        before_press[cut.1 * width..cut.3 * width],
        "CompareView scrolled on metrics table row press"
    );
    rig.press(Key::DownArrow);
    assert_eq!(
        ring_box(rig),
        Some(cut),
        "CompareView scrolled on metrics table row click"
    );
    let sent: Vec<_> = rig.inputs.borrow_mut().drain(..).collect();
    assert!(
        sent.contains(&Sent::Metrics(Input::Select(0)))
            && sent.contains(&Sent::Metrics(Input::Move(1))),
        "expected Select(0) and Move(1) after clicking metrics row, got {sent:?}"
    );
}

fn find_graph_spot(
    frame: &[Rgb8Pixel],
    graph_left: usize,
    graph_right: usize,
    top_limit: usize,
) -> Option<(usize, usize)> {
    let width = SIZE.0 as usize;
    (0..top_limit).rev().find_map(|gy| {
        (graph_left..graph_right)
            .find(|&gx| frame[gy * width + gx] == ACCENT)
            .map(|gx| (gx, gy))
    })
}

fn click_psnr_graph_above_table(rig: &mut Rig) {
    let at = |v: usize| i32::try_from(v).unwrap_or(i32::MAX);
    let height = at(SIZE.1 as usize);

    // Scroll back to full table view, locate the PSNR graph directly above it,
    // then push the table below the viewport while keeping the graph visible.
    rig.press(Key::Backtab);
    let _ = animate_window(rig);
    rig.press(Key::Tab);
    let _ = animate_window(rig);
    let full = ring_box(rig).unwrap_or_else(|| unreachable!("full table focus ring"));
    let frame = render_pixels(rig);
    let width = SIZE.0 as usize;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let graph_w = (rig.metrics().get_graph_width() as usize).max(40);
    // Skip the 3 px left selection bar of the table rows below the graph.
    let graph_left = full.0 + 3 + 8;
    let graph_right = (graph_left + graph_w).min(width);
    let graph_spot = find_graph_spot(&frame, graph_left, graph_right, full.1.saturating_sub(12))
        .unwrap_or_else(|| unreachable!("PSNR graph accent curve above table"));
    let table_gap = at(full.1) - at(graph_spot.1);

    // Move focus away before scrolling upward until the graph sits near the
    // bottom and the table is pushed below the viewport.
    rig.press(Key::Backtab);
    let _ = animate_window(rig);
    let mut current_spot = find_graph_spot(
        &render_pixels(rig),
        graph_left,
        graph_right,
        SIZE.1 as usize - 10,
    )
    .unwrap_or_else(|| unreachable!("PSNR graph after Backtab"));
    let mut total_wheel = 0_i32;
    for _ in 0..80 {
        if at(current_spot.1) >= height - 36 && at(current_spot.1) + table_gap >= height - 10 {
            break;
        }
        wheel_compare(rig, 12);
        total_wheel += 12;
        let frame = render_pixels(rig);
        let Some(spot) = find_graph_spot(&frame, graph_left, graph_right, SIZE.1 as usize - 10)
        else {
            break;
        };
        current_spot = spot;
    }
    assert!(
        at(current_spot.1) >= height - 36
            && at(current_spot.1) < height - 10
            && at(current_spot.1) + table_gap >= height - 10,
        "table should be cut or below viewport when clicking PSNR graph: spot={current_spot:?}, gap={table_gap}"
    );

    rig.inputs.borrow_mut().clear();
    let native = rig.window.window();
    #[allow(clippy::cast_precision_loss)]
    let graph_pos = LogicalPosition::new(current_spot.0 as f32, current_spot.1 as f32);
    native.dispatch_event(WindowEvent::PointerMoved {
        position: graph_pos,
    });
    let before_press = render_pixels(rig);
    native.dispatch_event(WindowEvent::PointerPressed {
        position: graph_pos,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: graph_pos,
        button: PointerEventButton::Left,
    });
    let after_press = animate_window(rig);
    let band_top = current_spot.1.saturating_sub(8);
    assert_eq!(
        after_press[band_top * width..SIZE.1 as usize * width],
        before_press[band_top * width..SIZE.1 as usize * width],
        "CompareView scrolled when clicking the PSNR graph above the table"
    );
    rig.press(Key::DownArrow);
    let sent: Vec<_> = rig.inputs.borrow_mut().drain(..).collect();
    assert!(
        sent.iter()
            .any(|item| matches!(item, Sent::Metrics(Input::SelectAt(_))))
            && sent.contains(&Sent::Metrics(Input::Move(1))),
        "expected SelectAt and Move(1) after clicking PSNR graph, got {sent:?}"
    );

    // Restore scroll position for subsequent checks and snapshots.
    wheel_compare(rig, -total_wheel);
    let _ = animate_window(rig);
}
