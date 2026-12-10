// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! C05.2 / #259 qualification of continuous Compare playback through the real
//! compiled Slint `AppWindow`, real `Session`, and real `splot-studio-engine`
//! child processes.
//!
//! Drives `c05-paired-clock` (8-bit and 10-bit 64x48 10-output ramps with a
//! moving numbered marker and exact 1/30 s timestamps), unequal tails,
//! multi-operating-point streams, delayed side B buffering, worker death,
//! hidden/closed window release, keyboard/accessibility checks, responsive
//! Light/Dark/high-DPI viewports, and concurrent-encode interaction latency
//! measurements.
//!
//! Runs headless on Slint's software renderer in one test function because a
//! process owns one Slint platform. Build `studio-engine` first
//! (`cargo build -p studio-engine`, same profile).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::private_unstable_api::re_exports::{
    AccessibleStringProperty, ItemRc, WindowInner, vtable,
};
use slint::{ComponentHandle, PhysicalSize, PlatformError, Rgb8Pixel, SharedString};
use studio_app::compare::pictures::{self, Input as PictureInput};
use studio_app::compare::{Input as CompareInput, Status};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::journal;
use studio_app::queue::ItemState;
use studio_app::session::{Route, Session, UiEffect};
use studio_app::state::{AppState, Intent, Startup};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, CompareArrangement, ComparePictures, Opening, Palette, StageState};
use studio_domain::compare::{
    AlignmentBasis, MAX_PAIR_BYTES, PairPlaybackState, Position, Side, WaitingSide,
};
use studio_domain::protocol::{BuildIdentity, Envelope, Event};

const JOB_TIMEOUT: Duration = Duration::from_secs(600);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const PLAY_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_SIZE: (u32, u32) = (1320, 840);

/// Multi-operating-point AV2 Annex B fixture (unknown timing, 2 operating points).
const MULTI_OP_OBU: &[u8] =
    include_bytes!("../../studio-engine/tests/preview/fixtures/syn-msdo-ops-random-access.obu");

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

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("studio-app-c05-playback-{}", std::process::id()));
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

/// Deterministic `c05-paired-clock` vector: `frames` 64x48 YUV420 outputs with
/// a moving numbered marker at `(n * 4, 8)` and exact `30:1` (`1/30` s) timing
/// at 8-bit (`ten_bit == false`) or 10-bit (`ten_bit == true`).
fn write_c05_paired_clock_y4m(path: &Path, frames: usize, ten_bit: bool) -> Vec<u16> {
    let (w, h) = (64_usize, 48_usize);
    let (cw, ch) = (w / 2, h / 2);
    let cs = if ten_bit { "420p10" } else { "420" };
    let mut bytes =
        format!("YUV4MPEG2 W{w} H{h} F30:1 Ip A1:1 C{cs} XCOLORRANGE=LIMITED\n").into_bytes();
    let shift = if ten_bit { 2 } else { 0 };
    let mut markers = Vec::with_capacity(frames);
    for n in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        let mx = (n * 4) % (w - 4);
        let my = 8_usize;
        let marker = u16::try_from((180 + (n % 10) * 6) << shift).unwrap_or(0);
        markers.push(marker);
        for y in 0..h {
            for x in 0..w {
                let in_marker = x >= mx && x < mx + 4 && y >= my && y < my + 4;
                let v = if in_marker {
                    marker
                } else {
                    u16::try_from((20 + ((x * 2 + y + n * 9) % 140)) << shift).unwrap_or(0)
                };
                if ten_bit {
                    bytes.extend_from_slice(&v.to_le_bytes());
                } else {
                    bytes.push(u8::try_from(v).unwrap_or(0));
                }
            }
        }
        for (offset, seed) in [(0_usize, 110_usize), (1, 130)] {
            for y in 0..ch {
                for x in 0..cw {
                    let v = u16::try_from((seed + (x + y + n * 3 + offset * 7) % 30) << shift)
                        .unwrap_or(0);
                    if ten_bit {
                        bytes.extend_from_slice(&v.to_le_bytes());
                    } else {
                        bytes.push(u8::try_from(v).unwrap_or(0));
                    }
                }
            }
        }
    }
    fs::write(path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
    markers
}

struct Rig {
    platform: Rc<MinimalSoftwareWindow>,
    window: AppWindow,
    session: Session,
    rx: Receiver<(Route, Delivery)>,
    compare_spawn: u64,
    compare_inputs: Rc<RefCell<Vec<CompareInput>>>,
    picture_inputs: Rc<RefCell<Vec<PictureInput>>>,
    picks: VecDeque<PathBuf>,
}

impl Rig {
    fn open(platform: &Rc<MinimalSoftwareWindow>, window: &AppWindow, scratch: &Scratch) -> Self {
        let (tx, rx) = mpsc::channel();
        let post = Arc::new(move |route, delivery| {
            let _ = tx.send((route, delivery));
        });
        let (startup, journal_path) = scratch.startup();
        let writer =
            journal::Writer::spawn(journal_path, |_| {}).unwrap_or_else(|e| unreachable!("{e}"));
        let session = Session::new(AppState::new(startup), Ok(engine()), post, Some(writer));
        let compare_inputs: Rc<RefCell<Vec<CompareInput>>> = Rc::default();
        studio_app::bind_compare(window, {
            let inputs = compare_inputs.clone();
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
            compare_spawn: 0,
            compare_inputs,
            picture_inputs,
            picks: VecDeque::new(),
        };
        let client = BuildIdentity {
            name: "studio-app-c05-playback-test".into(),
            version: "0".into(),
        };
        rig.session.start_hello(client, Instant::now());
        rig.settle("engine hello", ANSWER_TIMEOUT, |s| {
            s.state().capabilities().is_some()
        });
        rig
    }

    fn render_all(&self) {
        studio_app::render(&self.window, self.session.state(), Instant::now());
        studio_app::render_compare(&self.window, self.session.compare());
        studio_app::render_compare_pictures(&self.window, self.session.compare_pictures());
        studio_app::render_compare_actions(&self.window, &self.session);
        studio_app::render_metrics(&self.window, self.session.compare(), self.session.metrics());
        self.frame();
    }

    fn frame(&self) -> (Vec<Rgb8Pixel>, usize) {
        let native = self.window.window();
        native.request_redraw();
        let (w, h) = (native.size().width as usize, native.size().height as usize);
        let mut pixels = vec![Rgb8Pixel::default(); w * h];
        self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, w);
        });
        (pixels, w)
    }

    fn pump_once(&mut self) {
        let compare_inputs: Vec<CompareInput> =
            self.compare_inputs.borrow_mut().drain(..).collect();
        for input in compare_inputs {
            let outcome = self.session.compare_input(input, Instant::now());
            if outcome.ui.iter().any(|effect| {
                matches!(
                    effect,
                    UiEffect::ShowCompareDialog | UiEffect::ShowReferenceDialog
                )
            }) {
                let picked = self.picks.pop_front();
                self.session
                    .compare_picked_for(self.session.compare_dialog_generation(), picked);
            }
        }
        let pic_inputs: Vec<PictureInput> = self.picture_inputs.borrow_mut().drain(..).collect();
        for input in pic_inputs {
            self.session.compare_pictures_input(input);
        }
        while let Ok((route, delivery)) = self.rx.try_recv() {
            if let Route::ComparePictures(spawn) = route {
                self.compare_spawn = spawn;
            }
            self.session.deliver(route, delivery, Instant::now());
        }
        self.render_all();
    }

    fn settle(&mut self, what: &str, timeout: Duration, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_once();
            if done(&self.session)
                && self.compare_inputs.borrow().is_empty()
                && self.picture_inputs.borrow().is_empty()
            {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "timed out waiting for {what}: stage={:?} msg={:?} playback={:?}",
                pictures::view(self.session.compare_pictures()).stage,
                pictures::view(self.session.compare_pictures()).message,
                pictures::view(self.session.compare_pictures()).playback_status,
            );
            if let Ok((route, delivery)) = self.rx.recv_timeout(Duration::from_millis(15)) {
                if let Route::ComparePictures(spawn) = route {
                    self.compare_spawn = spawn;
                }
                self.session.deliver(route, delivery, Instant::now());
            }
        }
    }

    fn area(&self) -> ComparePictures<'_> {
        self.window.global::<ComparePictures>()
    }

    fn mode_input(&self, name: &str) -> PictureInput {
        let modes = pictures::view(self.session.compare_pictures()).modes;
        let idx = modes
            .iter()
            .position(|m| *m == name)
            .unwrap_or_else(|| unreachable!("mode {name} not in {modes:?}"));
        PictureInput::Mode(idx)
    }

    fn surface_input(&self, name: &str) -> PictureInput {
        let surfaces = pictures::view(self.session.compare_pictures()).surfaces;
        let idx = surfaces
            .iter()
            .position(|s| *s == name)
            .unwrap_or_else(|| unreachable!("surface {name} not in {surfaces:?}"));
        PictureInput::Surface(idx)
    }

    fn dispatch(&mut self, intent: Intent) {
        self.session.dispatch(intent, Instant::now());
        self.settle("destination check", ANSWER_TIMEOUT, |s| {
            !s.state().checks_destinations()
        });
    }

    fn encode(&mut self, source: &Path) -> (usize, PathBuf) {
        let before = self.session.state().items().len();
        self.dispatch(Intent::FilesOpened(vec![source.to_path_buf()]));
        self.settle("source probed", ANSWER_TIMEOUT, |s| {
            s.state().items().len() > before
                && s.state()
                    .items()
                    .iter()
                    .all(|i| i.state() != ItemState::Probing)
        });
        self.dispatch(Intent::ConvertRequested);
        self.settle("encode completed", JOB_TIMEOUT, |s| !s.state().running());
        assert_eq!(
            self.session.state().items()[before].state(),
            ItemState::Completed
        );
        let destination = source.with_extension("ivf");
        assert!(destination.is_file(), "missing {}", destination.display());
        (before, destination)
    }

    fn open_compare_with_source(&mut self, item_index: usize) {
        self.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
        self.dispatch(Intent::RowSelected(i32::try_from(item_index).unwrap_or(0)));
        self.settle("selected row ready", ANSWER_TIMEOUT, |_| true);
        self.window.invoke_compare_result_requested();
        self.settle("compare ready and pictured", ANSWER_TIMEOUT, |s| {
            !s.comparing()
                && matches!(s.compare().status(), Status::Ready(_))
                && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
                && pictures::view(s.compare_pictures()).message.is_empty()
        });
    }

    fn pair_two_streams(&mut self, a: PathBuf, b: PathBuf, assume_offset: bool) {
        self.picks.push_back(a);
        self.compare_inputs
            .borrow_mut()
            .push(CompareInput::Pick(Side::A));
        self.settle("side A picked", ANSWER_TIMEOUT, |s| {
            !s.comparing() && matches!(s.compare().status(), Status::Ready(_))
        });
        self.picks.push_back(b);
        self.compare_inputs
            .borrow_mut()
            .push(CompareInput::Pick(Side::B));
        self.settle("paired streams read", ANSWER_TIMEOUT, |s| {
            !s.comparing() && matches!(s.compare().status(), Status::Ready(_))
        });
        if assume_offset {
            // Untimed Annex B streams require an explicit labelled offset basis.
            self.compare_inputs
                .borrow_mut()
                .push(CompareInput::Basis(1));
        }
        self.settle("paired streams pictured", ANSWER_TIMEOUT, |s| {
            !s.comparing()
                && matches!(s.compare().status(), Status::Ready(_))
                && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
                && pictures::view(s.compare_pictures()).message.is_empty()
        });
    }

    fn press(&self, text: impl Into<SharedString>) {
        let text = text.into();
        let window = self.window.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.frame();
    }

    fn resize_and_render(&mut self, width: u32, height: u32, scale: f32, scheme: ColorScheme) {
        self.window.global::<Palette>().set_color_scheme(scheme);
        let native = self.window.window();
        native.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        native.set_size(slint::LogicalSize::new(
            f32::from(u16::try_from(width).unwrap_or(u16::MAX)),
            f32::from(u16::try_from(height).unwrap_or(u16::MAX)),
        ));
        self.render_all();
        // Flush any Resize input emitted by PictureArea layout change.
        self.pump_once();
    }
}

/// Walks keyboard focus with Tab to locate an accessible control with `want_label`
/// and returns its accessible description.
fn find_accessible_by_tab(rig: &Rig, want_label: &str) -> Option<String> {
    let window = WindowInner::from_pub(rig.window.window());
    (0..120).find_map(|_| {
        rig.press(Key::Tab);
        let focus = window.focus_item.borrow().upgrade()?;
        let tree = vtable::VRc::borrow_pin(focus.item_tree());
        let nodes = tree.as_ref().get_item_tree();
        let nodes = nodes.as_slice();
        let mut parents = std::iter::successors(Some(focus.index()), |&index| {
            (index != 0).then(|| nodes[index as usize].parent_index())
        });
        parents.find_map(|index| {
            let at = ItemRc::new(focus.item_tree().clone(), index);
            at.accessible_string_property(AccessibleStringProperty::Label)
                .is_some_and(|label| label == want_label)
                .then(|| at.accessible_string_property(AccessibleStringProperty::Description))
                .flatten()
                .map(|text| text.to_string())
        })
    })
}

/// Finds child `splot-studio-engine <role>` PIDs owned by this test process.
#[cfg(unix)]
fn engine_children(role: &str) -> Vec<u32> {
    let me = std::process::id();
    let Ok(output) = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,args="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid: u32 = words.next()?.parse().ok()?;
            let parent: u32 = words.next()?.parse().ok()?;
            let exe = words.next()?;
            let arg1 = words.next()?;
            (parent == me && exe.contains(ENGINE_NAME) && arg1 == role).then_some(pid)
        })
        .collect()
}

/// Reads current process RSS in KiB via `ps` on Unix.
#[cfg(unix)]
fn process_rss_kib() -> Option<u64> {
    let pid = std::process::id().to_string();
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

fn parse_sample_values(lines: &[String]) -> (Option<i32>, Option<i32>, Option<i32>) {
    let num = |prefix: &str| {
        lines.iter().find_map(|line| {
            let rest = line.strip_prefix(prefix)?;
            rest.split_whitespace().next()?.parse::<i32>().ok()
        })
    };
    (num("A = "), num("B = "), num("A − B = "))
}

#[test]
#[allow(clippy::too_many_lines)]
fn c05_paired_clock_continuous_compare_transport_and_load_qualification() {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    platform.set_size(PhysicalSize::new(DEFAULT_SIZE.0, DEFAULT_SIZE.1));
    slint::platform::set_platform(Box::new(Headless {
        window: platform.clone(),
    }))
    .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    let scratch = Scratch::new();
    let mut rig = Rig::open(&platform, &window, &scratch);
    rig.dispatch(Intent::PresetEdited(10));
    rig.dispatch(Intent::CrfEdited(40));

    // 1. Generate and encode 8-bit and 10-bit `c05-paired-clock` (10 outputs + 8-output tail).
    let y4m_8 = scratch.media("c05-8bit-10.y4m");
    let markers_8 = write_c05_paired_clock_y4m(&y4m_8, 10, false);
    let (item_8, ivf_8) = rig.encode(&y4m_8);

    let y4m_8_short = scratch.media("c05-8bit-8.y4m");
    let _ = write_c05_paired_clock_y4m(&y4m_8_short, 8, false);
    let (_, ivf_8_short) = rig.encode(&y4m_8_short);

    let y4m_10 = scratch.media("c05-10bit-10.y4m");
    let markers_10 = write_c05_paired_clock_y4m(&y4m_10, 10, true);
    let (item_10, _ivf_10) = rig.encode(&y4m_10);

    // 2. Drive both 8-bit and 10-bit through compiled Slint:
    // play across A/B, Wipe, Side by Side, and Difference, rapid seek, pause at
    // output 5, and assert exact native sample values.
    for (label, item_idx, markers) in [
        ("8bit", item_8, &markers_8),
        ("10bit", item_10, &markers_10),
    ] {
        rig.open_compare_with_source(item_idx);
        assert!(rig.area().get_can_play(), "{label}: Play must be enabled");
        assert!(!rig.area().get_playing(), "{label}: must start paused");

        // Accessibility: verify Play button is reachable by keyboard Tab navigation.
        let play_desc = find_accessible_by_tab(&rig, "Play")
            .unwrap_or_else(|| unreachable!("{label}: Play button must be reachable via Tab"));
        assert!(
            play_desc.contains("Play or pause paired outputs"),
            "{label}: {play_desc}"
        );

        // Start playback via the compiled Slint Play/Pause callback.
        rig.area().invoke_play_pause();
        rig.settle("playback started", PLAY_TIMEOUT, |s| {
            s.compare_pictures().is_playing()
        });
        assert!(rig.area().get_playing(), "{label}");
        let pause_desc = find_accessible_by_tab(&rig, "Pause")
            .unwrap_or_else(|| unreachable!("{label}: Pause button must be reachable via Tab"));
        assert!(
            pause_desc.contains("Play or pause paired outputs"),
            "{label}: {pause_desc}"
        );

        // Switch live to Wipe, adjust wipe position, and verify continuous aligned playback.
        rig.picture_inputs.borrow_mut().extend([
            rig.mode_input("Wipe"),
            PictureInput::Wipe(350),
            PictureInput::Wipe(650),
        ]);
        rig.settle("wipe playback advances", PLAY_TIMEOUT, |s| {
            s.compare_position().is_some_and(|p| p.a >= Some(2))
        });
        assert_eq!(rig.area().get_arrangement(), CompareArrangement::Wipe);
        if let Some(pos) = rig.session.compare_position() {
            assert_eq!(pos.a, pos.b, "{label}: Wipe pair drifted");
        }
        assert!(rig.session.compare_pictures().picture_bytes() <= MAX_PAIR_BYTES as usize);

        // Switch live to Side by Side, then Difference (native Y plane), keeping aligned pairs.
        rig.picture_inputs
            .borrow_mut()
            .push(rig.mode_input("Side by Side"));
        rig.settle("side-by-side playback", PLAY_TIMEOUT, |s| {
            let v = pictures::view(s.compare_pictures());
            v.arrangement == pictures::Arrangement::Two && v.stage == pictures::Stage::Picture
        });
        rig.picture_inputs
            .borrow_mut()
            .push(rig.mode_input("Difference"));
        rig.settle("difference playback", PLAY_TIMEOUT, |s| {
            let v = pictures::view(s.compare_pictures());
            v.difference && v.stage == pictures::Stage::Picture
        });

        // Rapid seeks while playing: jump 1 -> 8 -> 3 -> 5, wait for output 5, then pause.
        if !rig.session.compare_pictures().is_playing() {
            rig.picture_inputs
                .borrow_mut()
                .push(PictureInput::PlayPause);
            rig.pump_once();
        }
        rig.picture_inputs.borrow_mut().extend([
            PictureInput::Seek(1),
            PictureInput::Seek(8),
            PictureInput::Seek(3),
            PictureInput::Seek(5),
        ]);
        rig.settle("seeked to output 5", PLAY_TIMEOUT, |s| {
            s.compare_position()
                == Some(Position {
                    a: Some(5),
                    b: Some(5),
                })
                && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
        });
        rig.picture_inputs.borrow_mut().push(PictureInput::Pause);
        rig.settle("paused at output 5", PLAY_TIMEOUT, |s| {
            !s.compare_pictures().is_playing()
        });
        assert_eq!(rig.area().get_row(), 5, "{label}");

        // Read exact native sample at moving marker (5 * 4 = 20, y = 8) on paused output 5.
        rig.picture_inputs
            .borrow_mut()
            .push(PictureInput::Sample(Some(20), Some(8)));
        rig.settle("paused sample readout", ANSWER_TIMEOUT, |s| {
            !pictures::view(s.compare_pictures()).sample_copy.is_empty()
        });
        let lines = pictures::view(rig.session.compare_pictures()).sample_lines;
        let (a_val, b_val, diff_val) = parse_sample_values(&lines);
        assert_eq!(
            a_val,
            Some(i32::from(markers[5])),
            "{label}: paused sample A must equal exact marker at output 5: {lines:?}"
        );
        assert!(b_val.is_some(), "{label}: missing B sample: {lines:?}");
        assert_eq!(
            diff_val,
            a_val.zip(b_val).map(|(a, b)| a - b),
            "{label}: paused sample difference must be exact: {lines:?}"
        );

        // Return to A or B before next cycle.
        rig.picture_inputs
            .borrow_mut()
            .extend([PictureInput::ClearSample, rig.mode_input("A or B")]);
        rig.settle("back to single", ANSWER_TIMEOUT, |s| {
            pictures::view(s.compare_pictures()).single
                && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
        });
        rig.picture_inputs
            .borrow_mut()
            .push(rig.surface_input("Picture (RGB)"));
        rig.settle("back to RGB", ANSWER_TIMEOUT, |s| {
            pictures::view(s.compare_pictures()).surface == 0
                && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
        });
    }

    // 3. Delayed side B buffering visibility in compiled Slint (verifying HUD + live region).
    rig.picture_inputs
        .borrow_mut()
        .extend([PictureInput::Seek(0), PictureInput::PlayPause]);
    rig.settle("playing for buffering check", PLAY_TIMEOUT, |s| {
        s.compare_pictures().is_playing()
    });
    let active_gen = rig.session.compare_pictures().requests();
    // Deliver a live Buffering(SideB) status on the active preview route
    // and assert the real Slint HUD badge and polite live status render visibly.
    rig.session.deliver(
        Route::ComparePictures(rig.compare_spawn),
        Delivery::Event(Envelope::new(
            active_gen,
            Event::ComparePlaybackStatus {
                generation: active_gen,
                row: 3,
                state: PairPlaybackState::Buffering {
                    waiting_for: WaitingSide::SideB,
                },
                displayed: 3,
                dropped: 1,
            },
        )),
        Instant::now(),
    );
    rig.render_all();
    assert!(
        rig.area().get_buffering(),
        "buffering indicator must be visible in Slint"
    );
    assert!(rig.area().get_playback_problem());
    assert!(
        rig.area()
            .get_playback_status()
            .as_str()
            .contains("Buffering side B")
    );
    rig.picture_inputs.borrow_mut().push(PictureInput::Pause);
    rig.settle("paused after buffering check", PLAY_TIMEOUT, |s| {
        !s.compare_pictures().is_playing()
    });
    assert!(!rig.area().get_buffering());

    // Keyboard shortcut check in Wipe mode: Space and P both emit PlayPause on PictureArea.
    rig.picture_inputs.borrow_mut().push(rig.mode_input("Wipe"));
    rig.settle("wipe mode ready for keyboard check", ANSWER_TIMEOUT, |s| {
        pictures::view(s.compare_pictures()).arrangement == pictures::Arrangement::Wipe
            && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
    });
    let focused_picture = (0..120).any(|_| {
        rig.press(Key::Tab);
        let window = WindowInner::from_pub(rig.window.window());
        let Some(focus) = window.focus_item.borrow().upgrade() else {
            return false;
        };
        let tree = vtable::VRc::borrow_pin(focus.item_tree());
        let nodes = tree.as_ref().get_item_tree();
        let nodes = nodes.as_slice();
        std::iter::successors(Some(focus.index()), |&index| {
            (index != 0).then(|| nodes[index as usize].parent_index())
        })
        .any(|index| {
            ItemRc::new(focus.item_tree().clone(), index)
                .accessible_string_property(AccessibleStringProperty::Description)
                .is_some_and(|d| d.as_str().contains("Press Space or P to play or pause."))
        })
    });
    assert!(focused_picture, "PictureArea must be reachable via Tab");
    rig.picture_inputs.borrow_mut().clear();
    rig.press(" ");
    assert_eq!(
        rig.picture_inputs
            .borrow_mut()
            .drain(..)
            .collect::<Vec<_>>(),
        vec![PictureInput::PlayPause]
    );
    rig.press("p");
    assert_eq!(
        rig.picture_inputs
            .borrow_mut()
            .drain(..)
            .collect::<Vec<_>>(),
        vec![PictureInput::PlayPause]
    );

    // 4. Unequal tails (10 vs 8 outputs): Side by Side plays unmatched rows 8..9
    // with Side B absent; Difference stops cleanly at row 7 with UnmatchedTail.
    rig.pair_two_streams(ivf_8.clone(), ivf_8_short, false);
    assert_eq!(rig.area().get_rows(), 10);
    rig.picture_inputs.borrow_mut().extend([
        rig.mode_input("Side by Side"),
        PictureInput::Seek(6),
        PictureInput::PlayPause,
    ]);
    rig.settle("unequal tail sides EOF", PLAY_TIMEOUT, |s| {
        !s.compare_pictures().is_playing()
            && s.compare_position()
                == Some(Position {
                    a: Some(9),
                    b: None,
                })
    });
    assert!(rig.area().get_has_first() && !rig.area().get_has_second());
    assert!(rig.area().get_row_unmatched());

    // Difference stops cleanly at row 7 (last matched row) with actionable UnmatchedTail status.
    rig.picture_inputs.borrow_mut().extend([
        PictureInput::Seek(5),
        rig.mode_input("Difference"),
        PictureInput::PlayPause,
    ]);
    rig.settle("unequal tail difference stop", PLAY_TIMEOUT, |s| {
        !s.compare_pictures().is_playing()
            && s.compare_position()
                == Some(Position {
                    a: Some(7),
                    b: Some(7),
                })
    });
    assert!(rig.area().get_playback_problem());
    assert!(
        rig.area()
            .get_playback_status()
            .as_str()
            .contains("unmatched row"),
        "expected UnmatchedTail note, got {:?}",
        rig.area().get_playback_status()
    );

    // 5. Multi-operating-point Annex B stream (unknown timing -> visible 30 fps assumption):
    // switch operating point while playing and verify clean invalidation.
    let multi_op_a = scratch.media("multi-op-a.obu");
    let multi_op_b = scratch.media("multi-op-b.obu");
    fs::write(&multi_op_a, MULTI_OP_OBU).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&multi_op_b, MULTI_OP_OBU).unwrap_or_else(|e| unreachable!("{e}"));
    rig.pair_two_streams(multi_op_a, multi_op_b, true);
    assert!(
        rig.area().get_playback_status().as_str().contains("30 fps"),
        "unknown timing must surface visible 30 fps assumption: {:?}",
        rig.area().get_playback_status()
    );
    rig.picture_inputs
        .borrow_mut()
        .extend([rig.mode_input("Side by Side"), PictureInput::PlayPause]);
    rig.settle("multi-op playing", PLAY_TIMEOUT, |s| {
        s.compare_pictures().is_playing()
    });
    // Switch operating point on side B mid-playback: must stop playback and re-read cleanly.
    rig.compare_inputs
        .borrow_mut()
        .push(CompareInput::OperatingPoint(Side::B, 1));
    rig.settle("operating point switched", ANSWER_TIMEOUT, |s| {
        matches!(s.compare().status(), Status::Ready(_))
            && !s.compare_pictures().is_playing()
            && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
            && pictures::view(s.compare_pictures()).message.is_empty()
    });
    assert!(!rig.area().get_playing());

    // 6. Worker death mid-playback (Unix): kill preview worker, verify actionable
    // notice and clean restart when pressing Play again.
    #[cfg(unix)]
    {
        rig.open_compare_with_source(0);
        rig.picture_inputs
            .borrow_mut()
            .push(PictureInput::PlayPause);
        rig.settle("playing before kill", PLAY_TIMEOUT, |s| {
            s.compare_pictures().is_playing() && s.comparing_pictures()
        });
        let pids = engine_children("preview");
        assert!(!pids.is_empty(), "expected running preview worker to kill");
        for pid in &pids {
            let status = std::process::Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
            assert!(status.is_ok_and(|s| s.success()), "failed to kill {pid}");
        }
        rig.settle("worker death handled", ANSWER_TIMEOUT, |s| {
            !s.compare_pictures().is_playing()
                && s.compare_pictures()
                    .playback_note()
                    .is_some_and(|n| n.contains("preview worker exited"))
        });
        assert!(rig.area().get_playback_problem());
        // Pressing Play again spawns a fresh worker and completes cleanly.
        rig.picture_inputs
            .borrow_mut()
            .extend([PictureInput::Seek(0), PictureInput::PlayPause]);
        rig.settle("recovered after worker death", PLAY_TIMEOUT, |s| {
            !s.compare_pictures().is_playing()
                && s.compare_position()
                    == Some(Position {
                        a: Some(9),
                        b: Some(9),
                    })
        });
    }

    // 7. Hidden window, workspace switch, close/reopen lifecycle: releases worker & pictures.
    rig.picture_inputs
        .borrow_mut()
        .extend([PictureInput::Seek(0), PictureInput::PlayPause]);
    rig.settle("playing before hide", PLAY_TIMEOUT, |s| {
        s.compare_pictures().is_playing() && s.comparing_pictures()
    });
    rig.picture_inputs
        .borrow_mut()
        .push(PictureInput::Visible(false));
    rig.pump_once();
    assert!(!rig.session.compare_pictures().is_playing());
    assert!(!rig.session.comparing_pictures());
    assert_eq!(rig.session.compare_pictures().picture_bytes(), 0);
    // Restore window: stays paused (never auto-plays) and shows the paused row.
    rig.picture_inputs
        .borrow_mut()
        .push(PictureInput::Visible(true));
    rig.settle("restored paused view", ANSWER_TIMEOUT, |s| {
        !s.compare_pictures().is_playing()
            && pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
    });
    // Switch away to Encode workspace and back to Compare.
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
    rig.pump_once();
    assert!(!rig.session.comparing_pictures());
    assert_eq!(rig.session.compare_pictures().picture_bytes(), 0);
    rig.dispatch(Intent::WorkspaceRequested(Workspace::Compare));
    rig.settle("reopened Compare workspace", ANSWER_TIMEOUT, |s| {
        pictures::view(s.compare_pictures()).stage == pictures::Stage::Picture
    });

    // 8. Responsive tiers, high-DPI, and Light/Dark themes.
    for (w, h, scale, scheme) in [
        (460, 540, 1.0, ColorScheme::Light),
        (460, 540, 2.0, ColorScheme::Dark),
        (760, 600, 1.0, ColorScheme::Dark),
        (1320, 840, 2.0, ColorScheme::Light),
        (1320, 840, 1.0, ColorScheme::Dark),
    ] {
        rig.resize_and_render(w, h, scale, scheme);
        assert_eq!(rig.area().get_state(), StageState::Picture);
        assert!(rig.area().get_can_play());
    }
    rig.resize_and_render(DEFAULT_SIZE.0, DEFAULT_SIZE.1, 1.0, ColorScheme::Dark);

    // 9. Concurrent-encode load qualification: start a real 24-frame AV2 encode
    // while interacting with Compare playback and record real host measurements.
    let load_y4m = scratch.media("c05-load-encode.y4m");
    let _ = write_c05_paired_clock_y4m(&load_y4m, 24, false);
    let load_item = rig.session.state().items().len();
    rig.dispatch(Intent::FilesOpened(vec![load_y4m]));
    rig.settle("load source probed", ANSWER_TIMEOUT, |s| {
        s.state().items().len() > load_item
            && s.state()
                .items()
                .iter()
                .all(|i| i.state() != ItemState::Probing)
    });
    rig.dispatch(Intent::ConvertRequested);
    rig.pump_once();

    let mut latencies_us: Vec<u128> = Vec::new();
    let mut peak_pair_bytes = 0_usize;
    let ops = [
        PictureInput::Seek(0),
        PictureInput::PlayPause,
        rig.mode_input("Wipe"),
        PictureInput::Wipe(250),
        PictureInput::Wipe(500),
        PictureInput::Wipe(750),
        PictureInput::Seek(4),
        rig.mode_input("Side by Side"),
        PictureInput::Zoom(1),
        PictureInput::Pan(8, 4),
        PictureInput::Zoom(0),
        rig.mode_input("Difference"),
        PictureInput::Seek(5),
        PictureInput::Pause,
        PictureInput::Sample(Some(20), Some(8)),
        PictureInput::ClearSample,
        rig.mode_input("A or B"),
        PictureInput::Show(Side::A),
        PictureInput::Show(Side::B),
        PictureInput::PlayPause,
        PictureInput::Pause,
    ];
    for op in ops {
        let t0 = Instant::now();
        rig.session.compare_pictures_input(op);
        rig.pump_once();
        latencies_us.push(t0.elapsed().as_micros());
        peak_pair_bytes = peak_pair_bytes.max(rig.session.compare_pictures().picture_bytes());
    }
    assert!(peak_pair_bytes <= MAX_PAIR_BYTES as usize);
    latencies_us.sort_unstable();
    let p50_us = latencies_us[latencies_us.len() / 2];
    let p95_us = latencies_us[(latencies_us.len() * 95) / 100];
    let max_us = *latencies_us.last().unwrap_or(&0);

    // Wait for concurrent encode to finish cleanly, then verify idle release.
    rig.settle("concurrent encode finished", JOB_TIMEOUT, |s| {
        !s.state().running() && s.state().items()[load_item].state() == ItemState::Completed
    });
    rig.picture_inputs
        .borrow_mut()
        .push(PictureInput::Visible(false));
    rig.pump_once();
    assert!(!rig.session.comparing_pictures());
    assert_eq!(rig.session.compare_pictures().picture_bytes(), 0);
    #[cfg(unix)]
    {
        let rss_kib = process_rss_kib().unwrap_or(0);
        let idle_preview_workers = engine_children("preview").len();
        assert_eq!(
            idle_preview_workers, 0,
            "preview worker leaked while hidden"
        );
        let to_ms = |us: u128| {
            let capped = u32::try_from(us).unwrap_or(u32::MAX);
            f64::from(capped) / 1000.0
        };
        eprintln!(
            "c05-qualification: os={} arch={} renderer=slint-software interactions={} \
             latency_p50_ms={:.2} latency_p95_ms={:.2} latency_max_ms={:.2} \
             peak_pair_bytes={} max_pair_bytes={} rss_kib={} idle_preview_workers={}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            latencies_us.len(),
            to_ms(p50_us),
            to_ms(p95_us),
            to_ms(max_us),
            peak_pair_bytes,
            MAX_PAIR_BYTES,
            rss_kib,
            idle_preview_workers,
        );
    }
    assert!(matches!(
        rig.session.compare().status(),
        Status::Ready(session) if session.setup.basis == AlignmentBasis::Provenance
    ));
    assert!(rig.session.shutdown().is_ok());
}
