// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A destination check that takes 2 s, in the real compiled window with the
//! real engine and a real source: while the check waits, the window thread
//! keeps drawing frames and handling intents, and Convert does not start.
//! When the answer arrives, Convert goes on and the file converts.
//!
//! The disk of the checks is the real one, except that a question about the
//! destination takes 2 s, as on a slow network path. Runs headless on
//! Slint's software renderer and prints what it measured. Build the engine
//! first (`cargo build -p studio-engine`, same profile).

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, PlatformError, Rgb8Pixel};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::queue::ItemState;
use studio_app::recovery::{Disk, FileState, Kind, RealDisk};
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::workspace::Workspace;
use studio_domain::protocol::BuildIdentity;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 680);
const DELAY: Duration = Duration::from_secs(2);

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

/// The real disk, except that once `slow` is set, a question about `path`
/// takes [`DELAY`].
struct SlowPath {
    path: PathBuf,
    slow: AtomicBool,
}

impl Disk for SlowPath {
    fn kind(&self, path: &Path) -> Kind {
        if self.slow.load(Ordering::SeqCst) && path == self.path {
            std::thread::sleep(DELAY);
        }
        RealDisk.kind(path)
    }

    fn fingerprint(&self, path: &Path) -> FileState {
        RealDisk.fingerprint(path)
    }
}

/// A fresh directory, removed afterwards.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "studio-app-destination-check-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        ok(fs::create_dir_all(&dir));
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A progressive 8-bit 4:2:0 Y4M of `frames` grey pictures.
fn write_y4m(path: &Path, frames: usize) {
    let (width, height) = (64_usize, 36_usize);
    let mut bytes = format!("YUV4MPEG2 W{width} H{height} F25:1 Ip A1:1 C420jpeg\n").into_bytes();
    for _ in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        bytes.resize(bytes.len() + width * height * 3 / 2, 128);
    }
    ok(fs::write(path, bytes));
}

/// Delivers the answers of the session's workers until `done` holds.
fn settle(
    session: &mut Session,
    rx: &Receiver<(Route, Delivery)>,
    what: &str,
    done: impl Fn(&Session) -> bool,
) {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    while !done(session) {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "waiting for {what}");
        if let Ok((route, delivery)) = rx.recv_timeout(Duration::from_millis(20)) {
            let _ = session.deliver(route, delivery, Instant::now());
        }
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn the_window_keeps_drawing_while_a_slow_destination_check_waits() {
    let scratch = Scratch::new();
    let source = scratch.0.join("clip.y4m");
    write_y4m(&source, 2);
    let destination = scratch.0.join("clip.ivf");
    let disk = Arc::new(SlowPath {
        path: destination.clone(),
        slow: AtomicBool::new(false),
    });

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
    let mut session = Session::new(AppState::new(Startup::default()), Ok(engine()), post, None)
        .with_disk(disk.clone());
    let client = BuildIdentity {
        name: "studio-app-destination-check-test".into(),
        version: "0".into(),
    };
    session.start_hello(client, Instant::now());
    settle(&mut session, &rx, "the engine", |s| {
        s.state().capabilities().is_some()
    });
    let _ = session.dispatch(Intent::PresetEdited(10), Instant::now());
    let _ = session.dispatch(Intent::FilesOpened(vec![source]), Instant::now());
    settle(&mut session, &rx, "the source and its name", |s| {
        s.state().items()[0].state() == ItemState::Waiting && !s.state().checks_destinations()
    });
    assert_eq!(session.state().items()[0].destination().path, destination);

    // From now on the destination takes 2 s to answer.
    disk.slow.store(true, Ordering::SeqCst);
    let pressed = Instant::now();
    let _ = session.dispatch(Intent::ConvertRequested, pressed);
    let convert_took = pressed.elapsed();
    assert_eq!(
        session.state().blocker().map(|b| b.text).as_deref(),
        Some("Checking destinations…")
    );

    let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
    let mut frames = 0_u32;
    // The gaps cover all the time from Convert to the start, so every call on
    // the window thread in that time, Convert and the last delivery included,
    // is inside one gap. The time of one frame does not count.
    let mut last_frame = pressed;
    let mut longest_gap = Duration::ZERO;
    let mut longest_intent = Duration::ZERO;
    let mut intents = 0_u32;
    let mut workspace = Workspace::Analyze;
    let deadline = pressed + ANSWER_TIMEOUT;
    let started = loop {
        assert!(Instant::now() < deadline, "waiting for the start");
        if let Ok((route, delivery)) = rx.recv_timeout(Duration::from_millis(16)) {
            let _ = session.deliver(route, delivery, Instant::now());
        }
        if session.state().items()[0].attempt().is_some() {
            longest_gap = longest_gap.max(last_frame.elapsed());
            break pressed.elapsed();
        }
        // An intent every few frames, as a user would switch workspaces.
        if frames.is_multiple_of(4) {
            let at = Instant::now();
            let _ = session.dispatch(Intent::WorkspaceRequested(workspace), at);
            longest_intent = longest_intent.max(at.elapsed());
            assert_eq!(session.state().workspace(), workspace, "intent {intents}");
            intents += 1;
            workspace = if workspace == Workspace::Analyze {
                Workspace::Encode
            } else {
                Workspace::Analyze
            };
        }
        studio_app::render(&window, session.state(), Instant::now());
        platform.request_redraw();
        assert!(platform.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, SIZE.0 as usize);
        }));
        frames += 1;
        longest_gap = longest_gap.max(last_frame.elapsed());
        last_frame = Instant::now();
    };
    eprintln!(
        "destination check of {DELAY:?}: Convert returned in {convert_took:?}; the file \
         started after {started:?}; meanwhile {frames} frames drawn (longest gap \
         {longest_gap:?}) and {intents} intents handled (longest {longest_intent:?})"
    );
    assert!(started >= DELAY, "started after {started:?}");
    assert!(
        convert_took < Duration::from_millis(500),
        "{convert_took:?}"
    );
    // With `started >= DELAY`, gaps under 500 ms also mean that the window
    // drew frames all through the check, at whatever speed the runner draws.
    assert!(longest_gap < Duration::from_millis(500), "{longest_gap:?}");
    assert!(
        longest_intent < Duration::from_millis(500),
        "{longest_intent:?}"
    );

    settle(&mut session, &rx, "the conversion", |s| {
        !s.state().running()
    });
    assert_eq!(session.state().items()[0].state(), ItemState::Completed);
    assert!(destination.is_file());
}
