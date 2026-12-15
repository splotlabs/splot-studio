// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Jobs and the document lifecycle against the real engine, real files and
//! the real compiled window: an encode that keeps going while its first
//! result is inspected, Jobs driven with the keyboard, a cancelled and a
//! closed read, an inspect process that is killed, and restarts that
//! restore the documents only after checking their files (unchanged,
//! replaced, deleted, and with read-only or corrupt state storage).
//!
//! The session is driven as the window drives it, with worker events and
//! journal results brought back over channels instead of the Slint event
//! loop. Every scenario has its own data folder; the developer's real one
//! is never touched. Build the engine first (`cargo build -p
//! studio-engine`). Runs headless on Slint's software renderer: one test
//! function, because a process has one Slint platform, and because the
//! killed inspect process is found as this process's child.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc, WindowInner};
use slint::{
    ComponentHandle, LogicalPosition, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
};
use studio_app::analysis::{Input, Phase, ReadEnd};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::jobs::{State, Work};
use studio_app::journal;
use studio_app::queue::ItemState;
use studio_app::session::{Route, Session, UiEffect};
use studio_app::state::{AppState, Intent, JournalProblem};
use studio_app::workspace::Workspace;
use studio_app::{AnalysisState, AppWindow, JobAction, Opening, Prepared};
use studio_domain::analysis::{ProblemKind, ScanOutcome};
use studio_domain::protocol::BuildIdentity;
use studio_domain::validation::{ReportFormat, ValidationSettings};

/// Long enough for a debug-build encode of a small clip.
#[path = "jobs/export.rs"]
mod export;

const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (900, 680);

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

/// A fresh directory: `media/` for sources and outputs, `data/` as the
/// app's data folder.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("studio-app-jobs-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["media", "data"] {
            fs::create_dir_all(dir.join(sub)).unwrap_or_else(|e| unreachable!("{e}"));
        }
        Self(dir)
    }

    fn media(&self, name: &str) -> PathBuf {
        self.0.join("media").join(name)
    }

    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    fn journal(&self) -> PathBuf {
        self.data().join(journal::FILE_NAME)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        #[cfg(unix)]
        set_read_only(&self.data(), false);
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn set_read_only(dir: &Path, read_only: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if read_only { 0o555 } else { 0o755 };
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode));
}

/// A progressive 8-bit 4:2:0 Y4M with a moving pattern.
fn write_y4m(path: &Path, width: usize, height: usize, frames: usize) {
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

/// A 32 MiB Annex B stream, a temporal delimiter then padding OBUs of
/// 1 MiB: reading it takes long enough to be cancelled.
fn write_long_stream(path: &Path) {
    let mut bytes = vec![0x01, 0x08];
    for _ in 0..32 {
        bytes.extend([0x81, 0x80, 0x40, 0x64]);
        bytes.resize(bytes.len() + (1 << 20), 0);
    }
    fs::write(path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
}

/// What the window asked for through its Jobs and result callbacks.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Asked {
    Show(i32),
    Cancel(i32),
    /// A link of a Jobs row. The test checks it. The session does not get it.
    Action(i32, JobAction),
    /// Open in Analyze of the converted file that Encode shows.
    AnalyzeResult,
    /// Compare with Source of the converted file that Encode shows.
    CompareResult,
    /// Clone settings or Re-encode of the converted file that Encode shows.
    Result(JobAction),
}

/// The window, the session behind it, and the channels that bring its
/// workers' events and its journal results back.
struct Rig {
    platform: Rc<MinimalSoftwareWindow>,
    window: AppWindow,
    session: Option<Session>,
    rx: Receiver<(Route, Delivery)>,
    saved_tx: Sender<Result<(), String>>,
    saved_rx: Receiver<Result<(), String>>,
    asked: Rc<RefCell<Vec<Asked>>>,
}

impl Rig {
    fn new() -> Self {
        let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(platform.clone())))
            .unwrap_or_else(|e| unreachable!("{e}"));
        let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
        window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
        window.show().unwrap_or_else(|e| unreachable!("{e}"));
        let asked = Rc::new(RefCell::new(Vec::new()));
        window.on_job_show({
            let asked = asked.clone();
            move |i| asked.borrow_mut().push(Asked::Show(i))
        });
        window.on_job_cancel({
            let asked = asked.clone();
            move |i| asked.borrow_mut().push(Asked::Cancel(i))
        });
        window.on_job_action({
            let asked = asked.clone();
            move |i, action| asked.borrow_mut().push(Asked::Action(i, action))
        });
        window.on_analyze_result_requested({
            let asked = asked.clone();
            move || asked.borrow_mut().push(Asked::AnalyzeResult)
        });
        window.on_compare_result_requested({
            let asked = asked.clone();
            move || asked.borrow_mut().push(Asked::CompareResult)
        });
        window.on_result_action({
            let asked = asked.clone();
            move |action| asked.borrow_mut().push(Asked::Result(action))
        });
        let (_, rx) = mpsc::channel();
        let (saved_tx, saved_rx) = mpsc::channel();
        Self {
            platform,
            window,
            session: None,
            rx,
            saved_tx,
            saved_rx,
            asked,
        }
    }

    /// Starts the app on `scratch`'s data folder as `main` does (without
    /// its instance lock), stopping any session before.
    fn start(&mut self, scratch: &Scratch) {
        self.stop();
        let Opening::Owner(prepared) = studio_app::prepare(Ok(scratch.data())) else {
            unreachable!("the data folder is locked")
        };
        let Prepared {
            journal, startup, ..
        } = *prepared;
        let saved = self.saved_tx.clone();
        let writer = journal.map(|path| {
            journal::Writer::spawn(path, move |result| {
                let _ = saved.send(result);
            })
            .unwrap_or_else(|e| unreachable!("{e}"))
        });
        // A channel per session: a reader thread of the last one that ends
        // late reaches nobody, as in the app, where a process has one.
        let (tx, rx) = mpsc::channel();
        self.rx = rx;
        let post = Arc::new(move |route, delivery| {
            let _ = tx.send((route, delivery));
        });
        let mut session = Session::new(AppState::new(startup), Ok(engine()), post, writer);
        let client = BuildIdentity {
            name: "studio-app-jobs-test".into(),
            version: "0".into(),
        };
        session.start_hello(client, Instant::now());
        self.session = Some(session);
        self.settle("the engine answered", |s| {
            s.state().capabilities().is_some()
        });
        self.dispatch(Intent::PresetEdited(10));
        self.dispatch(Intent::CrfEdited(40));
    }

    /// Quits: the session shuts down; what its workers still send goes to
    /// its own channel and is dropped.
    fn stop(&mut self) {
        if let Some(mut session) = self.session.take() {
            let _ = session.shutdown();
        }
        while self.rx.try_recv().is_ok() {}
        while self.saved_rx.try_recv().is_ok() {}
    }

    fn session(&mut self) -> &mut Session {
        self.session
            .as_mut()
            .unwrap_or_else(|| unreachable!("no session"))
    }

    /// Dispatches `intent`, then delivers worker answers while a destination
    /// check is awaited, as the window goes on between frames.
    fn dispatch(&mut self, intent: Intent) {
        self.session().dispatch(intent, Instant::now());
        self.settle("the destination check", |s| {
            !s.state().checks_destinations()
        });
    }

    fn input(&mut self, input: Input) -> Vec<UiEffect> {
        self.session().analysis_input(input).ui
    }

    /// Hands the window's Jobs requests, the workers' events and the
    /// journal results to the session until `done` holds, then draws the
    /// window from it.
    fn settle(&mut self, what: &str, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + JOB_TIMEOUT;
        loop {
            let asked: Vec<Asked> = self.asked.borrow_mut().drain(..).collect();
            for asked in asked {
                let now = Instant::now();
                match asked {
                    Asked::Show(i) => self.session().show_job(index(i), now),
                    Asked::Cancel(i) => self.session().cancel_job(index(i), now),
                    _ => unreachable!("the test checks {asked:?} itself"),
                };
            }
            while let Ok(result) = self.saved_rx.try_recv() {
                self.dispatch(Intent::JournalSaved(result));
            }
            while let Ok((route, delivery)) = self.rx.try_recv() {
                self.session().deliver(route, delivery, Instant::now());
            }
            if done(self.session()) {
                break;
            }
            assert!(Instant::now() < deadline, "waiting for {what}");
            if let Ok((route, delivery)) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.session().deliver(route, delivery, Instant::now());
            }
        }
        self.render();
    }

    fn render(&self) {
        let Some(session) = &self.session else {
            return;
        };
        let now = Instant::now();
        let window = &self.window;
        studio_app::render(window, session.state(), now);
        studio_app::render_analysis(window, session.analysis());
        studio_app::render_jobs(window, &session.jobs());
    }

    /// `(kind, name, state)` of every job, as the window lists them.
    fn rows(&self) -> Vec<(String, String, String)> {
        self.window
            .get_jobs()
            .iter()
            .map(|r| (r.kind.into(), r.name.into(), r.state.into()))
            .collect()
    }

    fn states(&mut self) -> Vec<State> {
        self.session().jobs().iter().map(|j| j.state).collect()
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    /// Whether the Jobs list is open: its right edge (12 px from the right
    /// of the 900 px window) is drawn where no workspace reaches.
    fn jobs_open(&self) -> bool {
        let pixels = self.pixels();
        let width = SIZE.0 as usize;
        let at = |x: usize, y: usize| pixels[y * width + x];
        let background = at(width - 5, SIZE.1 as usize - 5);
        (100..300).all(|y| at(887, y) != background)
    }

    fn pixels(&self) -> Vec<Rgb8Pixel> {
        self.window.window().request_redraw();
        let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
        self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, SIZE.0 as usize);
        });
        buffer
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop();
    }
}

fn index(i: i32) -> usize {
    usize::try_from(i).unwrap_or(usize::MAX)
}

fn phase(session: &Session, at: usize) -> Option<&Phase> {
    session
        .analysis()
        .documents()
        .get(at)
        .map(studio_app::analysis::Document::phase)
}

fn reading(session: &Session) -> bool {
    session
        .analysis()
        .documents()
        .iter()
        .any(|d| matches!(d.phase(), Phase::Opening | Phase::Cancelling))
        || session.analysis().waiting()
}

#[test]
fn jobs_and_documents_survive_cancel_close_worker_death_and_restart() {
    let mut rig = Rig::new();
    let scratch = Scratch::new("lifecycle");
    validation_setup_keyboard(&rig);
    export::shared_worker_and_restore(&mut rig).unwrap_or_else(|error| unreachable!("{error}"));
    export::stage_region(&mut rig).unwrap_or_else(|error| unreachable!("{error}"));
    batch_reports_in_jobs_and_analyze(&mut rig);
    buffer_batch_in_jobs(&mut rig);
    partial_batch_reports_can_export_without_attaching(&mut rig);
    concurrent_encode_and_inspection(&mut rig, &scratch);
    cancel_and_close(&mut rig, &scratch);
    #[cfg(unix)]
    worker_death(&mut rig);
    restart(&mut rig, &scratch);
    corrupt_storage(&mut rig, &scratch);
    #[cfg(unix)]
    read_only_storage(&mut rig);
}

fn validation_setup_keyboard(rig: &Rig) {
    let weak = rig.window.as_weak();
    rig.window.on_validation_cancel(move || {
        if let Some(window) = weak.upgrade() {
            window.invoke_close_validation_setup();
        }
    });
    assert!(!rig.window.get_validation_strict());
    rig.window.invoke_show_validation_setup();
    assert!(rig.window.get_validation_open());
    rig.pixels();
    rig.press(Key::Escape);
    assert!(!rig.window.get_validation_open());

    rig.window.invoke_show_validation_setup();
    // Cancel takes focus when the dialog opens.
    rig.pixels();
    rig.press(" ");
    assert!(!rig.window.get_validation_open());

    validation_setup_compact_scrollable_dialog(rig);
}

fn popup_bounds(item: &ItemRc) -> (f32, f32, f32, f32) {
    let rect = item.geometry();
    let start = item.map_to_native_window(rect.origin);
    let end = item.map_to_native_window(rect.max());
    (start.x, start.y, end.x, end.y)
}

fn find_popup_item_bounds(
    window: &AppWindow,
    label_substring: &str,
) -> Option<(f32, f32, f32, f32)> {
    find_popup_item(window, label_substring)
        .as_ref()
        .map(popup_bounds)
}

fn find_popup_item(window: &AppWindow, label_substring: &str) -> Option<ItemRc> {
    fn visit(item: &ItemRc, target: &str) -> Option<ItemRc> {
        if !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|label| label.contains(target))
        {
            let (left, top, right, bottom) = popup_bounds(item);
            if right > left && bottom > top {
                return Some(item.clone());
            }
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node, target) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    let inner = WindowInner::from_pub(window.window());
    for popup in inner.active_popups().iter() {
        let root = ItemRc::new_root(popup.component.clone());
        if let Some(item) = visit(&root, label_substring) {
            return Some(item);
        }
    }
    None
}

fn click_bounds_center(window: &AppWindow, bounds: (f32, f32, f32, f32)) {
    let center = LogicalPosition::new(
        f32::midpoint(bounds.0, bounds.2),
        f32::midpoint(bounds.1, bounds.3),
    );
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
}

fn wire_validation_setup_callbacks(window: &AppWindow) -> (Rc<RefCell<usize>>, Rc<RefCell<usize>>) {
    let choose_hits = Rc::new(RefCell::new(0_usize));
    let cancel_hits = Rc::new(RefCell::new(0_usize));
    window.on_validation_cancel({
        let weak = window.as_weak();
        let hits = cancel_hits.clone();
        move || {
            *hits.borrow_mut() += 1;
            if let Some(w) = weak.upgrade() {
                w.invoke_close_validation_setup();
            }
        }
    });
    window.on_validation_choose_files({
        let weak = window.as_weak();
        let hits = choose_hits.clone();
        move || {
            *hits.borrow_mut() += 1;
            if let Some(w) = weak.upgrade() {
                w.invoke_close_validation_setup();
            }
        }
    });
    (choose_hits, cancel_hits)
}

fn validation_setup_compact_scrollable_dialog(rig: &Rig) {
    let window = &rig.window;
    let (choose_hits, cancel_hits) = wire_validation_setup_callbacks(window);

    window.window().set_size(PhysicalSize::new(460, 540));
    let long_context = format!("{}context.obu", "/very/long/validation/context/".repeat(48));
    let long_notice = format!("Validation notice: {}", "detail ".repeat(40));
    window.set_validation_context(long_context.into());
    window.set_validation_notice(long_notice.into());
    window.invoke_show_validation_setup();
    assert!(window.get_validation_open());

    let render_compact = || {
        window.window().request_redraw();
        let mut buf = vec![Rgb8Pixel::default(); 460 * 540];
        rig.platform.draw_if_needed(|renderer| {
            renderer.render(&mut buf, 460);
        });
    };
    render_compact();
    render_compact();

    let card = find_popup_item_bounds(window, "Validate Files")
        .unwrap_or_else(|| unreachable!("ValidationSetup DialogCard must be visible at 460x540"));
    assert!(
        card.0 >= 0.0 && card.2 <= 460.0 && card.1 >= 0.0 && card.3 <= 540.0,
        "ValidationSetup DialogCard must fit inside 460x540 viewport, got {card:?}"
    );

    let cancel_bounds = find_popup_item_bounds(window, "Cancel")
        .unwrap_or_else(|| unreachable!("Cancel footer button must be visible at 460x540"));
    let choose_bounds = find_popup_item_bounds(window, "Choose Files…")
        .unwrap_or_else(|| unreachable!("Choose Files… footer button must be visible at 460x540"));
    for (name, b) in [("Cancel", cancel_bounds), ("Choose Files…", choose_bounds)] {
        assert!(
            b.0 >= 0.0 && b.2 <= 460.0 && b.1 >= 0.0 && b.3 <= 540.0,
            "ValidationSetup footer {name} clipped outside 460x540: {b:?}"
        );
    }

    // Text wrapping can move the checkbox entirely out of the viewport.
    // Keep the original visible item so the second measurement uses the same control.
    let checkbox = find_popup_item(window, "Treat warnings as failure")
        .unwrap_or_else(|| unreachable!("CheckField inside ScrollContainer"));
    let check_before = popup_bounds(&checkbox);
    let scroll_pos = LogicalPosition::new(
        f32::midpoint(card.0, card.2),
        f32::midpoint(check_before.3, cancel_bounds.1),
    );
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: scroll_pos,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: scroll_pos,
            delta_x: 0.0,
            delta_y: -540.0,
        });
    render_compact();
    let check_after = popup_bounds(&checkbox);
    assert!(
        check_after.3 < card.1,
        "The checkbox did not pass the top of the card. {check_after:?}"
    );
    let notice = find_popup_item_bounds(window, "Validation notice:")
        .unwrap_or_else(|| unreachable!("Missing validation notice after scrolling"));
    assert!(
        notice.1 >= card.1 && notice.3 <= cancel_bounds.1,
        "Expected the validation notice above the footer, got {notice:?} (cancel={cancel_bounds:?})"
    );
    assert!(
        check_after.1 < check_before.1,
        "ValidationSetup ScrollContainer must scroll content at 460x540 (before={check_before:?}, after={check_after:?})"
    );
    let cancel_after = find_popup_item_bounds(window, "Cancel")
        .unwrap_or_else(|| unreachable!("Cancel after scroll"));
    assert!(
        (cancel_after.1 - cancel_bounds.1).abs() < 1.0,
        "ValidationSetup footer must stay pinned outside ScrollContainer while scrolling"
    );

    click_bounds_center(window, choose_bounds);
    assert_eq!(*choose_hits.borrow(), 1);
    assert!(!window.get_validation_open());

    // Re-open, verify Tab+Return reaches Choose Files…, and Escape dismisses.
    window.invoke_show_validation_setup();
    render_compact();
    rig.press(Key::Tab);
    rig.press(Key::Return);
    assert_eq!(
        *choose_hits.borrow(),
        2,
        "Tab+Return in ValidationSetup must activate Choose Files…"
    );
    assert!(!window.get_validation_open());

    window.invoke_show_validation_setup();
    render_compact();
    let before_cancel = *cancel_hits.borrow();
    rig.press(Key::Escape);
    assert_eq!(*cancel_hits.borrow(), before_cancel + 1);
    assert!(!window.get_validation_open());

    window.set_validation_context(SharedString::default());
    window.set_validation_notice(SharedString::default());
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    rig.pixels();
}

fn batch_reports_in_jobs_and_analyze(rig: &mut Rig) {
    let scratch = Scratch::new("batch-validation");
    let source = scratch.media("delimiter.obu");
    let absent = scratch.media("absent.obu");
    let unsupported = scratch.media("unknown.obu");
    fs::write(&source, [0x01, 0x08]).unwrap_or_else(|error| unreachable!("{error}"));
    fs::write(&unsupported, b"unknown type").unwrap_or_else(|error| unreachable!("{error}"));
    rig.start(&scratch);

    rig.session().batch_start(
        vec![source.clone(), absent, unsupported],
        ValidationSettings::default(),
    );
    assert_eq!(rig.states(), [State::Queued; 3]);
    rig.settle("all three independent validations ended", |session| {
        !session.batch_active()
    });
    assert_eq!(
        rig.states(),
        [State::Completed, State::Failed, State::Failed]
    );
    assert_eq!(
        rig.rows()[0],
        (
            "Validate".into(),
            "delimiter.obu".into(),
            "Completed".into()
        )
    );

    assert!(
        rig.window
            .get_jobs()
            .row_data(0)
            .is_some_and(|row| { row.detail.contains("1 error, 0 warnings.") })
    );
    let (report, _) = rig
        .session()
        .batch_export_target(0)
        .unwrap_or_else(|| unreachable!("report"));
    assert!(
        rig.session().batch_export_target(1).is_some(),
        "failed inputs also have reports"
    );
    let destination = scratch.media("report.json");
    rig.session()
        .batch_export(report, &destination, ReportFormat::Json);
    rig.settle("the report was published", |session| {
        session
            .batch_notice()
            .is_some_and(|notice| notice.contains("was exported"))
    });
    let exported = fs::read_to_string(destination).unwrap_or_else(|error| unreachable!("{error}"));
    assert!(exported.contains("delimiter.obu"));
    assert!(!exported.contains(&scratch.0.display().to_string()));

    rig.session()
        .batch_start(vec![source.clone()], ValidationSettings::default());
    rig.session().batch_cancel_remaining();
    assert_eq!(
        rig.states(),
        [
            State::Completed,
            State::Failed,
            State::Failed,
            State::Cancelled
        ]
    );
    assert!(rig.session().batch_export_target(0).is_some());

    rig.window.invoke_job_show(0);
    rig.settle("the batch report is in Analyze", |session| {
        session.state().workspace() == Workspace::Analyze
            && matches!(phase(session, 0), Some(Phase::Open(_)))
    });
    let analysis = rig.window.global::<studio_app::Analysis>();
    assert_eq!(analysis.get_evidence_tab(), 2);
    let status = analysis.get_findings_status();
    assert!(status.contains("1 error, 0 warnings"));
    assert!(status.contains("1 OBU checked."));
    assert_eq!(rig.session().analysis().documents()[0].path(), source);
    batch_report_refuses_rewritten_source(rig, &source);

    let last = rig.session().jobs().len() - 1;
    rig.session().remove_job(last);
    // A changed file has no read in Jobs. On Windows the new read completed.
    let read = if cfg!(windows) {
        vec![State::Completed]
    } else {
        Vec::new()
    };
    let rest = [State::Completed, State::Failed, State::Failed];
    assert_eq!(rig.states(), [read, rest.to_vec()].concat());
    rig.stop();
}

fn buffer_batch_in_jobs(rig: &mut Rig) {
    let scratch = Scratch::new("batch-buffer");
    let paths = ["8bit", "underflow", "overflow", "reset", "missing"].map(|name| {
        let path = scratch.media(&format!("{name}.obu"));
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../studio-engine/tests/inspect/fixtures/c12-{name}.obu"
        ));
        fs::copy(fixture, &path).unwrap_or_else(|error| unreachable!("{error}"));
        path
    });
    let settings = ValidationSettings {
        buffer: true,
        ..ValidationSettings::default()
    };
    rig.start(&scratch);
    rig.session().batch_start(paths.to_vec(), settings.clone());
    rig.settle("buffer validations ended", |session| {
        !session.batch_active()
    });
    assert_eq!(
        rig.states(),
        [
            State::Completed,
            State::Stopped,
            State::Completed,
            State::Completed,
            State::Stopped
        ]
    );
    for (i, detail) in [
        "12 events",
        "Underflow at event 1",
        "Overflow at event 2",
        "16 events in 2 clock epochs",
        "no usable buffer removal timing",
    ]
    .iter()
    .enumerate()
    {
        let row = rig
            .window
            .get_jobs()
            .row_data(i)
            .unwrap_or_else(|| unreachable!("missing batch result"));
        assert!(row.detail.contains(*detail), "{}", row.detail);
        assert_eq!(
            row.detail.contains("pass the requested policy"),
            matches!(i, 0 | 3)
        );
    }

    rig.session().batch_start(paths.to_vec(), settings);
    rig.session().batch_cancel_remaining();
    assert_eq!(&rig.states()[5..], &[State::Cancelled; 5]);
    assert!(rig.session().batch_export_target(3).is_some());
    rig.window.invoke_job_show(1);
    rig.settle("underflow is available in Analyze", |session| {
        session.state().workspace() == Workspace::Analyze
            && matches!(phase(session, 0), Some(Phase::Open(_)))
    });
    let status = rig
        .window
        .global::<studio_app::Analysis>()
        .get_findings_status();
    assert!(status.contains("Underflow at event 1"), "{status}");
    assert!(!status.contains("No errors found"));
    rig.stop();
}

fn partial_batch_reports_can_export_without_attaching(rig: &mut Rig) {
    let scratch = Scratch::new("partial-batch");
    let source = scratch.media("oversize.obu");
    // Temporal delimiter, then an Annex B length of 64 MiB plus one byte.
    let mut contents = vec![0x01, 0x08, 0x81, 0x80, 0x80, 0x20];
    contents.resize(128 * 1024, 0);
    fs::write(&source, contents).unwrap_or_else(|error| unreachable!("{error}"));
    rig.start(&scratch);
    rig.session()
        .batch_start(vec![source], ValidationSettings::default());
    rig.settle("the resource-limited validation ended", |session| {
        !session.batch_active()
    });
    let jobs = rig.session().jobs();
    assert_eq!(jobs[0].state, State::Stopped);
    assert!(jobs[0].can_export());
    assert!(!jobs[0].can_show());
    let detail = studio_app::present::jobs::line(&jobs[0]).detail;
    assert!(detail.contains("source prefix"));
    rig.stop();
}

fn batch_report_refuses_rewritten_source(rig: &mut Rig, source: &Path) {
    let previous = rig.session().analysis().documents()[0].id();
    let modified = fs::metadata(source)
        .and_then(|metadata| metadata.modified())
        .unwrap_or_else(|error| unreachable!("{error}"));
    #[cfg(windows)]
    {
        // Close releases the source asynchronously. Wait for the reader's handle.
        rig.input(Input::Close);
        rig.settle("the inspector released the source", |_| {
            fs::File::options().write(true).open(source).is_ok()
        });
    }
    fs::write(source, [0x01, 0x09]).unwrap_or_else(|error| unreachable!("{error}"));
    fs::File::options()
        .write(true)
        .open(source)
        .and_then(|file| file.set_times(fs::FileTimes::new().set_modified(modified)))
        .unwrap_or_else(|error| unreachable!("{error}"));
    let validation = rig
        .session()
        .jobs()
        .iter()
        .position(|job| job.state == State::Completed && matches!(job.work, Work::Validate(_)))
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or_else(|| unreachable!("completed validation"));
    rig.window.invoke_job_show(validation);
    // A new read (a new document id at the same place) hashes other content
    // under the same size and time. The digest decides: the kept view and
    // the report wait, as for a changed file. On Windows the document was
    // closed, so a new one opens with no view to keep, and the report
    // refuses it.
    rig.settle(
        "the source is checked again without revalidating it",
        |session| {
            session.analysis().documents().first().is_some_and(|doc| {
                doc.id() > previous
                    && if cfg!(windows) {
                        matches!(doc.phase(), Phase::Open(_))
                            && doc.notice().is_some_and(|n| n.contains("could not verify"))
                    } else {
                        matches!(doc.phase(), Phase::Changed { .. })
                    }
            })
        },
    );
    let analysis = rig.window.global::<studio_app::Analysis>();
    if cfg!(windows) {
        assert_ne!(analysis.get_evidence_tab(), 2);
        let status = analysis.get_findings_status();
        assert!(!status.contains("1 OBU checked."), "{status}");
    } else {
        // The window says that the file changed. It draws no evidence pane.
        assert_eq!(analysis.get_state(), AnalysisState::Attention);
        assert_eq!(analysis.get_heading(), "This file changed");
    }
}

/// Two files convert in one run; while the second converts, the first
/// one's result is inspected. Jobs lists the three operations, each with
/// its own state, and the window offers them to the keyboard.
fn concurrent_encode_and_inspection(rig: &mut Rig, scratch: &Scratch) {
    let small = scratch.media("small.y4m");
    let large = scratch.media("large.y4m");
    write_y4m(&small, 32, 32, 3);
    write_y4m(&large, 96, 64, 24);
    rig.start(scratch);
    rig.dispatch(Intent::FilesOpened(vec![small, large.clone()]));
    rig.settle("both files read", |s| {
        s.state()
            .items()
            .iter()
            .all(|i| i.state() == ItemState::Waiting)
    });
    rig.dispatch(Intent::ConvertRequested);
    rig.settle("the first file working", |s| {
        s.state().items()[0]
            .attempt()
            .is_some_and(|attempt| attempt.partial.is_some())
            || s.state().items()[0].state() == ItemState::Completed
    });
    let journal::Loaded::Found(saved) = journal::load(&scratch.journal()) else {
        unreachable!("the submitted batch was not saved");
    };
    assert_ne!(saved.items[0].attempt_policy.as_slice(), &[]);
    let next_policy = saved.items[1]
        .submitted
        .as_ref()
        .map(|submission| &submission.policy);
    assert!(
        next_policy.is_some_and(|policy| !policy.is_empty())
            || !saved.items[1].attempt_policy.is_empty()
    );
    rig.settle("the second file converting", |s| {
        s.state().items()[0].state() == ItemState::Completed
            && s.state().items()[1].state().is_active()
    });
    rig.dispatch(Intent::RowSelected(0));
    let result = rig.session().analyze_result(Instant::now());
    assert!(result.analysis, "Open in Analyze did nothing");
    // No answer is handled between the check above and here, so this does
    // not depend on which ends first: the read started while the encode
    // ran, and Jobs lists both as running, each on its own row.
    rig.render();
    assert_eq!(
        rig.states(),
        [State::Completed, State::Running, State::Running]
    );
    assert_eq!(
        rig.rows(),
        [
            ("Convert".into(), "small.y4m".into(), "Completed".into()),
            ("Convert".into(), "large.y4m".into(), "Running".into()),
            ("Inspect".into(), "small.ivf".into(), "Running".into()),
        ]
    );
    assert_eq!(rig.window.get_jobs_label(), "Jobs · 2");
    rig.settle("the result read", |s| {
        matches!(phase(s, 0), Some(Phase::Open(_))) && !s.analysis().waiting()
    });
    // The read ends on its own row, whatever the encode does meanwhile.
    assert_eq!(rig.states()[2], State::Completed);
    assert_eq!(rig.rows()[2].2, "Completed");

    // The keyboard: Jobs is the stop after the workspace switch, and Space
    // opens the list over Analyze; Escape closes it.
    rig.press(Key::Tab);
    rig.press(Key::Tab);
    let closed = rig.pixels();
    rig.press(" ");
    let open = rig.pixels();
    assert!(open != closed, "the Jobs list did not open");
    rig.press(Key::Escape);
    assert!(rig.pixels() != open, "Escape did not close the Jobs list");
    // Show on the running conversion goes to Encode and selects its file.
    rig.window.invoke_job_show(1);
    rig.settle("Show handled", |_| true);
    assert_eq!(rig.session().state().workspace(), Workspace::Encode);
    assert_eq!(rig.session().state().chosen_index(), Some(1));
    // In the list, Close has the focus and the stop before it is the last
    // row's Show: the inspection, back in Analyze.
    rig.window.invoke_show_jobs();
    rig.press(Key::Backtab);
    rig.press(" ");
    rig.settle("Show handled", |_| true);
    assert_eq!(rig.session().state().workspace(), Workspace::Analyze);
    assert_eq!(rig.session().analysis().shown_index(), 0);

    rig.settle("the second file converted", |s| {
        s.state().items()[1].state() == ItemState::Completed
    });
    assert!(scratch.media("large.ivf").is_file());
    assert_eq!(
        rig.states(),
        [State::Completed, State::Completed, State::Completed]
    );
    assert_eq!(rig.window.get_jobs_label(), "Jobs");
    result_links_keyboard(rig);
}

/// The links of a converted file, in Jobs and in Encode, are Tab stops,
/// and Return or Space activates them.
fn result_links_keyboard(rig: &mut Rig) {
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
    rig.dispatch(Intent::RowSelected(0));
    rig.render();
    rig.pixels();
    assert!(
        rig.window.get_job_actions_enabled(),
        "{}",
        rig.window.get_job_actions_reason()
    );
    let take = |rig: &Rig| rig.asked.borrow_mut().drain(..).collect::<Vec<_>>();
    // In the list, Close has the focus. Tab goes to the first row: its Show,
    // then its links.
    rig.window.invoke_show_jobs();
    rig.press(Key::Tab);
    rig.press(Key::Tab);
    let (enter, space): (SharedString, SharedString) = (Key::Return.into(), " ".into());
    for (key, action) in [
        (&enter, JobAction::Analyze),
        (&space, JobAction::Compare),
        (&enter, JobAction::CloneSettings),
        (&space, JobAction::Reencode),
    ] {
        rig.press(key.clone());
        assert_eq!(take(rig), [Asked::Action(0, action)]);
        rig.press(Key::Tab);
    }
    rig.press(Key::Escape);
    assert!(!rig.jobs_open());
    take(rig);

    // The selected converted row in Encode. Walk the Tab stops and press
    // Space on each: the four links are four stops in a row.
    let mut seen = Vec::new();
    while !seen.contains(&vec![Asked::Result(JobAction::Reencode)]) {
        assert!(seen.len() < 80, "no Tab stop reached Re-encode: {seen:?}");
        rig.press(Key::Tab);
        rig.press(" ");
        seen.push(take(rig));
        if rig.jobs_open() {
            rig.press(Key::Escape);
        }
    }
    let links: Vec<Vec<Asked>> = seen.iter().rev().take(4).rev().cloned().collect();
    assert_eq!(
        links,
        [
            vec![Asked::AnalyzeResult],
            vec![Asked::CompareResult],
            vec![Asked::Result(JobAction::CloneSettings)],
            vec![Asked::Result(JobAction::Reencode)],
        ]
    );
}

/// A long read is cancelled from Jobs: the document stays, with what was
/// read. Closing every document lets the inspect process go; a new open
/// starts another.
fn cancel_and_close(rig: &mut Rig, scratch: &Scratch) {
    let long = scratch.media("long.obu");
    write_long_stream(&long);
    rig.input(Input::Open(vec![long]));
    let at = rig.session().jobs().len() - 1;
    assert!(matches!(
        rig.session().jobs()[at].state,
        State::Running | State::Queued
    ));
    // The keyboard: Shift+Tab from Close is the last row's Cancel. Space
    // cancels, the row loses its Cancel, and the focus goes to Close:
    // Space closes the list.
    rig.render();
    rig.window.invoke_show_jobs();
    assert!(rig.jobs_open(), "the Jobs list did not open");
    rig.press(Key::Backtab);
    rig.press(" ");
    rig.settle("Cancel handled", |_| true);
    assert!(!rig.session().jobs()[at].can_cancel());
    assert!(rig.jobs_open(), "Cancel closed the Jobs list");
    rig.press(" ");
    assert!(!rig.jobs_open(), "the focus left the Jobs list");
    // Escape closes it as well.
    rig.window.invoke_show_jobs();
    rig.press(Key::Escape);
    assert!(!rig.jobs_open(), "Escape did not close the Jobs list");
    rig.settle("the cancelled read answered", |s| !reading(s));
    let session = rig.session();
    assert_eq!(
        session.analysis().documents().len(),
        2,
        "the document was deleted"
    );
    let doc = &session.analysis().documents()[1];
    // A real race: cancelled before reading (nothing to keep), while
    // reading (the start kept), or after the read ended (all kept). The
    // document never goes away, and Jobs says what happened.
    let job = session.jobs()[at].state;
    match (doc.phase(), doc.summary().map(|s| &s.outcome)) {
        (Phase::Failed { by, .. }, _) => {
            assert_eq!(*by, ReadEnd::Cancel);
            assert_eq!(job, State::Cancelled);
        }
        (_, Some(ScanOutcome::Stopped { problem })) => {
            assert_eq!(problem.kind, ProblemKind::Cancelled);
            assert!(doc.summary().is_some_and(|s| s.obus >= 1));
            assert_eq!(job, State::Cancelled);
            assert!(session.analysis().can_read_again());
        }
        (_, outcome) => {
            assert_eq!(outcome, Some(&ScanOutcome::Complete));
            assert_eq!(job, State::Completed);
        }
    }
    // The first document is still open there.
    assert!(session.inspecting());

    // The keyboard is on the last row's Show when that row goes away (its
    // document is closed): the focus stays in the list, on Close, so Space
    // closes the list.
    rig.window.invoke_show_jobs();
    rig.press(Key::Backtab);
    rig.input(Input::Close);
    rig.settle("one job fewer", |s| s.jobs().len() == 3);
    assert!(rig.jobs_open(), "the Jobs list closed by itself");
    rig.press(" ");
    assert!(rig.asked.borrow().is_empty(), "{:?}", rig.asked.borrow());
    assert!(!rig.jobs_open(), "the focus left the Jobs list");

    // Close both documents: no process is kept, and nothing late arrives.
    rig.input(Input::Close);
    assert!(!rig.session().inspecting(), "the inspect process was kept");
    rig.settle("late answers delivered", |s| !s.analysis().waiting());
    assert_eq!(rig.session().analysis().documents().len(), 0);
    assert_eq!(
        rig.window.global::<studio_app::Analysis>().get_state(),
        AnalysisState::Empty
    );
}

/// The inspect process is killed while a document is open: the document
/// says so, its read is interrupted in Jobs, and Reopen in a new process
/// brings back its selection.
#[cfg(unix)]
fn worker_death(rig: &mut Rig) {
    let small = rig.session().state().items()[0].destination().path.clone();
    rig.input(Input::Open(vec![small]));
    rig.settle("the document read", |s| {
        matches!(phase(s, 0), Some(Phase::Open(_))) && !s.analysis().waiting()
    });
    rig.input(Input::RowClicked(2));
    rig.settle("the selection", |s| {
        s.analysis().shown().and_then(|d| d.selected()).is_some() && !s.analysis().waiting()
    });
    let pid = inspect_child();
    let killed = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .status();
    assert!(killed.is_ok_and(|s| s.success()), "could not kill {pid}");
    rig.settle("the death noticed", |s| {
        matches!(phase(s, 0), Some(Phase::Failed { .. }))
    });
    assert!(matches!(
        phase(rig.session(), 0),
        Some(Phase::Failed {
            by: ReadEnd::EngineStopped,
            ..
        })
    ));
    assert!(!rig.session().inspecting());
    let last = rig.session().jobs().len() - 1;
    assert_eq!(rig.session().jobs()[last].state, State::Interrupted);
    assert_eq!(rig.rows()[last].2, "Interrupted");
    rig.input(Input::Reopen);
    rig.settle("the document read again", |s| {
        s.analysis()
            .shown()
            .and_then(|d| d.selected())
            .is_some_and(|s| s.position == studio_app::analysis::Position::Row(2))
            && !s.analysis().waiting()
    });
    assert!(rig.session().inspecting());
    assert!(inspect_child() != pid, "the dead process came back");
}

/// This process's one child that runs the inspect engine, once there is
/// exactly one (a released one may take a moment to exit).
#[cfg(unix)]
fn inspect_child() -> u32 {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        if let Some(pid) = inspect_children().and_then(|c| (c.len() == 1).then(|| c[0])) {
            return pid;
        }
        assert!(Instant::now() < deadline, "not one inspect process");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
fn inspect_children() -> Option<Vec<u32>> {
    engine_children("inspect")
}

#[cfg(unix)]
fn engine_children(role: &str) -> Option<Vec<u32>> {
    let listing = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,args="])
        .output()
        .ok()?;
    let me = std::process::id();
    let children: Vec<u32> = String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse::<u32>().ok()?;
            let parent = words.next()?.parse::<u32>().ok()?;
            let args: Vec<&str> = words.collect();
            let inspect =
                args.first().is_some_and(|a| a.contains(ENGINE_NAME)) && args.get(1) == Some(&role);
            (parent == me && inspect).then_some(pid)
        })
        .collect();
    Some(children)
}

/// Quits with documents open in Analyze and starts again, three times:
/// unchanged files come back with their view; only the shown document is
/// read, and another one is read when it is shown; a replaced file waits,
/// without a read, until it is read as new; a moved one waits until it is
/// located, and is checked there. A read under way at a crash is read
/// again from the start.
fn restart(rig: &mut Rig, scratch: &Scratch) {
    let small = scratch.media("small.ivf");
    let large = scratch.media("large.ivf");
    rig.input(Input::Close);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    rig.input(Input::Open(vec![large.clone(), small.clone()]));
    rig.settle("both read", |s| !reading(s));
    rig.input(Input::RowClicked(3));
    rig.input(Input::ToggleBytes);
    rig.settle("the view set", |s| {
        s.analysis().shown().and_then(|d| d.selected()).is_some() && !s.analysis().waiting()
    });
    let selected = |s: &Session| {
        s.analysis()
            .shown()
            .and_then(|d| d.selected())
            .map(|s| s.row.index)
    };
    let chosen = selected(rig.session());

    // Unchanged: Analyze is shown again and the shown file is read before
    // its view comes back. The other one waits until it is shown.
    rig.start(scratch);
    assert_eq!(rig.session().state().workspace(), Workspace::Analyze);
    assert_eq!(phase(rig.session(), 0), Some(&Phase::Unread));
    rig.settle("the shown document read again", |s| {
        !reading(s) && selected(s).is_some()
    });
    let analysis = rig.session().analysis();
    assert_eq!(analysis.documents().len(), 2);
    assert_eq!(analysis.shown_index(), 1);
    assert_eq!(phase(rig.session(), 0), Some(&Phase::Unread));
    assert_eq!(selected(rig.session()), chosen);
    assert!(
        !rig.session()
            .analysis()
            .shown()
            .is_some_and(|d| d.bytes().shown)
    );

    // Replaced, and moved, while the app was closed.
    rig.stop();
    fs::write(&large, b"DKIF but not the same file").unwrap_or_else(|e| unreachable!("{e}"));
    let moved = scratch.media("moved.ivf");
    fs::rename(&small, &moved).unwrap_or_else(|e| unreachable!("{e}"));
    rig.start(scratch);
    let session = rig.session();
    assert_eq!(phase(session, 1), Some(&Phase::Missing));
    assert_eq!(phase(session, 0), Some(&Phase::Unread));
    assert!(!session.inspecting());
    assert_eq!(
        rig.window.global::<studio_app::Analysis>().get_state(),
        AnalysisState::Attention
    );
    // Locate: the session asks where it is; there it is the same file,
    // checked by the engine, so its view comes back.
    assert_eq!(rig.input(Input::Resolve), [UiEffect::ShowLocateDialog]);
    rig.session().locate_picked(Some(moved));
    rig.settle("the moved file read", |s| {
        !reading(s) && selected(s).is_some()
    });
    assert_eq!(selected(rig.session()), chosen);
    // The replaced one, once shown: its size differs, so the engine refuses
    // it before it scans. It waits as changed, and Jobs has no read of it.
    rig.input(Input::Show(0));
    rig.settle("the replaced file checked", |s| !reading(s));
    let session = rig.session();
    assert!(matches!(phase(session, 0), Some(Phase::Changed { .. })));
    assert!(!reading(session));
    assert!(
        !session
            .jobs()
            .iter()
            .any(|j| matches!(j.work, studio_app::jobs::Work::Inspect(0, _)))
    );
    assert!(session.analysis().documents()[0].summary().is_none());
    // It is read as new only on request, with no old view.
    rig.input(Input::Resolve);
    rig.settle("read as new", |s| !reading(s));
    assert!(matches!(phase(rig.session(), 0), Some(Phase::Open(_))));
    assert_eq!(selected(rig.session()), None);

    // A crash during a read: the journal has the document and no part of
    // its read, and the next start reads the whole file again.
    let long = scratch.media("long.obu");
    rig.input(Input::Open(vec![long]));
    let at_crash = wait_for_journal(scratch, "long.obu");
    rig.stop();
    fs::write(scratch.journal(), at_crash).unwrap_or_else(|e| unreachable!("{e}"));
    rig.start(scratch);
    rig.settle("the long file read", |s| !reading(s));
    let long_doc = rig
        .session()
        .analysis()
        .documents()
        .iter()
        .find(|d| d.path().ends_with("long.obu"))
        .and_then(|d| d.summary().cloned())
        .unwrap_or_else(|| unreachable!("the long file was not read again"));
    assert_eq!(
        (long_doc.obus, long_doc.outcome),
        (33, ScanOutcome::Complete)
    );
}

/// Waits until the journal on disk contains `needle`.
fn wait_for_journal(scratch: &Scratch, needle: &str) -> String {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    loop {
        let text = fs::read_to_string(scratch.journal()).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "the journal never said {needle:?}: {text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A journal that does not parse restores nothing and says so; the file
/// is kept beside it. One whose view alone does not parse restores the
/// list of files, and a copy of it as it was is kept beside it.
fn corrupt_storage(rig: &mut Rig, lifecycle: &Scratch) {
    let scratch = Scratch::new("corrupt");
    fs::write(scratch.journal(), br#"{"version": 2, "items": "#)
        .unwrap_or_else(|e| unreachable!("{e}"));
    rig.start(&scratch);
    let session = rig.session();
    assert_eq!(session.state().workspace(), Workspace::Encode);
    assert_eq!(session.analysis().documents().len(), 0);
    assert!(session.state().restored().is_none());
    assert!(matches!(
        session.state().journal_problem(),
        Some(JournalProblem::MovedAside(_))
    ));
    assert!(scratch.data().join("queue.json.corrupt-1").is_file());
    rig.stop();

    // The last session's journal, with a view no build of this version
    // wrote.
    let scratch = Scratch::new("view-unreadable");
    let text = fs::read(lifecycle.journal()).unwrap_or_default();
    let mut journal: serde_json::Value =
        serde_json::from_slice(&text).unwrap_or_else(|e| unreachable!("{e}"));
    let files = journal["items"].as_array().map_or(0, Vec::len);
    assert!(files > 0);
    journal["view"]["workspace"] = "decode".into();
    let written = serde_json::to_vec(&journal).unwrap_or_default();
    fs::write(scratch.journal(), &written).unwrap_or_else(|e| unreachable!("{e}"));
    rig.start(&scratch);
    let session = rig.session();
    assert_eq!(session.state().items().len(), files);
    assert_eq!(session.state().workspace(), Workspace::Encode);
    assert_eq!(session.analysis().documents().len(), 0);
    let copy = scratch.data().join("queue.json.corrupt-1");
    assert!(matches!(
        session.state().journal_problem(),
        Some(JournalProblem::ViewUnreadable(at)) if *at == copy
    ));
    assert!(
        session
            .analysis()
            .notice_line()
            .is_some_and(|n| n.contains("none was restored")),
        "{:?}",
        session.analysis().notice_line()
    );
    // The copy holds the file as it was; the journal now saves the list.
    assert_eq!(fs::read(&copy).unwrap_or_default(), written);
    rig.stop();
}

/// Without an engine: the first switch to Analyze is drawn, and a read
/// that cannot start fails as a failure, never as interrupted.
#[test]
fn a_read_whose_engine_did_not_start_fails() {
    let (tx, _rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let missing = Err("no engine in this test".to_owned());
    let mut session = Session::new(AppState::default(), missing, post, None);
    let outcome = session.dispatch(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );
    assert!(outcome.analysis, "the first Analyze was not drawn");
    session.analysis_input(Input::Open(vec![PathBuf::from("stream.obu")]));
    assert!(
        matches!(
            phase(&session, 0),
            Some(Phase::Failed { message, by: ReadEnd::Failure }) if message.contains("did not start")
        ),
        "{:?}",
        phase(&session, 0)
    );
    assert!(!session.inspecting());
    assert_eq!(
        session.jobs().iter().map(|j| j.state).collect::<Vec<_>>(),
        [State::Failed]
    );
}

/// A data folder that cannot be written: what was saved is restored and
/// checked as usual, but no save is claimed; Encode and Analyze both say
/// that nothing is saved, and the journal stays as it was.
#[cfg(unix)]
fn read_only_storage(rig: &mut Rig) {
    let scratch = Scratch::new("read-only");
    let stream = scratch.media("small.obu");
    fs::write(&stream, [0x01, 0x08]).unwrap_or_else(|e| unreachable!("{e}"));
    rig.start(&scratch);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    rig.input(Input::Open(vec![stream.clone()]));
    rig.settle("read", |s| !reading(s));
    rig.stop();
    let before = fs::read(scratch.journal()).unwrap_or_default();
    assert!(String::from_utf8_lossy(&before).contains("small.obu"));
    set_read_only(&scratch.data(), true);
    rig.start(&scratch);
    rig.settle("read again", |s| !reading(s));
    assert!(matches!(phase(rig.session(), 0), Some(Phase::Open(_))));
    rig.input(Input::Close);
    rig.settle("the save failed", |s| s.state().save_error().is_some());
    assert!(
        rig.session()
            .analysis()
            .notice_line()
            .is_some_and(|n| n.contains("cannot be saved")),
        "{:?}",
        rig.session().analysis().notice_line()
    );
    assert_eq!(fs::read(scratch.journal()).unwrap_or_default(), before);
    rig.stop();
    set_read_only(&scratch.data(), false);
}
