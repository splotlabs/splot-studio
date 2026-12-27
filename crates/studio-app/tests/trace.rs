// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The encoder decision trace in the real compiled window, with the real
//! engine and real files: the capture is off by default, the Expert controls
//! set it, a real encode writes the trace file next to its output, the
//! summary shows what the trace holds, and Verify Trace attaches the file
//! only while it names the output, source and settings of the job.
//!
//! Runs headless on Slint's software renderer: one test function, because a
//! process has one Slint platform. The engine is looked up next to the app
//! binary; build it first (`cargo build -p studio-engine`). Set
//! `SPLOT_STUDIO_TEST_SNAPSHOTS` to a folder to keep renders of the states.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::journal;
use studio_app::queue::{Ending, ItemState};
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::trace::{Input, Verdict};
use studio_app::{AppWindow, DecisionTraces, JobView, Opening};
use studio_domain::protocol::BuildIdentity;
use studio_domain::trace::{
    TraceOutcome, TraceRefusal, TraceRequest, TraceStatus, TraceStop, sidecar_path,
};

/// Long enough for a debug-build encode of a tiny clip.
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 900);

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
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
        let dir = std::env::temp_dir().join(format!("studio-app-trace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["media", "data"] {
            fs::create_dir_all(dir.join(sub)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        Self(dir)
    }

    fn media(&self, name: &str) -> PathBuf {
        self.0.join("media").join(name)
    }

    fn journal(&self) -> PathBuf {
        self.0.join("data").join(journal::FILE_NAME)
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

/// The window, the session behind it and the inputs the window sent.
struct Rig {
    platform: Rc<MinimalSoftwareWindow>,
    window: AppWindow,
    session: Session,
    rx: Receiver<(Route, Delivery)>,
    inputs: Rc<RefCell<Vec<Input>>>,
}

impl Rig {
    fn open(platform: &Rc<MinimalSoftwareWindow>, window: &AppWindow, scratch: &Scratch) -> Self {
        let (tx, rx) = mpsc::channel();
        let post = Arc::new(move |route, delivery| {
            let _ = tx.send((route, delivery));
        });
        let writer = journal::Writer::spawn(scratch.journal(), |_| {})
            .unwrap_or_else(|e| unreachable!("{e}"));
        let state = AppState::new(scratch.startup());
        let session = Session::new(state, Ok(engine()), post, Some(writer));
        let inputs: Rc<RefCell<Vec<Input>>> = Rc::default();
        studio_app::bind_trace(window, {
            let inputs = inputs.clone();
            move |input| inputs.borrow_mut().push(input)
        });
        let mut rig = Self {
            platform: platform.clone(),
            window: window.clone_strong(),
            session,
            rx,
            inputs,
        };
        let client = BuildIdentity {
            name: "studio-app-trace-test".into(),
            version: "0".into(),
        };
        rig.session.start_hello(client, Instant::now());
        rig.settle("the engine answered", ANSWER_TIMEOUT, |s| {
            s.state().capabilities().is_some()
        });
        rig
    }

    /// Hands the window's inputs to the session and delivers the engine's
    /// answers until `done` holds. Then redraws.
    fn settle(&mut self, what: &str, timeout: Duration, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            let inputs: Vec<Input> = self.inputs.borrow_mut().drain(..).collect();
            for input in inputs {
                self.session.trace_input(input, Instant::now());
            }
            while let Ok((route, delivery)) = self.rx.try_recv() {
                self.session.deliver(route, delivery, Instant::now());
            }
            if done(&self.session) && self.inputs.borrow().is_empty() {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "waiting for {what}");
            if let Ok((route, delivery)) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.session.deliver(route, delivery, Instant::now());
            }
        }
        studio_app::render(&self.window, self.session.state(), Instant::now());
        studio_app::render_trace(&self.window, self.session.state(), self.session.trace());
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

    fn global(&self) -> DecisionTraces<'_> {
        self.window.global::<DecisionTraces>()
    }

    fn fact(&self, label: &str) -> String {
        self.global()
            .get_facts()
            .iter()
            .find(|fact| fact.label == label)
            .map_or_default(|fact| fact.value.to_string())
    }

    fn field(&self, id: &str) -> String {
        self.global()
            .get_fields()
            .iter()
            .find(|field| field.id == id)
            .map_or_default(|field| field.text.to_string())
    }

    /// Presses Verify Trace and waits for the answer of the engine.
    fn verify(&mut self, what: &str) -> Verdict {
        assert!(self.global().get_can_verify(), "{what}");
        self.global().invoke_verify();
        self.settle(what, ANSWER_TIMEOUT, |s| {
            let item = s.state().trace_outcome().map(|(item, _)| item);
            item.and_then(|item| s.trace().verdict(item))
                .is_some_and(|verdict| *verdict != Verdict::Checking)
        });
        let (item, _) = self
            .session
            .state()
            .trace_outcome()
            .unwrap_or_else(|| unreachable!("{what}"));
        self.session
            .trace()
            .verdict(item)
            .cloned()
            .unwrap_or_else(|| unreachable!("{what}"))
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
        native.set_size(slint::LogicalSize::new(960.0, 1100.0));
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
fn a_real_encode_writes_a_trace_that_the_window_shows_and_verifies() {
    let scratch = Scratch::new();
    let (plain, traced) = (scratch.media("plain.y4m"), scratch.media("traced.y4m"));
    write_y4m(&plain, 3);
    write_y4m(&traced, 3);

    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(platform.clone())))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    // The capture is off by default: a plain encode has no trace file.
    let mut rig = Rig::open(&platform, &window, &scratch);
    rig.dispatch(Intent::PresetEdited(10));
    rig.dispatch(Intent::CrfEdited(40));
    assert!(!rig.global().get_enabled());
    assert_eq!(rig.session.state().visible_trace(), None);
    let plain_row = rig.convert(&plain);
    let plain_ivf = scratch.media("plain.ivf");
    assert!(plain_ivf.is_file() && !sidecar_path(&plain_ivf).exists());
    assert_eq!(window.get_job_view(), JobView::Completed);
    assert!(!rig.global().get_shown());
    let plain_job = rig.session.state().items()[plain_row]
        .attempt()
        .map_or_else(|| unreachable!(), |attempt| attempt.job.clone());
    assert_eq!(plain_job.trace, None);

    // A finished file shows its own request. The next file takes a new one.
    rig.dispatch(Intent::FilesOpened(vec![traced.clone()]));
    // The Expert controls. A refused edit keeps the value and says why.
    window.set_advanced_open(true);
    window.set_advanced_expert_enabled(true);
    rig.global().invoke_toggle(true);
    rig.settle("the capture is on", ANSWER_TIMEOUT, |s| {
        s.state().visible_trace().is_some()
    });
    assert!(rig.global().get_enabled() && !rig.global().get_locked());
    assert_eq!(
        rig.session.state().visible_trace(),
        Some(TraceRequest::default())
    );
    assert_eq!(
        (rig.field("first_frame"), rig.field("frame_count")),
        ("1".into(), "1".into())
    );
    rig.global()
        .invoke_edit("frame_count".into(), "none".into());
    rig.settle("the refused edit", ANSWER_TIMEOUT, |_| true);
    assert_eq!(
        rig.global().get_error(),
        "Enter the number of frames: 1 or more."
    );
    assert_eq!(rig.field("frame_count"), "1");
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "trace-setup-light.ppm",
    );
    rig.global().invoke_edit("frame_count".into(), "2".into());
    rig.global().invoke_edit("max_events".into(), "40".into());
    rig.global()
        .invoke_set_kind("partition_trials".into(), false);
    rig.settle("the edits", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.global().get_error(), "");
    assert!(!rig.global().get_partition_trials() && rig.global().get_mode_trials());
    let mut request = TraceRequest {
        frame_count: 2,
        max_events: 40,
        ..TraceRequest::default()
    };
    request.kinds.partition_trials = false;
    assert_eq!(rig.session.state().visible_trace(), Some(request));

    // Keyboard only, from the last control back: Choose of the output file,
    // the three event kinds, the five values and the capture switch.
    let kind = |id: &str, on| Input::Kind { id: id.into(), on };
    assert_eq!(rig.back(" "), []);
    assert_eq!(rig.back(" "), [kind("committed_blocks", false)]);
    assert_eq!(rig.back(" "), [kind("mode_trials", false)]);
    assert_eq!(rig.back(" "), [kind("partition_trials", true)]);
    for (id, text) in [
        ("max_mib", "4"),
        ("max_events", "40"),
        ("region", ""),
        ("frame_count", "2"),
        ("first_frame", "1"),
    ] {
        let edit = Input::Edit {
            id: id.into(),
            text: text.into(),
        };
        assert_eq!(rig.back(Key::Return), [edit]);
    }
    assert_eq!(rig.back(" "), [Input::Toggle(false)]);
    // The probes were not sent to the session: the draft is unchanged.
    rig.settle("the keyboard probes", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.session.state().visible_trace(), Some(request));
    assert!(rig.global().get_enabled() && rig.global().get_committed_blocks());

    // A real encode with the capture on. The settings are those of the
    // plain encode: the output has the same bytes.
    rig.dispatch(Intent::TraceEdited(Some(request)));
    let row = rig.convert(&traced);
    let ivf = scratch.media("traced.ivf");
    let sidecar = sidecar_path(&ivf);
    assert!(ivf.is_file() && sidecar.is_file());
    assert_eq!(fs::read(&ivf).ok(), fs::read(&plain_ivf).ok());
    let item = rig.session.state().items()[row].clone();
    let job = item.attempt().map(|attempt| attempt.job.clone());
    let job = job.unwrap_or_else(|| unreachable!());
    assert_eq!(job.trace.as_deref(), Some(&request));
    assert_eq!(job.settings, plain_job.settings);
    let Some(Ending::Completed(report)) = item.ending() else {
        unreachable!("{:?}", item.ending())
    };
    let Some(TraceOutcome::Written { summary }) = &report.trace else {
        unreachable!("{:?}", report.trace)
    };
    assert_eq!(summary.status, TraceStatus::Partial(TraceStop::Budget));
    assert_eq!(summary.counts.events(), 40);
    assert_eq!(summary.bytes, fs::metadata(&sidecar).map_or(0, |m| m.len()));

    // The summary of the selected converted file.
    rig.dispatch(Intent::RowSelected(i32::try_from(row).unwrap_or(0)));
    rig.settle("the selected row", ANSWER_TIMEOUT, |_| true);
    let global = rig.global();
    assert!(global.get_shown() && global.get_can_verify());
    assert!(
        global
            .get_status()
            .starts_with("Partial. A limit stopped the capture.")
    );
    assert!(global.get_status_problem());
    assert_eq!(global.get_verdict(), "");
    assert_eq!(rig.fact("Scope"), "Input frames 1 to 2. Whole picture.");
    assert_eq!(rig.fact("Limits"), "40 events, 4 MiB of event memory");
    assert!(
        rig.fact("Events")
            .starts_with("40: 1 frame coding (0 replaced), ")
    );
    assert!(
        rig.fact("Events")
            .contains("partition trials not requested")
    );
    assert!(
        rig.fact("Not recorded")
            .contains("events of the traced frames")
    );
    assert!(
        rig.fact("Trace file")
            .starts_with("traced.ivf.splot-trace · ")
    );
    assert!(rig.fact("Output").contains(&summary.output.sha256));
    assert!(rig.fact("Identity").ends_with("Trace schema 3"));
    assert!(summary.record_digest.is_some());
    // The selected job shows its own capture, and it cannot be edited.
    assert!(global.get_enabled() && global.get_locked());
    assert_eq!(rig.field("max_events"), "40");

    // The plain encode has no trace to show.
    rig.dispatch(Intent::RowSelected(i32::try_from(plain_row).unwrap_or(0)));
    rig.settle("the plain row", ANSWER_TIMEOUT, |_| true);
    assert!(!rig.global().get_shown() && !rig.global().get_enabled());

    // One file: the summary is in the result of the file.
    rig.dispatch(Intent::RemoveRequested(
        i32::try_from(plain_row).unwrap_or(0),
    ));
    rig.settle("the one file", ANSWER_TIMEOUT, |_| true);
    let row = 0;
    assert_eq!(window.get_job_view(), JobView::Completed);
    assert!(rig.global().get_shown() && rig.global().get_can_verify());
    window.set_advanced_open(false);
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "trace-result-light.ppm",
    );

    // Verify Trace is a keyboard stop of the window.
    assert!((0..40).any(|_| rig.back(Key::Return) == [Input::Verify]));

    // Verify Trace reads the files again.
    assert!(matches!(rig.verify("the check"), Verdict::Attached(read) if read == *summary));
    assert!(rig.global().get_verdict().starts_with("Verified."));
    assert!(!rig.global().get_verdict_problem());
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "trace-verified-dark-2x.ppm",
    );

    // A changed trace file, another output and a changed source are refused.
    let good = fs::read(&sidecar).unwrap_or_else(|e| unreachable!("{e}"));
    let mut damaged = good.clone();
    let last = damaged.len() - 40;
    damaged[last] ^= 1;
    fs::write(&sidecar, &damaged).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(matches!(
        rig.verify("the damaged trace"),
        Verdict::Refused(TraceRefusal::Corrupt { .. })
    ));
    assert!(rig.global().get_verdict().starts_with("Not attached. "));
    assert!(rig.global().get_verdict_problem() && rig.global().get_can_verify());
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "trace-refused-light.ppm",
    );
    fs::write(&sidecar, &good).unwrap_or_else(|e| unreachable!("{e}"));
    let output = fs::read(&ivf).unwrap_or_else(|e| unreachable!("{e}"));
    let mut other = output.clone();
    let last = other.len() - 1;
    other[last] ^= 1;
    fs::write(&ivf, &other).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        rig.verify("another output"),
        Verdict::Refused(TraceRefusal::WrongOutput)
    );
    fs::write(&ivf, &output).unwrap_or_else(|e| unreachable!("{e}"));

    // After a restart the journal gives the capture request and the summary
    // back. The check is not remembered: Studio reads the files again.
    rig.session
        .shutdown()
        .unwrap_or_else(|e| unreachable!("{e}"));
    drop(rig);
    let text = fs::read_to_string(scratch.journal()).unwrap_or_else(|e| unreachable!("{e}"));
    let text: String = text.split_whitespace().collect();
    assert!(text.starts_with(r#"{"version":22,"#));
    assert!(text.contains(r#""trace":{"first_frame":0,"frame_count":2,"#));
    assert!(text.contains(r#""trace":{"outcome":"written","#));
    let mut rig = Rig::open(&platform, &window, &scratch);
    assert_eq!(rig.session.state().visible_trace(), Some(request));
    assert_eq!(rig.session.state().items().len(), row + 1);
    rig.settle("the restored file", ANSWER_TIMEOUT, |_| true);
    assert!(rig.global().get_shown());
    assert_eq!(rig.global().get_verdict(), "");
    assert_eq!(rig.fact("Limits"), "40 events, 4 MiB of event memory");
    assert!(matches!(
        rig.verify("the restored trace"),
        Verdict::Attached(_)
    ));
    write_y4m(&traced, 4);
    assert_eq!(
        rig.verify("a changed source"),
        Verdict::Refused(TraceRefusal::WrongSource)
    );
    assert!(rig.global().get_verdict().contains("the source changed"));
    // The capture is off for the next file: the draft is not remembered.
    rig.dispatch(Intent::ResetRequested);
    assert_eq!(rig.session.state().visible_trace(), None);

    rig.session
        .shutdown()
        .unwrap_or_else(|e| unreachable!("{e}"));
}
