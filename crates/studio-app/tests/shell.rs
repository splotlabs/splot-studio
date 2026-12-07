// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The workspace shell in the real compiled window: the switch is the first
//! Tab stop and chooses with the arrow keys, the hidden workspace takes no
//! keyboard focus, and a round trip through Analyze leaves Encode exactly
//! as it was, scrolled file list included. A click on the file list or on
//! a segmented control at the bottom edge of the page does not scroll the
//! page.
//!
//! Runs headless on Slint's software renderer, so it needs no display: one
//! test function, because a process has one Slint platform.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    EventLoopProxy, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::{
    ComponentHandle, EventLoopError, LogicalPosition, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString,
};
use studio_app::analysis::Analysis;
use studio_app::recovery::{Disk, Kind};
use studio_app::state::{AppState, Effect, Intent};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, WorkspaceView};
use studio_domain::job::{
    ChromaLayout, Omissions, Rational, SourceColor, SourceFacts, SourceFingerprint, SourceReader,
};

struct Headless(Rc<MinimalSoftwareWindow>, Arc<AtomicUsize>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(ExitRequests(Arc::clone(&self.1))))
    }
}

struct ExitRequests(Arc<AtomicUsize>);

impl EventLoopProxy for ExitRequests {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn invoke_from_event_loop(&self, _: Box<dyn FnOnce() + Send>) -> Result<(), EventLoopError> {
        Err(EventLoopError::EventLoopTerminated)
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
        file: None,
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
    let exit_requests = Arc::new(AtomicUsize::new(0));
    slint::platform::set_platform(Box::new(Headless(
        platform.clone(),
        Arc::clone(&exit_requests),
    )))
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

    let mut state = assert_scrolled_round_trip(&platform, &window);

    clicks_at_the_page_end_keep_the_page(&platform, &window, &mut state);

    update_controls_use_the_keyboard(&window);

    assert_eq!(studio_app::APP_ID, "io.github.splotlabs.studio");
    drop(window);
    assert!(
        studio_app::NoticeWindow::new().is_ok(),
        "NoticeWindow with embedded icon did not build"
    );
    closing_studio_requests_event_loop_exit(&exit_requests);
}

fn closing_studio_requests_event_loop_exit(exit_requests: &AtomicUsize) {
    let studio = studio_app::build_with_engine(
        studio_app::Prepared {
            instance: None,
            journal: None,
            startup: studio_app::state::Startup::default(),
        },
        vec![],
        Err("No engine for this test.".into()),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    studio
        .window()
        .show()
        .unwrap_or_else(|e| unreachable!("{e}"));
    studio
        .window()
        .window()
        .dispatch_event(WindowEvent::CloseRequested);
    assert_eq!(exit_requests.load(Ordering::Relaxed), 1);
    assert!(studio.window().window().is_visible());
}

fn update_controls_use_the_keyboard(window: &AppWindow) {
    window.set_advanced_open(true);
    assert!(window.get_update_draft_open());
    window.set_advanced_open(false);
    assert!(!window.get_update_draft_open());

    let events = Rc::new(RefCell::new(Vec::new()));
    window.on_automatic_updates_changed({
        let events = events.clone();
        move |enabled| {
            events
                .borrow_mut()
                .push(if enabled { "automatic" } else { "manual" });
        }
    });
    let listen = |event| {
        let events = events.clone();
        move || events.borrow_mut().push(event)
    };
    window.on_check_updates(listen("check"));
    window.on_update_notes_failed(listen("notes"));
    window.on_defer_update(listen("defer"));
    window.on_restart_for_update(listen("restart"));
    window.set_update_available(true);
    window.set_update_check_enabled(true);
    window.set_update_notes_url(
        "https://github.com/splotlabs/splot-studio/releases/tag/v1.2.3".into(),
    );
    window.set_update_defer_enabled(true);
    window.set_update_restart_enabled(true);
    window.set_automatic_updates(true);
    window.invoke_show_updates();

    // The popup gives Close the initial focus. Move through its controls.
    for _ in 0..5 {
        press(window, Key::Backtab);
        press(window, Key::Return);
    }
    assert_eq!(
        &*events.borrow(),
        &["defer", "restart", "notes", "check", "manual"]
    );
    events.borrow_mut().clear();
    press(window, Key::Escape);
    window.set_update_restart_enabled(false);
    window.invoke_show_updates();
    press(window, Key::Backtab);
    press(window, Key::Backtab);
    press(window, Key::Return);
    assert_eq!(&*events.borrow(), &["notes"]);
    press(window, Key::Escape);
}

fn assert_scrolled_round_trip(platform: &MinimalSoftwareWindow, window: &AppWindow) -> AppState {
    // Encode with a scrolled file list, then Analyze and back: the same
    // pixels, so its scroll position and view state survived.
    let mut state = eight_files();
    studio_app::render(window, &state, Instant::now());
    let top = pixels(platform, window);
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
    let scrolled = pixels(platform, window);
    assert!(top != scrolled, "the file list did not scroll");
    let initial_size = window.window().size();
    workspace(&mut state, Workspace::Analyze);
    studio_app::render(window, &state, Instant::now());
    let analyze = pixels(platform, window);
    assert!(analyze != scrolled, "Analyze is not shown");
    assert_eq!(
        window.window().size(),
        initial_size,
        "Analyze changed the window size"
    );
    workspace(&mut state, Workspace::Compare);
    studio_app::render(window, &state, Instant::now());
    let _ = pixels(platform, window);
    assert_eq!(
        window.window().size(),
        initial_size,
        "Compare changed the window size"
    );
    workspace(&mut state, Workspace::Encode);
    studio_app::render(window, &state, Instant::now());
    let back = pixels(platform, window);
    assert!(back == scrolled, "Encode changed across a workspace switch");
    assert_eq!(
        window.window().size(),
        initial_size,
        "Encode changed the window size"
    );
    state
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
