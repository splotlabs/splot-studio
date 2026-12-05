// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Compare workspace in the real compiled window, with the real engine
//! and real files: two encodes run through the session, a converted file
//! pairs with the source its job read, two results pair explicitly, a
//! stream of another size is refused for numerical comparison, the policy
//! comes back from the journal, and a replaced source is refused. The
//! picture area shows each pair: the sample values of the source are the
//! values this test wrote, the views share one row, a row without a match
//! shows one side, and a file that changes after the read removes every
//! picture.
//!
//! Runs headless on Slint's software renderer: one test function, because a
//! process has one Slint platform. The engine is looked up next to the app
//! binary; build it first (`cargo build -p studio-engine`). Set
//! `SPLOT_STUDIO_TEST_SNAPSHOTS` to a folder to keep renders of the states.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, WindowInner};
use slint::{
    ComponentHandle, LogicalPosition, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
};
use studio_app::compare::pictures::{self, Input as PictureInput};
use studio_app::compare::{Input, OperationKind, Status};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::jobs::{self, Work};
use studio_app::metrics::Input as MetricInput;
use studio_app::preview::ViewerTool;
use studio_app::queue::ItemState;
use studio_app::session::{Route, Session, UiEffect};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::workspace::Workspace;
use studio_app::{
    AppWindow, CompareArrangement, ComparePictures, CompareState, Comparison, Opening, StageState,
    WorkspaceView,
};
use studio_app::{journal, present};
use studio_domain::compare::metrics::StructuralMetric;
use studio_domain::compare::{
    AlignmentBasis, AlignmentRefusal, ComparisonSession, Compatibility, ConfigComparison,
    DomainMismatch, DomainProperty, Position, Side,
};
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{BuildIdentity, Event};

/// Long enough for a debug-build encode of a tiny clip.
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 680);

/// An AV2 conformance stream of the engine tests: four 64 x 64 pictures, no encode job.
const FOREIGN: &[u8] =
    include_bytes!("../../studio-engine/tests/inspect/fixtures/syn-lcr-64x64.ivf");

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clipboard: Rc<RefCell<String>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            text.clone_into(&mut self.clipboard.borrow_mut());
        }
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
        let dir = std::env::temp_dir().join(format!("studio-app-compare-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["media", "data"] {
            fs::create_dir_all(dir.join(sub)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        Self(dir)
    }

    fn media(&self, name: &str) -> PathBuf {
        self.0.join("media").join(name)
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

/// The window, the session behind it, the inputs the window sent and the
/// files the next Compare dialogs answer with.
struct Rig {
    platform: Rc<MinimalSoftwareWindow>,
    window: AppWindow,
    session: Session,
    rx: Receiver<(Route, Delivery)>,
    inputs: Rc<RefCell<Vec<Input>>>,
    /// What the picture area sent.
    picture_inputs: Rc<RefCell<Vec<PictureInput>>>,
    picks: VecDeque<PathBuf>,
}

impl Rig {
    fn open(platform: &Rc<MinimalSoftwareWindow>, window: &AppWindow, scratch: &Scratch) -> Self {
        // An app that starts has a new window. This window is used again:
        // it forgets the comparison of the session before, so the picture
        // area is laid out again and reports its size to the new session.
        studio_app::render_compare(window, &studio_app::compare::Compare::default());
        studio_app::render_compare_pictures(window, &pictures::Pictures::default());
        window.window().request_redraw();
        platform.draw_if_needed(|renderer| {
            let size = window.window().size();
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
        });
        let (tx, rx) = mpsc::channel();
        let post = Arc::new(move |route, delivery| {
            let _ = tx.send((route, delivery));
        });
        let (startup, journal) = scratch.startup();
        let writer =
            journal::Writer::spawn(journal, |_| {}).unwrap_or_else(|e| unreachable!("{e}"));
        let session = Session::new(AppState::new(startup), Ok(engine()), post, Some(writer));
        let inputs: Rc<RefCell<Vec<Input>>> = Rc::default();
        studio_app::bind_compare(window, {
            let inputs = inputs.clone();
            move |input| inputs.borrow_mut().push(input)
        });
        let picture_inputs: Rc<RefCell<Vec<PictureInput>>> = Rc::default();
        studio_app::bind_compare_pictures(window, {
            let inputs = picture_inputs.clone();
            move |input| inputs.borrow_mut().push(input)
        });
        let mut rig = Self {
            platform: platform.clone(),
            window: window.clone_strong(),
            session,
            rx,
            inputs,
            picture_inputs,
            picks: VecDeque::new(),
        };
        let client = BuildIdentity {
            name: "studio-app-compare-test".into(),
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
            let inputs: Vec<Input> = self.inputs.borrow_mut().drain(..).collect();
            for input in inputs {
                let outcome = self.session.compare_input(input, Instant::now());
                if outcome.ui.iter().any(|effect| {
                    matches!(
                        effect,
                        UiEffect::ShowCompareDialog | UiEffect::ShowReferenceDialog
                    )
                }) {
                    let picked = self.picks.pop_front();
                    self.session.compare_picked(picked);
                }
            }
            let inputs: Vec<PictureInput> = self.picture_inputs.borrow_mut().drain(..).collect();
            for input in inputs {
                self.session.compare_pictures_input(input);
            }
            while let Ok((route, delivery)) = self.rx.try_recv() {
                self.session.deliver(route, delivery, Instant::now());
            }
            // The picture area reports its size when the window first lays it out.
            studio_app::render_compare(&self.window, self.session.compare());
            studio_app::render_compare_pictures(&self.window, self.session.compare_pictures());
            studio_app::render_compare_actions(&self.window, &self.session);
            self.frame();
            if done(&self.session)
                && self.inputs.borrow().is_empty()
                && self.picture_inputs.borrow().is_empty()
            {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "waiting for {what}: {:?}",
                pictures::view(self.session.compare_pictures()).message
            );
            if let Ok((route, delivery)) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.session.deliver(route, delivery, Instant::now());
            }
        }
        studio_app::render(&self.window, self.session.state(), Instant::now());
        studio_app::render_compare(&self.window, self.session.compare());
        studio_app::render_compare_pictures(&self.window, self.session.compare_pictures());
        studio_app::render_metrics(&self.window, self.session.compare(), self.session.metrics());
    }

    /// Sends `inputs` of the picture area and waits until the pictures of
    /// the selected row are on screen.
    fn pictured(&mut self, what: &str, inputs: &[PictureInput]) -> pictures::PicturesView {
        self.picture_inputs.borrow_mut().extend_from_slice(inputs);
        self.settle(what, ANSWER_TIMEOUT, |s| {
            let view = pictures::view(s.compare_pictures());
            view.stage == pictures::Stage::Picture && view.message.is_empty()
        });
        pictures::view(self.session.compare_pictures())
    }

    /// Sends `inputs` of the picture area and waits until the area says
    /// that it has no picture.
    fn unpictured(&mut self, what: &str, inputs: &[PictureInput]) -> pictures::PicturesView {
        self.picture_inputs.borrow_mut().extend_from_slice(inputs);
        self.settle(what, ANSWER_TIMEOUT, |s| {
            pictures::view(s.compare_pictures()).stage == pictures::Stage::Unavailable
        });
        pictures::view(self.session.compare_pictures())
    }

    /// Reads the sample at (`x`, `y`) of the selected plane.
    fn sample(&mut self, x: u32, y: u32) -> Vec<String> {
        self.picture_inputs
            .borrow_mut()
            .push(PictureInput::Sample(Some(x), Some(y)));
        self.settle("the sample", ANSWER_TIMEOUT, |s| {
            !pictures::view(s.compare_pictures()).sample_copy.is_empty()
        });
        pictures::view(self.session.compare_pictures()).sample_lines
    }

    /// Draws the window and returns its pixels with their row length.
    fn frame(&self) -> (Vec<Rgb8Pixel>, usize) {
        let native = self.window.window();
        native.request_redraw();
        let (width, height) = (native.size().width as usize, native.size().height as usize);
        let mut pixels = vec![Rgb8Pixel::default(); width * height];
        self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width);
        });
        (pixels, width)
    }

    fn area(&self) -> ComparePictures<'_> {
        self.window.global::<ComparePictures>()
    }

    /// What the picture area sent since the last call. Nothing of it goes
    /// to the session.
    fn sent(&self) -> Vec<PictureInput> {
        self.picture_inputs.borrow_mut().drain(..).collect()
    }

    /// Moves the keyboard focus one stop back, presses `probe` there and
    /// returns what the picture area sent.
    fn back_to_pictures(&self, probe: impl Into<SharedString>) -> Vec<PictureInput> {
        self.press(Key::Backtab);
        self.press(probe);
        self.sent()
    }

    /// Runs the animations of the window, a smooth scroll among them, to
    /// their end.
    fn animate(&self) {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            slint::platform::update_timers_and_animations();
            self.frame();
            if !self.window.window().has_active_animations() {
                break;
            }
            assert!(Instant::now() < deadline, "the animations did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn pointer(&self, x: f32, y: f32, down: Option<bool>) {
        let position = LogicalPosition::new(x, y);
        let window = self.window.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        let button = PointerEventButton::Left;
        match down {
            Some(true) => window.dispatch_event(WindowEvent::PointerPressed { position, button }),
            Some(false) => {
                window.dispatch_event(WindowEvent::PointerReleased { position, button });
            }
            None => {}
        }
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
        self.settle(what, ANSWER_TIMEOUT, |s| {
            !s.comparing()
                && matches!(
                    s.compare().status(),
                    Status::Ready(_) | Status::Failed { .. }
                )
        });
        // An idle comparison holds no process.
        assert!(!self.session.comparing(), "{what}");
    }

    fn session(&self) -> &ComparisonSession {
        match self.session.compare().status() {
            Status::Ready(session) => session,
            other => unreachable!("{other:?}"),
        }
    }

    fn global(&self) -> Comparison<'_> {
        self.window.global::<Comparison>()
    }

    fn lines(&self, side: Side) -> Vec<String> {
        let side = match side {
            Side::A => self.global().get_a(),
            Side::B => self.global().get_b(),
        };
        side.lines
            .iter()
            .chain(side.exact.iter())
            .map(|line| line.to_string())
            .collect()
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    /// Moves the keyboard focus one stop back, presses `probe` there and
    /// returns what the window sent. The inputs are not sent to the session.
    fn back(&self, probe: impl Into<SharedString>) -> Vec<Input> {
        self.press(Key::Backtab);
        self.press(probe);
        self.inputs.borrow_mut().drain(..).collect()
    }

    fn snapshot(&self, scheme: slint::language::ColorScheme, scale: f32, file_name: &str) {
        self.snapshot_at_width(scheme, scale, 800.0, file_name);
    }

    fn snapshot_at_width(
        &self,
        scheme: slint::language::ColorScheme,
        scale: f32,
        width: f32,
        file_name: &str,
    ) {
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
        native.set_size(slint::LogicalSize::new(width, 900.0));
        // The labels change on the first frame. The control backgrounds animate.
        slint::platform::update_timers_and_animations();
        self.frame();
        std::thread::sleep(Duration::from_millis(220));
        slint::platform::update_timers_and_animations();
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

#[test]
#[allow(clippy::too_many_lines)]
fn encodes_pair_with_their_source_and_with_each_other_in_the_running_window() {
    let scratch = Scratch::new();
    let (first, second) = (scratch.media("first.y4m"), scratch.media("second.y4m"));
    write_y4m(&first, 5);
    write_y4m(&second, 7);
    let foreign = scratch.media("foreign.ivf");
    fs::write(&foreign, FOREIGN).unwrap_or_else(|e| unreachable!("{e}"));

    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard: Rc<RefCell<String>> = Rc::default();
    slint::platform::set_platform(Box::new(Headless {
        window: platform.clone(),
        clipboard: clipboard.clone(),
    }))
    .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    // Two real encodes with different settings.
    let mut rig = Rig::open(&platform, &window, &scratch);
    rig.dispatch(Intent::PresetEdited(10));
    rig.dispatch(Intent::CrfEdited(40));
    let first_row = rig.convert(&first);
    rig.dispatch(Intent::CrfEdited(50));
    rig.convert(&second);
    let jobs = rig.session.state().items().to_vec();
    let (first_ivf, second_ivf) = (scratch.media("first.ivf"), scratch.media("second.ivf"));
    assert!(first_ivf.is_file() && second_ivf.is_file());

    // Compare lists no pair yet and says how to make one.
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.settle("the empty workspace", ANSWER_TIMEOUT, |_| true);
    assert_eq!(window.get_workspace(), WorkspaceView::Compare);
    assert_eq!(window.get_workspace_index(), 2);
    assert_eq!(rig.global().get_state(), CompareState::Empty);
    assert!(rig.global().get_message().contains("Compare with Source"));
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-empty.ppm",
    );

    // Compare with Source on the first converted file: no file is chosen.
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
    rig.dispatch(Intent::RowSelected(i32::try_from(first_row).unwrap_or(0)));
    rig.settle("the selected row", ANSWER_TIMEOUT, |_| true);
    assert!(window.get_can_compare_result());
    window.invoke_compare_result_requested();
    rig.compared("the encode pair");
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    assert_eq!(rig.global().get_state(), CompareState::Ready);
    let session = rig.session().clone();
    let job = jobs[first_row].attempt().map(|attempt| attempt.job.clone());
    assert_eq!(
        Some(session.a.fingerprint),
        job.as_ref().map(|job| job.fingerprint),
        "the source is the file the job read"
    );
    assert_eq!((session.outputs(Side::A), session.outputs(Side::B)), (5, 5));
    assert_eq!(session.setup.basis, AlignmentBasis::Provenance);
    assert_eq!(session.alignment().map(|m| m.matched()), Ok(5));
    assert_eq!(session.timestamps_agree(), Some(true));
    assert!(matches!(
        session.compatibility(),
        Compatibility::Exact { .. }
    ));
    assert_eq!(
        session.configuration(),
        ConfigComparison::Unknown { a: false, b: true }
    );
    // The window says the same, in words.
    assert_eq!(rig.global().get_a().name, "first.y4m");
    assert_eq!(rig.global().get_b().name, "first.ivf");
    assert!(
        rig.lines(Side::A)
            .contains(&"The size and the modification time match the encode job.".to_owned()),
        "{:?}",
        rig.lines(Side::A)
    );
    assert_eq!(
        rig.global().get_verdict(),
        "Sample values can be compared without a conversion."
    );
    assert!(!rig.global().get_verdict_problem());
    assert!(
        rig.global()
            .get_alignment()
            .starts_with("5 pictures match. Without a match: 0 of side A, 0 of side B."),
        "{}",
        rig.global().get_alignment()
    );
    let bases: Vec<String> = rig
        .global()
        .get_basis_labels()
        .iter()
        .map(Into::into)
        .collect();
    assert_eq!(
        bases,
        [
            "Frame order of the encode job",
            "Exact timestamps",
            "Assumed index offset"
        ]
    );
    assert_eq!(
        rig.global().get_settings_status(),
        "Side A is the source. It has no encoder settings."
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-encode-light.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "compare-encode-dark-2x.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        1.0,
        "compare-encode-dark.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        2.0,
        "compare-encode-light-2x.ppm",
    );
    stop_from_the_bottom_row(
        &mut rig,
        Input::PairResult,
        "Stop Check",
        "Stop the check of first.y4m and first.ivf. The comparison stays.",
    );
    // Compare with Source again: both files are read again to check them.
    rig.inputs.borrow_mut().push(Input::PairResult);
    rig.settle("the check of both files", ANSWER_TIMEOUT, |s| {
        s.compare().running().is_none() && !s.comparing()
    });
    assert_eq!(
        rig.session.compare().notice(),
        Some("Studio read both files again. They did not change.")
    );
    assert_eq!(rig.global().get_state(), CompareState::Ready);
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-checked-light.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "compare-checked-dark-2x.ppm",
    );

    // The pictures of the pair: the source and its result, row by row.
    let shown = rig.pictured("the first row", &[]);
    assert!(rig.session.comparing_pictures());
    assert_eq!((shown.rows, shown.row_text.as_str()), (5, "Row 1 of 5"));
    assert_eq!(
        shown.row_status,
        "Output 0 of side A matches output 0 of side B."
    );
    assert_eq!(
        shown.modes,
        ["A or B", "Side by Side", "Wipe", "Difference"]
    );
    assert_eq!(shown.panes[0].label, "Side B · output 0");
    let area = rig.area();
    assert!(area.get_available() && area.get_shared() && area.get_single());
    assert_eq!(area.get_state(), StageState::Picture);
    assert_eq!(area.get_arrangement(), CompareArrangement::One);
    assert_eq!(
        (
            area.get_first().size().width,
            area.get_first().size().height
        ),
        (64, 36)
    );
    assert_eq!(area.get_row_text(), "Row 1 of 5");
    assert!(
        area.get_spoken().contains("Side B · output 0"),
        "{}",
        area.get_spoken()
    );
    // The source values are the values this test wrote into the Y4M file.
    // The difference is theirs, at both ends of the plane and in chroma.
    let luma = |x: u32, y: u32, frame: u32| (x * 7 + y * 3 + frame * 5) % 256;
    let values = |lines: &[String]| {
        let number = |line: &str, after: &str| {
            line.split_once(after)
                .and_then(|(_, rest)| rest.split([' ', ',']).next()?.parse::<i32>().ok())
        };
        (
            number(&lines[1], "A = "),
            number(&lines[2], "B = "),
            number(&lines[3], "A − B = "),
        )
    };
    for (x, y) in [(0, 0), (63, 35), (3, 2)] {
        let lines = rig.sample(x, y);
        assert_eq!(lines[0], format!("Y luma ({x}, {y})"));
        let (a, b, difference) = values(&lines);
        assert_eq!(a, i32::try_from(luma(x, y, 0)).ok(), "{lines:?}");
        assert!(lines[1].ends_with("(8 bits), output 0"), "{lines:?}");
        assert_eq!(difference, a.zip(b).map(|(a, b)| a - b), "{lines:?}");
    }
    // One past the last column is refused before anything is sent.
    rig.pictured(
        "a coordinate outside",
        &[PictureInput::Sample(Some(64), Some(0))],
    );
    assert!(rig.area().get_sample_problem());
    // The U plane of the 64 x 36 picture has 32 x 18 samples.
    let chroma = rig.pictured("the U plane", &[PictureInput::Surface(2)]);
    assert_eq!(chroma.surfaces[chroma.surface], "U plane");
    assert_eq!(rig.area().get_first().size().width, 32);
    let lines = rig.sample(31, 17);
    assert_eq!(lines[0], "U chroma (31, 17)");
    assert_eq!(
        values(&lines).0,
        Some((31 * 7 + 17 * 3 + 60) % 256),
        "{lines:?}"
    );
    rig.pictured(
        "a chroma coordinate outside",
        &[PictureInput::Sample(Some(32), Some(0))],
    );
    assert!(rig.area().get_sample_problem());

    // The next row: the same coordinate, the values of the next pictures.
    let stepped = rig.pictured(
        "the second row",
        &[PictureInput::Surface(1), PictureInput::Step(1)],
    );
    assert_eq!(stepped.panes[0].label, "Side B · output 1");
    let lines = rig.sample(3, 2);
    let (a, b, exact) = values(&lines);
    assert_eq!(a, i32::try_from(luma(3, 2, 1)).ok(), "{lines:?}");
    assert!(lines[1].ends_with("output 1") && lines[2].ends_with("output 1"));
    // The shared position is the row of both outputs.
    let second = studio_domain::compare::Position {
        a: Some(1),
        b: Some(1),
    };
    assert_eq!(rig.session.compare_position(), Some(second));

    // The difference picture shows the same exact value at that sample.
    let modes = &stepped.modes;
    let mode = |name: &str| PictureInput::Mode(modes.iter().position(|m| *m == name).unwrap_or(9));
    let difference = rig.pictured(
        "the absolute difference",
        &[mode("Difference"), PictureInput::Signed(false)],
    );
    assert_eq!(difference.panes[0].label, "A − B · Y luma · absolute · ×1");
    let pixels = difference.panes[0]
        .pixels
        .clone()
        .unwrap_or_else(|| unreachable!());
    assert_eq!((pixels.width(), pixels.height()), (64, 36));
    let shown = pixels.as_slice()[2 * 64 + 3];
    assert_eq!(Some(i32::from(shown.r)), exact.map(i32::abs), "{lines:?}");
    // The amplification changes the picture. The values stay.
    let amplified = rig.pictured("the amplified difference", &[PictureInput::Gain(3)]);
    let pixels = amplified.panes[0]
        .pixels
        .clone()
        .unwrap_or_else(|| unreachable!());
    let expected = exact.map(|d| (d.abs() * 8).min(255));
    assert_eq!(Some(i32::from(pixels.as_slice()[2 * 64 + 3].r)), expected);
    assert_eq!(values(&rig.sample(3, 2)), (a, b, exact));
    assert!(
        amplified
            .notes
            .iter()
            .any(|note| note.contains("multiplies the differences by 8")),
        "{:?}",
        amplified.notes
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-difference-light.ppm",
    );

    // Side by side and wipe show both sides of the one row.
    let two = rig.pictured(
        "side by side",
        &[mode("Side by Side"), PictureInput::Surface(0)],
    );
    assert_eq!(
        [two.panes[0].label.as_str(), two.panes[1].label.as_str()],
        ["Side A · output 1", "Side B · output 1"]
    );
    assert_eq!(rig.area().get_arrangement(), CompareArrangement::Two);
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "compare-side-by-side-dark-2x.ppm",
    );
    rig.pictured("the wipe", &[mode("Wipe"), PictureInput::Wipe(250)]);
    assert_eq!(rig.area().get_arrangement(), CompareArrangement::Wipe);
    assert!(rig.area().get_has_first() && rig.area().get_has_second());
    rig.snapshot(
        slint::language::ColorScheme::Light,
        2.0,
        "compare-wipe-light-2x.ppm",
    );

    let single = rig.pictured("the single view", &[mode("A or B")]);
    assert!(single.single && single.showing_b && !single.sample_copy.is_empty());

    // Check the keyboard order of the Compare controls from the last control.
    let metric_inputs = Rc::new(RefCell::new(Vec::new()));
    studio_app::bind_metrics(&rig.window, {
        let inputs = metric_inputs.clone();
        move |input| inputs.borrow_mut().push(input)
    });
    // The bottom control kept the focus since the stopped check.
    assert_eq!(focused_label(&rig).as_deref(), Some("Close Comparison"));
    rig.press(Key::Return);
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Input::Close]
    );
    assert_eq!(rig.back(Key::Return), []);
    assert!(
        clipboard.borrow().contains("Side A: first.y4m")
            && clipboard
                .borrow()
                .contains("Alignment (Frame order of the encode job): 5 pictures match."),
        "{}",
        clipboard.borrow()
    );
    assert_eq!(rig.back(Key::Return), []);
    assert_eq!(*metric_inputs.borrow(), [MetricInput::Measure]);
    metric_inputs.borrow_mut().clear();
    assert_eq!(rig.back(Key::RightArrow), []);
    assert_eq!(
        *metric_inputs.borrow(),
        [MetricInput::ChooseStructural(Some(
            StructuralMetric::SsimWang2004Gaussian11V1
        ))]
    );
    assert_eq!(rig.back(Key::DownArrow), [Input::Basis(1)]);
    assert_eq!(rig.back(" "), [Input::Grain(false)]);
    // Further back: the sample inspector, the row slider, the picture and
    // the toolbar. Each control answers its keys.
    rig.sent();
    assert_eq!(
        rig.back_to_pictures(Key::Return),
        [PictureInput::ClearSample],
        "Clear"
    );
    assert_eq!(rig.back_to_pictures(Key::Return), [], "Copy Values");
    assert!(
        clipboard.borrow().starts_with("Y luma ("),
        "{}",
        clipboard.borrow()
    );
    assert!(matches!(
        rig.back_to_pictures(Key::Return).as_slice(),
        [PictureInput::Sample(Some(_), Some(_))]
    ));
    // The Y field and the X field take the typed digits. The field holds 2
    // and 3 before. A style that selects the text on focus replaces them.
    // Return reads the sample.
    assert_eq!(rig.back_to_pictures("7"), []);
    assert_eq!(rig.back_to_pictures("9"), []);
    rig.press(Key::Return);
    let typed = rig.sent();
    assert!(
        matches!(
            typed.as_slice(),
            [PictureInput::Sample(Some(93 | 9), Some(72 | 7))]
        ),
        "{typed:?}"
    );
    assert_eq!(
        rig.back_to_pictures(Key::RightArrow),
        [PictureInput::Seek(2)]
    );
    assert_eq!(rig.area().get_row(), 1);
    // The picture: rows, the side, the momentary other side and the sample.
    assert_eq!(
        rig.back_to_pictures(Key::RightArrow),
        [PictureInput::Step(1)]
    );
    for (key, expected) in [
        (
            SharedString::from(Key::LeftArrow),
            vec![PictureInput::Step(-1)],
        ),
        (Key::PageDown.into(), vec![PictureInput::Step(10)]),
        (Key::Home.into(), vec![PictureInput::Seek(0)]),
        (Key::End.into(), vec![PictureInput::Seek(4)]),
        (" ".into(), vec![PictureInput::Show(Side::A)]),
        (
            "o".into(),
            vec![PictureInput::Hold(true), PictureInput::Hold(false)],
        ),
        ("l".into(), vec![PictureInput::MoveSample(1, 0)]),
        ("i".into(), vec![PictureInput::MoveSample(0, -1)]),
    ] {
        rig.press(key.clone());
        assert_eq!(rig.sent(), expected, "{key:?}");
    }
    assert_eq!(
        rig.back_to_pictures(Key::Return),
        [PictureInput::Show(Side::B)]
    );
    assert_eq!(
        rig.back_to_pictures(Key::Return),
        [PictureInput::Show(Side::A)]
    );
    // Focus Viewer toggle chip, 1:1 chip, zoom-in (+), Zoom combo (Fit and −
    // are disabled at Fit), Pan chip, Select chip, Surface combo, Mode combo.
    assert_eq!(rig.back_to_pictures(Key::UpArrow), []);
    assert_eq!(rig.back_to_pictures(Key::Return), [PictureInput::Zoom(1)]);
    assert_eq!(
        rig.back_to_pictures(Key::Return),
        [PictureInput::ZoomStep(1)]
    );
    assert_eq!(
        rig.back_to_pictures(Key::DownArrow),
        [PictureInput::Zoom(1)]
    );
    assert_eq!(
        rig.back_to_pictures(Key::Return),
        [PictureInput::Tool(ViewerTool::Pan)]
    );
    assert_eq!(
        rig.back_to_pictures(Key::Return),
        [PictureInput::Tool(ViewerTool::Select)]
    );
    assert_eq!(
        rig.back_to_pictures(Key::DownArrow),
        [PictureInput::Surface(1)]
    );
    assert_eq!(
        rig.back_to_pictures(Key::DownArrow),
        [PictureInput::Mode(1)]
    );
    // Further back: the actions of side B and its Choose File. Side A is the
    // source. Its actions are disabled, so the focus passes them.
    rig.inputs.borrow_mut().clear();
    assert_eq!(rig.back(Key::Return), [Input::Reencode(Side::B)]);
    assert_eq!(rig.back(" "), [Input::CloneSettings(Side::B)]);
    assert_eq!(rig.back(Key::Return), [Input::Analyze(Side::B)]);
    assert_eq!(rig.back(Key::Return), [Input::Pick(Side::B)]);
    assert_eq!(rig.back(Key::Return), [Input::PickReference]);
    assert_eq!(rig.back(Key::Return), [Input::Pick(Side::A)]);
    assert_eq!(rig.sent(), [] as [PictureInput; 0]);
    // Focus Viewer toggles on and Escape restores the surrounding compare chrome.
    rig.area().set_focus_viewer(true);
    assert!(rig.area().get_focus_viewer());
    rig.press(Key::Escape);
    assert!(!rig.area().get_focus_viewer());
    let a = rig.global().get_a_actions();
    assert!(!a.can_analyze && !a.can_reuse && !a.reason.is_empty());
    rig.inputs.borrow_mut().clear();
    rig.inputs
        .borrow_mut()
        .extend([Input::Basis(1), Input::Grain(false)]);
    rig.settle("the policy edits", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.session().setup.basis, AlignmentBasis::Timestamps);
    assert_eq!(rig.session().setup.grain, GrainPolicy::Skip);
    assert_eq!(rig.session().alignment().map(|m| m.matched()), Ok(5));
    assert!(!rig.global().get_grain());
    assert_eq!(rig.global().get_basis_index(), 1);
    // The jobs are what they were: the policy belongs to the session.
    assert_eq!(rig.session.state().items(), jobs);
    // Jobs lists the read of the pair with the two conversions.
    let read = rig
        .session
        .jobs()
        .into_iter()
        .find_map(|job| match job.work {
            Work::Compare(_) => Some((job.state, present::jobs::line(&job).name)),
            _ => None,
        });
    assert_eq!(
        read,
        Some((jobs::State::Completed, "first.y4m and first.ivf".to_owned()))
    );

    // The pointer in the real window. The picture area is found by a click
    // that it answers: the cards above it have no fixed height. The click
    // says where it is in the picture, so it also gives the left edge.
    rig.pictured("the wipe", &[mode("Wipe"), PictureInput::Wipe(250)]);
    let right = 700.0_f32;
    rig.sent();
    let (top, pick, inside, left, span) = (15_u16..60)
        .map(|step| f32::from(step) * 10.0)
        .find_map(|y| {
            rig.pointer(right, y, Some(true));
            rig.pointer(right, y, Some(false));
            rig.sent().into_iter().find_map(|input| match input {
                PictureInput::Pick { x, width, .. } => {
                    let x = f32::from(u16::try_from(x).ok()?);
                    let span = f32::from(u16::try_from(width).ok()?);
                    Some((y, input, y + 20.0, right - x, span))
                }
                _ => None,
            })
        })
        .unwrap_or_else(|| unreachable!("no click reached the picture area"));
    rig.inputs.borrow_mut().clear();
    // That click focused the picture area near its top edge, with the rest of
    // it below the window. The page did not move: a click at the same place
    // picks the same sample (#219). The keys of the picture work.
    rig.animate();
    rig.pointer(right, top, Some(true));
    rig.pointer(right, top, Some(false));
    assert_eq!(rig.sent(), [pick]);
    rig.press("]");
    assert_eq!(rig.sent(), [PictureInput::Wipe(260)]);
    // Fit paints the 64 x 36 picture at a whole number of pixels per sample.
    assert!(span >= 640.0 && span % 64.0 == 0.0, "{span}");
    // The wipe line is at a quarter of the width. A drag moves it.
    let line = left + span * 0.25;
    rig.pointer(line, inside, Some(true));
    rig.pointer(line + span * 0.25, inside, None);
    rig.pointer(line + span * 0.25, inside, Some(false));
    let dragged = rig.sent();
    assert!(
        dragged
            .iter()
            .any(|input| matches!(input, PictureInput::Wipe(at) if (495..=505).contains(at))),
        "{dragged:?}"
    );
    // At 16:1 the picture is larger than its area: left drag in Pan mode,
    // middle drag in Select mode, and scroll pan it.
    let zoomed = rig.pictured(
        "the zoomed wipe in Pan mode",
        &[PictureInput::Zoom(5), PictureInput::Tool(ViewerTool::Pan)],
    );
    assert_eq!(zoomed.magnification, 16);
    rig.pointer(right, inside, Some(true));
    rig.pointer(right - 40.0, inside + 20.0, None);
    rig.pointer(right - 40.0, inside + 20.0, Some(false));
    assert_eq!(rig.sent(), [PictureInput::Pan(40, -20)]);
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(right, inside),
            delta_x: 0.0,
            delta_y: -30.0,
        });
    assert_eq!(rig.sent(), [PictureInput::Pan(0, 30)]);
    // Back in Select mode: middle-drag temporarily pans, and left-click reads
    // the sample under the pointer (16 pixels are one sample).
    rig.pictured("Select tool", &[PictureInput::Tool(ViewerTool::Select)]);
    let middle_start = LogicalPosition::new(right, inside);
    let middle_end = LogicalPosition::new(right - 20.0, inside + 10.0);
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerPressed {
            position: middle_start,
            button: PointerEventButton::Middle,
        });
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerMoved {
            position: middle_end,
        });
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: middle_end,
            button: PointerEventButton::Middle,
        });
    assert_eq!(rig.sent(), [PictureInput::Pan(20, -10)]);
    rig.pointer(right, inside, Some(true));
    rig.pointer(right, inside, Some(false));
    let click = rig.sent();
    assert!(
        matches!(click.as_slice(), [PictureInput::Pick { width, .. }] if width % 16 == 0),
        "{click:?}"
    );
    rig.picture_inputs.borrow_mut().extend(click);
    rig.pictured("the clicked sample", &[]);
    assert!(rig.area().get_marker());
    let back = rig.pictured("fit again", &[PictureInput::Zoom(0), mode("A or B")]);
    assert_eq!(back.magnification, 0);
    rig.sent();

    // Two results, chosen one by one. Both keep the settings of their jobs.
    rig.picks.extend([first_ivf.clone(), second_ivf.clone()]);
    rig.inputs.borrow_mut().push(Input::Pick(Side::A));
    rig.settle("side A", ANSWER_TIMEOUT, |_| true);
    rig.inputs.borrow_mut().push(Input::Pick(Side::B));
    rig.compared("the result pair");
    let session = rig.session().clone();
    assert_eq!(session.setup.common_source(), None);
    assert_eq!(session.setup.basis, AlignmentBasis::Timestamps);
    // Unequal lengths at one rate: two pictures of side B have no match.
    assert_eq!(
        session
            .alignment()
            .map(|m| (m.matched(), m.unmatched(Side::A), m.unmatched(Side::B))),
        Ok((5, 0, 2))
    );
    let ConfigComparison::Known(pair) = session.configuration() else {
        unreachable!("{:?}", session.configuration())
    };
    assert_eq!(pair.effective_known, (true, true));
    assert!(pair.rows.iter().any(|row| row.key == "rate_control"));
    let settings: Vec<_> = rig.global().get_settings().iter().collect();
    assert!(
        settings
            .iter()
            .any(|row| row.key == "rate_control" && row.difference == "Different value"),
        "{settings:?}"
    );
    assert!(rig.global().get_settings_status().contains("differ"));
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-results-light.ppm",
    );
    // Seven rows: the last two pictures of side B have no match. They are
    // shown alone and nothing is subtracted for them.
    assert!(matches!(
        session.compatibility(),
        Compatibility::Exact { .. }
    ));
    let tail = rig.pictured(
        "the missing tail",
        &[PictureInput::Seek(6), mode("Side by Side")],
    );
    assert_eq!(tail.rows, 7);
    assert!(tail.row_unmatched);
    assert_eq!(
        tail.row_status,
        "Only side B has a picture in this row: output 6. Side A has no match."
    );
    assert!(tail.panes[0].pixels.is_none() && tail.panes[1].pixels.is_some());
    assert_eq!(tail.panes[0].label, "Side A has no picture in this row");
    assert!(rig.area().get_row_unmatched() && !rig.area().get_has_first());
    let lines = rig.sample(3, 2);
    assert_eq!(lines[1], "A: no picture in this row");
    assert!(lines[2].ends_with("(8 bits), output 6"), "{lines:?}");
    assert_eq!(lines[3], "No difference: the row has one side.");
    // Zooming at the right pane on an unmatched Side-B-only row uses Side B's geometry.
    let zoomed = rig.pictured(
        "right-pane zoom on unmatched row",
        &[PictureInput::ZoomAt {
            step: 1,
            x: 16,
            y: 12,
            width: 64,
            height: 36,
        }],
    );
    assert_eq!(tail.magnification, 0);
    assert_eq!(
        zoomed.zoom, 1,
        "expected 1x zoom index, got {}",
        zoomed.zoom
    );
    assert_eq!(
        zoomed.magnification, 1,
        "expected Native (1x) magnification from Side B geometry, got {}",
        zoomed.magnification
    );
    assert!(zoomed.panes[0].pixels.is_none());
    assert!(zoomed.panes[1].pixels.is_some());
    assert_eq!(zoomed.panes[1].label, "Side B · output 6");
    // Switching surface from Y to U chroma clears stale luma geometry safely before zoom.
    let chroma = rig.pictured(
        "chroma surface on unmatched row",
        &[PictureInput::Surface(2)],
    );
    assert_eq!(chroma.surface, 2);
    assert_eq!(chroma.magnification, 1);
    assert!(chroma.panes[0].pixels.is_none() && chroma.panes[1].pixels.is_some());
    rig.pictured(
        "back to Y luma Fit",
        &[PictureInput::Surface(1), PictureInput::Zoom(0)],
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-unmatched-light.ppm",
    );
    let gap = rig.unpictured("no difference for one side", &[mode("Difference")]);
    assert!(
        gap.message.contains("computes no difference"),
        "{}",
        gap.message
    );
    assert_eq!(rig.area().get_state(), StageState::Unavailable);
    // A matched row of the two results has a difference.
    let matched = rig.pictured("a matched row", &[PictureInput::Seek(4)]);
    assert_eq!(matched.panes[0].label, "A − B · Y luma · absolute · ×8");
    let lines = rig.sample(3, 2);
    let (a, b, exact) = values(&lines);
    assert_eq!(exact, a.zip(b).map(|(a, b)| a - b), "{lines:?}");
    rig.pictured("the single view again", &[mode("A or B")]);

    // An investigation saved on the unmatched tail opens on that row again.
    let tail_row = studio_domain::compare::Position {
        a: None,
        b: Some(6),
    };
    rig.pictured("the tail again", &[PictureInput::Seek(6)]);
    assert_eq!(rig.session.compare_position(), Some(tail_row));
    let file = scratch.media("work.splot-investigation.json");
    studio_app::investigation::save(&file, rig.session.investigation_snapshot(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    rig.pictured("the first row", &[PictureInput::Seek(0)]);
    let loaded = studio_app::investigation::load(&file).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        loaded.view.comparison.as_ref().and_then(|c| c.position),
        Some(tail_row)
    );
    rig.session.investigation_opened(loaded, Instant::now());
    rig.settle("the reopened investigation", ANSWER_TIMEOUT, |s| {
        let view = pictures::view(s.compare_pictures());
        s.compare_position() == Some(tail_row)
            && view.stage == pictures::Stage::Picture
            && view.message.is_empty()
    });
    let reopened = pictures::view(rig.session.compare_pictures());
    assert!(reopened.row_unmatched, "{}", reopened.row_status);
    assert_eq!(reopened.panes[0].label, "Side B · output 6");
    assert!(reopened.panes[0].pixels.is_some());

    // A stream that no job of the list published, with another picture size.
    rig.picks.push_back(foreign.clone());
    rig.inputs.borrow_mut().push(Input::Pick(Side::B));
    rig.compared("the foreign pair");
    let session = rig.session().clone();
    assert_eq!(
        session.configuration(),
        ConfigComparison::Unknown { a: true, b: false }
    );
    assert_eq!(
        session.compatibility(),
        Compatibility::Refused {
            reasons: vec![DomainMismatch::Differs(DomainProperty::Height)]
        }
    );
    assert_eq!(
        rig.global().get_verdict(),
        "Numerical comparison is not available."
    );
    assert!(rig.global().get_verdict_problem());
    let details: Vec<_> = rig.global().get_verdict_details().iter().collect();
    assert!(
        details.contains(&"The height differs: side A has 36, side B has 64.".into()),
        "{details:?}"
    );
    assert_eq!(
        rig.global().get_settings_status(),
        "No encode job is recorded for side B. Studio does not infer settings from a stream."
    );
    // 25 and 30 pictures per second share only the first timestamp of these
    // short streams. A labelled offset is the user's assumption.
    rig.inputs.borrow_mut().push(Input::Basis(1));
    rig.inputs.borrow_mut().push(Input::Offset(-1));
    rig.settle("the assumed offset", ANSWER_TIMEOUT, |_| true);
    assert_eq!(
        rig.session().setup.basis,
        AlignmentBasis::AssumedOffset { offset: -1 }
    );
    assert!(rig.global().get_offset_shown());
    assert_eq!(rig.global().get_offset(), -1);
    assert!(
        rig.global()
            .get_alignment()
            .contains("This is your assumption"),
        "{}",
        rig.global().get_alignment()
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-refused-light.ppm",
    );
    // The pictures have two sizes. Each one is fitted. Wipe, difference,
    // zoom and sample values are not offered.
    let fitted = rig.pictured(
        "the fitted pair",
        &[
            PictureInput::Seek(1),
            mode("Side by Side"),
            PictureInput::Zoom(3),
            PictureInput::Sample(Some(1), Some(1)),
        ],
    );
    assert_eq!(fitted.modes, ["A or B", "Side by Side"]);
    assert!(!fitted.shared && fitted.magnification == 0 && fitted.sample_lines.is_empty());
    assert!(
        fitted.notes[0].contains("scales each picture to fit"),
        "{:?}",
        fitted.notes
    );
    assert_eq!(
        [
            fitted.panes[0].label.as_str(),
            fitted.panes[1].label.as_str()
        ],
        ["Side A · output 1", "Side B · output 0"]
    );
    let area = rig.area();
    assert!(!area.get_shared());
    assert_eq!(
        (
            area.get_first().size().height,
            area.get_second().size().height
        ),
        (36, 64)
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-fitted-light.ppm",
    );
    let saved = rig.session.compare().saved();
    assert!(saved.as_ref().is_some_and(|s| s.identity.is_some()));

    // The app closes and starts again: the pair is read again with its policy.
    let Rig { session, .. } = rig;
    drop(session);
    let mut rig = Rig::open(&platform, &window, &scratch);
    assert_eq!(rig.session.state().workspace(), Workspace::Compare);
    assert_eq!(rig.session.compare().saved(), saved, "nothing was lost");
    rig.compared("the restored pair");
    assert_eq!(
        rig.session().setup.basis,
        AlignmentBasis::AssumedOffset { offset: -1 }
    );
    assert_eq!(rig.session.compare().notice(), None);
    assert_eq!(rig.session.compare().saved(), saved);
    assert_eq!(rig.global().get_offset(), -1);
    // The pictures come back from a new process.
    let restored = rig.pictured("the restored pictures", &[]);
    assert!(rig.session.comparing_pictures());
    // The journal kept the selected row of the fitted pair.
    let fitted_row = studio_domain::compare::Position {
        a: Some(1),
        b: Some(0),
    };
    assert_eq!(rig.session.compare_position(), Some(fitted_row));
    assert!(!restored.row_unmatched, "{}", restored.row_status);
    // The journal kept the picture view too.
    assert_eq!(restored.modes[restored.mode], "Side by Side");
    finding_and_back(&mut rig, &scratch, fitted_row);
    // The first row has output 0 of side A only. The single view of side B
    // says so.
    let unmatched_row = rig.pictured(
        "the first restored row",
        &[
            PictureInput::Mode(0),
            PictureInput::Show(Side::B),
            PictureInput::Seek(0),
        ],
    );
    assert!(unmatched_row.row_unmatched);
    assert_eq!(
        unmatched_row.panes[0].label,
        "Side B has no picture in this row"
    );
    assert!(unmatched_row.panes[0].pixels.is_none());
    // A file changes after the read: no picture of the pair stays.
    let mut changed = FOREIGN.to_vec();
    if let Some(byte) = changed.last_mut() {
        *byte ^= 0xff;
    }
    // Windows denies a write while a process reads the file. Another
    // workspace lets the preview process go, and its handle closes when it ends.
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
    assert!(!rig.session.comparing_pictures());
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    while let Err(e) = fs::write(&foreign, &changed) {
        assert!(Instant::now() < deadline, "{e}");
        std::thread::sleep(Duration::from_millis(20));
    }
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    let gone = rig.unpictured("the changed file", &[PictureInput::Step(1)]);
    assert!(
        gone.message
            .starts_with("A file changed after Studio read it."),
        "{}",
        gone.message
    );
    assert!(gone.panes.iter().all(|pane| pane.pixels.is_none()));
    assert_eq!(rig.session.compare_pictures().picture_bytes(), 0);
    assert!(!rig.area().get_has_first() && !rig.area().get_has_second());
    rig.unpictured("the changed file again", &[PictureInput::Step(-1)]);

    // The source is replaced after its encode: the pair is refused.
    write_y4m(&first, 6);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
    // Another workspace: the preview process of the comparison is let go.
    assert!(!rig.session.comparing_pictures());
    rig.dispatch(Intent::RowSelected(i32::try_from(first_row).unwrap_or(0)));
    rig.inputs.borrow_mut().push(Input::PairResult);
    rig.compared("the replaced source");
    assert_eq!(rig.global().get_state(), CompareState::Failed);
    assert_eq!(
        rig.global().get_message(),
        "Studio did not read first.y4m and first.ivf. The source changed after the encode. \
         Studio cannot verify it."
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-failed-light.ppm",
    );

    rig.inputs.borrow_mut().push(Input::Close);
    rig.settle("the closed comparison", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.global().get_state(), CompareState::Empty);
    assert_eq!(rig.session.compare().saved(), None);
    assert!(!rig.area().get_available());
    assert!(!rig.session.comparing_pictures());
    assert_eq!(rig.session.compare_position(), None);

    // A long stream: Compare and Jobs say how much of it is read, and
    // Close Comparison stops the read.
    let long = scratch.media("long.obu");
    fs::write(&long, LONG_UNIT.repeat(LONG_COPIES)).unwrap_or_else(|e| unreachable!("{e}"));
    rig.picks.extend([long, foreign]);
    rig.inputs
        .borrow_mut()
        .extend([Input::Pick(Side::A), Input::Pick(Side::B)]);
    rig.settle("the progress of the read", ANSWER_TIMEOUT, |s| {
        s.compare().progress().is_some()
    });
    assert_eq!(rig.global().get_state(), CompareState::Reading);
    let progress = rig.global().get_progress().to_string();
    assert!(
        progress.starts_with("Side A: ") && progress.ends_with(" read."),
        "{progress}"
    );
    let line = rig
        .session
        .jobs()
        .iter()
        .find(|job| matches!(job.work, Work::Compare(_)))
        .map(present::jobs::line);
    assert!(
        line.as_ref()
            .is_some_and(|line| line.detail.ends_with(&progress)
                && line.fraction.is_some_and(|share| share < 1.0)),
        "{line:?}"
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "compare-reading-dark-2x.ppm",
    );
    rig.inputs.borrow_mut().push(Input::Close);
    rig.settle("the stopped read", ANSWER_TIMEOUT, |s| !s.comparing());
    assert_eq!(rig.global().get_state(), CompareState::Empty);
    assert_eq!(rig.global().get_progress(), "");

    operating_points(&mut rig, &scratch);
    external_reference(&mut rig, &scratch, &first_ivf);
}

/// The reference import runs through the compiled Compare workspace and its normal worker routes.
#[allow(clippy::too_many_lines)]
fn external_reference(rig: &mut Rig, scratch: &Scratch, stream: &Path) {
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
    rig.picks.push_back(path.clone());
    rig.global().invoke_pick_reference();
    rig.settle("retry the cancelled reference", ANSWER_TIMEOUT, |_| true);
    rig.global().invoke_import_reference(true, 1, layout.into());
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
    assert_eq!(lines[1], "A = 74 (8 bits), output 2");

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
    assert_eq!(rig.session.compare().notice(), None);
    assert_eq!(
        rig.session().setup.basis,
        AlignmentBasis::AssumedOffset { offset: -1 }
    );
    rig.pictured(
        "replacement reference samples",
        &[PictureInput::Seek(2), PictureInput::Surface(1)],
    );
    let lines = rig.sample(17, 9);
    assert_eq!(lines[1], "A = 75 (8 bits), output 2");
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
    let submit = reference_draft_after_focus(rig, &invalid_layout);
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
        rig.session().alignment().map(|mapping| mapping.matched()),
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
    // Side A shows its reason from the same answer.
    let single = rig.pictured("side A alone", &[PictureInput::Show(Side::A)]);
    assert!(!single.showing_b && single.panes[0].label.contains(REASON));
    assert!(!rig.area().get_has_first());
    let wipe = rig.pictured("a wipe without side A", &[mode("Wipe")]);
    assert!(wipe.panes.iter().all(|pane| pane.pixels.is_none()));
    assert!(rig.area().get_first_label().contains(REASON));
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
    rig.session.compare_picked(Some(stream.to_path_buf()));
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert!(rig.session.comparing());
    assert_eq!(rig.global().get_state(), CompareState::Reading);
    assert_eq!(rig.global().get_stop_label(), "Stop Import");
    assert!(rig.global().get_pair_locked() && rig.global().get_reference_setup());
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

/// The accessible `property` of the control that has the keyboard focus.
fn focused(rig: &Rig, property: AccessibleStringProperty) -> Option<String> {
    WindowInner::from_pub(rig.window.window())
        .focus_item
        .borrow()
        .upgrade()
        .and_then(|item| item.accessible_string_property(property))
        .map(|text| text.to_string())
}

/// The accessible label of the control that has the keyboard focus.
fn focused_label(rig: &Rig) -> Option<String> {
    focused(rig, AccessibleStringProperty::Label)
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
    rig.session.compare_picked(Some(b));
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

/// Starts the read of `input` over a read pair with no reference setup open,
/// and stops it with the bottom stop control by keyboard. This control was
/// the place of defect B1: it closed the comparison.
fn stop_from_the_bottom_row(rig: &mut Rig, input: Input, label: &str, description: &str) {
    let ready = rig.session().clone();
    let saved = rig.session.compare().saved();
    assert!(rig.area().get_focus_viewer_available());
    let _ = rig.session.compare_input(input, Instant::now());
    studio_app::render_compare(&rig.window, rig.session.compare());
    rig.frame();
    assert!(rig.session.comparing());
    assert!(!rig.global().get_reference_setup());
    assert_eq!(rig.global().get_stop_label(), label);
    assert!(!rig.area().get_focus_viewer_available());
    // The engine answers wait until the rig settles: the read runs.
    let mut labels = Vec::new();
    for _ in 0..80 {
        rig.press(Key::Tab);
        labels.extend(focused_label(rig));
        if labels.last().map(String::as_str) == Some(label) {
            break;
        }
    }
    assert!(
        !labels.iter().any(|shown| shown == "Close Comparison"),
        "{labels:?}"
    );
    assert_eq!(focused_label(rig).as_deref(), Some(label), "{labels:?}");
    assert_eq!(
        focused(rig, AccessibleStringProperty::Description).as_deref(),
        Some(description)
    );
    rig.press(Key::Return);
    assert_eq!(rig.inputs.borrow().as_slice(), [Input::Stop]);
    rig.settle("the stopped read", ANSWER_TIMEOUT, |s| {
        !s.comparing() && s.compare().running().is_none()
    });
    assert_eq!(rig.session(), &ready);
    assert_eq!(rig.session.compare().saved(), saved);
    assert_eq!(rig.global().get_stop_label(), "");
    assert!(
        rig.global().get_notice().contains("You stopped"),
        "{}",
        rig.global().get_notice()
    );
    assert!(rig.area().get_focus_viewer_available());
    // The control that replaces the stop control has the focus.
    assert_eq!(focused_label(rig).as_deref(), Some("Close Comparison"));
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
        let read_candidate = matches!(route, Route::Compare(_))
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

/// Enters the raw layout and submits the form with the keyboard.
fn reference_draft_after_focus(rig: &Rig, layout: &str) -> Input {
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

/// The AV2 conformance stream of extended layers 3 and 7 (the fixture of the Analyze
/// layer tests) on both sides. Its default decodes both layers, whose
/// formats differ. The declared operating points are offered on each side;
/// global set 0, point 1 gives one layer, and the pair can be compared.
fn operating_points(rig: &mut Rig, scratch: &Scratch) {
    for name in ["layers-a.obu", "layers-b.obu"] {
        let path = scratch.media(name);
        fs::write(&path, LAYERED).unwrap_or_else(|e| unreachable!("{e}"));
        rig.picks.push_back(path);
    }
    rig.inputs
        .borrow_mut()
        .extend([Input::Pick(Side::A), Input::Pick(Side::B)]);
    rig.compared("the layered pair");
    let declared = [
        "Stream default",
        "Global scope · Set 0, point 0",
        "Global scope · Set 0, point 1",
        "Global scope · Set 1, point 0",
        "Extended layer 3 · Set 2, point 0",
    ];
    for side in [rig.global().get_a(), rig.global().get_b()] {
        let points: Vec<_> = side.points.iter().collect();
        assert_eq!(points, declared);
        assert!(side.can_choose_point);
    }
    assert_eq!(
        (rig.global().get_a_point(), rig.global().get_b_point()),
        (0, 0)
    );
    assert!(matches!(
        rig.session().compatibility(),
        Compatibility::Refused { .. }
    ));
    let before = rig.session().identity();

    // Keyboard only: Tab reaches the operating point of side A, then Choose
    // File of side B, then the operating point of side B. Down selects the
    // next point. The inputs are not sent to the session.
    let mut answers = Vec::new();
    for _ in 0..40 {
        rig.press(Key::Tab);
        rig.press(Key::DownArrow);
        answers.push(rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>());
    }
    let at = answers
        .iter()
        .position(|answer| *answer == [Input::OperatingPoint(Side::A, 1)])
        .unwrap_or_else(|| unreachable!("{answers:?}"));
    assert_eq!(answers.get(at + 1), Some(&Vec::new()), "Choose File");
    assert_eq!(
        answers.get(at + 2),
        Some(&vec![Input::OperatingPoint(Side::B, 1)])
    );
    // The window shows the selection of the session again.
    rig.settle("the unchanged pair", ANSWER_TIMEOUT, |_| true);
    assert_eq!(
        (rig.global().get_a_point(), rig.global().get_b_point()),
        (0, 0)
    );

    stop_from_the_bottom_row(
        rig,
        Input::OperatingPoint(Side::B, 2),
        "Stop Reading Operating Point",
        "Stop the read of side B layers-b.obu at the selected operating point. The comparison \
         stays as it is.",
    );
    for side in [Side::A, Side::B] {
        rig.inputs.borrow_mut().push(Input::OperatingPoint(side, 2));
        rig.compared("the selected operating point");
    }
    let session = rig.session().clone();
    let selected = studio_domain::layers::LayerDecodeSelection::OperatingPoint {
        scope: studio_domain::layers::LayerScope::Global,
        set: 0,
        point: 1,
    };
    assert_eq!(session.setup.b.selection, selected);
    assert_eq!((session.outputs(Side::A), session.outputs(Side::B)), (6, 6));
    assert!(
        matches!(session.compatibility(), Compatibility::Exact { .. }),
        "{:?}",
        session.compatibility()
    );
    assert_ne!(session.identity(), before);
    assert_eq!(
        (rig.global().get_a_point(), rig.global().get_b_point()),
        (2, 2)
    );
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "compare-operating-point-light.ppm",
    );
    rig.inputs.borrow_mut().push(Input::Close);
    rig.settle("the closed layered pair", ANSWER_TIMEOUT, |_| true);
}

/// The AV2 conformance fixture with global and local operating points.
const LAYERED: &[u8] =
    include_bytes!("../../studio-engine/tests/preview/fixtures/syn-msdo-ops-random-access.obu");

/// One Annex B stream of two intra pictures. Copies of it follow each other
/// as one valid stream, which takes several seconds to decode.
const LONG_UNIT: &[u8] =
    include_bytes!("../../studio-engine/tests/preview/fixtures/syn-2seq-crop-intra-64x64.obu");
const LONG_COPIES: usize = 200_000;

/// A real validation finding in Analyze, the way back from it, and back to
/// Compare: the comparison keeps its pair and its row, and nothing is read
/// again.
fn finding_and_back(rig: &mut Rig, scratch: &Scratch, row: studio_domain::compare::Position) {
    use studio_app::analysis::Input as Analyze;

    let window = rig.window.clone_strong();
    let analysis = window.global::<studio_app::Analysis>();
    let path = scratch.media("bad trailing bit.obu");
    fs::write(&path, [0x01, 0x08, 0x02, 0x08, 0x00]).unwrap_or_else(|e| unreachable!("{e}"));
    let session = rig.session.compare().saved();
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    let _ = rig.session.analysis_input(Analyze::Open(vec![path]));
    let settled = |rig: &mut Rig, what: &str, done: &dyn Fn(&Session) -> bool| {
        rig.settle(what, ANSWER_TIMEOUT, |s| done(s) && !s.analysis().waiting());
        studio_app::render_analysis(&rig.window, rig.session.analysis());
    };
    settled(rig, "the fixture", &|s| {
        s.analysis().shown().is_some_and(|d| d.summary().is_some())
    });
    let _ = rig.session.analysis_input(Analyze::RowClicked(0));
    settled(rig, "the first row", &|s| {
        s.analysis().shown().is_some_and(|d| d.selected().is_some())
    });
    let _ = rig.session.analysis_input(Analyze::Validate);
    let _ = rig.session.analysis_input(Analyze::EvidenceView(2));
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        settled(rig, "the findings", &|_| true);
        if !analysis.get_validation_running() && analysis.get_evidence_rows().row_count() > 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{}",
            analysis.get_findings_status()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        analysis.get_evidence_rows().row_count() > 0,
        "{}",
        analysis.get_findings_status()
    );
    let before = rig
        .session
        .analysis()
        .shown()
        .and_then(|d| d.selected())
        .map(|s| s.row.index);
    let _ = rig.session.analysis_input(Analyze::EvidencePick(0));
    settled(rig, "the finding", &|s| {
        s.analysis()
            .shown()
            .and_then(|d| d.selected())
            .map(|s| s.row.index)
            != before
    });
    let _ = rig.session.analysis_input(Analyze::Back);
    settled(rig, "the way back from the finding", &|s| {
        s.analysis()
            .shown()
            .and_then(|d| d.selected())
            .map(|s| s.row.index)
            == before
    });
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.pictured("the pair again", &[]);
    assert_eq!(
        rig.session.compare().saved(),
        session,
        "the pair was not read again"
    );
    assert!(!rig.session.comparing(), "nothing is read again");
    assert_eq!(rig.session.compare_position(), Some(row));
}
