// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Investigations in the real compiled window, with the real engine and
//! real files: notes and bookmarks are made with the keyboard, saved to an
//! investigation file and opened again; a moved folder is relinked by
//! content, and a missing file, a changed file of the same name and size,
//! another codec and an unknown file version are handled without the loss
//! of a note.
//!
//! Runs headless on Slint's software renderer: one test function, because a
//! process has one Slint platform. The engine is looked up next to the app
//! binary; build it first (`cargo build -p studio-engine`). Set
//! `SPLOT_STUDIO_TEST_SNAPSHOTS` to a folder to keep renders of the panel.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString};
use studio_app::analysis::{self, Phase};
use studio_app::compare::pictures::{Input as PicturesInput, Mode as PicturesMode};
use studio_app::compare::{self, Status};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::investigation::{self, Input, Target};
use studio_app::queue::ItemState;
use studio_app::session::{Route, Session, UiEffect};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, BookmarkRow, Investigation, Opening, journal};
use studio_domain::analysis::SourceDigest;
use studio_domain::compare::{AlignmentBasis, Side};
use studio_domain::identity::IdentityCompletion;
use studio_domain::protocol::BuildIdentity;
use studio_domain::timeline::TimelineTarget;

#[path = "investigation/first_difference.rs"]
mod first_difference;

/// Long enough for a debug-build encode of a tiny clip.
const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 680);

/// AV2 conformance streams of the engine tests. `A` has four 64 x 64 pictures.
const A: &[u8] = include_bytes!("../../studio-engine/tests/inspect/fixtures/syn-lcr-64x64.ivf");
const B: &[u8] =
    include_bytes!("../../studio-engine/tests/inspect/fixtures/syn-output-ci-2frame-64x64.ivf");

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

/// The value of `result`. An error panics at the line of the caller; a
/// closure in this body would report its own line.
#[track_caller]
fn ok<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => unreachable!("{error}"),
    }
}

/// A fresh directory, removed afterwards.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("studio-app-investigation-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        ok(fs::create_dir_all(dir.join("data")));
        Self(dir)
    }

    /// A folder with `a.ivf` and `b.ivf` in `clips`, written now.
    fn folder(&self, name: &str, a: &[u8], b: &[u8]) -> PathBuf {
        let folder = self.0.join(name);
        ok(fs::create_dir_all(folder.join("clips")));
        ok(fs::write(folder.join("clips").join("a.ivf"), a));
        ok(fs::write(folder.join("clips").join("b.ivf"), b));
        folder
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
    ok(fs::write(path, bytes));
}

/// Every file under `folder` with its bytes and modification time.
fn files(folder: &Path) -> BTreeMap<PathBuf, (Vec<u8>, Option<SystemTime>)> {
    let mut found = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in ok(fs::read_dir(&folder)).map(ok) {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let modified = entry.metadata().ok().and_then(|m| m.modified().ok());
                found.insert(path.clone(), (ok(fs::read(&path)), modified));
            }
        }
    }
    found
}

/// The window, the session behind it and the inputs the panel sent.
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
        let (startup, journal) = scratch.startup();
        let writer = ok(journal::Writer::spawn(journal, |_| {}));
        let session = Session::new(AppState::new(startup), Ok(engine()), post, Some(writer));
        let inputs: Rc<RefCell<Vec<Input>>> = Rc::default();
        studio_app::bind_investigation(window, {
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
            name: "studio-app-investigation-test".into(),
            version: "0".into(),
        };
        rig.session.start_hello(client, Instant::now());
        rig.settle("the engine answered", ANSWER_TIMEOUT, |s| {
            s.state().capabilities().is_some()
        });
        rig
    }

    fn render(&self) {
        studio_app::render(&self.window, self.session.state(), Instant::now());
        studio_app::render_analysis(&self.window, self.session.analysis());
        studio_app::render_compare(&self.window, self.session.compare());
        studio_app::render_investigation(&self.window, &self.session);
    }

    /// Hands the panel's inputs to the session and delivers the engine's
    /// answers until `done` holds. Then redraws.
    fn settle(&mut self, what: &str, timeout: Duration, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            let inputs: Vec<Input> = self.inputs.borrow_mut().drain(..).collect();
            for input in inputs {
                self.session.investigation_input(input, Instant::now());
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
        self.render();
    }

    /// Waits until the shown document is read to its end and nothing is asked.
    fn read(&mut self, what: &str) {
        self.settle(what, ANSWER_TIMEOUT, |s| {
            s.analysis().shown().is_some_and(|d| d.digest().is_some()) && !s.analysis().waiting()
        });
    }

    fn analyze(&mut self, input: analysis::Input, what: &str) {
        self.session.analysis_input(input);
        self.settle(what, ANSWER_TIMEOUT, |s| !s.analysis().waiting());
    }

    /// Dispatches `intent`, then delivers worker answers while a destination
    /// check is awaited, as the window goes on between frames.
    fn dispatch(&mut self, intent: Intent) {
        self.session.dispatch(intent, Instant::now());
        self.settle("the destination check", ANSWER_TIMEOUT, |s| {
            !s.state().checks_destinations()
        });
    }

    fn convert(&mut self, source: &Path) {
        self.dispatch(Intent::FilesOpened(vec![source.to_path_buf()]));
        self.settle("the file read", ANSWER_TIMEOUT, |s| {
            s.state()
                .items()
                .iter()
                .all(|i| i.state() != ItemState::Probing)
        });
        self.dispatch(Intent::ConvertRequested);
        self.settle("the encode", JOB_TIMEOUT, |s| !s.state().running());
        assert_eq!(
            self.session.state().items()[0].state(),
            ItemState::Completed
        );
    }

    /// Picks one side of the comparison, as the Compare dialog does.
    fn pick(&mut self, side: Side, path: &Path) {
        let outcome = self
            .session
            .compare_input(compare::Input::Pick(side), Instant::now());
        assert!(outcome.ui.contains(&UiEffect::ShowCompareDialog));
        self.session.compare_picked_for(
            self.session.compare_dialog_generation(),
            Some(path.to_path_buf()),
        );
    }

    fn compared(&mut self, what: &str) {
        self.settle(what, ANSWER_TIMEOUT, |s| {
            matches!(
                s.compare().status(),
                Status::Ready(_) | Status::Failed { .. }
            )
        });
    }

    /// Saves as the Save action does, without its dialog and thread.
    fn save(&mut self, path: &Path) -> Result<(), String> {
        let snapshot = self.session.investigation_snapshot();
        let held = (
            snapshot.view.investigation.clone(),
            snapshot.view.experiment.clone(),
            snapshot.view.curves.clone(),
        );
        let saved = investigation::save(path, snapshot, None).map_err(|e| e.to_string());
        self.session
            .investigation_saved(saved.clone().map(|_| held));
        self.render();
        saved.map(drop)
    }

    /// Opens as the Open action does, without its dialog and thread.
    fn open_file(&mut self, path: &Path) -> Result<investigation::Loaded, String> {
        let loaded = investigation::load(path).map_err(|e| e.to_string());
        match &loaded {
            Ok(loaded) => {
                self.session
                    .investigation_opened(loaded.clone(), Instant::now());
            }
            Err(error) => {
                self.session.investigation_said(error.clone(), true);
            }
        }
        self.render();
        loaded
    }

    fn global(&self) -> Investigation<'_> {
        self.window.global::<Investigation>()
    }

    fn rows(&self) -> Vec<BookmarkRow> {
        self.global().get_bookmarks().iter().collect()
    }

    fn selected(&self) -> Option<u64> {
        self.session
            .analysis()
            .shown()
            .and_then(|d| d.selected())
            .map(|s| s.row.index)
    }

    fn output(&self) -> Option<u64> {
        self.session
            .analysis()
            .shown()
            .and_then(|d| d.timeline().selection())
            .and_then(|selection| selection.output_ordinal)
    }

    fn phase(&self) -> &Phase {
        self.session
            .analysis()
            .shown()
            .map_or(&Phase::Unread, |d| d.phase())
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    fn type_text(&self, text: &str) {
        for c in text.chars() {
            self.press(c);
        }
    }

    /// Moves the keyboard focus `stops` stops on, presses Return there and
    /// returns what the panel sent. The inputs stay for the next settle.
    fn tab_return(&self, stops: usize) -> Vec<Input> {
        for _ in 0..stops {
            self.press(Key::Tab);
        }
        self.press(Key::Return);
        self.inputs.borrow().clone()
    }

    fn pixels(&self) -> Vec<Rgb8Pixel> {
        self.window.window().request_redraw();
        let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
        self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, SIZE.0 as usize);
        });
        buffer
    }

    /// Whether the panel is open: its right edge (12 px from the right of
    /// the window) is drawn where no workspace reaches.
    fn panel_open(&self) -> bool {
        let pixels = self.pixels();
        let width = SIZE.0 as usize;
        let at = |x: usize, y: usize| pixels[y * width + x];
        let background = at(width - 5, SIZE.1 as usize - 5);
        (100..300).all(|y| at(width - 13, y) != background)
    }

    fn snapshot(&self, scheme: slint::language::ColorScheme, scale: f32, file_name: &str) {
        self.snapshot_at(
            scheme,
            scale,
            slint::LogicalSize::new(960.0, 680.0),
            file_name,
        );
    }

    fn snapshot_at(
        &self,
        scheme: slint::language::ColorScheme,
        scale: f32,
        logical: slint::LogicalSize,
        file_name: &str,
    ) {
        use std::io::Write;
        let Some(folder) = std::env::var_os("SPLOT_STUDIO_TEST_SNAPSHOTS").map(PathBuf::from)
        else {
            return;
        };
        ok(fs::create_dir_all(&folder));
        let native = self.window.window();
        let size = native.size();
        let palette = self.window.global::<studio_app::Palette>();
        let old_scheme = palette.get_color_scheme();
        let old_scale = native.scale_factor();
        palette.set_color_scheme(scheme);
        native.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        native.set_size(logical);
        slint::platform::update_timers_and_animations();
        native.request_redraw();
        let (width, height) = (native.size().width, native.size().height);
        let mut pixels = vec![Rgb8Pixel::default(); (width * height) as usize];
        // The labels change on the first frame. The control backgrounds animate.
        self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
        std::thread::sleep(Duration::from_millis(220));
        slint::platform::update_timers_and_animations();
        native.request_redraw();
        assert!(self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        }));
        let mut out = ok(fs::File::create(folder.join(file_name)));
        ok(write!(out, "P6\n{width} {height}\n255\n"));
        let rgb: Vec<_> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        ok(out.write_all(&rgb));
        native.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: old_scale,
        });
        native.set_size(size);
        palette.set_color_scheme(old_scheme);
    }
}

/// The digest and the first byte of the bookmark at `index`.
fn target(session: &Session, index: usize) -> (SourceDigest, u64, Option<u64>) {
    let Target::Stream {
        digest,
        offset,
        output,
        ..
    } = &session.investigation().record().bookmarks[index].target
    else {
        unreachable!("bookmark {index} is not of a stream");
    };
    (digest.clone(), *offset, *output)
}

/// The investigation file at `from`, changed and written to `to`.
fn rewrite(from: &Path, to: &Path, change: impl FnOnce(&mut serde_json::Value)) {
    let mut value: serde_json::Value = ok(serde_json::from_slice(&ok(fs::read(from))));
    change(&mut value);
    ok(fs::write(to, ok(serde_json::to_vec(&value))));
}

#[test]
#[allow(clippy::too_many_lines)]
fn an_investigation_is_saved_opened_and_relinked_in_the_running_window() {
    let scratch = Scratch::new();
    let work = scratch.folder("work", A, B);
    let (a, b) = (
        work.join("clips").join("a.ivf"),
        work.join("clips").join("b.ivf"),
    );
    let source = work.join("clips").join("clip.y4m");
    write_y4m(&source, 2);

    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    ok(slint::platform::set_platform(Box::new(Headless(
        platform.clone(),
    ))));
    let window = ok(studio_app::new_window());
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    ok(window.show());

    // One real job, so that the queue has something an open must not change.
    let mut rig = Rig::open(&platform, &window, &scratch);
    rig.dispatch(Intent::PresetEdited(10));
    rig.dispatch(Intent::CrfEdited(50));
    rig.convert(&source);
    let jobs = rig.session.state().items().to_vec();

    // Two streams in Analyze. The timeline of `a` gives an output picture.
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    rig.session
        .analysis_input(analysis::Input::Open(vec![a.clone(), b.clone()]));
    rig.analyze(analysis::Input::Show(0), "both streams read");
    rig.read("stream a");
    assert_eq!(rig.global().get_label(), "Investigation");
    assert!(!rig.global().get_can_bookmark());
    assert_eq!(
        rig.global().get_bookmark_hint(),
        "Select an element in Analyze first."
    );
    rig.session.analysis_input(analysis::Input::TimelineBuild);
    rig.settle("the timeline", ANSWER_TIMEOUT, |s| {
        s.analysis().shown().is_some_and(|d| {
            d.timeline().completion() == Some(&IdentityCompletion::Complete) && !d.timeline().busy()
        })
    });
    rig.session
        .analysis_input(analysis::Input::TimelineSelect(TimelineTarget::Output {
            index: 2,
        }));
    rig.settle("output 2 selected", ANSWER_TIMEOUT, |s| {
        s.analysis().shown().is_some_and(|d| {
            !d.timeline().busy()
                && d.timeline()
                    .selection()
                    .is_some_and(|t| t.output_ordinal == Some(2))
        }) && !s.analysis().waiting()
    });
    let picture = rig.selected().unwrap_or_else(|| unreachable!("no element"));
    assert!(rig.global().get_can_bookmark());

    // The panel, with the keyboard only. It opens on the notes.
    window.invoke_show_investigation();
    assert!(rig.panel_open(), "the panel did not open");
    rig.type_text("Seam in picture 2.");
    rig.settle("the notes", ANSWER_TIMEOUT, |_| true);
    assert_eq!(
        rig.session.investigation().record().notes,
        "Seam in picture 2."
    );
    // Tab leaves the editor. The next stop is Add Bookmark.
    assert_eq!(rig.tab_return(1), [Input::Add]);
    rig.settle("the first bookmark", ANSWER_TIMEOUT, |_| true);
    assert_eq!(
        rig.session.investigation().record().notes,
        "Seam in picture 2.",
        "Tab or Return changed the notes"
    );
    assert_eq!(rig.global().get_label(), "Investigation \u{b7} 1");
    let (digest_a, first_byte, output) = target(&rig.session, 0);
    assert_eq!(output, Some(2));
    assert_eq!(
        Some(&digest_a),
        rig.session.analysis().shown().and_then(|d| d.digest())
    );
    // The next stop is the note of the new bookmark.
    rig.press(Key::Tab);
    rig.type_text("Starts here");
    rig.settle("the bookmark note", ANSWER_TIMEOUT, |_| true);
    assert_eq!(
        rig.session.investigation().record().bookmarks[0].note,
        "Starts here"
    );
    let rows = rig.rows();
    assert!(
        rows[0].title.starts_with("a.ivf \u{b7} OBU ") && rows[0].title.ends_with("output 3"),
        "{}",
        rows[0].title
    );
    assert!(rows[0].usable && rows[0].state.starts_with("Verified."));
    rig.snapshot(
        slint::language::ColorScheme::Light,
        1.0,
        "investigation-light.ppm",
    );
    rig.snapshot(
        slint::language::ColorScheme::Dark,
        2.0,
        "investigation-dark-2x.ppm",
    );
    // Escape closes the panel from a text field.
    rig.press(Key::Escape);
    assert!(!rig.panel_open(), "Escape did not close the panel");

    // A second bookmark on a plain element, then the user moves on.
    rig.analyze(analysis::Input::RowClicked(1), "row 1 selected");
    let plain = rig.selected().unwrap_or_else(|| unreachable!("no element"));
    assert_ne!(plain, picture);
    assert_eq!(rig.output(), None);
    rig.inputs.borrow_mut().push(Input::Add);
    rig.settle("the second bookmark", ANSWER_TIMEOUT, |_| true);
    assert_eq!(target(&rig.session, 1).2, None);

    // Go to, with the keyboard: Add Bookmark, the note, then Go to. The
    // timeline is complete, so the output picture is selected again.
    window.invoke_show_investigation();
    assert_eq!(rig.tab_return(3), [Input::Go(0)]);
    assert!(!rig.panel_open(), "Go to left the panel open");
    rig.settle("the bookmarked picture", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
            && s.analysis()
                .shown()
                .is_some_and(|d| !d.timeline().busy() && d.timeline().selection().is_some())
    });
    assert_eq!((rig.selected(), rig.output()), (Some(picture), Some(2)));

    // Remove, with the keyboard: the last stop of the second bookmark. The
    // focus then goes to Close, and Space closes the panel.
    rig.inputs.borrow_mut().push(Input::Add);
    rig.settle("a third bookmark", ANSWER_TIMEOUT, |_| true);
    window.invoke_show_investigation();
    assert_eq!(rig.tab_return(10), [Input::Remove(2)]);
    rig.settle("the bookmark removed", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.session.investigation().record().bookmarks.len(), 2);
    assert!(rig.panel_open(), "Remove closed the panel");
    rig.press(" ");
    assert!(!rig.panel_open(), "the focus left the panel");
    assert!(rig.inputs.borrow().is_empty(), "{:?}", rig.inputs.borrow());

    // A comparison of the two streams under a policy of the user.
    rig.pick(Side::A, &a);
    rig.pick(Side::B, &b);
    rig.compared("the pair");
    rig.session
        .compare_input(compare::Input::Offset(1), Instant::now());
    rig.session
        .compare_input(compare::Input::Grain(false), Instant::now());
    // The picture view of the user: a wipe on side A, zoomed.
    let mode_index = |rig: &Rig, label: &str| {
        compare::pictures::view(rig.session.compare_pictures())
            .modes
            .iter()
            .position(|mode| *mode == label)
            .unwrap_or_else(|| unreachable!("{label} is not offered"))
    };
    for input in [
        PicturesInput::Mode(mode_index(&rig, "Wipe")),
        PicturesInput::Wipe(300),
        PicturesInput::Show(Side::A),
        PicturesInput::Zoom(2),
    ] {
        rig.session.compare_pictures_input(input);
    }
    let saved_view = rig.session.compare_pictures().saved_view();
    assert_eq!(
        (
            saved_view.mode,
            saved_view.side,
            saved_view.wipe,
            saved_view.zoom
        ),
        (PicturesMode::Wipe, Side::A, 300, 2)
    );
    rig.analyze(analysis::Input::RowClicked(1), "row 1 selected again");

    // Save. The file names the media. It does not contain them.
    assert!(rig.session.investigation().unsaved());
    let file = work.join("seam.json");
    assert_eq!(rig.save(&file), Ok(()));
    assert!(!rig.session.investigation().unsaved());
    assert_eq!(rig.global().get_status(), "Studio saved the investigation.");
    assert!(!rig.global().get_status_problem());
    let written = ok(fs::read(&file));
    assert!(written.len() < 16 * 1024, "{} bytes", written.len());
    // A second save to the same name replaces nothing.
    let refused = rig.save(&file);
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.contains("Choose a new name")),
        "{refused:?}"
    );
    assert!(rig.global().get_status_problem());
    assert_eq!(ok(fs::read(&file)), written);
    let before = files(&work);
    let saved_documents = rig.session.analysis().saved();
    let saved_comparison = rig.session.compare().saved();
    let saved_record = rig.session.investigation().record().clone();
    assert!(saved_comparison.as_ref().is_some_and(|c| {
        c.setup.basis == AlignmentBasis::AssumedOffset { offset: 1 } && c.identity.is_some()
    }));

    // The report of what this session read: verified, with file names only.
    let report = rig.session.investigation_report();
    for expected in [
        format!(
            "1. a.ivf\n    Identity: verified in this session. SHA-256 {}, {} bytes.\n",
            digest_a.sha256,
            A.len()
        ),
        "    Validation: not computed.\n".to_owned(),
        "Comparison\n    Read and verified in this session.\n    Side A: a.ivf\n".to_owned(),
        "    Film grain: not applied\n".to_owned(),
        "    Metrics: not computed.\n".to_owned(),
        format!(
            "    Evidence: verified in this session. An open stream has SHA-256 {}.\n    \
             Note: Starts here\n",
            digest_a.sha256
        ),
    ] {
        assert!(
            report.contains(&expected),
            "{expected:?} is not in:\n{report}"
        );
    }
    for private in [scratch.0.to_string_lossy().as_ref(), "clips"] {
        assert!(!report.contains(private), "{private} is in:\n{report}");
    }

    // The user goes on: other notes, no bookmark, no document, no pair.
    rig.inputs.borrow_mut().extend([
        Input::Notes("something else".into()),
        Input::Remove(1),
        Input::Remove(0),
    ]);
    rig.settle("the edits", ANSWER_TIMEOUT, |_| true);
    rig.session.analysis_input(analysis::Input::Close);
    rig.session.analysis_input(analysis::Input::Close);
    for input in [
        PicturesInput::Mode(mode_index(&rig, "A or B")),
        PicturesInput::Show(Side::B),
        PicturesInput::Zoom(0),
    ] {
        rig.session.compare_pictures_input(input);
    }
    assert_ne!(rig.session.compare_pictures().saved_view(), saved_view);
    rig.session
        .compare_input(compare::Input::Close, Instant::now());
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
    rig.settle("everything closed", ANSWER_TIMEOUT, |s| {
        !s.inspecting() && !s.comparing()
    });
    assert_eq!(rig.session.analysis().documents().len(), 0);

    // Open the file: the workspace, the documents with their selection, the
    // notes, the bookmarks and the comparison policy come back.
    let loaded = ok(rig.open_file(&file));
    assert_eq!((loaded.relocated, loaded.refused), (0, 0));
    assert_eq!(rig.session.state().workspace(), Workspace::Analyze);
    rig.read("stream a of the opened investigation");
    assert_eq!(rig.session.analysis().saved(), saved_documents);
    assert_eq!(rig.selected(), Some(plain));
    assert_eq!(*rig.session.investigation().record(), saved_record);
    assert!(!rig.session.investigation().unsaved());
    assert_eq!(rig.global().get_notes(), "Seam in picture 2.");
    assert_eq!(
        rig.global().get_status(),
        "Studio opened the investigation."
    );
    let rows = rig.rows();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.usable), "{rows:?}");
    assert_eq!(rows[0].note, "Starts here");
    // The comparison waits until Compare is shown, then reads the same pair.
    assert_eq!(
        rig.session.compare().saved().map(|c| c.setup),
        saved_comparison.clone().map(|c| c.setup)
    );
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.compared("the opened pair");
    assert_eq!(rig.session.compare().saved(), saved_comparison);
    // The picture view of the pair comes back with it.
    assert_eq!(rig.session.compare_pictures().saved_view(), saved_view);
    assert_eq!(rig.session.compare().notice(), None);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    // The queue, its job and every file are as they were. The open wrote nothing.
    assert_eq!(rig.session.state().items(), jobs);
    assert_eq!(files(&work), before);

    // Go to the picture bookmark: the auto-built timeline resolves both the
    // element and output 2 without asking the user to build the timeline first.
    rig.settle("auto timeline ready", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    rig.global().invoke_go(0);
    rig.settle("the bookmarked element", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    assert_eq!((rig.selected(), rig.output()), (Some(picture), Some(2)));
    assert_eq!(rig.session.analysis().notice_line(), None);
    rig.global().invoke_go(1);
    rig.settle("the plain bookmark", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    assert_eq!(rig.selected(), Some(plain));
    assert_eq!(first_byte, target(&rig.session, 0).1);

    // The folder moved to another place, and its files have new times.
    let moved = scratch.folder("moved", A, B);
    ok(fs::copy(&file, moved.join("seam.json")));
    let later = SystemTime::now() + Duration::from_hours(24);
    for name in ["a.ivf", "b.ivf"] {
        let media = ok(fs::File::options()
            .write(true)
            .open(moved.join("clips").join(name)));
        ok(media.set_modified(later));
    }
    let loaded = ok(rig.open_file(&moved.join("seam.json")));
    // Two documents and both sides of the comparison.
    assert_eq!((loaded.relocated, loaded.refused), (4, 0));
    assert!(rig.global().get_status().contains("found 4 of the files"));
    rig.read("the moved stream");
    let shown = rig
        .session
        .analysis()
        .shown()
        .map(|d| d.path().to_path_buf());
    assert_eq!(shown, Some(moved.join("clips").join("a.ivf")));
    // The same content: the selection applies and the bookmarks are usable.
    assert_eq!(rig.selected(), Some(plain));
    assert!(rig.rows().iter().all(|row| row.usable));
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.compared("the moved pair");
    assert!(matches!(rig.session.compare().status(), Status::Ready(_)));
    assert_eq!(
        rig.session.compare().saved().map(|c| c.setup.basis),
        Some(AlignmentBasis::AssumedOffset { offset: 1 })
    );
    // Results for the files at the old place do not apply to these.
    assert!(rig.session.compare().notice().is_some());
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));

    // A file of the same name and size with other content is not the file.
    let mut other = A.to_vec();
    if let Some(last) = other.last_mut() {
        *last ^= 0xff;
    }
    let changed = scratch.folder("changed", &other, B);
    ok(fs::copy(&file, changed.join("seam.json")));
    ok(rig.open_file(&changed.join("seam.json")));
    rig.settle("the changed stream", ANSWER_TIMEOUT, |s| {
        !s.inspecting() && !s.analysis().waiting()
    });
    assert!(
        matches!(rig.phase(), Phase::Changed { .. }),
        "{:?}",
        rig.phase()
    );
    assert!(
        rig.session
            .analysis()
            .shown()
            .is_some_and(|d| d.summary().is_none())
    );
    assert_eq!(*rig.session.investigation().record(), saved_record);
    assert!(rig.rows().iter().all(|row| !row.usable), "{:?}", rig.rows());
    assert!(rig.rows()[0].state.starts_with("Not verified."));
    let report = rig.session.investigation_report();
    assert!(
        report.contains(
            "1. a.ivf\n    Identity: not verified. The file with this name is not the file of \
             the investigation."
        ) && report.contains("Evidence: not verified. No open stream has SHA-256"),
        "{report}"
    );
    // Go to says why it does nothing. The note stays.
    rig.global().invoke_go(0);
    rig.settle("the refused bookmark", ANSWER_TIMEOUT, |_| true);
    assert!(rig.global().get_status_problem());
    assert!(rig.global().get_status().contains("cannot verify"));
    // Read as New shows the other file. It is still not the bookmarked one.
    rig.session.analysis_input(analysis::Input::Resolve);
    rig.read("the other file");
    assert_eq!(rig.selected(), None);
    assert!(rig.rows().iter().all(|row| !row.usable));
    assert_eq!(rig.rows()[0].note, "Starts here");

    // A file that is not there. The user locates it at the moved place.
    let missing = work.join("missing.json");
    rewrite(&file, &missing, |v| {
        v["view"]["documents"][0]["source"]["value"] = work
            .join("clips")
            .join("absent.ivf")
            .to_string_lossy()
            .into();
    });
    ok(rig.open_file(&missing));
    rig.settle("the missing stream", ANSWER_TIMEOUT, |s| !s.inspecting());
    assert_eq!(*rig.phase(), Phase::Missing);
    assert_eq!(*rig.session.investigation().record(), saved_record);
    assert!(rig.rows().iter().all(|row| !row.usable));
    assert!(
        rig.session
            .investigation_report()
            .contains("1. absent.ivf\n    Identity: not verified. The file is missing.")
    );
    let outcome = rig.session.analysis_input(analysis::Input::Resolve);
    assert!(outcome.ui.contains(&UiEffect::ShowLocateDialog));
    rig.session
        .locate_picked(Some(moved.join("clips").join("a.ivf")));
    rig.read("the located stream");
    assert_eq!(rig.selected(), Some(plain));
    assert!(rig.rows().iter().all(|row| row.usable));

    // Format 17 has no selection of one embedded layer.
    let layered = work.join("layered.json");
    rewrite(&file, &layered, |v| {
        v["version"] = 17.into();
        v["view"]["documents"][0]["read"]["layer"] =
            serde_json::json!({"kind": "embedded_layer", "id": 1});
    });
    let refused = rig.open_file(&layered);
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.contains("a selection of one embedded layer")),
        "{refused:?}"
    );

    // A file of another format version changes nothing.
    let state = (
        rig.session.analysis().saved(),
        rig.session.investigation().record().clone(),
    );
    let newer = work.join("newer.json");
    let next = investigation::VERSION + 1;
    rewrite(&file, &newer, |v| v["version"] = next.into());
    let refused = rig.open_file(&newer);
    assert!(
        refused
            .as_ref()
            .is_err_and(|e| e.contains(&format!("format {next}"))),
        "{refused:?}"
    );
    assert!(rig.global().get_status_problem());
    assert_eq!(
        (
            rig.session.analysis().saved(),
            rig.session.investigation().record().clone()
        ),
        state
    );

    // Another codec revision: an element index of that parser is not used.
    // A bookmark names a byte, so it still leads to its element. References
    // that are not plain local paths are left out, and the notes stay.
    let codec = work.join("codec.json");
    rewrite(&file, &codec, |v| {
        v["codec_revision"] = "f".repeat(40).into();
        v["view"]["documents"][1]["source"]["value"] = "../../etc/passwd".into();
        v["view"]["comparison"]["setup"]["b"]["path"]["value"] = "clips/b.ivf".into();
    });
    let loaded = ok(rig.open_file(&codec));
    assert_eq!((loaded.relocated, loaded.refused), (0, 2));
    let status = rig.global().get_status();
    assert!(
        status.contains("saved with codec ffffffffffff") && status.contains("left out 2 file"),
        "{status}"
    );
    rig.read("stream a under another codec");
    assert_eq!(rig.session.analysis().documents().len(), 1);
    assert_eq!(rig.session.compare().saved(), None);
    assert_eq!(rig.selected(), None);
    assert_eq!(*rig.session.investigation().record(), saved_record);
    rig.global().invoke_go(1);
    rig.settle("the bookmark by its byte", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    assert_eq!(rig.selected(), Some(plain));
    assert_eq!(rig.session.state().items(), jobs);

    // The app closes and starts again: the journal kept the notes and the
    // bookmarks. Studio cannot tell if a file holds them.
    rig.inputs
        .borrow_mut()
        .push(Input::Notes("Seam in picture 2. Confirmed.".into()));
    rig.settle("a last note", ANSWER_TIMEOUT, |_| true);
    let record = rig.session.investigation().record().clone();
    let Rig { session, .. } = rig;
    drop(session);
    let mut rig = Rig::open(&platform, &window, &scratch);
    assert_eq!(*rig.session.investigation().record(), record);
    assert!(rig.session.investigation().unsaved());
    assert_eq!(rig.global().get_notes(), "Seam in picture 2. Confirmed.");
    assert_eq!(rig.global().get_label(), "Investigation \u{b7} 2");

    block_bookmark(&mut rig, &a, &work);
    drop(rig);
    first_difference::exercise(&platform, &window, &scratch);
}

/// Opens `a` alone in Analyze, shows its first picture without film grain
/// and picks a block of the partition map.
fn pick_block(rig: &mut Rig, a: &Path) {
    use studio_app::analysis::BlockOverlayInput;
    use studio_app::preview::{Input as PreviewInput, StageState};
    use studio_domain::preview::{GrainPolicy, PictureBox};

    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(analysis::Input::Close);
    }
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
    rig.session
        .analysis_input(analysis::Input::Open(vec![a.to_path_buf()]));
    rig.read("stream a for a block");
    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(128, 72),
        thumb: PictureBox::clamped(64, 36),
    });
    rig.settle("the paused picture", ANSWER_TIMEOUT, |s| {
        s.preview().view().state == StageState::Picture && s.preview().view().viewer.can_sample
    });
    // The picture view of the user.
    rig.session
        .preview_input(PreviewInput::Grain(GrainPolicy::Skip));
    rig.settle("the picture without film grain", ANSWER_TIMEOUT, |s| {
        !s.preview().waiting()
    });
    rig.session.block_overlay_input(BlockOverlayInput::Mode(1));
    rig.settle("the partition map", ANSWER_TIMEOUT, |s| {
        s.preview().view().viewer.can_sample && !s.analysis().waiting()
    });
    rig.session.block_overlay_input(BlockOverlayInput::Pick {
        x: 64,
        y: 36,
        width: 128,
        height: 72,
    });
    rig.settle("the picked block", ANSWER_TIMEOUT, |s| {
        s.analysis().selected_block().is_some()
    });
}

/// The surface and the zoom of the picture of the user.
fn picture_view(rig: &mut Rig, surface: studio_domain::preview::PictureSurface, zoom: u8) {
    use studio_app::preview::Input as PreviewInput;
    rig.session.preview_input(PreviewInput::Surface(surface));
    rig.session.preview_input(PreviewInput::Zoom(zoom));
    // The view is the view of the shown document.
    assert_eq!(
        rig.session
            .analysis()
            .shown()
            .map(analysis::Document::picture_view),
        Some((surface, zoom))
    );
}

/// The decoder block of a picture, with the picture view and the layout of
/// Analyze, is saved and opened again. Under another codec revision the
/// bookmark leads to the frame that holds the block and says why.
fn block_bookmark(rig: &mut Rig, a: &Path, work: &Path) {
    use studio_app::analysis::{BlockOverlayInput, Layout};
    use studio_app::preview::Input as PreviewInput;
    use studio_domain::preview::{GrainPolicy, PictureSurface};

    pick_block(rig, a);
    let picked = rig.session.analysis().selected_block();
    let codec = rig
        .session
        .state()
        .capabilities()
        .and_then(|c| c.options.as_ref())
        .map(|o| o.codec_revision.clone());
    // The panels of the user.
    rig.session.analysis_input(analysis::Input::EvidenceView(5));
    // A bookmark names an element too.
    rig.session.analysis_input(analysis::Input::RowClicked(1));
    let layout = Layout {
        timeline: true,
        timeline_table: true,
    };
    rig.session
        .analysis_input(analysis::Input::TimelineLayout(layout));
    rig.settle("the block still selected", ANSWER_TIMEOUT, |s| {
        s.analysis().selected_block() == picked && !s.analysis().waiting()
    });
    rig.inputs.borrow_mut().push(Input::Add);
    rig.settle("the block bookmark", ANSWER_TIMEOUT, |_| true);
    picture_view(rig, PictureSurface::Y, 2);
    let marks = rig.session.investigation().record().bookmarks.len();
    let Target::Stream {
        block: Some(block), ..
    } = rig.session.investigation().record().bookmarks[marks - 1]
        .target
        .clone()
    else {
        unreachable!("the bookmark has no block");
    };
    assert_eq!(Some(&block.codec_revision), codec.as_ref());
    assert_eq!(picked.map(|p| p.1), Some(block.block()));
    assert!(rig.rows()[marks - 1].title.contains(&block.describe()));
    let file = work.join("block.json");
    ok(rig.save(&file));

    // The user moves on. The file brings the block, the view and the layout back.
    rig.session.block_overlay_input(BlockOverlayInput::Mode(0));
    rig.session
        .preview_input(PreviewInput::Grain(GrainPolicy::Apply));
    picture_view(rig, PictureSurface::Rgb, 0);
    rig.session
        .analysis_input(analysis::Input::TimelineLayout(Layout::default()));
    rig.analyze(analysis::Input::EvidenceView(0), "the details tab");
    assert_eq!(rig.session.analysis().selected_block(), None);
    ok(rig.open_file(&file));
    rig.read("stream a with its view");
    let shown = rig.session.analysis().shown();
    assert_eq!(
        shown.map(|d| (d.tab(), d.grain(), d.picture_view())),
        Some((5, GrainPolicy::Skip, (PictureSurface::Y, 2)))
    );
    assert_eq!(rig.session.analysis().layout(), layout);
    let timeline = rig.window.global::<studio_app::TimelineUi>();
    assert!(timeline.get_expanded() && timeline.get_show_table());
    rig.global()
        .invoke_go(i32::try_from(marks - 1).unwrap_or(0));
    rig.settle("the bookmarked block", ANSWER_TIMEOUT, |s| {
        s.analysis().selected_block().is_some()
    });
    // The viewer shows the picture with the saved surface and zoom.
    rig.settle("the saved picture view", ANSWER_TIMEOUT, |s| {
        let viewer = &s.preview().view().viewer;
        viewer.surface == 1 && viewer.magnification == 2
    });
    assert_eq!(rig.session.analysis().selected_block(), picked);
    assert!(
        !rig.global().get_status_problem(),
        "{}",
        rig.global().get_status()
    );

    // Another codec revision gave the block identity: the frame only.
    let other = work.join("block-other-codec.json");
    rewrite(&file, &other, |v| {
        v["view"]["investigation"]["bookmarks"][marks - 1]["target"]["block"]["codec_revision"] =
            "f".repeat(40).into();
    });
    ok(rig.open_file(&other));
    rig.read("stream a again");
    rig.global()
        .invoke_go(i32::try_from(marks - 1).unwrap_or(0));
    rig.settle("the frame of the block", ANSWER_TIMEOUT, |s| {
        !s.analysis().waiting()
    });
    let status = rig.global().get_status();
    assert!(
        rig.global().get_status_problem()
            && status.contains("Studio selected the frame that holds the bookmarked")
            && status.contains(
                " The block identity comes from codec ffffffffffff. This engine has codec "
            ),
        "{status}"
    );
    assert_eq!(rig.session.analysis().selected_block(), None);
    let frame = rig.session.analysis().shown().and_then(|d| d.selected());
    assert!(frame.is_some(), "no frame is selected");
}
