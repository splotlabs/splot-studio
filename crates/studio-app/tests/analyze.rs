// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Analyze workspace in the real compiled window, against the real
//! inspect engine process: an IVF file and a truncated Annex B stream,
//! driven with the keyboard and the pointer as a user would.
//!
//! The window's callbacks reach the session through `bind_analysis`, as in
//! the app; engine events come back over a channel instead of the Slint
//! event loop. The fixtures are the hand-built ones of the engine tests,
//! whose offsets were worked out by hand. The engine is looked up next to
//! the app binary; build it first (`cargo build -p studio-engine`).
//!
//! Runs headless on Slint's software renderer, so it needs no display: one
//! test function, because a process has one Slint platform.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, Model, PhysicalPosition, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
};
use studio_app::analysis::{DEFAULT_ROWS, Input, Position};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, Intent};
use studio_app::workspace::Workspace;
use studio_app::{AnalysisState, AppWindow, ByteRegion};

#[path = "analyze/accessibility.rs"]
mod accessibility;
#[path = "analyze/blocks.rs"]
mod blocks;
#[path = "analyze/entropy.rs"]
mod entropy;
#[path = "analyze/layers.rs"]
mod layers;
#[path = "analyze/motion.rs"]
mod motion;
#[path = "analyze/overlays.rs"]
mod overlays;
#[path = "analyze/stages.rs"]
mod stages;
#[path = "analyze/statistics.rs"]
mod statistics;
#[path = "analyze/timeline.rs"]
mod timeline;
#[path = "analyze/workbench.rs"]
mod workbench;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(60);
const SIZE: (u32, u32) = (960, 680);
// The light colour of the focus ring.
const RING: (u8, u8, u8) = (0x0B, 0x72, 0xA8);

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

/// The engine tests' `ivf()`: three records (TD and sequence header, an
/// empty payload, TD and a tile group with the extension), 82 bytes.
fn ivf() -> Vec<u8> {
    let mut bytes = b"DKIF".to_vec();
    bytes.extend(0_u16.to_le_bytes());
    bytes.extend(32_u16.to_le_bytes());
    bytes.extend(b"AV02");
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(30_u32.to_le_bytes());
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend(3_u32.to_le_bytes());
    bytes.extend(0_u32.to_le_bytes());
    for (pts, payload) in [
        (0_u64, &[0x01, 0x08, 0x04, 0x04, 0xAA, 0xBB, 0xCC][..]),
        (1, &[]),
        (2, &[0x01, 0x08, 0x04, 0x9D, 0x45, 0x11, 0x22]),
    ] {
        bytes.extend(u32::try_from(payload.len()).unwrap_or(0).to_le_bytes());
        bytes.extend(pts.to_le_bytes());
        bytes.extend(payload);
    }
    assert_eq!(bytes.len(), 82);
    bytes
}

/// TD, sequence header, then a padding OBU that declares 131 bytes and has
/// two. 11 bytes.
const TRUNCATED: [u8; 11] = [
    0x01, 0x08, 0x04, 0x04, 0xAA, 0xBB, 0xCC, 0x83, 0x01, 0x64, 0x5A,
];

/// A fresh directory, removed afterwards.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
    /// Hands the window's inputs to the session and the engine's answers
    /// back, until `done` holds, then redraws the window.
    fn settle(&mut self, what: &str, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            let inputs: Vec<Input> = self.inputs.borrow_mut().drain(..).collect();
            for input in inputs {
                self.session.analysis_input(input);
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
        studio_app::render_analysis(&self.window, self.session.analysis());
    }

    /// Waits until the shown document has every visible row and its bytes.
    fn idle(&mut self, what: &str) {
        self.settle(what, |s| {
            s.analysis().shown().is_some_and(|d| {
                let rows = d.total().is_some_and(|t| {
                    (d.top()..t.min(d.top() + DEFAULT_ROWS)).all(|p| d.row(p).is_some())
                });
                rows && d.bytes().get(d.bytes().cursor).is_some()
            }) && !s.analysis().waiting()
        });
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

    fn click(&self, (x, y): (usize, usize)) {
        let position = PhysicalPosition::new(
            i32::try_from(x).unwrap_or(i32::MAX),
            i32::try_from(y).unwrap_or(i32::MAX),
        )
        .to_logical(1.0);
        let window = self.window.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        for pressed in [true, false] {
            window.dispatch_event(if pressed {
                WindowEvent::PointerPressed {
                    position,
                    button: PointerEventButton::Left,
                }
            } else {
                WindowEvent::PointerReleased {
                    position,
                    button: PointerEventButton::Left,
                }
            });
        }
    }

    fn pixels(&self) -> Vec<Rgb8Pixel> {
        self.window.window().request_redraw();
        let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
        self.platform.draw_if_needed(|renderer| {
            renderer.render(&mut buffer, SIZE.0 as usize);
        });
        buffer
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
        self.animate();
        native.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        // Keep the focused row in the same viewport across scale changes.
        native.set_size(size.to_logical(1.0));
        native.request_redraw();
        let width = native.size().width;
        let height = native.size().height;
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
        self.animate();
    }

    /// The top-left pixel of the first vertical run of `color` at least
    /// `tall` pixels high: the selected row's bar, not text or a tab mark.
    fn find_bar(&self, color: (u8, u8, u8), tall: usize) -> Option<(usize, usize)> {
        let (width, height) = (SIZE.0 as usize, SIZE.1 as usize);
        let pixels = self.pixels();
        let is = |x: usize, y: usize| {
            let p = pixels[y * width + x];
            (p.r, p.g, p.b) == color
        };
        (0..height - tall)
            .flat_map(|y| (1..width).map(move |x| (x, y)))
            .find(|&(x, y)| !is(x - 1, y) && (0..tall).all(|d| is(x, y + d)))
    }

    /// The top-left corner of the box around every pixel of `color`.
    fn corner(&self, color: (u8, u8, u8)) -> Option<(usize, usize)> {
        let width = SIZE.0 as usize;
        let spots: Vec<usize> = self
            .pixels()
            .iter()
            .enumerate()
            .filter(|(_, p)| (p.r, p.g, p.b) == color)
            .map(|(at, _)| at)
            .collect();
        let x = spots.iter().map(|at| at % width).min()?;
        let y = spots.iter().map(|at| at / width).min()?;
        Some((x, y))
    }

    /// Runs the animations of the window, a smooth scroll among them, to
    /// their end, and returns the last frame.
    fn animate(&self) -> Vec<Rgb8Pixel> {
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            slint::platform::update_timers_and_animations();
            let frame = self.pixels();
            if !self.window.window().has_active_animations() {
                return frame;
            }
            assert!(Instant::now() < deadline, "the animations did not end");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The box (left, top, right, bottom) of the shown focus ring.
    fn ring(&self) -> (usize, usize, usize, usize) {
        let width = SIZE.0 as usize;
        let spots: Vec<(usize, usize)> = self
            .pixels()
            .iter()
            .enumerate()
            .filter(|(_, p)| (p.r, p.g, p.b) == RING)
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

    /// The focused control: Back Tab and Tab focus it again at its full
    /// size and show all of it. The mouse wheel scrolls the page until the
    /// page cuts the control: with `at_top`, only its lowest 60 px show
    /// under the top edge, else only its highest 20 px above the bottom
    /// edge. Tab (with `at_top`) or Back Tab moves the focus to a shown stop
    /// next to it. A click 10 px into the shown part, `x` px from the left
    /// of the control, focuses it, and `key` shows its ring. The page did
    /// not scroll: the ring is where it was before the click. Returns the
    /// inputs of the click and the key.
    fn click_cut_control(&mut self, at_top: bool, x: usize, key: Key) -> Vec<Input> {
        self.animate();
        self.press(Key::Backtab);
        self.press(Key::Tab);
        self.animate();
        // The ring is 3 px outside the control and 2 px wide.
        let ring = self.ring();
        let (left, top, bottom) = (ring.0 + 3, ring.1 + 3, ring.3 - 2);
        let height = SIZE.1 as usize;
        #[allow(clippy::cast_precision_loss)]
        let (scroll_x, scroll_y) = (
            (left + x) as f32,
            usize::midpoint(top, bottom.min(height)) as f32,
        );
        #[allow(clippy::cast_precision_loss)]
        let delta = if at_top {
            60.0 - bottom as f32
        } else {
            (height - 20) as f32 - top as f32
        };
        let window = self.window.window();
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(scroll_x, scroll_y),
            delta_x: 0.0,
            delta_y: delta,
        });
        let cut = self.ring();
        let y = if at_top {
            (cut.1 + 14).max(50).min(cut.3.saturating_sub(10))
        } else {
            (cut.1 + 13).min(height - 10)
        };
        self.press(if at_top { Key::Tab } else { Key::Backtab });
        #[allow(clippy::cast_precision_loss)]
        let position = slint::LogicalPosition::new((left + x) as f32, y as f32);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        self.animate();
        self.inputs.borrow_mut().clear();
        window.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        window.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
        self.animate();
        self.press(key);
        assert_eq!(self.ring(), cut, "the page scrolled");
        self.inputs.borrow_mut().drain(..).collect()
    }

    /// Tabs until `focused` says the wanted control has the keys, and
    /// returns how many Tabs that took. `probe` must be a key only that
    /// control answers.
    fn tab_to(&mut self, probe: Key, focused: impl Fn(&Input) -> bool) -> usize {
        // The Investigation panel opens on Return and holds the focus for
        // its own stops before Close gives it back.
        for tabs in 1..64 {
            self.press(Key::Tab);
            self.press(probe);
            let hit = self.inputs.borrow().iter().any(&focused);
            if hit {
                self.inputs.borrow_mut().retain(&focused);
                return tabs;
            }
            self.inputs.borrow_mut().clear();
        }
        unreachable!("no Tab stop answered {probe:?}");
    }

    /// The name in the selected row of the Syntax or Findings list.
    fn evidence(&self) -> Option<SharedString> {
        let global = self.global();
        let slot = global.get_evidence_selected() - global.get_evidence_first();
        let row = global
            .get_evidence_rows()
            .row_data(usize::try_from(slot).ok()?);
        row.map(|row| row.label)
    }

    fn selected(&self) -> Option<(u64, Position)> {
        self.session
            .analysis()
            .shown()
            .and_then(|d| d.selected())
            .map(|s| (s.row.index, s.position))
    }

    fn global(&self) -> studio_app::Analysis<'_> {
        self.window.global::<studio_app::Analysis>()
    }

    /// The region and cursor flag of byte `offset` in the byte view.
    fn byte(&self, offset: usize) -> (String, ByteRegion, bool) {
        let lines = self.global().get_byte_lines();
        let window = self
            .session
            .analysis()
            .shown()
            .map_or(0, |d| d.bytes().offset);
        let window = usize::try_from(window).unwrap_or(usize::MAX);
        let at = offset - window;
        let line = lines
            .row_data(at / 16)
            .unwrap_or_else(|| unreachable!("line"));
        let cell = line
            .cells
            .row_data(at % 16)
            .unwrap_or_else(|| unreachable!("cell"));
        (cell.text.to_string(), cell.region, cell.cursor)
    }

    fn row_titles(&self) -> Vec<String> {
        self.global()
            .get_rows()
            .iter()
            .map(|r| {
                format!(
                    "{}{}",
                    "  ".repeat(usize::try_from(r.depth).unwrap_or(0)),
                    r.title
                )
            })
            .collect()
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn ivf_and_annex_b_documents_in_the_running_window() {
    let scratch =
        Scratch(std::env::temp_dir().join(format!("studio-app-analyze-{}", std::process::id())));
    let _ = fs::remove_dir_all(&scratch.0);
    fs::create_dir_all(&scratch.0).unwrap_or_else(|e| unreachable!("{e}"));
    let ivf_path = scratch.0.join("park walk.ivf");
    fs::write(&ivf_path, ivf()).unwrap_or_else(|e| unreachable!("{e}"));
    let obu_path = scratch.0.join("cut short.obu");
    fs::write(&obu_path, TRUNCATED).unwrap_or_else(|e| unreachable!("{e}"));
    let text_path = scratch.0.join("notes.txt");
    fs::write(&text_path, b"not a stream").unwrap_or_else(|e| unreachable!("{e}"));

    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard: Rc<RefCell<String>> = Rc::default();
    slint::platform::set_platform(Box::new(Headless {
        window: platform.clone(),
        clipboard: clipboard.clone(),
    }))
    .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    // The colours the pointer steps look for are the light ones.
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));
    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let session = Session::new(AppState::default(), Ok(engine()), post, None);
    let inputs: Rc<RefCell<Vec<Input>>> = Rc::default();
    studio_app::bind_analysis(&window, {
        let inputs = inputs.clone();
        move |input| inputs.borrow_mut().push(input)
    });
    let mut rig = Rig {
        platform,
        window,
        session,
        rx,
        inputs,
    };
    rig.session.start_hello(
        studio_domain::protocol::BuildIdentity {
            name: "studio-app-analyze-test".into(),
            version: "0".into(),
        },
        Instant::now(),
    );
    rig.settle("the engine identity", |s| {
        s.state().capabilities().is_some()
    });
    rig.session.dispatch(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );

    // Not a stream: a failed document that says why, not an empty one.
    rig.session.analysis_input(Input::Open(vec![text_path]));
    rig.settle("the refusal", |s| {
        s.analysis().shown().is_some_and(|d| {
            d.summary().is_none() && !matches!(d.phase(), studio_app::analysis::Phase::Opening)
        })
    });
    assert_eq!(rig.global().get_state(), AnalysisState::Failed);
    assert!(
        rig.global().get_message().contains("neither an IVF file"),
        "{}",
        rig.global().get_message()
    );
    rig.session.analysis_input(Input::Close);

    // The IVF file: its rows, nested under their packets.
    rig.session
        .analysis_input(Input::Open(vec![ivf_path.clone()]));
    rig.idle("the IVF document");
    assert_eq!(rig.global().get_state(), AnalysisState::Open);
    assert_eq!(
        rig.global().get_summary_line(),
        "IVF · 82 bytes · 3 packets, 4 OBUs"
    );
    assert_eq!(
        rig.row_titles(),
        [
            "IVF file header",
            "IVF record 0",
            "  OBU 0 · OBU_TEMPORAL_DELIMITER",
            "  OBU 1 · OBU_SEQUENCE_HEADER",
            "IVF record 1",
            "IVF record 2",
            "  OBU 2 · OBU_TEMPORAL_DELIMITER",
            "  OBU 3 · OBU_REGULAR_TILE_GROUP",
        ]
    );
    // Nothing is selected: the inspector shows the file.
    assert_eq!(rig.global().get_inspector_title(), "File");
    // Every control fits a window 800 logical pixels wide.
    assert!(
        rig.window.get_fitted_width() <= 800.0,
        "{}",
        rig.window.get_fitted_width()
    );

    // Switch to Bitstream for structural navigator, properties, and default-open bytes.
    rig.session.analysis_input(Input::ChooseTask(1));
    rig.idle("bitstream task");
    assert_eq!(rig.global().get_evidence_tab(), 1);
    rig.global().invoke_evidence_view(0);
    rig.idle("the properties");
    assert!(rig.global().get_bytes_shown());

    // Keyboard only: Tab to the navigator, End selects the last row.
    let tabs = rig.tab_to(Key::End, |i| {
        *i == Input::Move(studio_app::analysis::Step::End)
    });
    rig.idle("the last row");
    assert_eq!(rig.selected(), Some((7, Position::Row(7))));
    // A new selection keeps the row items, so assistive technology is told
    // only of the two rows whose selection changed, not of every row.
    let rows = rig.global().get_rows();
    assert_eq!(rig.global().get_selected_row(), 7);
    rig.press(Key::UpArrow);
    rig.idle("the row above");
    assert!(
        rig.global().get_rows() == rows,
        "the rows model was replaced"
    );
    assert_eq!(rig.global().get_selected_row(), 6);
    rig.press(Key::DownArrow);
    rig.idle("the last row again");
    assert_eq!(rig.selected(), Some((7, Position::Row(7))));
    assert_eq!(
        rig.global().get_inspector_title(),
        "OBU 3 · OBU_REGULAR_TILE_GROUP"
    );
    let props: Vec<(String, String, String)> = rig
        .global()
        .get_properties()
        .iter()
        .map(|p| (p.label.to_string(), p.value.to_string(), p.note.to_string()))
        .collect();
    let find = |label: &str| props.iter().find(|p| p.0 == label).cloned();
    assert_eq!(
        find("tlayer"),
        Some(("tlayer".into(), "1".into(), "signaled in the file".into()))
    );
    assert_eq!(
        find("Header").map(|p| p.1),
        Some("2 bytes at 78 (0x4E)".into())
    );
    assert_eq!(
        find("In packet").map(|p| p.1),
        Some("IVF record 2, element 5".into())
    );
    // Its bytes, by part: prefix 77, header 78-79, payload 80-81; 76 is
    // the TD before it. The cursor is on its first byte.
    assert_eq!(rig.byte(76), ("08".into(), ByteRegion::Outside, false));
    assert_eq!(rig.byte(77), ("04".into(), ByteRegion::Prefix, true));
    assert_eq!(rig.byte(78), ("9D".into(), ByteRegion::Header, false));
    assert_eq!(rig.byte(79), ("45".into(), ByteRegion::Header, false));
    assert_eq!(rig.byte(81), ("22".into(), ByteRegion::Payload, false));
    assert_eq!(
        rig.global().get_byte_lines().row_count(),
        6,
        "82 bytes, 16 a line"
    );
    // The legend says where each span came from, and the cursor's part is
    // in words.
    let legend: Vec<String> = rig
        .global()
        .get_legend()
        .iter()
        .map(|l| l.label.to_string())
        .collect();
    assert_eq!(
        legend,
        [
            "Length prefix (located)",
            "Header (located)",
            "Payload (located)"
        ]
    );
    assert!(rig.global().get_cursor_line().contains("length prefix"));

    // Left selects the packet that holds it; Up the TD before that.
    rig.press(Key::LeftArrow);
    rig.idle("the packet");
    assert_eq!(rig.selected(), Some((5, Position::Row(5))));
    assert_eq!(rig.byte(63), ("07".into(), ByteRegion::RecordHeader, true));
    assert_eq!(rig.byte(75), ("01".into(), ByteRegion::Payload, false));
    rig.press(Key::UpArrow);
    rig.idle("record 1");
    assert_eq!(rig.selected(), Some((4, Position::Row(4))));

    // A pointer click on a row is the same selection as the keyboard's.
    // The selected row's accent bar marks where the rows are.
    let bar = rig
        .find_bar((0x63, 0x42, 0xD6), 20)
        .unwrap_or_else(|| unreachable!("no selection bar"));
    rig.click((bar.0 + 60, bar.1 + 19 - 38 - 38));
    rig.idle("the clicked row");
    assert_eq!(rig.selected(), Some((2, Position::Row(2))));

    // The byte view: Tab to it, then the cursor and Enter. Byte 47 is the
    // sequence header's first byte: Enter selects that OBU.
    let byte_tabs = rig.tab_to(Key::Home, |i| {
        *i == Input::Cursor(studio_app::analysis::Step::Home)
    });
    rig.idle("the cursor");
    for _ in 0..2 {
        rig.press(Key::DownArrow);
    }
    for _ in 0..15 {
        rig.press(Key::RightArrow);
    }
    rig.idle("the cursor moves");
    assert_eq!(
        rig.session.analysis().shown().map(|d| d.bytes().cursor),
        Some(47)
    );
    rig.press(Key::Return);
    rig.idle("the byte's element");
    assert_eq!(rig.selected(), Some((3, Position::Row(3))));
    assert!(
        rig.global()
            .get_cursor_line()
            .contains("in the selection's header")
    );

    // A click on another byte of the same OBU changes nothing: no history.
    // The byte view's focus ring is 3px outside it; in it, line 3 starts at
    // y 54 and byte 1 of a line at x 92 (64 of offsets, 8 of space, 20 a
    // byte).
    let view = rig
        .corner((0x0B, 0x72, 0xA8))
        .unwrap_or_else(|| unreachable!("no focus ring"));
    rig.click((view.0 + 3 + 92 + 10, view.1 + 3 + 54 + 9));
    rig.idle("the clicked byte");
    assert_eq!(
        rig.session.analysis().shown().map(|d| d.bytes().cursor),
        Some(49)
    );
    assert_eq!(rig.selected(), Some((3, Position::Row(3))));
    // Back: the clicked row, then record 1, then the packet.
    rig.global().invoke_back();
    rig.idle("back");
    assert_eq!(rig.selected(), Some((2, Position::Row(2))));
    rig.global().invoke_back();
    rig.idle("back again");
    assert_eq!(rig.selected(), Some((4, Position::Row(4))));
    rig.global().invoke_forward();
    rig.idle("forward");
    assert_eq!(rig.selected(), Some((2, Position::Row(2))));
    assert_eq!(rig.byte(44), ("01".into(), ByteRegion::Prefix, true));

    // Copy: Shift+Tab back to the inspector; Control+C copies a value.
    rig.press(Key::Backtab);
    rig.press(Key::Backtab);
    rig.chord(Key::Control, "c");
    assert_eq!(*clipboard.borrow(), "2", "the element index");
    rig.press(Key::DownArrow);
    rig.chord(Key::Control, "c");
    assert_eq!(*clipboard.borrow(), "0", "the OBU index");

    // Clicking the label column of a property row chooses that property and
    // focuses the inspector (#225).
    let inspector_ring = rig.ring();
    rig.press(Key::Tab);
    clipboard.borrow_mut().clear();
    rig.chord(Key::Control, "c");
    assert!(
        clipboard.borrow().is_empty(),
        "focus left the inspector before the label click"
    );
    // 24 px from the left edge of the inspector hits the 112 px label column
    // of the first property row ("Element", value "2").
    rig.click((inspector_ring.0 + 3 + 24, inspector_ring.1 + 3 + 10));
    rig.chord(Key::Control, "c");
    assert_eq!(
        *clipboard.borrow(),
        "2",
        "clicking a property label chooses that property and focuses the inspector"
    );

    // A filter that hides the selection keeps it, and says so.
    let types: Vec<String> = rig
        .global()
        .get_type_labels()
        .iter()
        .map(|s| s.to_string())
        .collect();
    let tiles = types
        .iter()
        .position(|t| t.starts_with("OBU_REGULAR_TILE_GROUP"))
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or_else(|| unreachable!("{types:?}"));
    rig.global().invoke_type_filter(tiles);
    rig.idle("the filter");
    assert_eq!(rig.selected(), Some((2, Position::Hidden)));
    assert_eq!(rig.row_titles(), ["  OBU 3 · OBU_REGULAR_TILE_GROUP"]);
    assert!(rig.global().get_hidden_note().contains("OBU 0"));
    assert_eq!(rig.global().get_rows_line(), "1 of 8 elements match");
    rig.global().invoke_clear_filters();
    rig.idle("no filter");
    assert_eq!(rig.selected(), Some((2, Position::Row(2))));
    // Go to a byte: 0x20 is record 0's header.
    rig.global().invoke_go_to("0x20".into());
    rig.idle("the offset");
    assert_eq!(rig.selected(), Some((1, Position::Row(1))));

    // A second document: the truncated Annex B stream.
    rig.session.analysis_input(Input::Open(vec![obu_path]));
    rig.idle("the Annex B document");
    assert!(rig.global().get_outcome_problem());
    assert!(
        rig.global()
            .get_outcome_line()
            .starts_with("Reading stopped at byte 7 (0x7) (malformed)")
    );
    assert_eq!(
        rig.row_titles(),
        [
            "OBU 0 · OBU_TEMPORAL_DELIMITER",
            "OBU 1 · OBU_SEQUENCE_HEADER",
            "Unparsed · malformed",
        ]
    );
    assert!(
        rig.selected().is_none(),
        "documents do not share a selection"
    );
    rig.global().invoke_move(studio_app::NavStep::End);
    rig.idle("the unparsed region");
    assert_eq!(rig.selected(), Some((2, Position::Row(2))));
    // Every byte of the region, and nothing past the file's end.
    for at in 7..11 {
        assert_eq!(rig.byte(at).1, ByteRegion::Unparsed, "byte {at}");
    }
    assert_eq!(rig.global().get_byte_lines().row_count(), 1);
    assert_eq!(
        rig.global()
            .get_byte_lines()
            .row_data(0)
            .map(|l| l.cells.row_count()),
        Some(11)
    );
    // The IVF document kept its own selection.
    rig.global().invoke_show(0);
    rig.idle("the IVF document again");
    assert_eq!(rig.selected(), Some((1, Position::Row(1))));
    assert_eq!(rig.global().get_document_index(), 0);

    offsets_are_never_cut(&rig);
    line_offsets_are_never_cut(&rig);
    linked_validation_evidence(&mut rig, &scratch, &clipboard);
    a_large_findings_view_pages_retained_rows(&mut rig, &scratch);
    a_byte_only_finding_keeps_both_offsets(&mut rig, &scratch);
    reopen_finding(&mut rig, &scratch);
    layers::inspect(&mut rig, &scratch);
    preview_extraction(&mut rig, &scratch);
    reference_table_follows_the_native_bridge(&mut rig, &scratch);

    eprintln!("Tab stops: navigator after {tabs}, byte view {byte_tabs} later");
    timeline::controls(&mut rig, &scratch);
    statistics::inspect(&mut rig, &scratch);
    blocks::inspect(&mut rig, &scratch);
    blocks::scroll(&mut rig, &scratch);
    overlays::inspect(&mut rig, &scratch, &clipboard);
    entropy::inspect(&mut rig, &scratch, &clipboard);
    motion::inspect(&mut rig, &scratch);
    stages::inspect(&mut rig, &scratch, &clipboard);
    workbench::inspect(&mut rig, &scratch);
    syntax_of_a_frame_scrolls(&mut rig, &scratch);
    places_come_back(&mut rig, &scratch);
    press_focus_keeps_analyze_scrolls(&mut rig);
    compact_hidpi_and_focus_viewer_escape(&mut rig);

    let stable_size = rig.window.window().size();
    for tab in 0..8 {
        rig.global().invoke_evidence_view(tab);
        rig.idle("stable window size across Analyze inspector tabs");
        let _ = rig.pixels();
        assert_eq!(
            rig.window.window().size(),
            stable_size,
            "switching to Analyze inspector tab {tab} resized the window"
        );
    }
}

/// A malformed trailing bit has a native rule, a known bit position and
/// an independently identifiable syntax row.
fn linked_validation_evidence(rig: &mut Rig, scratch: &Scratch, clipboard: &RefCell<String>) {
    let path = scratch.0.join("bad trailing bit.obu");
    fs::write(&path, [0x01, 0x08, 0x02, 0x08, 0x00]).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.idle("the trailing bit fixture");
    rig.global().invoke_row_clicked(0);
    rig.idle("the first delimiter");
    assert_eq!(rig.selected(), Some((0, Position::Row(0))));

    rig.global().invoke_evidence_view(1);
    rig.idle("the first delimiter syntax");
    assert!(
        rig.global()
            .get_syntax_status()
            .contains("parsed the modeled syntax")
    );
    rig.global().invoke_evidence_search("obu_type".into());
    rig.idle("the OBU type field");
    let rows = rig.global().get_evidence_rows();
    assert_eq!(rows.row_count(), 1);
    assert!(
        rows.row_data(0)
            .is_some_and(|row| row.label == "obu_type" && row.detail == "2 · f(5)")
    );
    rig.global().invoke_evidence_pick(0);
    rig.idle("the selected OBU type field");
    rig.global().invoke_evidence_search("".into());
    rig.idle("clear the syntax search");

    rig.global().invoke_validate_stream();
    rig.idle("validation findings");
    let status = rig.global().get_findings_status();
    assert!(status.contains("completed with errors"), "{status}");
    rig.global()
        .invoke_evidence_rule("trailing-bits/missing-one-bit".into());
    rig.idle("the rule filter");
    assert_eq!(rig.global().get_evidence_rows().row_count(), 1);

    rig.tab_to(Key::Home, |input| matches!(input, Input::EvidenceMove(_)));
    // Earlier probe keys can also reach the navigator and byte view.
    rig.inputs
        .borrow_mut()
        .retain(|input| matches!(input, Input::EvidenceMove(_)));
    rig.idle("the exact finding location");
    assert_eq!(rig.selected(), Some((1, Position::Row(1))));
    assert!(
        rig.global()
            .get_evidence_note()
            .contains("File byte 4, bit 0")
    );
    assert!(
        rig.global()
            .get_evidence_note()
            .contains("trailing_one_bit")
    );
    let lines = rig.global().get_byte_lines();
    let highlighted = lines.row_data(0).and_then(|line| line.cells.row_data(4));
    assert!(highlighted.is_some_and(|cell| cell.evidence && cell.cursor));
    rig.chord(Key::Control, "c");
    assert!(clipboard.borrow().contains("trailing-bits/missing-one-bit"));

    // The same logical viewport must render at two physical pixels per
    // logical pixel, with the evidence pane and byte view both present.
    let window = rig.window.window();
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    window.set_size(PhysicalSize::new(SIZE.0 * 2, SIZE.1 * 2));
    let mut pixels = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1 * 4) as usize];
    window.request_redraw();
    assert!(rig.platform.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, (SIZE.0 * 2) as usize);
    }));
    assert!(pixels.windows(2).any(|pair| pair[0] != pair[1]));
    assert_eq!(window.size(), PhysicalSize::new(SIZE.0 * 2, SIZE.1 * 2));
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.set_size(PhysicalSize::new(SIZE.0, SIZE.1));

    rig.global().invoke_evidence_view(1);
    rig.idle("the linked syntax field");
    assert_eq!(rig.evidence(), Some("trailing_one_bit".into()));

    rig.global().invoke_back();
    rig.idle("the selection before the finding jump");
    assert_eq!(rig.selected(), Some((0, Position::Row(0))));
    assert_eq!(rig.global().get_evidence_tab(), 1);
    assert_eq!(rig.evidence(), Some("obu_type".into()));
    rig.global().invoke_forward();
    rig.idle("the restored finding");
    assert_eq!(rig.selected(), Some((1, Position::Row(1))));
    // Bitstream shows the field of the finding, and Findings the finding.
    assert_eq!(rig.global().get_evidence_tab(), 1);
    assert_eq!(rig.evidence(), Some("trailing_one_bit".into()));
    rig.session.analysis_input(Input::ChooseTask(3));
    rig.idle("the finding in Findings");
    assert_eq!(rig.global().get_evidence_tab(), 2);
    assert!(
        rig.evidence()
            .is_some_and(|row| row.contains("missing-one-bit"))
    );

    rig.global()
        .invoke_evidence_search("no matching diagnostics".into());
    rig.idle("the empty filtered view");
    assert_eq!(rig.global().get_evidence_rows().row_count(), 0);
    assert_eq!(rig.global().get_findings_status(), status);
    assert!(rig.global().get_evidence_note().contains("filters hide"));
}

/// The worker sends multiple finding pages. The list draws only the rows in
/// view, and the selection keeps the native position.
fn a_large_findings_view_pages_retained_rows(rig: &mut Rig, scratch: &Scratch) {
    let path = scratch.0.join("many bad trailing bits.obu");
    fs::write(&path, [0x02, 0x08, 0x00].repeat(160)).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Close);
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.idle("the large findings fixture");
    rig.global().invoke_validate_stream();
    rig.idle("the complete retained findings");
    rig.global()
        .invoke_evidence_rule("trailing-bits/missing-one-bit".into());
    rig.idle("the filtered findings");
    assert_eq!(rig.global().get_evidence_count(), "160 of 320 rows");
    assert_eq!(rig.global().get_evidence_total(), 160);
    assert!(rig.global().get_evidence_rows().row_count() < 160);
    rig.global().invoke_view_evidence(8, 8);
    assert_eq!(rig.global().get_evidence_rows().row_count(), 10);
    rig.global().invoke_evidence_pick(0);
    rig.idle("the ninth finding");
    assert_eq!(rig.selected(), Some((8, Position::Row(8))));
    assert!(
        rig.global()
            .get_evidence_note()
            .contains("File byte 26, bit 0")
    );
}

/// The validator identifies a header byte and layer for this rule. It
/// supplies no exact field position.
fn a_byte_only_finding_keeps_both_offsets(rig: &mut Rig, scratch: &Scratch) {
    let path = scratch.0.join("delimiter layer 5.obu");
    fs::write(&path, [0x02, 0x88, 0x05]).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Close);
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.idle("the invalid layer fixture");
    rig.global().invoke_validate_stream();
    rig.idle("validation of the invalid layer fixture");
    rig.global()
        .invoke_evidence_rule("obu-header/global-xlayer-required".into());
    rig.global().invoke_evidence_layer(6);
    rig.idle("the verified layer filter");
    assert_eq!(rig.global().get_evidence_rows().row_count(), 1);
    rig.global().invoke_evidence_pick(0);
    rig.idle("the byte-only location");
    let report = rig
        .session
        .offline_report()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(report.text().contains("obu-header/global-xlayer-required"));
    assert!(report.text().contains("File byte 1. Stream byte 1."));
    assert_eq!(rig.selected(), Some((0, Position::Row(0))));
    let location = rig.global().get_evidence_note();
    assert!(
        location.contains("File byte 1") && location.contains("Stream byte 1"),
        "{location}"
    );
    assert!(
        location.contains("Field-level evidence is unavailable"),
        "{location}"
    );
    let bytes = rig.global().get_byte_lines();
    let byte = bytes.row_data(0).and_then(|line| line.cells.row_data(1));
    assert!(byte.is_some_and(|cell| cell.cursor && !cell.evidence));
}

/// Activate the actual panel control in keyboard order, by accessible name.
fn press_report_button(rig: &Rig, label: &str) {
    use slint::private_unstable_api::re_exports::{ItemRc, WindowInner};

    studio_app::render_investigation(&rig.window, &rig.session);
    let native = rig.window.window();
    let inner = WindowInner::from_pub(native);
    for _ in 0..32 {
        slint::platform::update_timers_and_animations();
        let size = native.size();
        native.request_redraw();
        rig.platform.draw_if_needed(|renderer| {
            let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
            renderer.render(&mut pixels, size.width as usize);
        });
        let focused = inner.focus_item.borrow().upgrade();
        if focused.is_some_and(|focus| {
            inner.active_popups().iter().any(|popup| {
                accessibility::contains_focus(
                    &ItemRc::new_root(popup.component.clone()),
                    &focus,
                    Some(label),
                )
            })
        }) {
            rig.press(Key::Return);
            return;
        }
        rig.press(Key::Tab);
    }
    unreachable!("Keyboard focus did not reach {label}");
}

fn export_finding(
    rig: &mut Rig,
    file: &std::path::Path,
) -> Rc<std::cell::Cell<Option<studio_app::investigation::offline::Visit>>> {
    use std::cell::Cell;
    use studio_app::investigation::offline::Format;

    let input = Rc::new(RefCell::new(None));
    let event = input.clone();
    studio_app::bind_investigation(&rig.window, move |action| {
        *event.borrow_mut() = Some(action);
    });
    let export = Rc::new(Cell::new(None));
    let format = export.clone();
    let visit = Rc::new(Cell::new(None));
    let action = visit.clone();
    studio_app::bind_report_files(
        &rig.window,
        move |choice| format.set(Some(choice)),
        move |choice| action.set(Some(choice)),
    );
    rig.window.invoke_show_investigation();
    press_report_button(rig, "Export Investigation Report");
    let input = input.borrow_mut().take().unwrap_or_else(|| unreachable!());
    rig.session.investigation_input(input, Instant::now());
    press_report_button(rig, "Save HTML…");
    let format = export.take().unwrap_or_else(|| unreachable!());
    assert_eq!(format, Format::Html { crop: false });
    let report = rig
        .session
        .take_report_preview()
        .unwrap_or_else(|| unreachable!());
    format
        .save(&report, file, None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    studio_app::render_investigation(&rig.window, &rig.session);
    rig.press(Key::Escape);
    visit
}

fn reopen_finding(rig: &mut Rig, scratch: &Scratch) {
    use std::cell::Cell;
    use studio_app::investigation::{offline::Visit, read_open};
    let file = scratch.0.join("finding.html");
    let visit = export_finding(rig, &file);
    let doc = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!());
    let source = doc.path().to_owned();
    let moved = scratch.0.join("relocated.obu");
    // The stale document, verified copy and changed original can each
    // need a slot. Close the fixtures from the preceding cases.
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    fs::write(&moved, [0x02, 0x88, 0x04]).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![moved.clone()]));
    rig.idle("the earlier bytes at the new path");
    let document = |rig: &Rig| {
        rig.session
            .analysis()
            .shown()
            .map(studio_app::analysis::Document::id)
    };
    let stale = document(rig);
    let chosen = Rc::new(Cell::new(false));
    let picker = chosen.clone();
    rig.window
        .global::<studio_app::Investigation>()
        .on_open(move || picker.set(true));
    rig.window.invoke_show_investigation();
    press_report_button(rig, "Open Investigation");
    assert!(chosen.get());
    let opened = read_open(&file).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session
        .investigation_file_opened(opened, Instant::now());
    let choose = |rig: &Rig, label, expected| {
        press_report_button(rig, label);
        let action = visit.take().unwrap_or_else(|| unreachable!());
        assert_eq!(action, expected);
        action
    };
    assert!(check_report(rig, Visit::Relink, Some(scratch.0.join("absent.obu"))).is_err());
    assert!(check_report(rig, Visit::Relink, Some(moved.clone())).is_err());
    // Analyze denies writes to an open source on Windows. Keep the stale
    // document open and relink to a separate copy there.
    let moved = if cfg!(windows) {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        let write = fs::write(&moved, [0x02, 0x88, 0x05]);
        assert!(
            matches!(&write, Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION)),
            "{write:?}"
        );
        scratch.0.join("verified.obu")
    } else {
        moved
    };
    fs::copy(&source, &moved).unwrap_or_else(|e| unreachable!("{e}"));
    let action = choose(rig, "Relink…", Visit::Relink);
    let checked =
        check_report(rig, action, Some(moved.clone())).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    rig.idle("the relocated source");
    assert_ne!(document(rig), stale);
    let action = choose(rig, "Finding", Visit::Finding);
    let checked = check_report(rig, action, None).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    assert!(
        rig.session
            .investigation()
            .status()
            .is_some_and(|(s, problem)| problem && s.contains("Validate"))
    );
    rig.press(Key::Escape);
    rig.global().invoke_validate_stream();
    rig.idle("fresh findings");
    let validated = document(rig);
    rig.window.invoke_show_investigation();
    let action = choose(rig, "Relink…", Visit::Relink);
    let checked = check_report(rig, action, Some(moved)).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    rig.idle("reuse the validated source");
    assert_eq!(document(rig), validated);
    let action = choose(rig, "Finding", Visit::Finding);
    let checked = check_report(rig, action, None).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    rig.idle("the matching report finding");
    rig.press(Key::Escape);
    assert!(rig.global().get_evidence_note().contains("File byte 1"));
    assert!(
        rig.global()
            .get_byte_lines()
            .row_data(0)
            .and_then(|line| line.cells.row_data(1))
            .is_some_and(|cell| cell.cursor && !cell.evidence)
    );
    assert_eq!(rig.selected(), Some((0, Position::Row(0))));
    #[cfg(unix)]
    check_replaced_handle(rig, &source);
    check_changed_before_open(rig, &source);
}

fn check_report(
    rig: &Rig,
    action: studio_app::investigation::offline::Visit,
    selected: Option<PathBuf>,
) -> Result<studio_app::investigation::offline::Checked, studio_app::investigation::RelinkError> {
    rig.session
        .prepare_report_visit(action, selected)
        .unwrap_or_else(|e| unreachable!("{e}"))
        .run(&|| false)
}

fn check_changed_before_open(rig: &mut Rig, source: &std::path::Path) {
    use studio_app::investigation::offline::Visit;
    let checked = check_report(rig, Visit::Relink, Some(source.to_owned()))
        .unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(source, [0x02, 0x88, 0x04]).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(check_report(rig, Visit::Relink, Some(source.to_owned())).is_err());
    rig.session.visit_report(checked, Instant::now());
    let analysis = rig.session.analysis();
    assert_eq!(
        analysis.shown().map(studio_app::analysis::Document::path),
        Some(source),
        "{:?}",
        analysis.notice()
    );
    rig.settle(
        "source replaced between verification and Analyze open",
        |session| {
            !session.analysis().waiting()
                && session
                    .analysis()
                    .shown()
                    .is_some_and(studio_app::analysis::Document::source_changed)
        },
    );
    assert!(
        rig.session
            .analysis()
            .shown()
            .and_then(studio_app::analysis::Document::digest)
            .is_none()
    );
    rig.session.analysis_input(Input::Close);
}

#[cfg(unix)]
fn check_replaced_handle(rig: &mut Rig, copy: &std::path::Path) {
    use studio_app::investigation::offline::Visit;
    let current = |rig: &Rig| {
        rig.session
            .analysis()
            .shown()
            .map(studio_app::analysis::Document::id)
    };
    let id = current(rig);
    let path = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!())
        .path()
        .to_owned();
    let replacement = path.with_extension("replacement");
    fs::copy(copy, &replacement).unwrap_or_else(|e| unreachable!("{e}"));
    fs::rename(replacement, &path).unwrap_or_else(|e| unreachable!("{e}"));
    let checked =
        check_report(rig, Visit::Relink, Some(path)).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    assert!(
        rig.session
            .prepare_report_visit(Visit::Element, None)
            .is_err()
    );
    rig.idle("the identical copy at the same path");
    assert_ne!(current(rig), id);
    let checked = check_report(rig, Visit::Element, None).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.visit_report(checked, Instant::now());
    rig.idle("the element in the replacement");
    assert_eq!(rig.selected(), Some((0, Position::Row(0))));
}

/// An offset of 16 hex digits, the most a `u64` has, is drawn whole in the
/// navigator. The offsets are monospace, so 18 characters ("0x" and 16
/// digits) are three times as wide as 6 ("0xFFFF"), which always fit.
fn offsets_are_never_cut(rig: &Rig) {
    let shown = rig
        .global()
        .get_rows()
        .row_data(0)
        .unwrap_or_else(|| unreachable!("no row"));
    let row = |offset: &str| {
        let mut row = shown.clone();
        row.depth = 0;
        row.title = SharedString::new();
        row.detail = SharedString::new();
        row.offset = offset.into();
        row
    };
    // A selected row has the accent bar at its left edge; the rest of the
    // row is its tint, except the offset's glyphs.
    let width = SIZE.0 as usize;
    let ink = |offset: &str| {
        rig.global()
            .set_rows(Rc::new(slint::VecModel::from(vec![row(offset)])).into());
        rig.global().set_selected_row(rig.global().get_top_row());
        let (x0, top) = rig
            .find_bar((0x63, 0x42, 0xD6), 36)
            .unwrap_or_else(|| unreachable!("no selected row"));
        let pixels = rig.pixels();
        let row_end = (x0 + 3..width)
            .take_while(|&x| {
                let p = pixels[top * width + x];
                (p.r, p.g, p.b) == (0xE9, 0xE4, 0xFB)
            })
            .last()
            .map_or(x0 + 3, |x| x + 1);
        let columns: Vec<usize> = (x0 + 3..width)
            .filter(|&x| {
                (top..top + 38).any(|y| {
                    let p = pixels[y * width + x];
                    (p.r, p.g, p.b) != (0xE9, 0xE4, 0xFB) && (p.r, p.g, p.b) != (0x63, 0x42, 0xD6)
                })
            })
            .take_while(|&x| x < row_end)
            .collect();
        columns.last().map_or(0, |last| last - columns[0])
    };
    let (short, long) = (ink("0xFFFF"), ink(&format!("0x{:X}", u64::MAX)));
    assert!(short > 0, "the short offset was not drawn");
    assert!(
        long * 6 >= short * 15,
        "cut: {long} px for 18 characters, {short} px for 6"
    );
}

/// The byte view's line offsets follow the same rule: 16 hex digits are
/// drawn whole. The lines have no bytes and nothing is drawn beside them,
/// so the pixels that differ between the two drawings are the offsets.
fn line_offsets_are_never_cut(rig: &Rig) {
    let lines = rig.global().get_byte_lines();
    let full = lines
        .row_data(0)
        .unwrap_or_else(|| unreachable!("no byte line"));
    let mut line = full.clone();
    line.cells = slint::ModelRc::default();
    line.ascii = SharedString::new();
    let set = |offsets: [&str; 2]| {
        let rows: Vec<_> = offsets
            .iter()
            .map(|offset| {
                let mut row = line.clone();
                row.offset = (*offset).into();
                row
            })
            .collect();
        rig.global()
            .set_byte_lines(Rc::new(slint::VecModel::from(rows)).into());
        rig.pixels()
    };
    // Nothing else is drawn beside the lines.
    let (legend, cursor) = (rig.global().get_legend(), rig.global().get_cursor_line());
    rig.global().set_legend(slint::ModelRc::default());
    rig.global().set_cursor_line(SharedString::new());
    let blank = set(["", ""]);
    let drawn = set(["FFFFFF", "FFFFFFFFFFFFFFFF"]);
    let width = SIZE.0 as usize;
    let differ: Vec<(usize, usize)> = (0..blank.len())
        .filter(|&at| blank[at] != drawn[at])
        .map(|at| (at % width, at / width))
        .collect();
    let top = differ.iter().map(|p| p.1).min().unwrap_or(0);
    // The two lines are 18 px apart; split the glyphs between them.
    let ink = |first: bool| {
        let xs: Vec<usize> = differ
            .iter()
            .filter(|p| (p.1 < top + 18) == first)
            .map(|p| p.0)
            .collect();
        xs.iter()
            .max()
            .zip(xs.iter().min())
            .map_or(0, |(max, min)| max - min)
    };
    let (short, long) = (ink(true), ink(false));
    assert!(short > 0, "the short offset was not drawn");
    assert!(
        long * 6 >= short * 13,
        "cut: {long} px for 16 digits, {short} px for 6"
    );
    // With its 16 bytes and the legend beside it, a line with the longest
    // offset still fits a window 800 logical pixels wide.
    rig.global().set_legend(legend);
    rig.global().set_cursor_line(cursor);
    let mut longest = full;
    longest.offset = "FFFFFFFFFFFFFFF0".into();
    rig.global()
        .set_byte_lines(Rc::new(slint::VecModel::from(vec![longest])).into());
    rig.pixels();
    assert!(
        rig.window.get_fitted_width() <= 800.0,
        "{}",
        rig.window.get_fitted_width()
    );
}

fn seek_extraction_picture(rig: &mut Rig, ordinal: u64) {
    rig.session
        .preview_input(studio_app::preview::Input::Seek(ordinal));
    rig.settle("extraction picture", |s| {
        s.preview()
            .view()
            .picture
            .is_some_and(|p| p.header.frame == ordinal)
            && !s.analysis().waiting()
    });
}

fn preview_extraction(rig: &mut Rig, scratch: &Scratch) {
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    let path = scratch.0.join("closure.ivf");
    let source = include_bytes!("../../studio-engine/tests/inspect/fixtures/c16-closure-8.ivf");
    fs::write(&path, source).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![path.clone()]));
    rig.session
        .preview_input(studio_app::preview::Input::Resized {
            stage: studio_domain::preview::PictureBox::clamped(200, 160),
            thumb: studio_domain::preview::PictureBox::clamped(64, 36),
        });
    rig.idle("extraction source");
    rig.settle("first picture", |s| s.preview().view().picture.is_some());
    seek_extraction_picture(rig, 2);
    rig.global().invoke_evidence_view(4);
    rig.idle("reference inspection");
    rig.window
        .global::<studio_app::References>()
        .invoke_preview_extraction();
    rig.idle("verify extraction");
    let panel = rig.window.global::<studio_app::References>();
    assert!(
        panel.get_range().contains("Keep unit indices 0–2"),
        "{}",
        panel.get_status()
    );
    assert!(panel.get_unit().contains("Requested output"));
    assert!(panel.get_detail().contains("356"));
    assert!(panel.get_policy().contains("byte 70"));
    assert!(!panel.get_next());
    panel.invoke_step(-1);
    rig.idle("earlier unit");
    let panel = rig.window.global::<studio_app::References>();
    assert!(panel.get_unit().contains("Retained context"));
    assert!(panel.get_detail().contains("220"));
    panel.invoke_step(-1);
    rig.idle("independent start");
    let panel = rig.window.global::<studio_app::References>();
    assert!(panel.get_unit().contains("Independent start"));
    assert!(!panel.get_previous());
    seek_extraction_picture(rig, 1);
    assert!(
        rig.window
            .global::<studio_app::References>()
            .get_range()
            .is_empty()
    );
    assert_eq!(
        fs::read(path).unwrap_or_else(|e| unreachable!("{e}")),
        source
    );
}

fn reference_table_follows_the_native_bridge(rig: &mut Rig, scratch: &Scratch) {
    use studio_app::preview::Input as PreviewInput;
    use studio_domain::preview::PictureBox;
    use studio_domain::timeline::TimelineTarget;

    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    let path = scratch.0.join("reference bridge.ivf");
    fs::write(
        &path,
        include_bytes!("../../studio-engine/tests/inspect/fixtures/syn-bridge-celu-64x64.ivf"),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![path.clone()]));
    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(200, 160),
        thumb: PictureBox::clamped(64, 36),
    });
    rig.idle("reference fixture");
    let document = rig
        .session
        .analysis()
        .shown()
        .map_or(0, studio_app::analysis::Document::id);
    assert_ne!(document, 0);
    rig.session.analysis_input(Input::TimelineBuild);
    rig.settle("verified Bridge timeline", |session| {
        session
            .analysis()
            .shown()
            .and_then(|doc| doc.timeline().page())
            .is_some_and(|page| page.complete && page.verified)
    });
    rig.session
        .analysis_input(Input::TimelineSelect(TimelineTarget::CodedOffset {
            offset: 85,
        }));
    rig.idle("Bridge coded frame");
    rig.global().invoke_layer_filter(1);
    rig.idle("filtered Bridge coded frame");
    filter_to_bridge_type(rig);
    let bridge = reference_selection(rig, document, &path, 85, 1, None);
    assert!(bridge.layer.is_some());
    assert_ne!(bridge.kind, studio_domain::analysis::KindFilter::All);

    rig.global().invoke_evidence_view(4);
    rig.idle("reference inspector");
    rig.window
        .global::<studio_app::References>()
        .invoke_inspect();
    rig.idle("bridge references");
    check_bridge_links(rig);
    check_unsupported_bridge(rig);

    activate_analyze_key(rig, &Input::FollowReference(0));
    rig.idle("keyboard follows Bridge source");
    let source = reference_selection(rig, document, &path, 71, 0, Some(0));
    assert_eq!(source, bridge);
    rig.global().invoke_clear_filters();
    rig.idle("reference source with all rows visible");
    assert!(reference_selection(rig, document, &path, 71, 0, Some(0)).is_all());
    rig.session.preview_input(PreviewInput::Zoom(4));
    rig.settle("reference source at 4× zoom", |session| {
        reference_picture(session, 4)
    });

    activate_analyze_key(rig, &Input::Back);
    rig.idle("keyboard returns to Bridge investigation");
    assert_eq!(
        reference_selection(rig, document, &path, 85, 1, None),
        bridge
    );
    assert_eq!(rig.global().get_evidence_tab(), 4);
    assert_eq!(rig.session.preview().view().output, None);

    activate_analyze_key(rig, &Input::Forward);
    rig.idle("keyboard returns to the reference source");
    assert!(reference_selection(rig, document, &path, 71, 0, Some(0)).is_all());
    rig.settle("restored reference picture and zoom", |session| {
        reference_picture(session, 4)
    });
}

fn check_bridge_links(rig: &Rig) {
    let references = rig.window.global::<studio_app::References>();
    assert_eq!(references.get_frame(), "Coded frame at byte 85");
    assert!(
        references
            .get_context()
            .contains("Sequence header at byte 47")
    );
    let links = references.get_links();
    assert_eq!(links.row_count(), 1);
    let link = links.row_data(0).unwrap_or_default();
    assert_eq!(references.get_title(), "Built from 1 picture");
    assert_eq!((link.label.as_str(), link.index), ("Picture 1", 0));
    assert!(link.available);
    assert!(
        references
            .get_slots()
            .iter()
            .any(|row| row.before == "Picture 1")
    );
    let technical = references.get_technical();
    assert!(
        technical.contains("Bridge source")
            && technical.contains("Coded frame at byte 71 · 64 × 64 luma samples"),
        "{technical}"
    );

    assert!(references.get_output().contains("records no output"));
}

fn filter_to_bridge_type(rig: &mut Rig) {
    use studio_domain::analysis::{Element, KindFilter};

    let kind = rig
        .session
        .analysis()
        .shown()
        .and_then(|doc| {
            let Element::Obu { obu } = &doc.selected()?.row.element else {
                return None;
            };
            Some(KindFilter::Obu {
                obu_type: obu.obu_type,
            })
        })
        .unwrap_or_else(|| unreachable!("Bridge OBU type"));
    let index = rig
        .session
        .analysis()
        .type_choices()
        .iter()
        .position(|choice| *choice == kind)
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or_else(|| unreachable!("Bridge type filter"));
    rig.global().invoke_type_filter(index);
    rig.idle("Bridge OBU type filter");
}

fn activate_analyze_key(rig: &mut Rig, expected: &Input) {
    use slint::private_unstable_api::re_exports::WindowInner;

    for _ in 0..64 {
        rig.press(Key::Tab);
        rig.animate();
        rig.press(Key::Return);
        rig.inputs.borrow_mut().retain(|input| input == expected);
        if !rig.inputs.borrow().is_empty() {
            return;
        }
        // Return can open a combo box while searching for the link. Without
        // one, Escape would bring the focus back to the picture.
        let inner = WindowInner::from_pub(rig.window.window());
        let popup = !inner.active_popups().is_empty();
        if popup {
            rig.press(Key::Escape);
        }
        rig.inputs.borrow_mut().clear();
    }
    unreachable!("no Tab stop activated {expected:?}");
}

fn reference_selection(
    rig: &Rig,
    document: u64,
    path: &std::path::Path,
    offset: u64,
    coded: u64,
    output: Option<u64>,
) -> studio_domain::analysis::RowFilter {
    use studio_domain::analysis::Element;
    use studio_domain::layers::LayerDecodeSelection;

    let doc = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!("open reference fixture"));
    assert_eq!(doc.id(), document);
    assert_eq!(doc.path(), path);
    assert_eq!(doc.layer_decode_selection(), LayerDecodeSelection::Default);
    let selected = doc
        .selected()
        .unwrap_or_else(|| unreachable!("selected frame"));
    assert!(matches!(&selected.row.element, Element::Obu { obu } if obu.header.offset == offset));
    let target = doc
        .timeline()
        .selection()
        .unwrap_or_else(|| unreachable!("selected timeline frame"));
    assert_eq!(
        (
            target.coded_offset,
            target.coded_ordinal,
            target.output_ordinal
        ),
        (offset, coded, output)
    );
    assert_eq!(doc.bytes().cursor, offset);
    doc.filter()
}

fn reference_picture(session: &Session, zoom: i32) -> bool {
    let stage = session.preview().view();
    stage.viewer.magnification == zoom
        && stage.output.is_some_and(|output| {
            output.ordinal == 0
                && output.coded_offset == Some(71)
                && output.showing_offset == Some(71)
                && output.sequence_offset == Some(47)
        })
}

/// Clicks the active `WorkspaceSwitch` tab (outside every `ScrollView`,
/// unbound in this harness) to move focus off the current control without
/// scrolling any pane.
fn unfocus_via_workspace(rig: &Rig) {
    let frame = rig.pixels();
    let width = SIZE.0 as usize;
    let is_accent = |x: usize, y: usize| {
        let p = frame[y * width + x];
        (p.r, p.g, p.b) == (0x63, 0x42, 0xD6)
    };
    let (ax, ay) = (0..90)
        .flat_map(|y| (80..480).map(move |x| (x, y)))
        .find(|&(x, y)| (0..14).all(|d| is_accent(x + d, y)))
        .unwrap_or_else(|| unreachable!("WorkspaceSwitch active tab accent underline"));
    rig.click((ax + 7, ay.saturating_sub(10)));
    rig.animate();
    assert!(
        !rig.pixels()
            .iter()
            .any(|p| (p.r, p.g, p.b) == (0x0B, 0x72, 0xA8)),
        "WorkspaceSwitch click at ({}, {}) did not move focus",
        ax + 7,
        ay.saturating_sub(10)
    );
}

/// Scrolls the enclosing pane `ScrollView` (using wheel events at `scroll_pos`
/// relative to the focused control's ring) until the pane clips the focused
/// control, moves focus away, clicks the visible slice, and verifies the pane
/// stayed still while `key` shows the control took keyboard focus (#223).
fn click_cut_in_pane(
    rig: &mut Rig,
    at_top: bool,
    scroll_offset_y: i32,
    (x, depth): (usize, usize),
    key: impl Into<SharedString>,
) {
    rig.animate();
    let full = rig.ring();
    let full_h = full.3.saturating_sub(full.1);
    let at = |v: usize| i32::try_from(v).unwrap_or(i32::MAX);
    let scroll_x = full.0 + 3 + x;
    let scroll_y = (at(full.1) + scroll_offset_y).max(4);
    let window = rig.window.window();
    let wheel = |delta: i32| {
        #[allow(clippy::cast_precision_loss)]
        window.dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(scroll_x as f32, scroll_y as f32),
            delta_x: 0.0,
            delta_y: delta as f32,
        });
    };
    let step = if at_top { -12 } else { 12 };
    let mut cut = full;
    for _ in 0..80 {
        wheel(step);
        let now = rig.ring();
        let moved = if at_top {
            at(now.3) - at(full.3)
        } else {
            at(now.1) - at(full.1)
        };
        let y = if at_top {
            at(full.3) - 2 - at(depth) + moved
        } else {
            at(full.1) + 3 + at(depth) + moved
        };
        if (now.0, now.2) == (full.0, full.2)
            && at(now.1) < y
            && y < at(now.3)
            && now.3.saturating_sub(now.1) <= full_h.saturating_sub(8)
        {
            cut = now;
            break;
        }
    }
    let moved = if at_top {
        at(cut.3) - at(full.3)
    } else {
        at(cut.1) - at(full.1)
    };
    let y = if at_top {
        at(full.3) - 2 - at(depth) + moved
    } else {
        at(full.1) + 3 + at(depth) + moved
    };
    assert!(
        (cut.0, cut.2) == (full.0, full.2)
            && at(cut.1) < y
            && y < at(cut.3)
            && cut.3.saturating_sub(cut.1) <= full_h.saturating_sub(8),
        "the pane ScrollView did not cut the control: {full:?} moved by {moved} is {cut:?}"
    );
    // Unfocus without touching any ScrollView by clicking WorkspaceSwitch in
    // the top chrome bar (unbound in this harness).
    unfocus_via_workspace(rig);
    rig.inputs.borrow_mut().clear();
    #[allow(clippy::cast_precision_loss)]
    let position = slint::LogicalPosition::new((full.0 + 3 + x) as f32, y as f32);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    let before_press = rig.pixels();
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    assert!(rig.animate() == before_press, "the pane scrolled on press");
    rig.press(key);
    assert_eq!(rig.ring(), cut, "the pane scrolled on press");
    // Scroll back so later steps see the unscrolled pane.
    wheel(-moved);
    rig.animate();
}

/// The list settles, also when the view and the session answer each other.
fn drawn(rig: &mut Rig) {
    for _ in 0..3 {
        rig.idle("the rows in view");
        rig.animate();
    }
}

/// The middle of the item with this accessible name, in the window.
fn middle(rig: &Rig, label: &str) -> slint::LogicalPosition {
    use slint::private_unstable_api::re_exports::{ItemRc, WindowInner};

    let root = ItemRc::new_root(WindowInner::from_pub(rig.window.window()).component());
    let item = accessibility::find_accessible_item(&root, &|_, name| name == label)
        .unwrap_or_else(|| unreachable!("no {label}"));
    let at = item.map_to_native_window(item.geometry().center());
    slint::LogicalPosition::new(at.x, at.y)
}

/// Bitstream opens on the syntax of the frame. The list has all fields of the
/// frame header, and it scrolls with the wheel, the pointer and the keys.
fn syntax_of_a_frame_scrolls(rig: &mut Rig, scratch: &Scratch) {
    const LIST: &str = "Syntax observations";
    let path = scratch.0.join("frame syntax.ivf");
    let bytes = include_bytes!(
        "../../studio-engine/tests/inspect/fixtures/syn-gdf-xtile-lr-512x256-q190.ivf"
    );
    fs::write(&path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::ChooseTask(0));
    rig.session.analysis_input(Input::Open(vec![path]));
    drawn(rig);
    rig.session.analysis_input(Input::ChooseTask(1));
    drawn(rig);
    rig.session.analysis_input(Input::RowClicked(4));
    drawn(rig);
    assert_eq!(
        rig.global().get_inspector_title(),
        "OBU 2 · OBU_CLOSED_LOOP_KEY"
    );
    let global = |rig: &Rig| {
        let global = rig.global();
        (global.get_evidence_first(), global.get_evidence_selected())
    };
    assert_eq!(rig.global().get_evidence_tab(), 1);
    let total = rig.global().get_evidence_total();
    assert!(total > 100, "{total}");
    let status = rig.global().get_syntax_status();
    assert!(status.contains("Tile data follows"), "{status}");
    assert_eq!(global(rig), (0, -1));

    let position = middle(rig, LIST);
    rig.window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position,
            delta_x: 0.0,
            delta_y: -240.0,
        });
    drawn(rig);
    assert_eq!(global(rig), (10, -1));
    // A press chooses the row under the pointer and does not scroll.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    rig.click((position.x as usize, position.y as usize));
    drawn(rig);
    let (first, picked) = global(rig);
    assert_eq!(first, 10);
    assert!((11..total).contains(&picked), "{picked}");
    rig.press(Key::DownArrow);
    drawn(rig);
    assert_eq!(global(rig).1, picked + 1);
    rig.press(Key::End);
    drawn(rig);
    let (first, last) = global(rig);
    assert_eq!(last, total - 1);
    assert!(first > 10 && rig.evidence().is_some(), "{first}");

    bitstream_fits_each_width(rig);

    // The tab is the choice of the user for each task and document.
    let delimiter = scratch.0.join("delimiter.obu");
    fs::write(&delimiter, [0x01, 0x08]).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![delimiter]));
    drawn(rig);
    for tab in [0, 1] {
        rig.global().invoke_evidence_view(tab);
        rig.session.analysis_input(Input::ChooseTask(3));
        drawn(rig);
        rig.session.analysis_input(Input::ChooseTask(1));
        let last = rig.global().get_document_index();
        for document in [last - 1, last] {
            rig.session.analysis_input(Input::Show(document));
            drawn(rig);
            assert_eq!(rig.global().get_evidence_tab(), tab, "{document}");
        }
    }
    for _ in 0..2 {
        rig.session.analysis_input(Input::Close);
    }
    drawn(rig);
}

/// The named items that the right edge of the window cuts. The hex bytes
/// scroll sideways.
fn cut_items(rig: &Rig) -> Vec<String> {
    use slint::private_unstable_api::re_exports::{AccessibleRole, ItemRc, WindowInner};

    let window = WindowInner::from_pub(rig.window.window());
    let size = rig.window.window().size().to_logical(1.0);
    let cut = RefCell::new(Vec::new());
    let root = ItemRc::new_root(window.component());
    accessibility::find_accessible_item(&root, &|item, name| {
        let bounds = item.geometry();
        let right = item.map_to_native_window(bounds.origin).x + bounds.width();
        let role = item.accessible_role();
        if right > size.width + 0.5 && role != AccessibleRole::None && name != "Bytes" {
            cut.borrow_mut().push(format!("{name} at {right}"));
        }
        false
    });
    cut.into_inner()
}

/// No window width cuts a control of Bitstream at the right edge. The panels
/// stack below 760 px, and the navigator gives way above it.
fn bitstream_fits_each_width(rig: &mut Rig) {
    let mut cut = Vec::new();
    for bytes in [true, false] {
        assert_eq!(rig.global().get_bytes_shown(), bytes);
        for tab in [0, 1] {
            rig.global().invoke_evidence_view(tab);
            drawn(rig);
            for width in [460, 640, 740, 760, 780, 820, SIZE.0] {
                rig.window
                    .window()
                    .set_size(PhysicalSize::new(width, SIZE.1));
                rig.animate();
                let items = cut_items(rig);
                if !items.is_empty() {
                    cut.push(format!("{width} px, tab {tab}, bytes {bytes}: {items:?}"));
                }
            }
        }
        rig.session.analysis_input(Input::ToggleBytes);
        drawn(rig);
    }
    rig.window
        .window()
        .set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    drawn(rig);
    assert!(cut.is_empty(), "{cut:#?}");
}

/// The rows and the bytes in view come back with their document and their
/// task. A new selection shows its row.
fn places_come_back(rig: &mut Rig, scratch: &Scratch) {
    let wheel = |rig: &mut Rig, label: &str, distance: f32| {
        let position = middle(rig, label);
        rig.window
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position,
                delta_x: 0.0,
                delta_y: -distance,
            });
        drawn(rig);
    };
    let place = |rig: &Rig| {
        let global = rig.global();
        (global.get_top_row(), global.get_first_byte_line())
    };
    rig.session.analysis_input(Input::ChooseTask(1));
    let first = i32::try_from(rig.session.analysis().documents().len()).unwrap_or(i32::MAX);
    let mut places = Vec::new();
    for (name, count, lines) in [("long a.obu", 300, 10.0), ("long b.obu", 200, 99.0)] {
        let path = scratch.0.join(name);
        fs::write(&path, [0x01, 0x08].repeat(count)).unwrap_or_else(|e| unreachable!("{e}"));
        rig.session.analysis_input(Input::Open(vec![path]));
        drawn(rig);
        rig.session.analysis_input(Input::RowClicked(1));
        drawn(rig);
        // Both navigators have the same first row.
        wheel(rig, "Elements", 50.0 * 38.0);
        wheel(rig, "Bytes", lines * 18.0);
        places.push(place(rig));
    }
    // The second place is the end of the bytes.
    let end = places[1].1;
    assert_eq!(places, [(50, 10), (50, end)]);
    assert!(end > 10, "{end}");
    for at in [0, 1, 0] {
        rig.session.analysis_input(Input::Show(first + at));
        drawn(rig);
        let wanted = places[usize::try_from(at).unwrap_or(0)];
        assert_eq!(place(rig), wanted, "document {at}");
        for task in [0, 1] {
            rig.session.analysis_input(Input::ChooseTask(task));
            drawn(rig);
        }
        assert_eq!(place(rig), wanted, "document {at} after another task");
    }
    rig.session
        .analysis_input(Input::Move(studio_app::analysis::Step::Down));
    drawn(rig);
    assert_eq!(rig.selected(), Some((2, Position::Row(2))));
    assert_eq!(place(rig), (2, 0));
    for _ in 0..2 {
        rig.session.analysis_input(Input::Close);
    }
    rig.idle("the document before");
}

/// Checks press-focus scroll stability for `ByteView` (inside
/// `ByteWindowCard`'s horizontal `byte-scroll`) (#223).
fn press_focus_keeps_analyze_scrolls(rig: &mut Rig) {
    click_cut_byte_view(rig);
}

fn click_cut_byte_view(rig: &mut Rig) {
    // ByteView inside InspectInspectorPane's horizontal `byte-scroll`:
    // at 320 px inspector width, the ~510 px ByteView is horizontally cut.
    rig.session.analysis_input(Input::ChooseTask(0));
    rig.session.analysis_input(Input::SetInspectorOpen(true));
    rig.session.analysis_input(Input::SetInspectBytesOpen(true));
    rig.idle("Inspect with inline bytes");
    rig.tab_to(Key::RightArrow, |input| {
        *input == Input::Cursor(studio_app::analysis::Step::Right)
    });
    rig.animate();
    let full_bytes = rig.ring();
    let window = rig.window.window();
    // Scroll byte-scroll horizontally so ByteView is cut on both left and right,
    // keeping part of the 64 px offset gutter visible on the left.
    #[allow(clippy::cast_precision_loss)]
    let scroll_pos = slint::LogicalPosition::new(
        (full_bytes.0 + 40) as f32,
        usize::midpoint(full_bytes.1, full_bytes.3) as f32,
    );
    window.dispatch_event(WindowEvent::PointerScrolled {
        position: scroll_pos,
        delta_x: -16.0,
        delta_y: 0.0,
    });
    rig.animate();
    let cut_bytes = rig.ring();
    // Unfocus ByteView via WorkspaceSwitch (outside every ScrollView, leaving
    // no FocusRing anywhere in the window).
    unfocus_via_workspace(rig);
    // A press in the non-cell offset gutter (local x ~ 22 px inside 0..64 px)
    // is caught by PressFocus's guard TouchArea without focusing `point` at
    // full size or scrolling byte-scroll.
    rig.inputs.borrow_mut().clear();
    #[allow(clippy::cast_precision_loss)]
    let gutter_pos =
        slint::LogicalPosition::new((full_bytes.0 + 8) as f32, (full_bytes.1 + 3 + 10) as f32);
    window.dispatch_event(WindowEvent::PointerMoved {
        position: gutter_pos,
    });
    let before_gutter = rig.pixels();
    window.dispatch_event(WindowEvent::PointerPressed {
        position: gutter_pos,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: gutter_pos,
        button: PointerEventButton::Left,
    });
    assert!(
        rig.animate() == before_gutter,
        "byte-scroll scrolled on non-cell ByteView press"
    );
    rig.press(Key::RightArrow);
    assert!(
        rig.inputs.borrow().is_empty(),
        "non-cell gutter press should not focus ByteView: {:?}",
        rig.inputs.borrow()
    );
    // Click byte cell 0 inside ByteView (local x ~ 80 px inside 72..92 px).
    // Row 0's cursor cell updates its focus border on press; row 1 stays
    // visually unchanged unless byte-scroll scrolled.
    rig.inputs.borrow_mut().clear();
    #[allow(clippy::cast_precision_loss)]
    let byte_pos =
        slint::LogicalPosition::new((full_bytes.0 + 66) as f32, (full_bytes.1 + 3 + 10) as f32);
    window.dispatch_event(WindowEvent::PointerMoved { position: byte_pos });
    let before_byte_press = rig.pixels();
    window.dispatch_event(WindowEvent::PointerPressed {
        position: byte_pos,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position: byte_pos,
        button: PointerEventButton::Left,
    });
    let after_byte_click = rig.animate();
    let width = SIZE.0 as usize;
    let row1 = cut_bytes.1 + 3 + 27;
    assert_eq!(
        after_byte_click[row1 * width..(row1 + 1) * width],
        before_byte_press[row1 * width..(row1 + 1) * width],
        "byte-scroll scrolled horizontally on ByteView press"
    );
    rig.press(Key::RightArrow);
    assert_eq!(
        rig.ring(),
        cut_bytes,
        "byte-scroll scrolled horizontally on ByteView press"
    );
    let sent: Vec<_> = rig.inputs.borrow_mut().drain(..).collect();
    assert!(
        sent.contains(&Input::ByteClicked(0))
            && sent.contains(&Input::Cursor(studio_app::analysis::Step::Right)),
        "expected ByteClicked(0) and Cursor::Right after ByteView press, got {sent:?}"
    );
    // Native AccessKit Action::Focus (FocusReason::PointerClick) targeting the
    // ByteView PressFocus node must focus ByteView and deliver keyboard input.
    check_accesskit_focus_byte_view(rig);
    rig.session
        .analysis_input(Input::SetInspectBytesOpen(false));
    rig.idle("close inline bytes");
}

fn check_accesskit_focus_byte_view(rig: &Rig) {
    use slint::private_unstable_api::re_exports::{FocusReason, ItemRc, WindowInner};
    unfocus_via_workspace(rig);
    rig.inputs.borrow_mut().clear();
    let inner = WindowInner::from_pub(rig.window.window());
    let root = ItemRc::new_root(
        inner
            .try_component()
            .unwrap_or_else(|| unreachable!("window root component")),
    );
    let bytes = accessibility::find_accessible_item(&root, &|_, label| label == "Bytes")
        .unwrap_or_else(|| unreachable!("visible accessible ByteView"));
    inner.set_focus_item(&bytes, true, FocusReason::PointerClick);
    rig.animate();
    rig.press(Key::RightArrow);
    assert_eq!(
        rig.inputs.borrow_mut().drain(..).collect::<Vec<_>>(),
        [Input::Cursor(studio_app::analysis::Step::Right)],
        "AccessKit Action::Focus did not focus ByteView for keyboard input"
    );
}

/// Focus Viewer exits cleanly on Escape without closing the inspected stream,
/// and compact 460x540 dimensions at 1.25x DPI keep keyboard focus visible.
fn compact_hidpi_and_focus_viewer_escape(rig: &mut Rig) {
    rig.session.analysis_input(Input::ChooseTask(0));
    rig.idle("return to Inspect task");
    rig.session.analysis_input(Input::SetFocusViewer(true));
    rig.idle("enter Focus Viewer");
    assert!(
        rig.global().get_focus_viewer(),
        "Focus Viewer did not activate"
    );
    // Focus a control inside ViewerPane and confirm Escape exits Focus Viewer.
    for _ in 0..20 {
        rig.press(Key::Tab);
        rig.press(Key::Escape);
        rig.idle("try Escape inside ViewerPane");
        if !rig.global().get_focus_viewer() {
            break;
        }
    }
    assert!(
        !rig.global().get_focus_viewer(),
        "Escape did not exit Focus Viewer"
    );
    assert_eq!(
        rig.global().get_state(),
        AnalysisState::Open,
        "Escape from Focus Viewer must keep the inspected document open"
    );

    let (phys_w, phys_h) = (575_u32, 675_u32);
    rig.window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.25 });
    rig.window
        .window()
        .set_size(PhysicalSize::new(phys_w, phys_h));
    rig.press(Key::Tab);
    rig.window.window().request_redraw();
    let mut buf = vec![Rgb8Pixel::default(); (phys_w * phys_h) as usize];
    rig.platform.draw_if_needed(|renderer| {
        renderer.render(&mut buf, phys_w as usize);
    });
    let ring_pixels: Vec<(usize, usize)> = buf
        .iter()
        .enumerate()
        .filter(|(_, p)| (p.r, p.g, p.b) == RING)
        .map(|(i, _)| (i % phys_w as usize, i / phys_w as usize))
        .collect();
    let (Some(left), Some(top), Some(right), Some(bottom)) = (
        ring_pixels.iter().map(|s| s.0).min(),
        ring_pixels.iter().map(|s| s.1).min(),
        ring_pixels.iter().map(|s| s.0).max(),
        ring_pixels.iter().map(|s| s.1).max(),
    ) else {
        unreachable!("expected visible focus ring at compact 460x540 1.25x DPI in Analyze");
    };
    let span_w = right.saturating_sub(left) + 1;
    let span_h = bottom.saturating_sub(top) + 1;
    let top_edge = ring_pixels.iter().filter(|&&(_, y)| y <= top + 1).count();
    let bottom_edge = ring_pixels
        .iter()
        .filter(|&&(_, y)| y + 1 >= bottom)
        .count();
    let left_edge = ring_pixels.iter().filter(|&&(x, _)| x <= left + 1).count();
    let right_edge = ring_pixels.iter().filter(|&&(x, _)| x + 1 >= right).count();
    assert!(
        left > 0
            && top > 0
            && right + 1 < phys_w as usize
            && bottom + 1 < phys_h as usize
            && span_w >= 16
            && span_h >= 16
            && top_edge * 2 >= span_w
            && bottom_edge * 2 >= span_w
            && left_edge * 2 >= span_h
            && right_edge * 2 >= span_h,
        "Analyze focus ring incomplete or clipped at compact 460x540 1.25x DPI: ({left}, {top})..=({right}, {bottom}), edges=({top_edge},{bottom_edge},{left_edge},{right_edge})"
    );

    rig.window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    rig.window
        .window()
        .set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn check_unsupported_bridge(rig: &mut Rig) {
    let references = rig.window.global::<studio_app::References>();
    references.invoke_preview_extraction();
    rig.idle("unsupported bridge extraction");
    let panel = rig.window.global::<studio_app::References>();
    assert!(panel.get_range().is_empty());
    assert!(panel.get_status().contains("unavailable"));
    assert_eq!(panel.get_links().row_count(), 1);
}
