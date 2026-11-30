// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The workspace shell in the real compiled window: the switch is the first
//! Tab stop and chooses with the arrow keys, the hidden workspace takes no
//! keyboard focus, and a round trip through Analyze leaves Encode exactly
//! as it was, scrolled file list included. A click on the file list or on
//! a segmented control at the bottom edge of the page, or on the switch at
//! the top edge, does not scroll the page.
//!
//! Runs headless on Slint's software renderer, so it needs no display: one
//! test function, because a process has one Slint platform.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, PhysicalSize, PlatformError, Rgb8Pixel, SharedString,
};
use studio_app::analysis::Analysis;
use studio_app::recovery::{Disk, Kind};
use studio_app::state::{AppState, Effect, Intent};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, WorkspaceView};
use studio_domain::job::{
    ChromaLayout, Omissions, Rational, SourceColor, SourceFacts, SourceFingerprint, SourceReader,
};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn press(window: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

struct NoFiles;

impl Disk for NoFiles {
    fn kind(&self, _: &Path) -> Kind {
        Kind::Missing
    }
}

fn facts() -> SourceFacts {
    SourceFacts {
        reader: SourceReader::Y4m,
        fingerprint: SourceFingerprint {
            len: 1000,
            modified: None,
        },
        video_stream: 0,
        video_tracks: Vec::new(),
        omissions: Omissions::default(),
        width: 64,
        height: 48,
        frame_rate: Rational { num: 25, den: 1 },
        pixel_aspect: None,
        color: SourceColor::default(),
        bit_depth: 8,
        chroma: ChromaLayout::Yuv420,
        frame_count: Some(10),
        disclosures: Vec::new(),
    }
}

/// Eight probed files: the list shows three and scrolls the rest.
fn eight_files() -> AppState {
    let mut state = AppState::default();
    let now = Instant::now();
    let paths: Vec<PathBuf> = (0..8)
        .map(|i| PathBuf::from(format!("/media/clip {i}.y4m")))
        .collect();
    let mut effects = state.apply(Intent::FilesOpened(paths), now).effects;
    while let Some(effect) = effects.pop() {
        let answer = match effect {
            Effect::Probe { request, .. } => Intent::ProbeAnswered {
                id: request.id,
                result: Ok(facts()),
            },
            Effect::CheckDestinations { id, check } => Intent::DestinationsChecked {
                id,
                result: Ok(check.run(&NoFiles)),
            },
            _ => continue,
        };
        effects.extend(state.apply(answer, now).effects);
    }
    state
}

const SIZE: (u32, u32) = (900, 680);
// Light colours: the focus ring and the selected row.
const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);
const SELECTED_ROW: Rgb8Pixel = Rgb8Pixel::new(0xE9, 0xE4, 0xFB);

/// Renders the window into a fresh buffer.
fn pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, SIZE.0 as usize);
    });
    buffer
}

/// The box (left, top, right, bottom) of the pixels of `color`.
fn spot(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    color: Rgb8Pixel,
) -> (usize, usize, usize, usize) {
    let width = SIZE.0 as usize;
    let spots: Vec<(usize, usize)> = pixels(platform, window)
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == color)
        .map(|(at, _)| (at % width, at / width))
        .collect();
    let left = spots.iter().map(|s| s.0).min();
    let top = spots.iter().map(|s| s.1).min();
    let right = spots.iter().map(|s| s.0).max();
    let bottom = spots.iter().map(|s| s.1).max();
    match (left, top, right, bottom) {
        (Some(left), Some(top), Some(right), Some(bottom)) => (left, top, right, bottom),
        _ => unreachable!("no pixel has the colour {color:?}"),
    }
}

/// Runs the animations of the window, a smooth scroll among them, to their
/// end, and returns the last frame.
fn animate(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        slint::platform::update_timers_and_animations();
        let frame = pixels(platform, window);
        if !window.window().has_active_animations() {
            return frame;
        }
        assert!(Instant::now() < deadline, "the animations did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Turns the mouse wheel over the left margin of the page: a positive
/// `delta` moves the content down.
fn wheel(window: &AppWindow, delta: f32) {
    window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(10.0, 300.0),
            delta_x: 0.0,
            delta_y: delta,
        });
}

/// Moves the content down until the control at `top` starts 20 px above
/// the bottom of the page, so the page cuts it. A click 10 px into it, `x`
/// px from the left of the window, focuses it. The page does not scroll: no
/// pixel changes while the animations run to their end.
fn click_at_page_end(platform: &MinimalSoftwareWindow, window: &AppWindow, x: usize, top: usize) {
    #[allow(clippy::cast_precision_loss)]
    wheel(window, (SIZE.1 as usize - 20 - top) as f32);
    animate(platform, window);
    #[allow(clippy::cast_precision_loss)]
    let position = LogicalPosition::new(x as f32, (SIZE.1 - 10) as f32);
    let native = window.window();
    native.dispatch_event(WindowEvent::PointerMoved { position });
    animate(platform, window);
    native.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    let clicked = pixels(platform, window);
    assert!(animate(platform, window) == clicked, "the page scrolled");
}

fn workspace(state: &mut AppState, workspace: Workspace) {
    state.apply(Intent::WorkspaceRequested(workspace), Instant::now());
}

#[test]
fn the_switch_leads_the_keys_and_a_round_trip_keeps_encode() {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(platform.clone())))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));
    // Rust owns the title (no default); render sets it.
    assert_eq!(window.get_workspace_title(), "");
    let mut state = AppState::default();
    studio_app::render(&window, &state, Instant::now());
    assert_eq!(window.get_workspace(), WorkspaceView::Encode);
    assert_eq!(window.get_workspace_title(), "Encode");

    let chosen = Rc::new(Cell::new(-1));
    window.on_workspace_chosen({
        let chosen = chosen.clone();
        move |i| chosen.set(i)
    });
    let opened = Rc::new(Cell::new(0));
    window.on_open_requested({
        let n = opened.clone();
        move || n.set(n.get() + 1)
    });
    let analyze_opened = Rc::new(Cell::new(0));
    window.global::<studio_app::Analysis>().on_open({
        let n = analyze_opened.clone();
        move || n.set(n.get() + 1)
    });

    // The first Tab stop is the switch; Right asks for Analyze.
    press(&window, Key::Tab);
    press(&window, Key::RightArrow);
    assert_eq!(
        chosen.get(),
        1,
        "Right on the switch did not choose Analyze"
    );
    // Encode is still shown until Rust says otherwise: after Investigation,
    // Jobs and Experiment, the next stop is Encode's Open….
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, " ");
    assert_eq!(opened.get(), 1, "Tab did not reach Encode's Open… next");

    // Encode's Open… has the focus: Space activates it once more. A switch
    // to Analyze takes the focus away, so a Space pressed at once
    // activates nothing hidden.
    press(&window, " ");
    assert_eq!(opened.get(), 2, "Encode's Open… does not have the focus");
    workspace(&mut state, Workspace::Analyze);
    studio_app::render(&window, &state, Instant::now());
    press(&window, " ");
    assert_eq!(opened.get(), 2, "a hidden Encode control took a key");
    assert_eq!(analyze_opened.get(), 0);
    workspace(&mut state, Workspace::Encode);
    studio_app::render(&window, &state, Instant::now());

    // With Analyze shown, Encode's controls take no focus: the stop after
    // the switch, Investigation, Jobs and Experiment is Analyze's Open….
    workspace(&mut state, Workspace::Analyze);
    studio_app::render(&window, &state, Instant::now());
    studio_app::render_analysis(&window, &Analysis::new());
    assert_eq!(window.get_workspace(), WorkspaceView::Analyze);
    assert_eq!(window.get_workspace_index(), 1);
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, Key::Tab);
    press(&window, " ");
    assert_eq!(
        (opened.get(), analyze_opened.get()),
        (2, 1),
        "the hidden Encode took a key"
    );

    // Encode with a scrolled file list, then Analyze and back: the same
    // pixels, so its scroll position and view state survived.
    let mut state = eight_files();
    studio_app::render(&window, &state, Instant::now());
    let top = pixels(&platform, &window);
    // The wheel over the second visible row of the file list.
    let scroll = WindowEvent::PointerScrolled {
        position: LogicalPosition::new(150.0, 160.0),
        delta_x: 0.0,
        delta_y: -400.0,
    };
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(150.0, 160.0),
    });
    window.window().dispatch_event(scroll);
    // The pointer leaves, so no row shows a hover it would lose anyway.
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: LogicalPosition::new(890.0, 670.0),
    });
    let scrolled = pixels(&platform, &window);
    assert!(top != scrolled, "the file list did not scroll");
    workspace(&mut state, Workspace::Analyze);
    studio_app::render(&window, &state, Instant::now());
    let analyze = pixels(&platform, &window);
    assert!(analyze != scrolled, "Analyze is not shown");
    workspace(&mut state, Workspace::Encode);
    studio_app::render(&window, &state, Instant::now());
    let back = pixels(&platform, &window);
    assert!(back == scrolled, "Encode changed across a workspace switch");

    clicks_at_the_page_end_keep_the_page(&platform, &window, &mut state);
    a_click_on_the_cut_switch_keeps_the_page(&platform, &window, &chosen);
}

/// The page, still taller than the window, cuts the top of the workspace
/// switch. A click on Encode, the shown workspace, focuses the switch and
/// does not scroll the page; its keys work (#223).
fn a_click_on_the_cut_switch_keeps_the_page(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    chosen: &Cell<i32>,
) {
    wheel(window, 10_000.0);
    chosen.set(-1);
    for _ in 0..30 {
        press(window, Key::Tab);
        animate(platform, window);
        press(window, Key::Home);
        if chosen.get() == 0 {
            break;
        }
    }
    assert_eq!(chosen.get(), 0, "Tab did not reach the switch");
    animate(platform, window);
    // The wheel moves the ring up by 6 px, and the top of the page cuts
    // it. The tab starts 4 px under the top of the page; the ring is 2 px
    // outside the tab.
    let shown = spot(platform, window, RING);
    wheel(window, -6.0);
    let cut = spot(platform, window, RING);
    assert!(
        (cut.0, cut.2, cut.3) == (shown.0, shown.2, shown.3 - 6) && cut.1 > shown.1 - 6,
        "the page does not cut the switch: {shown:?} is {cut:?}"
    );
    // Investigation, the next stop, is in the same row.
    wheel(window, 6.0);
    press(window, Key::Tab);
    animate(platform, window);
    wheel(window, -6.0);
    chosen.set(-1);
    #[allow(clippy::cast_precision_loss)]
    let position = LogicalPosition::new((shown.0 + 14) as f32, (cut.3 - 4) as f32);
    let native = window.window();
    native.dispatch_event(WindowEvent::PointerMoved { position });
    native.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    native.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    assert_eq!(chosen.get(), 0, "the click did not choose Encode");
    animate(platform, window);
    chosen.set(-1);
    press(window, Key::Home);
    assert_eq!(chosen.get(), 0, "the switch does not have the focus");
    assert_eq!(spot(platform, window, RING), cut, "the page scrolled");
}

/// Notices above the list make the page taller than the window, so it
/// scrolls. A click on the file list or on the Quality control at the
/// bottom edge of the page focuses it and does not scroll the page; its keys
/// work (#222).
fn clicks_at_the_page_end_keep_the_page(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    state: &mut AppState,
) {
    // The colours are the light ones.
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    let chosen: Rc<RefCell<Vec<(&str, i32)>>> = Rc::default();
    window.on_row_selected({
        let chosen = chosen.clone();
        move |i| chosen.borrow_mut().push(("row", i))
    });
    window.on_quality_selected({
        let chosen = chosen.clone();
        move |i| chosen.borrow_mut().push(("quality", i))
    });
    state.apply(Intent::RowSelected(6), Instant::now());
    studio_app::render(window, state, Instant::now());
    let notice = studio_app::Notice {
        text: "Kept the converted output of a file that was not published.".into(),
        tone: studio_app::Tone::Warning,
    };
    window.set_notices(Rc::new(slint::VecModel::from(vec![notice; 32])).into());
    // At the end of the page, the selected row is the second of three shown.
    wheel(window, -10_000.0);
    let row = spot(platform, window, SELECTED_ROW);
    click_at_page_end(platform, window, row.0 + 150, row.1);
    press(window, Key::DownArrow);
    assert_eq!(
        chosen.borrow_mut().drain(..).collect::<Vec<_>>(),
        [("row", 6), ("row", 7)]
    );
    // Tab shows the ring around Quality. Back Tab moves the focus to the list.
    for _ in 0..20 {
        press(window, Key::Tab);
        press(window, Key::Home);
        if chosen
            .borrow_mut()
            .drain(..)
            .any(|(kind, _)| kind == "quality")
        {
            break;
        }
    }
    animate(platform, window);
    let quality = spot(platform, window, RING);
    press(window, Key::Backtab);
    animate(platform, window);
    click_at_page_end(platform, window, quality.0 + 40, quality.1 + 3);
    press(window, Key::End);
    assert_eq!(
        chosen.borrow_mut().drain(..).collect::<Vec<_>>(),
        [("quality", 0), ("quality", 3)]
    );
}
