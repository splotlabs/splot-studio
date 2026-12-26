// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Encoder Decisions inspector in the real compiled window, with the
//! real engine and real traces: a verified trace opens from Encode, its
//! lists answer the keyboard, a decoded block of Analyze leads to its
//! recorded decisions and back to its bytes, a decision is bookmarked,
//! copied and exported as text, both depths explain a decoded block, a
//! partial or untraced capture says what it lacks, and the stop of the
//! process that holds the trace leaves a clear state.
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
use slint::platform::{Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleRole, AccessibleStringProperty, ItemRc, WindowInner,
};
use slint::{
    ComponentHandle, LogicalPosition, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
};
use studio_app::analysis::{BlockOverlayInput, Input as AnalysisInput};
use studio_app::decisions::{Input, List};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::investigation::{Input as InvestigationInput, Target};
use studio_app::preview::{Input as PreviewInput, StageState};
use studio_app::queue::ItemState;
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::trace::{Input as TraceInput, Verdict};
use studio_app::{EncoderDecisions, Opening};
use studio_domain::preview::PictureBox;
use studio_domain::protocol::BuildIdentity;
use studio_domain::trace::record::TraceEvent;
use studio_domain::trace::{MAX_TRACE_BYTES, MAX_TRACE_EVENTS, TraceRefusal, TraceRequest};

/// Long enough for a debug-build encode of a tiny clip.
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
const SIZE: (u32, u32) = (1100, 900);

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

/// The engine behind a script that writes the process ID of each inspect
/// process to `<launcher>.pid`, so the test can stop that process.
#[cfg(unix)]
fn inspect_pid_launcher(scratch: &Scratch) -> PathBuf {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let launcher = scratch.0.join("launch");
    symlink(engine(), scratch.0.join("engine")).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(
        &launcher,
        "#!/bin/sh\nif [ \"$1\" = inspect ]; then printf '%s' \"$$\" > \"$0.pid\"; fi\nexec \"${0%/*}/engine\" \"$@\"\n",
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o700))
        .unwrap_or_else(|e| unreachable!("{e}"));
    launcher
}

/// A fresh directory, removed afterwards: `media/` and the app's `data/`.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("studio-app-decisions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["media", "data"] {
            fs::create_dir_all(dir.join(sub)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        Self(dir)
    }

    fn media(&self, name: &str) -> PathBuf {
        self.0.join("media").join(name)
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
    write_y4m_depth(path, frames, 8);
}

/// [`write_y4m`] at 8 or 10 bits. A 10-bit sample is two bytes, little-endian.
fn write_y4m_depth(path: &Path, frames: usize, depth: u8) {
    let (width, height) = (64_usize, 36_usize);
    let color = if depth == 10 { "C420p10" } else { "C420jpeg" };
    let mut bytes = format!("YUV4MPEG2 W{width} H{height} F25:1 Ip A1:1 {color}\n").into_bytes();
    let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
    for f in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        for (w, h, offset) in [(width, height, 0), (cw, ch, 60), (cw, ch, 130)] {
            for y in 0..h {
                for x in 0..w {
                    let value = (x * 7 + y * 3 + f * 5 + offset) % 256;
                    if depth == 10 {
                        let value = u16::try_from(value * 4 + x % 4).unwrap_or(0);
                        bytes.extend_from_slice(&value.to_le_bytes());
                    } else {
                        bytes.push(u8::try_from(value).unwrap_or(0));
                    }
                }
            }
        }
    }
    fs::write(path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
}

/// The window, the session behind it and the inputs the window sent.
struct Rig {
    platform: Rc<MinimalSoftwareWindow>,
    window: AppWindowHandle,
    session: Session,
    rx: Receiver<(Route, Delivery)>,
    inputs: Rc<RefCell<Vec<Input>>>,
    traces: Rc<RefCell<Vec<TraceInput>>>,
}

type AppWindowHandle = studio_app::AppWindow;

impl Rig {
    fn open(
        platform: &Rc<MinimalSoftwareWindow>,
        window: &AppWindowHandle,
        scratch: &Scratch,
        engine: PathBuf,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let post = Arc::new(move |route, delivery| {
            let _ = tx.send((route, delivery));
        });
        let state = AppState::new(scratch.startup());
        let session = Session::new(state, Ok(engine), post, None);
        let inputs: Rc<RefCell<Vec<Input>>> = Rc::default();
        studio_app::bind_decisions(window, {
            let inputs = inputs.clone();
            move |input| inputs.borrow_mut().push(input)
        });
        let traces: Rc<RefCell<Vec<TraceInput>>> = Rc::default();
        studio_app::bind_trace(window, {
            let traces = traces.clone();
            move |input| traces.borrow_mut().push(input)
        });
        let mut rig = Self {
            platform: platform.clone(),
            window: window.clone_strong(),
            session,
            rx,
            inputs,
            traces,
        };
        let client = BuildIdentity {
            name: "studio-app-decisions-test".into(),
            version: "0".into(),
        };
        rig.session.start_hello(client, Instant::now());
        rig.settle("the engine answered", |s| {
            s.state().capabilities().is_some()
        });
        rig
    }

    /// Hands the window's inputs to the session and delivers the engine's
    /// answers until `done` holds and no read waits. Then redraws.
    fn settle(&mut self, what: &str, done: impl Fn(&Session) -> bool) {
        self.settle_for(what, ANSWER_TIMEOUT, done);
    }

    fn settle_for(&mut self, what: &str, timeout: Duration, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            let inputs: Vec<Input> = self.inputs.borrow_mut().drain(..).collect();
            for input in inputs {
                self.session.decisions_input(input, Instant::now());
            }
            let traces: Vec<TraceInput> = self.traces.borrow_mut().drain(..).collect();
            for input in traces {
                self.session.trace_input(input, Instant::now());
            }
            while let Ok((route, delivery)) = self.rx.try_recv() {
                self.session.deliver(route, delivery, Instant::now());
            }
            if done(&self.session)
                && !self.session.decisions().busy()
                && !self.session.analysis().waiting()
                && self.inputs.borrow().is_empty()
                && self.traces.borrow().is_empty()
            {
                self.draw();
                // The lists report the rows that fit before the next frame.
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
        studio_app::render_trace(&self.window, self.session.state(), self.session.trace());
        studio_app::render_analysis(&self.window, self.session.analysis());
        studio_app::render_decisions(&self.window, &self.session);
        studio_app::render_investigation(&self.window, &self.session);
    }

    /// Dispatches `intent`, then delivers worker answers while a destination
    /// check is awaited, as the window goes on between frames.
    fn dispatch(&mut self, intent: Intent) {
        self.session.dispatch(intent, Instant::now());
        self.settle("the destination check", |s| {
            !s.state().checks_destinations()
        });
    }

    /// Converts `source` with `request` and selects its row.
    fn convert(&mut self, source: &Path, request: TraceRequest) -> usize {
        self.dispatch(Intent::FilesOpened(vec![source.to_path_buf()]));
        self.settle("the file read", |s| {
            s.state()
                .items()
                .iter()
                .all(|i| i.state() != ItemState::Probing)
        });
        // The capture of a waiting file can be edited. A converted file shows its own.
        let row = self.session.state().items().len() - 1;
        self.dispatch(Intent::RowSelected(i32::try_from(row).unwrap_or(0)));
        self.dispatch(Intent::TraceEdited(Some(request)));
        assert_eq!(self.session.state().visible_trace(), Some(request));
        self.dispatch(Intent::ConvertRequested);
        self.settle_for("the encode", JOB_TIMEOUT, |s| !s.state().running());
        let row = self.session.state().items().len() - 1;
        assert_eq!(
            self.session.state().items()[row].state(),
            ItemState::Completed
        );
        self.dispatch(Intent::RowSelected(i32::try_from(row).unwrap_or(0)));
        self.settle("the selected row", |_| true);
        row
    }

    /// Presses Verify Trace and waits for the answer.
    fn verify(&mut self, what: &str) -> Verdict {
        self.window
            .global::<studio_app::DecisionTraces>()
            .invoke_verify();
        self.settle(what, |s| {
            s.trace()
                .last_verdict()
                .is_some_and(|verdict| *verdict != Verdict::Checking)
        });
        self.session
            .trace()
            .last_verdict()
            .cloned()
            .unwrap_or_else(|| unreachable!("{what}"))
    }

    fn global(&self) -> EncoderDecisions<'_> {
        self.window.global::<EncoderDecisions>()
    }

    fn fact(facts: &slint::ModelRc<studio_app::DecisionFact>, label: &str) -> String {
        facts
            .iter()
            .find(|fact| fact.label == label)
            .map_or_default(|fact| fact.value.to_string())
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn chord(&self, modifier: Key, key: &str) {
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: modifier.into(),
        });
        self.press(key);
        window.dispatch_event(WindowEvent::KeyReleased {
            text: modifier.into(),
        });
    }

    /// Presses `key` and returns what the window sent, without sending it.
    fn probe(&self, key: impl Into<SharedString>) -> Vec<Input> {
        // The last frame can have changed the rows that fit.
        self.inputs
            .borrow_mut()
            .retain(|input| !matches!(input, Input::View(..)));
        self.press(key);
        self.inputs.borrow_mut().drain(..).collect()
    }

    /// Opens the selected converted file in Analyze, shows its first picture
    /// with the partition overlay, and picks the block at `point`.
    fn pick_block(&mut self, point: (i32, i32)) {
        while self.session.analysis().shown().is_some() {
            self.session.analysis_input(AnalysisInput::Close);
        }
        self.session.analyze_result(Instant::now());
        self.settle("the output read to its end", |s| {
            s.analysis()
                .shown()
                .is_some_and(|doc| doc.digest().is_some())
        });
        self.session.preview_input(PreviewInput::Resized {
            stage: PictureBox::clamped(128, 72),
            thumb: PictureBox::clamped(64, 36),
        });
        self.settle("the paused picture", |s| {
            s.preview().view().state == StageState::Picture && s.preview().view().viewer.can_sample
        });
        self.session.block_overlay_input(BlockOverlayInput::Mode(1));
        self.settle("the partition map", |s| {
            s.preview().view().viewer.can_sample
        });
        self.session.block_overlay_input(BlockOverlayInput::Pick {
            x: point.0,
            y: point.1,
            width: 128,
            height: 72,
        });
        self.settle("the picked block", |_| true);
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
        native.set_size(slint::LogicalSize::new(1100.0, 900.0));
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

// These checks need several candidates with recorded mode costs.
fn enable_mode_trials(rig: &mut Rig) {
    let mut settings = rig.session.state().option_request().clone();
    settings.values = serde_json::from_str(include_str!(
        "../../studio-engine/tests/inspect/fixtures/c14-trace-still.json"
    ))
    .unwrap_or_else(|e| unreachable!("{e}"));
    rig.dispatch(Intent::ReplaceOptions(settings));
}

fn whole_frames(frame_count: u64) -> TraceRequest {
    TraceRequest {
        frame_count,
        max_events: MAX_TRACE_EVENTS,
        max_bytes: MAX_TRACE_BYTES,
        ..TraceRequest::default()
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn real_traces_explain_decoded_blocks_in_the_running_window() {
    let scratch = Scratch::new();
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
    #[cfg(unix)]
    let launcher = inspect_pid_launcher(&scratch);
    #[cfg(unix)]
    let mut rig = Rig::open(&platform, &window, &scratch, launcher.clone());
    #[cfg(not(unix))]
    let mut rig = Rig::open(&platform, &window, &scratch, engine());
    rig.dispatch(Intent::PresetEdited(10));
    rig.dispatch(Intent::CrfEdited(40));
    enable_mode_trials(&mut rig);

    // A complete trace of both frames of a real encode.
    let source = scratch.media("clip.y4m");
    write_y4m(&source, 2);
    rig.convert(&source, whole_frames(2));
    assert!(!rig.global().get_can_open(), "no trace is verified yet");
    assert!(matches!(rig.verify("the check"), Verdict::Attached(_)));
    assert!(rig.global().get_can_open());

    // Explore Decisions opens the inspector at the first coding.
    rig.global().invoke_open();
    rig.settle("the first lists", |s| s.decisions().events.total.is_some());
    let global = rig.global();
    assert!(global.get_shown() && global.get_attached());
    assert_eq!(global.get_title(), "Encoder Decisions · clip.ivf");
    assert!(
        global.get_status().starts_with("Complete."),
        "{}",
        global.get_status()
    );
    assert_eq!(global.get_codings().position, "Row 1 of 2");
    let first = global.get_codings().rows.row_data(0);
    assert!(first.is_some_and(|row| row.label == "Input frame 1 · coding 1 · attempt 0"));
    assert!(global.get_superblocks().total > 0 && global.get_events().total > 0);
    let coding = global.get_coding_facts();
    assert!(
        Rig::fact(&coding, "Measured bits").ends_with("bits: the measured size of this coding")
    );
    assert!(Rig::fact(&coding, "Outcome").contains("Output bytes "));
    assert!(Rig::fact(&global.get_superblock_facts(), "λ").contains("(Q16 "));
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "decisions-light.ppm",
    );

    // The keyboard: the focus starts in the coding list. Down moves its
    // selection, Tab goes to the next list, Escape closes the inspector.
    assert_eq!(rig.probe(Key::DownArrow), [Input::Move(List::Codings, 1)]);
    rig.press(Key::Tab);
    assert_eq!(
        rig.probe(Key::End),
        [Input::Move(List::Superblocks, i64::from(i32::MAX))]
    );
    let mut stops = 0;
    while !rig
        .probe(Key::DownArrow)
        .contains(&Input::Move(List::Events, 1))
    {
        rig.press(Key::Tab);
        stops += 1;
        assert!(stops < 12, "the event list is a Tab stop");
    }
    assert_eq!(rig.probe(Key::Escape), [Input::Close]);

    // A filter hides rows. It changes no other list and no recorded outcome.
    let events = rig.global().get_events().total;
    let codings = rig.global().get_codings().total;
    rig.global()
        .invoke_set_kind("partition_trials".into(), false);
    rig.global().invoke_set_kind("committed".into(), false);
    rig.settle("the mode trials", |_| true);
    let modes = rig.global().get_events().total;
    assert!(modes > 0 && modes < events, "{modes} of {events}");
    assert_eq!(rig.global().get_codings().total, codings);
    let event = rig.global().get_event_facts();
    assert!(Rig::fact(&event, "Event").starts_with("Mode trial"));
    assert!(Rig::fact(&event, "Rate").contains("estimated by the search. Not measured."));
    assert!(Rig::fact(&event, "Compare with").contains("costs are not comparable."));
    assert!(Rig::fact(&event, "Cost").contains("distortion × 2^24 + λ × rate"));
    rig.global()
        .invoke_set_kind("partition_trials".into(), true);
    rig.global().invoke_set_kind("committed".into(), true);
    rig.settle("all kinds", |_| true);
    assert_eq!(rig.global().get_events().total, events);
    rig.global().invoke_close();
    rig.settle("the closed inspector", |s| !s.decisions().is_open());
    assert!(!rig.global().get_shown());

    // Analyze: a decoded block leads to its committed node.
    rig.pick_block((20, 20));
    let (coded_offset, block) = rig
        .session
        .analysis()
        .selected_block()
        .unwrap_or_else(|| unreachable!("a picked block"));
    assert!(rig.global().get_block_selected() && rig.global().get_can_explain());
    let before = rig
        .session
        .analysis()
        .shown()
        .and_then(studio_app::analysis::Document::place);
    rig.global().invoke_explain();
    rig.settle("the decisions of the block", |s| {
        s.decisions().located().is_some() && s.decisions().events.total.is_some()
    });
    let location = *rig
        .session
        .decisions()
        .located()
        .unwrap_or_else(|| unreachable!());
    assert_eq!(
        (location.coded_offset, location.block),
        (coded_offset, block)
    );
    let coding = location.coding.unwrap_or_else(|| unreachable!("no coding"));
    assert!(
        coding
            .bytes
            .is_some_and(|bytes| bytes.contains(coded_offset))
    );
    assert!(location.committed.is_some(), "{location:?}");
    assert!(
        rig.global()
            .get_located()
            .contains("has its committed node")
    );
    assert!(rig.global().get_only_node());
    let selected = rig.session.decisions().events.current().copied();
    assert!(
        matches!(selected, Some(row) if Some(row.index) == location.committed
            && matches!(row.event, TraceEvent::Committed(node) if node.block == block)),
        "{selected:?}"
    );
    assert!(Rig::fact(&rig.global().get_event_facts(), "Decoder").contains("same identity"));
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "decisions-block-dark-2x.ppm",
    );

    // A bookmark keeps the place, and an export explains it with names only.
    rig.global().invoke_bookmark();
    rig.settle("the bookmark", |_| true);
    let marks = &rig.session.investigation().record().bookmarks;
    let Some(mark) = marks.last() else {
        unreachable!("no bookmark");
    };
    let place = rig.session.decisions().place();
    assert_eq!(mark.target.decision(), place);
    assert!(matches!(mark.target, Target::Decision { .. }));
    let text = rig
        .session
        .decisions_explanation("test")
        .unwrap_or_else(|| unreachable!("an explanation"));
    assert!(text.contains("Output: clip.ivf") && text.contains("Not recorded"));
    assert!(
        !text.contains(&scratch.0.to_string_lossy().into_owned()),
        "{text}"
    );
    copy_and_export(&mut rig, &scratch, &clipboard);

    // Show Bytes selects the first byte of the coding in Analyze, and Back
    // returns to the earlier selection there.
    rig.global().invoke_show_bytes();
    rig.settle("the coding bytes", |s| !s.decisions().is_open());
    let bytes = coding.bytes.unwrap_or_else(|| unreachable!());
    let shown = rig
        .session
        .analysis()
        .shown()
        .and_then(studio_app::analysis::Document::place);
    assert!(
        shown
            .as_ref()
            .is_some_and(|place| place.offset <= bytes.offset),
        "{shown:?}"
    );
    rig.session.analysis_input(AnalysisInput::Back);
    rig.settle("the earlier selection", |_| true);
    assert_eq!(
        rig.session
            .analysis()
            .shown()
            .and_then(studio_app::analysis::Document::place),
        before
    );

    // Go to the bookmark opens the inspector at its place again.
    let index = rig.session.investigation().record().bookmarks.len() - 1;
    rig.session
        .investigation_input(InvestigationInput::Go(index), Instant::now());
    rig.settle("the bookmarked place", |s| {
        s.decisions().events.total.is_some()
    });
    assert_eq!(rig.session.decisions().place(), place);

    // A changed output: the check refuses it, and the trace is no longer
    // evidence. The bookmark says so. Analyze lets the file go first: Windows
    // does not write a file that another process has open.
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(AnalysisInput::Close);
    }
    let output = scratch.media("clip.ivf");
    // Close releases the file asynchronously. Wait for the readers' handles.
    rig.settle("the released output", |s| {
        s.analysis().documents().is_empty() && fs::File::options().write(true).open(&output).is_ok()
    });
    let good = fs::read(&output).unwrap_or_else(|e| unreachable!("{e}"));
    let mut other = good.clone();
    let last = other.len() - 1;
    other[last] ^= 1;
    fs::write(&output, &other).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        rig.verify("another output"),
        Verdict::Refused(TraceRefusal::WrongOutput)
    );
    assert!(rig.session.decisions().attached().is_none());
    assert!(!rig.global().get_can_open() && !rig.global().get_attached());
    fs::write(&output, &good).unwrap_or_else(|e| unreachable!("{e}"));

    // A partial trace says that it stopped, and where.
    let partial = scratch.media("partial.y4m");
    write_y4m(&partial, 2);
    rig.convert(
        &partial,
        TraceRequest {
            max_events: 200,
            ..whole_frames(2)
        },
    );
    assert!(matches!(
        rig.verify("the partial check"),
        Verdict::Attached(_)
    ));
    rig.global().invoke_open();
    rig.settle("the partial lists", |s| {
        s.decisions().codings.total.is_some()
    });
    assert!(
        rig.global()
            .get_status()
            .starts_with("Partial. The capture stopped.")
    );
    assert!(rig.global().get_status_problem());
    assert_eq!(rig.global().get_codings().position, "Row 1 of 1");
    assert!(
        Rig::fact(&rig.global().get_coding_facts(), "Events")
            .contains("The capture stopped in this coding.")
    );
    rig.global().invoke_close();

    explain_ten_bit(&mut rig, &scratch);

    // A frame outside the traced frames has no decision. Explain checks the
    // trace of the converted file first, then says what is missing.
    // Three frames: its output differs from the outputs of the other traces.
    let late = scratch.media("late.y4m");
    write_y4m(&late, 3);
    rig.convert(
        &late,
        TraceRequest {
            first_frame: 1,
            ..whole_frames(1)
        },
    );
    let late_item = rig.session.state().trace_outcome().map(|(item, _)| item);
    rig.pick_block((20, 20));
    assert_ne!(
        rig.session.decisions().attached().map(|a| a.item),
        late_item
    );
    assert!(
        rig.global().get_can_explain(),
        "{}",
        rig.global().get_explain_hint()
    );
    rig.global().invoke_explain();
    rig.settle("the check and the decisions", |s| {
        s.decisions().located().is_some()
    });
    assert_eq!(
        rig.session.decisions().attached().map(|a| a.item),
        late_item
    );
    let location = rig
        .session
        .decisions()
        .located()
        .copied()
        .unwrap_or_else(|| unreachable!());
    assert_eq!((location.coding, location.committed), (None, None));
    assert!(
        rig.global()
            .get_located()
            .contains("no committed coding of the trace holds")
    );
    assert!(rig.global().get_located_problem());
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "decisions-untraced-light.ppm",
    );

    #[cfg(unix)]
    stop_the_trace_process(&mut rig, &launcher);
    check_header_close_icon_and_focus_restoration(&mut rig);
    let _ = rig.session.shutdown();
    drop(rig);
    let mut fast = Rig::open(&platform, &window, &scratch, engine());
    explain_estimated_trials(&mut fast, &scratch);
    let _ = fast.session.shutdown();
    drop(fast);
    for depth in [8, 10] {
        let mut rig = Rig::open(&platform, &window, &scratch, engine());
        pair::paired_decisions(&mut rig, &scratch, depth);
        for rate in [false, true] {
            let mut other = Rig::open(&platform, &window, &scratch, engine());
            pair::attempts(&mut other, &scratch, depth, rate);
            let _ = other.session.shutdown();
        }
        let _ = rig.session.shutdown();
    }
}

/// Ctrl+C in a list and Copy write the explanation of the selection with its
/// provenance. Export writes the same text to a new file and never replaces
/// one.
fn copy_and_export(rig: &mut Rig, scratch: &Scratch, clipboard: &RefCell<String>) {
    let explanation = rig.global().get_explanation().to_string();
    assert_eq!(
        Some(explanation.as_str()),
        rig.session
            .decisions_explanation(env!("CARGO_PKG_VERSION"))
            .as_deref()
    );
    assert!(explanation.contains("Provenance") && explanation.contains("Output SHA-256"));
    clipboard.borrow_mut().clear();
    for _ in 0..40 {
        rig.press(Key::Tab);
        rig.chord(Key::Control, "c");
        if *clipboard.borrow() == explanation {
            break;
        }
    }
    assert_eq!(*clipboard.borrow(), explanation, "Ctrl+C in a list");

    let target = scratch.media("explanation.txt");
    let said = studio_app::decisions::export(&target, &explanation, None);
    assert_eq!(said, ("Studio saved the explanation.".to_owned(), false));
    assert_eq!(fs::read_to_string(&target).ok(), Some(explanation.clone()));
    rig.session.decisions_said(said);
    rig.settle("the saved notice", |_| true);
    assert_eq!(rig.global().get_notice(), "Studio saved the explanation.");
    assert!(!rig.global().get_notice_problem());

    // An existing file is never replaced.
    let again = studio_app::decisions::export(&target, "another text", None);
    assert_eq!(
        again,
        (
            "A file already uses this name. Choose a new name.".to_owned(),
            true
        )
    );
    assert_eq!(fs::read_to_string(&target).ok(), Some(explanation.clone()));
    rig.session.decisions_said(again);
    rig.settle("the refused notice", |_| true);
    assert!(rig.global().get_notice_problem());

    // A destination that cannot be created says why and leaves nothing.
    let missing = scratch.media("missing").join("explanation.txt");
    let failed = studio_app::decisions::export(&missing, &explanation, None);
    assert!(
        failed.1 && failed.0.starts_with("Cannot create the file."),
        "{failed:?}"
    );
    assert!(!missing.exists());
    let names: Vec<String> = fs::read_dir(scratch.media("")).map_or_else(
        |_| Vec::new(),
        |dir| {
            dir.filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        },
    );
    assert!(
        names.iter().all(|name| !name.ends_with(".partial")),
        "{names:?}"
    );
    fs::remove_file(&target).unwrap_or_else(|e| unreachable!("{e}"));
}

/// The fast search of the preset scores candidates without a transform.
fn explain_estimated_trials(rig: &mut Rig, scratch: &Scratch) {
    rig.dispatch(Intent::PresetEdited(10));
    let source = scratch.media("fast.y4m");
    write_y4m(&source, 1);
    rig.convert(&source, whole_frames(1));
    assert!(matches!(
        rig.verify("the fast search"),
        Verdict::Attached(_)
    ));
    rig.global().invoke_open();
    rig.global()
        .invoke_set_kind("partition_trials".into(), false);
    rig.global().invoke_set_kind("committed".into(), false);
    rig.settle("the estimated trials", |s| {
        s.decisions().events.total.is_some_and(|total| total > 0)
    });
    let row = rig.global().get_events().rows.row_data(0);
    assert!(
        row.as_ref()
            .is_some_and(|row| row.detail.contains("· estimated Y")),
        "{row:?}"
    );
    let event = rig.global().get_event_facts();
    assert!(Rig::fact(&event, "Stage").starts_with("Estimated:"));
    assert!(Rig::fact(&event, "Compare with").contains("costs are not comparable."));
    for (scheme, name) in [
        (
            slint::language::ColorScheme::Light,
            "decisions-estimated-light.ppm",
        ),
        (
            slint::language::ColorScheme::Dark,
            "decisions-estimated-dark.ppm",
        ),
    ] {
        rig.snapshot(scheme, 1.0, name);
    }
    rig.global()
        .invoke_set_kind("partition_trials".into(), true);
    rig.global().invoke_set_kind("committed".into(), true);
    rig.global().invoke_close();
    rig.settle("the closed inspector", |s| !s.decisions().is_open());
}

/// A 10-bit trace explains a decoded block as an 8-bit trace does.
fn explain_ten_bit(rig: &mut Rig, scratch: &Scratch) {
    let deep = scratch.media("deep.y4m");
    write_y4m_depth(&deep, 2, 10);
    rig.convert(&deep, whole_frames(2));
    assert!(matches!(
        rig.verify("the 10-bit check"),
        Verdict::Attached(_)
    ));
    rig.pick_block((20, 20));
    let (coded_offset, block) = rig
        .session
        .analysis()
        .selected_block()
        .unwrap_or_else(|| unreachable!("a picked 10-bit block"));
    rig.global().invoke_explain();
    rig.settle("the decisions of the 10-bit block", |s| {
        s.decisions().located().is_some() && s.decisions().events.total.is_some()
    });
    assert_eq!(rig.global().get_title(), "Encoder Decisions · deep.ivf");
    assert!(rig.global().get_status().starts_with("Complete."));
    let location = rig
        .session
        .decisions()
        .located()
        .copied()
        .unwrap_or_else(|| unreachable!());
    assert_eq!(
        (location.coded_offset, location.block),
        (coded_offset, block)
    );
    assert!(location.committed.is_some(), "{location:?}");
    rig.global().invoke_close();
    rig.settle("the closed 10-bit inspector", |s| !s.decisions().is_open());
}

/// The inspect process that holds the trace stops while the inspector is
/// open. The inspector says so, keeps no rows of the trace, asks nothing of
/// a process, and can attach the trace again.
#[cfg(unix)]
fn stop_the_trace_process(rig: &mut Rig, launcher: &Path) {
    let pid_file = launcher.with_extension("pid");
    let _ = fs::remove_file(&pid_file);
    assert!(matches!(
        rig.verify("the check before the stop"),
        Verdict::Attached(_)
    ));
    rig.global().invoke_open();
    rig.settle("the lists before the stop", |s| {
        s.decisions().codings.total.is_some()
    });
    let codings = rig.global().get_codings().total;
    assert!(codings > 0 && rig.global().get_attached());
    let pid = fs::read_to_string(&pid_file)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .parse::<u32>()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(pid > 1);
    let status = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    assert!(status.is_ok_and(|status| status.success()));
    rig.settle("the stopped process", |s| {
        s.decisions().attached().is_none()
    });
    let global = rig.global();
    assert!(global.get_shown() && !global.get_attached());
    assert!(
        global
            .get_notice()
            .starts_with("The process that holds the trace ended."),
        "{}",
        global.get_notice()
    );
    assert!(global.get_notice_problem());
    assert_eq!(global.get_codings().rows.row_count(), 0);
    assert_eq!(global.get_explanation(), "");
    assert!(!global.get_can_bookmark() && !global.get_can_open());
    // A selection asks nothing: no answer of the stopped process can come.
    rig.global().invoke_select(0, 0);
    rig.settle("a selection without a trace", |s| {
        !s.decisions().busy() && s.decisions().attached().is_none()
    });
    assert_eq!(rig.global().get_codings().rows.row_count(), 0);

    // Verify Trace starts a new process, and the inspector opens again.
    assert!(matches!(
        rig.verify("the check after the stop"),
        Verdict::Attached(_)
    ));
    rig.global().invoke_open();
    rig.settle("the lists after the stop", |s| {
        s.decisions().codings.total.is_some()
    });
    assert!(rig.global().get_attached());
    assert_eq!(rig.global().get_codings().total, codings);
}

fn button(item: &ItemRc, label: &str) -> Option<(f32, f32, f32, f32, String)> {
    if !item.is_visible() {
        return None;
    }
    if item
        .accessible_string_property(AccessibleStringProperty::Label)
        .as_deref()
        == Some(label)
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
        if let Some(found) = button(&node, label) {
            return Some(found);
        }
        child = node.next_sibling();
    }
    None
}

fn find_decisions_close_button(window: &AppWindowHandle) -> Option<(f32, f32, f32, f32, String)> {
    let inner = WindowInner::from_pub(window.window());
    for popup in inner.active_popups().iter() {
        let root = ItemRc::new_root(popup.component.clone());
        if let Some(found) = button(&root, "Close") {
            return Some(found);
        }
    }
    None
}

fn render_window_frame(
    platform: &MinimalSoftwareWindow,
    window: &AppWindowHandle,
    width: u32,
    height: u32,
) -> Vec<Rgb8Pixel> {
    let mut buf = vec![Rgb8Pixel::default(); (width * height) as usize];
    window.window().request_redraw();
    assert!(platform.draw_if_needed(|renderer| {
        renderer.render(&mut buf, width as usize);
    }));
    buf
}

fn ring_bounds_in_frame(frame: &[Rgb8Pixel], width: usize) -> Option<(usize, usize, usize, usize)> {
    const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    let mut count = 0_usize;
    for (at, px) in frame.iter().enumerate() {
        if *px == RING {
            let x = at % width;
            let y = at / width;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            count += 1;
        }
    }
    (count >= 12).then_some((min_x, min_y, max_x, max_y))
}

fn check_header_close_icon_and_focus_restoration(rig: &mut Rig) {
    // 1. Clicking the unified 1.5px × header IconButton dismisses DecisionsPanel cleanly.
    assert!(rig.global().get_shown());
    let _ = render_window_frame(&rig.platform, &rig.window, SIZE.0, SIZE.1);
    let (x0, y0, x1, y1, description) = find_decisions_close_button(&rig.window)
        .unwrap_or_else(|| unreachable!("DecisionsPanel must expose header Close IconButton"));
    assert_eq!(description, "Close the encoder decisions panel.");
    #[allow(clippy::cast_precision_loss)]
    let half_w = (SIZE.0 as f32) / 2.0;
    assert!(
        x0 > half_w && y0 < 120.0 && (x1 - x0) <= 36.0 && (y1 - y0) <= 36.0,
        "DecisionsPanel Close IconButton must sit in the top-right header as a compact icon button, got x=[{x0}, {x1}] y=[{y0}, {y1}]"
    );

    let center = LogicalPosition::new(f32::midpoint(x0, x1), f32::midpoint(y0, y1));
    let native = rig.window.window();
    native.dispatch_event(WindowEvent::PointerMoved { position: center });
    native.dispatch_event(WindowEvent::PointerPressed {
        position: center,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: center,
        button: PointerEventButton::Left,
    });
    assert!(
        !rig.inputs.borrow().is_empty(),
        "clicking header Close IconButton at {center:?} (bounds=({x0}, {y0}, {x1}, {y1}), window={:?}) did not emit Input::Close",
        native.size()
    );
    rig.settle("closed via header × IconButton", |s| {
        !s.decisions().is_open()
    });
    assert!(!rig.global().get_shown());

    // 2. When unattached (`attached = false`), `focus-start()` triggers `focus-close-seq` and sets
    // `active-target = 11`, focusing the new header × IconButton with a visible ring and preserving
    // that focus across responsive compact resize.
    rig.global().set_attached(false);
    let _ = render_window_frame(&rig.platform, &rig.window, SIZE.0, SIZE.1);
    rig.global().set_shown(true);
    slint::platform::update_timers_and_animations();
    let wide_frame = render_window_frame(&rig.platform, &rig.window, SIZE.0, SIZE.1);
    let close_rect = find_decisions_close_button(&rig.window)
        .unwrap_or_else(|| unreachable!("header Close IconButton when unattached"));
    let focus_box = ring_bounds_in_frame(&wide_frame, SIZE.0 as usize)
        .unwrap_or_else(|| unreachable!("focus-close-seq must show FocusRing on header Close"));
    #[allow(clippy::cast_precision_loss)]
    let (rx0, ry0, rx1, ry1) = (
        focus_box.0 as f32,
        focus_box.1 as f32,
        focus_box.2 as f32,
        focus_box.3 as f32,
    );
    assert!(
        (rx0 - close_rect.0).abs() <= 6.0
            && (ry0 - close_rect.1).abs() <= 6.0
            && (rx1 - close_rect.2).abs() <= 6.0
            && (ry1 - close_rect.3).abs() <= 6.0,
        "focus-close-seq FocusRing {focus_box:?} must target header Close IconButton {close_rect:?}"
    );
    assert_eq!(
        rig.probe(Key::Return),
        [Input::Close],
        "focus-close-seq must focus header Close IconButton for Return activation"
    );

    // Resize to compact 460x540 while active-target == 11 and confirm Return still activates Close.
    rig.window.window().set_size(PhysicalSize::new(460, 540));
    let _ = render_window_frame(&rig.platform, &rig.window, 460, 540);
    assert_eq!(
        rig.probe(Key::Return),
        [Input::Close],
        "active-target == 11 must restore focus to header Close IconButton across resize"
    );

    check_long_unbroken_title_compact_close(rig);

    rig.global().set_shown(false);
    rig.window
        .window()
        .set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    let _ = render_window_frame(&rig.platform, &rig.window, SIZE.0, SIZE.1);
}

fn check_long_unbroken_title_compact_close(rig: &mut Rig) {
    rig.global().set_shown(false);
    let _ = render_window_frame(&rig.platform, &rig.window, 460, 540);
    let prev_title = rig.global().get_title();
    rig.global().set_title(
        "Encoder Decisions · very_long_unbroken_av2_stream_filename_without_spaces_1920x1080_10bit_preset4.ivf"
            .into(),
    );
    rig.global().set_attached(true);
    rig.global().set_shown(true);
    slint::platform::update_timers_and_animations();
    let _ = render_window_frame(&rig.platform, &rig.window, 460, 540);
    let compact_close = find_decisions_close_button(&rig.window).unwrap_or_else(|| {
        unreachable!("header Close IconButton with long unbroken title at 460x540")
    });
    assert!(
        compact_close.0 >= 0.0 && compact_close.2 <= 460.0 && compact_close.1 >= 0.0,
        "header × IconButton must stay inside [0, 460] with long unbroken title, got {compact_close:?}"
    );
    rig.inputs.borrow_mut().clear();
    let compact_center = LogicalPosition::new(
        f32::midpoint(compact_close.0, compact_close.2),
        f32::midpoint(compact_close.1, compact_close.3),
    );
    let native = rig.window.window();
    native.dispatch_event(WindowEvent::PointerMoved {
        position: compact_center,
    });
    native.dispatch_event(WindowEvent::PointerPressed {
        position: compact_center,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position: compact_center,
        button: PointerEventButton::Left,
    });
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Input::Close],
        "clicking header × IconButton at 460x540 with long unbroken title must emit Input::Close"
    );
    rig.global().set_title(prev_title);
}

#[path = "decisions/pair.rs"]
mod pair;
