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

use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, PlatformError, Rgb8Pixel};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::queue::ItemState;
use studio_app::session::{ExperimentInput, Route, Session};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::{AppWindow, Experiment, Opening};
use studio_domain::protocol::BuildIdentity;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 680);

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn ok<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    result.unwrap_or_else(|e| unreachable!("{e}"))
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
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "studio-app-experiment-space-{}",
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

#[test]
fn the_preview_shows_the_free_space_and_warns_without_blocking_queue() {
    let scratch = Scratch::new();
    let source = scratch.0.join("clip.y4m");
    write_y4m(&source, 2);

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
}
