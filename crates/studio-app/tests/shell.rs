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
    Clipboard, EventLoopProxy, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
};
use slint::private_unstable_api::re_exports::{
    AccessibleRole, AccessibleStringProperty, ItemRc, WindowInner,
};
use slint::{
    ComponentHandle, EventLoopError, LogicalPosition, Model, PhysicalSize, PlatformError,
    Rgb8Pixel, SharedString, VecModel,
};
use studio_app::activity::Input as JobInput;
use studio_app::analysis::Analysis;
use studio_app::recovery::{Disk, Kind};
use studio_app::source::ProbeFailure;
use studio_app::state::{AppState, Effect, Intent};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, Opening, TooltipState, WorkspaceView};
use studio_domain::job::{
    ChromaLayout, FailureCode, Omissions, Progress, Rational, SourceColor, SourceFacts,
    SourceFingerprint, SourceReader, Stage,
};
use studio_domain::protocol::{Capabilities, Event, MediaTool, MediaToolOrigin};
use studio_domain::settings::OutputKind;

#[derive(Clone)]
struct HeadlessClock {
    start: Instant,
    offset: Rc<Cell<Duration>>,
    frozen: Rc<Cell<Option<Duration>>>,
}

impl HeadlessClock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            offset: Rc::new(Cell::new(Duration::ZERO)),
            frozen: Rc::new(Cell::new(None)),
        }
    }

    fn now(&self) -> Duration {
        self.frozen
            .get()
            .unwrap_or_else(|| self.start.elapsed() + self.offset.get())
    }

    fn freeze(&self) {
        self.frozen.set(Some(self.now()));
    }

    fn advance(&self, delta: Duration) {
        if let Some(t) = self.frozen.get() {
            self.frozen.set(Some(t + delta));
        } else {
            self.offset.set(self.offset.get() + delta);
        }
    }

    fn unfreeze(&self) {
        if let Some(t) = self.frozen.take() {
            let elapsed = self.start.elapsed();
            let cur = self.offset.get();
            if t > elapsed + cur {
                self.offset.set(t.saturating_sub(elapsed));
            }
        }
    }
}

struct Headless(
    Rc<MinimalSoftwareWindow>,
    Arc<AtomicUsize>,
    Rc<RefCell<String>>,
    HeadlessClock,
);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.3.now()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(ExitRequests(Arc::clone(&self.1))))
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            text.clone_into(&mut self.2.borrow_mut());
        }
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

fn chord(window: &AppWindow, modifier: Key, key: impl Into<SharedString>) {
    let mod_text: SharedString = modifier.into();
    window.window().dispatch_event(WindowEvent::KeyPressed {
        text: mod_text.clone(),
    });
    press(window, key);
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: mod_text });
}

fn click_at(window: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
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
// Light and Dark focus rings, and Light selected row.
const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);
const DARK_RING: Rgb8Pixel = Rgb8Pixel::new(0x5E, 0xE7, 0xFF);
const SELECTED_ROW: Rgb8Pixel = Rgb8Pixel::new(0xE9, 0xE4, 0xFB);

/// Renders the window into a fresh buffer of `(width, height)`.
fn pixels_sized(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    width: u32,
    height: u32,
) -> Vec<Rgb8Pixel> {
    window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); (width * height) as usize];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, width as usize);
    });
    buffer
}

/// Renders the window into a fresh buffer.
fn pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    pixels_sized(platform, window, SIZE.0, SIZE.1)
}

/// The box (left, top, right, bottom) of the pixels of `color` in a frame of `width`,
/// or `None` when no pixel has `color`.
fn try_spot_in(
    frame: &[Rgb8Pixel],
    width: usize,
    color: Rgb8Pixel,
) -> Option<(usize, usize, usize, usize)> {
    let spots: Vec<(usize, usize)> = frame
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == color)
        .map(|(at, _)| (at % width, at / width))
        .collect();
    let left = spots.iter().map(|s| s.0).min()?;
    let top = spots.iter().map(|s| s.1).min()?;
    let right = spots.iter().map(|s| s.0).max()?;
    let bottom = spots.iter().map(|s| s.1).max()?;
    Some((left, top, right, bottom))
}

/// The box (left, top, right, bottom) of the pixels of `color` in a frame of `width`.
fn spot_in(frame: &[Rgb8Pixel], width: usize, color: Rgb8Pixel) -> (usize, usize, usize, usize) {
    try_spot_in(frame, width, color)
        .unwrap_or_else(|| unreachable!("no pixel has the colour {color:?}"))
}

/// The box (left, top, right, bottom) of the pixels of `color`.
fn spot(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    color: Rgb8Pixel,
) -> (usize, usize, usize, usize) {
    let frame = pixels(platform, window);
    spot_in(&frame, SIZE.0 as usize, color)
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
    let clipboard = Rc::new(RefCell::new(String::new()));
    let clock = HeadlessClock::new();
    slint::platform::set_platform(Box::new(Headless(
        platform.clone(),
        Arc::clone(&exit_requests),
        Rc::clone(&clipboard),
        clock.clone(),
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
    for _ in 0..5 {
        press(&window, Key::Tab);
    }
    press(&window, " ");
    assert_eq!(
        (opened.get(), analyze_opened.get()),
        (2, 1),
        "the hidden Encode took a key"
    );

    let mut state = assert_scrolled_round_trip(&platform, &window);

    clicks_at_the_page_end_keep_the_page(&platform, &window, &mut state);

    update_controls_use_the_keyboard(&window);
    transients_dismiss_on_escape_and_restore_invoker(&platform, &window);
    modal_mutual_exclusion_scrim_blocking_and_update_guard(&platform, &window);
    setup_dialogs_safe_cancel_focus_and_confirm_first_parity(&platform, &window);
    modal_invokers_restore_focus_across_invocation_paths(&platform, &window);
    jobs_panel_keys(&platform, &window);
    bookmark_notes_at_the_scroll_boundary(&window);
    investigation_cli_result_starts_at_top_with_notes_focus(&platform, &window);
    investigation_offline_evidence_compact_bounds(&platform, &window);
    ds2_shell_shortcuts_appearance_drawers_and_file_drag(&platform, &window);
    decisions_panel_compact_layout_and_cmd_c_copy(&platform, &window, &clipboard);
    probe_refusals_disable_convert(&window);
    live_progress_keeps_focus_and_dark_contrast(&platform, &window);
    compact_long_path_and_nondefault_dpi(&platform, &window);
    analyze_file_drag_drop_target_feedback(&platform, &window);
    delayed_non_focus_stealing_toolbar_tooltips(&platform, &window, &clock);
    desktop_sizing(&platform, &window);

    assert_eq!(studio_app::APP_ID, "io.github.splotlabs.studio");
    drop(window);
    analyze_task_survives_restart();
    reduce_motion_mode_persists_and_controls_motion_freeze(&platform);
    notice_window_accepts_escape_return_and_space(studio_app::ALREADY_OPEN);
    notice_window_accepts_escape_return_and_space((
        "Entropy trace",
        "Studio saved the entropy trace.",
    ));
    closing_studio_requests_event_loop_exit(&exit_requests);
}

fn analyze_fit_and_actual_pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.set_workspace(WorkspaceView::Analyze);
    let analysis = window.global::<studio_app::Analysis>();
    analysis.set_state(studio_app::AnalysisState::Open);
    analysis.set_task(0);
    analysis.set_can_playback(true);
    analysis.set_navigator_open(false);
    analysis.set_dock_open(true);
    analysis.set_dock_height(188);
    window
        .global::<studio_app::TimelineUi>()
        .set_available(true);
    let playback = window.global::<studio_app::Playback>();
    playback.set_state(studio_app::StageState::None);
    analysis.set_restoring_picture(true);
    window
        .global::<studio_app::TimelineUi>()
        .set_total("32".into());
    let size = window.window().size();
    pixels_sized(platform, window, size.width, size.height);
    assert!(
        find_item_rect(
            window,
            "Locating the selected frame…  ·  32 indexed",
            false,
            None
        )
        .is_some()
    );
    assert!(find_item_rect(window, "Show Picture", false, None).is_none());
    analysis.set_restoring_picture(false);
    pixels_sized(platform, window, size.width, size.height);
    assert!(find_item_rect(window, "Show Picture", false, None).is_some());
    let color = Rgb8Pixel::new(21, 187, 93);
    let mut image = slint::SharedPixelBuffer::new(1280, 720);
    image.make_mut_slice().fill(color);
    playback.set_image(slint::Image::from_rgb8(image));
    playback.set_state(studio_app::StageState::Picture);
    playback.set_transport(true);
    playback.set_can_sample(true);
    let picked = Rc::new(Cell::new((0, 0)));
    let result = picked.clone();
    playback.on_pick_sample(move |_, _, w, h| result.set((w, h)));

    // The same wide viewer shrinks a cached preview at 1× and enlarges it at 2×.
    for (scale_factor, width, height) in [(1.0, 1728, 1045), (2.0, 3456, 2090)] {
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        window.window().set_size(PhysicalSize::new(width, height));
        pixels_sized(platform, window, width, height);
        let frame = pixels_sized(platform, window, width, height);
        let stage_h = window.get_stage_px_height();
        let (left, top, right, bottom) = spot_in(&frame, width as usize, color);
        let w = i32::try_from(right - left + 1).unwrap_or_default();
        let h = i32::try_from(bottom - top + 1).unwrap_or_default();
        assert_eq!(h, stage_h, "Fit should use the entire viewer height");
        assert!(
            (w * 9 - h * 16).abs() <= 5,
            "Fit distorted the 16:9 picture"
        );
        click_at(window, 600., 400.);
        assert_eq!(
            picked.get(),
            (w, h),
            "sample mapping must match the painted picture"
        );
    }

    // A native frame fits the 2728×1176 physical viewport on a 2× display.
    let mut native = slint::SharedPixelBuffer::new(1920, 1080);
    native.make_mut_slice().fill(color);
    playback.set_image(slint::Image::from_rgb8(native));
    playback.set_magnification(1);
    let frame = pixels_sized(platform, window, 3456, 2090);
    let (left, top, right, bottom) = spot_in(&frame, 3456, color);
    assert_eq!((right - left + 1, bottom - top + 1), (1920, 1080));
    click_at(window, 600., 400.);
    assert_eq!(picked.get(), (1920, 1080));

    let mut zoom = slint::SharedPixelBuffer::new(341, 147);
    zoom.make_mut_slice().fill(color);
    playback.set_image(slint::Image::from_rgb8(zoom));
    playback.set_magnification(8);
    let frame = pixels_sized(platform, window, 3456, 2090);
    let (left, top, right, bottom) = spot_in(&frame, 3456, color);
    assert_eq!((right - left + 1, bottom - top + 1), (2728, 1176));
    click_at(window, 600., 400.);
    assert_eq!(picked.get(), (2728, 1176));

    check_temporary_pan(window, &picked);
    let logical = |pixel: usize| f32::from(u16::try_from(pixel).unwrap_or_default()) / 2.;
    check_zoom_gestures(window, &picked, logical(left), logical(top));
}

fn check_temporary_pan(window: &AppWindow, picked: &Cell<(i32, i32)>) {
    let playback = window.global::<studio_app::Playback>();
    // Releasing Ctrl during a drag must not turn its mouse-up into a pick.
    let pan = Rc::new(Cell::new((0., 0.)));
    let movement = pan.clone();
    playback.on_pan(move |dx, dy| movement.set((dx, dy)));
    picked.set((0, 0));
    let ctrl: SharedString = Key::Control.into();
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
    click_at(window, 600., 400.);
    assert_eq!(picked.get(), (0, 0));
    let button = PointerEventButton::Left;
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: LogicalPosition::new(600., 400.),
        button,
    });
    let position = LogicalPosition::new(580., 410.);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: ctrl });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased { position, button });
    assert_eq!(pan.get(), (20., -10.));
    assert_eq!(picked.get(), (0, 0));
    assert_eq!(playback.get_tool(), 0);
    click_at(window, 600., 400.);
    assert_eq!(picked.get(), (2728, 1176));
}

fn check_zoom_gestures(window: &AppWindow, picked: &Cell<(i32, i32)>, left: f32, top: f32) {
    let playback = window.global::<studio_app::Playback>();
    playback.set_grid_width(341);
    playback.set_grid_height(147);
    picked.set((0, 0));
    let region = Rc::new(Cell::new(None));
    let result = region.clone();
    playback.on_zoom_region(move |x, y, w, h| result.set(Some([x, y, w, h])));
    let drag = |start, position, cancel| {
        let button = PointerEventButton::Left;
        window.window().dispatch_event(WindowEvent::PointerPressed {
            position: start,
            button,
        });
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        assert_eq!(region.get(), None, "dragging should only draw the overlay");
        if cancel {
            press(window, Key::Escape);
        }
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!(picked.get(), (0, 0), "drag must not select a sample");
        region.take()
    };
    // Two physical pixels per logical pixel at 8× means four logical pixels per sample.
    let a = LogicalPosition::new(left + 200., top + 120.);
    let b = LogicalPosition::new(left + 520., top + 280.);
    assert_eq!(drag(a, b, true), None);
    assert_eq!(drag(a, b, false), Some([50, 30, 80, 40]));
    assert_eq!(drag(b, a, false), Some([50, 30, 80, 40]));
    assert_eq!(
        drag(a, LogicalPosition::new(-8., -8.), false),
        Some([0, 0, 50, 30])
    );

    let zoom = Rc::new(Cell::new(-1));
    let result = zoom.clone();
    playback.on_choose_zoom(move |index| result.set(index));
    for (magnification, x, target) in [(0, 720., 1), (1, 770., 0)] {
        playback.set_magnification(magnification);
        click_at(window, x, 480.);
        click_at(window, x, 480.);
        assert_eq!(zoom.get(), target);
    }
}

fn analyze_dropdowns(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let playback = window.global::<studio_app::Playback>();
    let overlay = window.global::<studio_app::BlockOverlay>();
    playback.set_chroma(true);
    playback.set_surface(0);
    overlay.set_mode(0);
    let inner = WindowInner::from_pub(window.window());
    let open = |label: &str| {
        let (x, y, right, bottom) = find_item_rect(window, label, false, None)
            .unwrap_or_else(|| unreachable!("missing {label}"));
        click_at(window, x.midpoint(right), y.midpoint(bottom));
        assert_eq!(inner.active_popups().len(), 1, "{label}");
        bottom
    };
    let choose = |label: &str, item: &str| {
        let bottom = open(label);
        let (left, top, end, lower) =
            find_item_rect(window, item, true, Some(AccessibleRole::ListItem))
                .unwrap_or_else(|| unreachable!("missing {item}"));
        assert!(
            top >= bottom,
            "{item} overlaps its trigger ({top} < {bottom})"
        );
        click_at(window, left.midpoint(end), top.midpoint(lower));
        assert!(
            inner.active_popups().is_empty(),
            "{item} did not close the menu"
        );
    };
    // Exercise both ends of each menu, which used to paint outside its hit area.
    for (item, index) in [("Y luma", 1), ("V chroma", 3), ("U chroma", 2), ("RGB", 0)] {
        choose("Picture surface", item);
        assert_eq!(playback.get_surface(), index, "{item}");
    }
    for (item, index) in [("Tool Use", 5), ("Partitions", 1), ("Overlay Off", 0)] {
        choose("Decoder overlay", item);
        assert_eq!(overlay.get_mode(), index, "{item}");
    }
    // Dismiss by keyboard to return keyboard focus to the trigger.
    open("Decoder overlay");
    press(window, Key::DownArrow);
    assert_eq!(overlay.get_mode(), 1);
    press(window, Key::Escape);
    assert!(inner.active_popups().is_empty());
    press(window, " ");
    assert_eq!(inner.active_popups().len(), 1);
    press(window, Key::UpArrow);
    press(window, Key::Return);
    assert!(inner.active_popups().is_empty());
    assert_eq!(overlay.get_mode(), 0);
    pixels_sized(platform, window, 3456, 2090);
}

fn scroll_thumbnails(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let strip = window.global::<studio_app::FilmstripUi>();
    let weak = window.as_weak();
    strip.on_scroll_by(move |delta| {
        if let Some(window) = weak.upgrade() {
            let ui = window.global::<studio_app::FilmstripUi>();
            ui.set_first_visible(ui.get_first_visible() + delta);
        }
    });
    let picks = Rc::new(Cell::new(0));
    let count = picks.clone();
    strip.on_pick(move |_| count.set(count.get() + 1));
    strip.set_available(true);
    strip.set_total(130);
    pixels_sized(platform, window, 3456, 2090);
    let slider = || {
        find_item_rect(
            window,
            "Scroll thumbnails",
            false,
            Some(AccessibleRole::Slider),
        )
    };
    let (left, top, right, bottom) =
        slider().unwrap_or_else(|| unreachable!("missing filmstrip slider"));
    let y = top.midpoint(bottom);
    let position = LogicalPosition::new(left + 3., y);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    let position = LogicalPosition::new(left.midpoint(right), y);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
    assert!((55..75).contains(&strip.get_first_visible()));
    press(window, Key::End);
    let last = strip.get_first_visible();
    assert!((112..=127).contains(&last));
    press(window, Key::LeftArrow);
    assert_eq!(strip.get_first_visible(), last - 1);
    press(window, Key::Home);
    assert_eq!(strip.get_first_visible(), 0);
    assert_eq!(picks.get(), 0);
    strip.set_total(2);
    pixels_sized(platform, window, 3456, 2090);
    assert!(slider().is_none());
    strip.set_available(false);
}

fn desktop_sizing(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    use slint::private_unstable_api::re_exports::{ItemTreeRc, Orientation};

    let component = WindowInner::from_pub(window.window()).component();
    let root = ItemTreeRc::borrow_pin(&component);
    let mut state = AppState::default();
    for (width, height, scale, minimum) in [
        (1920, 1080, 1.0, (1280.0, 720.0)),
        (1856, 984, 1.0, (1280.0, 720.0)),
        (1280, 720, 1.0, (1280.0, 720.0)),
        (1216, 624, 1.0, (1216.0, 624.0)),
        (1824, 936, 1.5, (1216.0, 624.0)),
    ] {
        let size = PhysicalSize::new(width, height);
        let area = size.to_logical(scale);
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: scale,
            });
        window.set_available_width(area.width);
        window.set_available_height(area.height);
        window.window().set_size(size);
        for target in [Workspace::Encode, Workspace::Analyze, Workspace::Compare] {
            workspace(&mut state, target);
            studio_app::render(window, &state, Instant::now());
            window.invoke_set_appearance(1);
            pixels_sized(platform, window, width, height);
            let h = root.as_ref().layout_info(Orientation::Horizontal);
            let v = root.as_ref().layout_info(Orientation::Vertical);
            assert_eq!((h.min, v.min), minimum);
            assert_eq!(
                (h.preferred_bounded(), v.preferred_bounded()),
                (1920.0, 1080.0)
            );
            assert_eq!(window.window().size(), size);
            let (left, top, right, bottom) = find_item_rect(
                window,
                "Appearance: Light",
                false,
                Some(AccessibleRole::Button),
            )
            .unwrap_or_else(|| unreachable!("missing Appearance: Light in {target:?}"));
            assert!(
                left >= 0.0 && top >= 0.0 && right <= area.width && bottom <= area.height,
                "{target:?} at {area:?}: {left}, {top}, {right}, {bottom}"
            );
        }
    }
    analyze_fit_and_actual_pixels(platform, window);
    analyze_dropdowns(platform, window);
    scroll_thumbnails(platform, window);
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
}

fn notice_window_accepts_escape_return_and_space((heading, message): (&str, &str)) {
    let notice = studio_app::NoticeWindow::new()
        .unwrap_or_else(|e| unreachable!("NoticeWindow with embedded icon did not build: {e}"));
    notice.set_heading(heading.into());
    notice.set_message(message.into());
    let quits = Rc::new(Cell::new(0_usize));
    notice.on_quit_requested({
        let quits = quits.clone();
        move || quits.set(quits.get() + 1)
    });
    notice.show().unwrap_or_else(|e| unreachable!("{e}"));
    for key in [
        Key::Escape.into(),
        Key::Return.into(),
        SharedString::from(" "),
    ] {
        notice
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        notice
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text: key });
    }
    assert_eq!(
        quits.get(),
        3,
        "NoticeWindow must dismiss on Escape, Return, and Space"
    );
}

fn transients_dismiss_on_escape_and_restore_invoker(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    let mut state = AppState::default();
    let now = Instant::now();
    state.apply(
        Intent::EngineAnswered(Ok(Capabilities {
            encode_outputs: OutputKind::ALL.to_vec(),
            media_tool: Some(MediaTool {
                version: "8.0".into(),
                origin: MediaToolOrigin::System,
            }),
            analysis_framings: Vec::new(),
            analysis_evidence: None,
            options: None,
            vmaf: None,
        })),
        now,
    );
    studio_app::render(window, &state, now);
    // Move keyboard focus onto the chrome bar: Investigation toolbar button.
    // Account for in-window MenuBar height across native styles (cupertino ~24px, fluent ~32-40px).
    let mut inv_box = None;
    for _ in 0..30 {
        press(window, Key::Tab);
        let frame = pixels(platform, window);
        if let Some(box_pos) = try_spot_in(&frame, SIZE.0 as usize, RING)
            && box_pos.1 < 96
            && box_pos.0 > 450
        {
            inv_box = Some(box_pos);
            break;
        }
    }
    let inv_box = inv_box
        .unwrap_or_else(|| unreachable!("expected keyboard focus on Investigation toolbar button"));
    let before_inv = pixels(platform, window);
    press(window, Key::Return);
    assert!(
        pixels(platform, window) != before_inv,
        "Return on Investigation did not open the popup"
    );
    press(window, Key::Escape);
    assert!(
        pixels(platform, window) == before_inv,
        "Escape on Investigation did not dismiss popup and restore focus ring"
    );
    assert_eq!(
        spot(platform, window, RING),
        inv_box,
        "Escape did not restore focus to Investigation invoker"
    );

    // Tab advances directly from Investigation to Jobs; Space opens Jobs and Escape restores Jobs.
    press(window, Key::Tab);
    let jobs_box = spot(platform, window, RING);
    assert!(
        jobs_box.0 > inv_box.0 && jobs_box.1 == inv_box.1,
        "Tab after Investigation should land on Jobs: inv={inv_box:?} jobs={jobs_box:?}"
    );
    let before_jobs = pixels(platform, window);
    press(window, " ");
    assert!(
        pixels(platform, window) != before_jobs,
        "Space on Jobs did not open the Jobs popup"
    );
    press(window, Key::Escape);
    assert!(
        pixels(platform, window) == before_jobs,
        "Escape on Jobs did not dismiss popup and restore focus ring"
    );
    assert_eq!(
        spot(platform, window, RING),
        jobs_box,
        "Escape did not restore focus to Jobs invoker"
    );

    stale_toolbar_invoker_not_restored_after_outside_click(platform, window, inv_box, jobs_box);
    experiment_invoker_restores_in_both_toolbar_tiers_and_not_on_navigation(
        platform, window, jobs_box,
    );

    // About popup opens with Close focused and dismisses cleanly on Escape and Return.
    let before_about = pixels(platform, window);
    window.invoke_show_about();
    assert!(
        pixels(platform, window) != before_about,
        "About popup did not open"
    );
    press(window, Key::Escape);
    assert!(
        pixels(platform, window) == before_about,
        "Escape did not dismiss About popup"
    );
    window.invoke_show_about();
    assert!(
        pixels(platform, window) != before_about,
        "About popup did not re-open"
    );
    press(window, Key::Return);
    assert!(
        pixels(platform, window) == before_about,
        "Return on About's initial Close focus did not dismiss About popup"
    );
}

fn stale_toolbar_invoker_not_restored_after_outside_click(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    inv_box: (usize, usize, usize, usize),
    jobs_box: (usize, usize, usize, usize),
) {
    // If Investigation was opened from the toolbar, dismissed via outside click,
    // and then later opened via show_investigation() (menu/shortcut) while focus
    // is on Jobs, Escape must NOT restore the stale Investigation toolbar invoker.
    press(window, Key::Backtab);
    assert_eq!(spot(platform, window, RING), inv_box);
    press(window, Key::Return);
    let outside = LogicalPosition::new(20.0, 620.0);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: outside });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: outside,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: outside,
            button: PointerEventButton::Left,
        });
    press(window, Key::Tab);
    assert_eq!(spot(platform, window, RING), jobs_box);
    window.invoke_show_investigation();
    press(window, Key::Escape);
    // Also verify clicking outside Investigation dismisses it cleanly via
    // close-on-click-outside (Slint consumes the dismissing click without
    // firing InvestigationPanel.close), and focusing Jobs afterward is never
    // overridden back to Investigation.
    press(window, Key::Backtab);
    assert_eq!(spot(platform, window, RING), inv_box);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: outside });
    let before_inv = animate(platform, window);
    press(window, Key::Return);
    assert!(
        pixels(platform, window) != before_inv,
        "Investigation popup did not open before outside click"
    );
    #[allow(clippy::cast_precision_loss)]
    let jobs_center = LogicalPosition::new(
        usize::midpoint(jobs_box.0, jobs_box.2) as f32,
        usize::midpoint(jobs_box.1, jobs_box.3) as f32,
    );
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: jobs_center,
    });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: jobs_center,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: jobs_center,
            button: PointerEventButton::Left,
        });
    // Move pointer off Jobs and finish its short hover fade-out animation so
    // the frame matches `before_inv`.
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: outside });
    assert!(
        animate(platform, window) == before_inv,
        "outside click must dismiss Investigation popup cleanly"
    );
    // Advance to Jobs so subsequent toolbar assertions start from Jobs.
    press(window, Key::Tab);
    assert_eq!(spot(platform, window, RING), jobs_box);
}

fn curve_table_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let panel = window.global::<studio_app::Experiment>();
    let curves = window.global::<studio_app::Curves>();
    panel.set_rows(Rc::new(VecModel::from(vec![studio_app::TrialRow::default(); 2])).into());
    curves.set_rows(
        Rc::new(VecModel::from(vec![
            studio_app::CurveRow {
                anchor: true,
                label: "Anchor point".into(),
                x_share: 0.25,
                y_share: 0.75,
                ..Default::default()
            },
            studio_app::CurveRow {
                label: "Test point".into(),
                x_share: 0.75,
                y_share: 0.25,
                ..Default::default()
            },
        ]))
        .into(),
    );
    curves.set_plot(studio_app::CurvePlot {
        anchor: "M 250 750 L 500 500".into(),
        test: "M 500 500 L 750 250".into(),
        ..Default::default()
    });
    curves.on_select({
        let weak = window.as_weak();
        move |i| {
            if let Some(window) = weak.upgrade() {
                window.global::<studio_app::Curves>().set_selected(i);
            }
        }
    });
    press(window, Key::Return);
    press(window, Key::Backtab);
    press(window, Key::Backtab);
    curve_reference_controls(platform, window);
    for _ in 0..8 {
        press(window, Key::Tab);
        press(window, Key::End);
        if curves.get_selected() == 1 {
            break;
        }
    }
    assert_eq!(curves.get_selected(), 1);
    press(window, Key::UpArrow);
    assert_eq!(curves.get_selected(), 0);
    press(window, Key::DownArrow);
    assert_eq!(curves.get_selected(), 1);
    press(window, Key::Home);
    assert_eq!(curves.get_selected(), 0);
    let _ = animate(platform, window);
    for (label, role, expected) in [
        ("Select Test point", AccessibleRole::Button, 1),
        ("Anchor point", AccessibleRole::ListItem, 0),
    ] {
        let (x, y, right, bottom) = find_item_rect(window, label, true, Some(role))
            .unwrap_or_else(|| unreachable!("{label}"));
        click_at(window, x.midpoint(right), y.midpoint(bottom));
        assert_eq!(curves.get_selected(), expected, "{label}");
    }
    curve_export_controls(platform, window);
    curve_table_scroll(platform, window);
    press(window, Key::Escape);
    assert!(!panel.get_shown());
    curves.set_active(false);
    panel.set_rows(slint::ModelRc::default());
    curves.set_rows(slint::ModelRc::default());
    curves.set_plot(studio_app::CurvePlot::default());
}

fn curve_reference_controls(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let curves = window.global::<studio_app::Curves>();
    curves.set_can_keep(true);
    curves.on_keep_anchor({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<studio_app::Curves>()
                    .set_reference("Preset 10".into());
            }
        }
    });
    curves.on_clear_reference({
        let weak = window.as_weak();
        move || {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<studio_app::Curves>()
                    .set_reference("".into());
            }
        }
    });
    press(window, Key::RightArrow);
    assert!(curves.get_active(), "Right opens BD-rate from Trials");
    let _ = animate(platform, window);
    for label in ["Keep anchor", "Clear reference"] {
        let (x, y, right, bottom) =
            find_item_rect(window, label, true, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("{label}"));
        click_at(window, x.midpoint(right), y.midpoint(bottom));
        let _ = animate(platform, window);
        assert_eq!(
            curves.get_reference().is_empty(),
            label == "Clear reference"
        );
    }
    curves.set_can_keep(false);
}

fn curve_export_controls(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let curves = window.global::<studio_app::Curves>();
    let selected = Rc::new(Cell::new(""));
    let record = |format| {
        let selected = selected.clone();
        move || selected.set(format)
    };
    curves.on_export_json(record("JSON"));
    curves.on_export_csv(record("CSV"));
    curves.set_can_export(true);
    for format in ["JSON", "CSV"] {
        let label = format!("Export {format}…");
        for busy in [true, false] {
            curves.set_exporting(busy);
            let _ = animate(platform, window);
            let (x, y, right, bottom) =
                find_item_rect(window, &label, true, Some(AccessibleRole::Button))
                    .unwrap_or_else(|| unreachable!("{label}"));
            click_at(window, x.midpoint(right), y.midpoint(bottom));
            assert_eq!(selected.replace(""), if busy { "" } else { format });
        }
    }
    curves.set_can_export(false);
}

fn curve_table_scroll(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let curves = window.global::<studio_app::Curves>();
    curves.set_plot(studio_app::CurvePlot::default());
    let rows = (0..8)
        .map(|i| studio_app::CurveRow {
            label: format!("Trial {i}").into(),
            reason: "Incomplete measurement.\n".repeat(8).into(),
            ..Default::default()
        })
        .collect::<Vec<_>>();
    curves.set_rows(Rc::new(VecModel::from(rows)).into());
    let _ = animate(platform, window);
    let (_, _, _, header) = find_item_rect(window, "Experiment views", true, None)
        .unwrap_or_else(|| unreachable!("Experiment tabs"));
    let (_, _, _, panel) = find_item_rect(window, "Experiment", true, None)
        .unwrap_or_else(|| unreachable!("Experiment panel"));
    for (key, selected) in [
        (Key::End, 7),
        (Key::Home, 0),
        (Key::DownArrow, 1),
        (Key::DownArrow, 2),
    ] {
        press(window, key);
        let _ = animate(platform, window);
        assert_eq!(curves.get_selected(), selected);
        let label = format!("Trial {selected}");
        let (_, top, _, bottom) =
            find_item_rect(window, &label, true, Some(AccessibleRole::ListItem))
                .unwrap_or_else(|| unreachable!("{label} is outside the viewport"));
        assert!(
            top >= header && bottom <= panel,
            "{label}: {top}..{bottom} outside {header}..{panel}"
        );
    }
}

fn experiment_invoker_restores_in_both_toolbar_tiers_and_not_on_navigation(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    jobs_box: (usize, usize, usize, usize),
) {
    window.on_experiment_requested({
        let weak = window.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                w.global::<studio_app::Experiment>().set_shown(true);
            }
        }
    });
    window.global::<studio_app::Experiment>().on_close({
        let weak = window.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                w.global::<studio_app::Experiment>().set_shown(false);
            }
        }
    });

    // Standard toolbar tier (>= 640px): Tab from Jobs lands on Experiment;
    // Return opens ExperimentPanel, Escape dismisses and restores focus to Experiment.
    press(window, Key::Tab);
    let exp_box = spot(platform, window, RING);
    assert!(
        exp_box.0 > jobs_box.0 && exp_box.1 == jobs_box.1,
        "Tab after Jobs should land on Experiment: jobs={jobs_box:?} exp={exp_box:?}"
    );
    let before_exp = pixels(platform, window);
    press(window, Key::Return);
    assert!(
        window.global::<studio_app::Experiment>().get_shown(),
        "Return on Experiment did not open ExperimentPanel"
    );
    assert!(
        pixels(platform, window) != before_exp,
        "ExperimentPanel did not render when opened"
    );
    press(window, Key::Escape);
    assert!(
        !window.global::<studio_app::Experiment>().get_shown(),
        "Escape did not close ExperimentPanel"
    );
    assert_eq!(
        spot(platform, window, RING),
        exp_box,
        "Escape on Experiment did not restore focus to standard toolbar invoker"
    );
    curve_table_keys(platform, window);
    assert_eq!(spot(platform, window, RING), exp_box);

    // Non-dismissal close (e.g. Clone Settings closes Experiment without firing
    // ExperimentPanel.close, then opens Jobs) must keep keyboard focus inside
    // the destination popup rather than stealing focus back to Experiment.
    let closed_all = animate(platform, window);
    press(window, Key::Return);
    assert!(window.global::<studio_app::Experiment>().get_shown());
    window.global::<studio_app::Experiment>().set_shown(false);
    window.invoke_show_jobs();
    let jobs_open = animate(platform, window);
    assert!(
        jobs_open != closed_all,
        "Jobs popup should remain open when Experiment closes for Clone Settings"
    );
    assert_ne!(
        try_spot_in(&jobs_open, SIZE.0 as usize, RING),
        Some(exp_box),
        "Experiment non-dismissal close must not steal focus back to the Experiment toolbar button"
    );
    // Escape must reach JobsPanel (proving Experiment close did NOT steal focus back to toolbar).
    press(window, Key::Escape);
    let after_escape = animate(platform, window);
    assert!(
        after_escape != jobs_open,
        "Escape must dismiss Jobs popup because Experiment non-dismissal close did not steal focus"
    );
    let w = SIZE.0 as usize;
    let jobs_region_cleared = (100..SIZE.1 as usize)
        .all(|y| after_escape[y * w + 500..y * w + w] == closed_all[y * w + 500..y * w + w]);
    assert!(
        jobs_region_cleared,
        "Jobs popup pixels (x >= 500, y >= 100) remained visible after Escape"
    );

    experiment_invoker_restores_in_compact_toolbar_tier(platform, window);
}

fn experiment_invoker_restores_in_compact_toolbar_tier(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    // Compact toolbar tier (< 640px): open Experiment via keyboard and verify
    // Escape restores focus to the compact-row Experiment button.
    let (compact_w, compact_h) = (520_u32, 680_u32);
    window
        .window()
        .set_size(PhysicalSize::new(compact_w, compact_h));
    // Locate compact WorkspaceSwitch, then Tab 3 times to compact Experiment.
    let mut found_switch = false;
    for _ in 0..16 {
        press(window, Key::Tab);
        let frame = pixels_sized(platform, window, compact_w, compact_h);
        if let Some(ring) = try_spot_in(&frame, compact_w as usize, RING)
            && ring.2.saturating_sub(ring.0) > 200
            && ring.1 < 96
        {
            found_switch = true;
            break;
        }
    }
    assert!(
        found_switch,
        "could not focus WorkspaceSwitch in compact toolbar tier"
    );
    press(window, Key::Tab);
    let compact_inv = try_spot_in(
        &pixels_sized(platform, window, compact_w, compact_h),
        compact_w as usize,
        RING,
    )
    .unwrap_or_else(|| unreachable!("expected compact Investigation focus ring"));
    press(window, Key::Tab);
    let compact_jobs = try_spot_in(
        &pixels_sized(platform, window, compact_w, compact_h),
        compact_w as usize,
        RING,
    )
    .unwrap_or_else(|| unreachable!("expected compact Jobs focus ring"));
    press(window, Key::Tab);
    let compact_exp = try_spot_in(
        &pixels_sized(platform, window, compact_w, compact_h),
        compact_w as usize,
        RING,
    )
    .unwrap_or_else(|| unreachable!("expected compact Experiment focus ring"));
    assert!(
        compact_exp.0 > compact_jobs.0 && compact_exp.1 == compact_inv.1,
        "compact toolbar row must order Investigation -> Jobs -> Experiment: inv={compact_inv:?} jobs={compact_jobs:?} exp={compact_exp:?}"
    );
    press(window, Key::Return);
    assert!(
        window.global::<studio_app::Experiment>().get_shown(),
        "Return on compact Experiment did not open ExperimentPanel"
    );
    press(window, Key::Escape);
    assert!(
        !window.global::<studio_app::Experiment>().get_shown(),
        "Escape did not close compact ExperimentPanel"
    );
    assert_eq!(
        try_spot_in(
            &pixels_sized(platform, window, compact_w, compact_h),
            compact_w as usize,
            RING,
        ),
        Some(compact_exp),
        "Escape on Experiment did not restore focus to compact toolbar invoker"
    );

    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn srgb_luminance(px: Rgb8Pixel) -> f64 {
    let lin = |c: u8| {
        let v = f64::from(c) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(px.r) + 0.7152 * lin(px.g) + 0.0722 * lin(px.b)
}

fn contrast_ratio(a: Rgb8Pixel, b: Rgb8Pixel) -> f64 {
    let l1 = srgb_luminance(a);
    let l2 = srgb_luminance(b);
    (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05)
}

fn probe_refusals_disable_convert(window: &AppWindow) {
    disabled_convert_cannot_invoke(
        window,
        FailureCode::UnsupportedSource,
        "The video is HDR (PQ transfer). Only SDR video is encoded.",
    );
    disabled_convert_cannot_invoke(
        window,
        FailureCode::TooLarge,
        "a 4160x2160 job needs about 8226 MiB, over the 8192 MiB budget",
    );
}

fn disabled_convert_cannot_invoke(window: &AppWindow, code: FailureCode, message: &str) {
    let now = Instant::now();
    let mut refused = AppState::default();
    refused.apply(
        Intent::EngineAnswered(Ok(Capabilities {
            encode_outputs: OutputKind::ALL.to_vec(),
            media_tool: None,
            analysis_framings: Vec::new(),
            analysis_evidence: None,
            options: None,
            vmaf: None,
        })),
        now,
    );
    let effects = refused.apply(
        Intent::FilesOpened(vec![PathBuf::from("/media/refused.mov")]),
        now,
    );
    let request = effects
        .effects
        .into_iter()
        .find_map(|e| match e {
            Effect::Probe { request } => Some(request),
            _ => None,
        })
        .unwrap_or_else(|| unreachable!("FilesOpened must emit Effect::Probe for the source"));
    refused.apply(
        Intent::ProbeAnswered {
            id: request.id,
            result: Err(ProbeFailure {
                code: Some(code),
                message: message.into(),
            }),
        },
        now,
    );
    let encode_clicks = Rc::new(Cell::new(0_usize));
    window.on_encode_requested({
        let encode_clicks = encode_clicks.clone();
        move || encode_clicks.set(encode_clicks.get() + 1)
    });
    studio_app::render(window, &refused, now);
    assert_eq!(
        window.get_source_view(),
        studio_app::SourceView::Unreadable,
        "{code:?} must put Encode into Unreadable refused state"
    );
    assert!(
        window.get_source_problem().contains(message),
        "{code:?} refusal reason must be displayed, got: {:?}",
        window.get_source_problem()
    );
    assert!(
        !window.get_can_encode(),
        "{code:?} must keep Convert disabled"
    );
    for _ in 0..10 {
        press(window, Key::Tab);
        press(window, Key::Return);
        press(window, " ");
        press(window, Key::Escape);
    }
    assert_eq!(
        encode_clicks.get(),
        0,
        "disabled Convert button must never invoke encode_requested"
    );
}

fn start_first_encode_job(now: Instant) -> (AppState, u64) {
    let mut running = eight_files();
    running.apply(
        Intent::EngineAnswered(Ok(Capabilities {
            encode_outputs: OutputKind::ALL.to_vec(),
            media_tool: None,
            analysis_framings: Vec::new(),
            analysis_evidence: None,
            options: None,
            vmaf: None,
        })),
        now,
    );
    let mut start_effects = running.apply(Intent::ConvertRequested, now).effects;
    while let Some(idx) = start_effects
        .iter()
        .position(|e| matches!(e, Effect::CheckDestinations { .. }))
    {
        if let Effect::CheckDestinations { id, check } = start_effects.remove(idx) {
            start_effects.extend(
                running
                    .apply(
                        Intent::DestinationsChecked {
                            id,
                            result: Ok(check.run(&NoFiles)),
                        },
                        now,
                    )
                    .effects,
            );
        }
    }
    let job_id = start_effects
        .iter()
        .find_map(|e| match e {
            Effect::Start { id, .. } => Some(*id),
            _ => None,
        })
        .unwrap_or_else(|| unreachable!("convert did not start a job"));
    running.apply(
        Intent::Job {
            id: job_id,
            input: JobInput::Event(Event::Stage {
                stage: Stage::Encoding,
            }),
        },
        now,
    );
    (running, job_id)
}

fn live_progress_keeps_focus_and_dark_contrast(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    // Live progress updates must never steal focus from another interactive control.
    let (mut running, job_id) = start_first_encode_job(now);
    studio_app::render(window, &running, now);
    studio_app::render_jobs(window, &studio_app::jobs::list(&running, &Analysis::new()));

    // Focus a toolbar ActionButton while an encode is running, then stream live progress updates.
    let mut focused_before = None;
    for _ in 0..30 {
        press(window, Key::Tab);
        let frame = pixels(platform, window);
        if let Some(ring) = try_spot_in(&frame, SIZE.0 as usize, RING)
            && ring.1 < 96
            && ring.0 > 450
        {
            focused_before = Some(ring);
            break;
        }
    }
    let focused_before = focused_before
        .unwrap_or_else(|| unreachable!("expected keyboard focus on a chrome toolbar control"));
    for encoded in [2_u64, 4, 6, 8] {
        running.apply(
            Intent::Job {
                id: job_id,
                input: JobInput::Event(Event::Progress {
                    progress: Progress {
                        frames_read: encoded + 1,
                        frames_encoded: encoded,
                        bytes_written: encoded * 120_000,
                        frames_coded_milli: encoded * 1000,
                    },
                }),
            },
            now,
        );
        studio_app::render(window, &running, now);
        studio_app::render_jobs(window, &studio_app::jobs::list(&running, &Analysis::new()));
    }
    assert_eq!(
        spot(platform, window, RING),
        focused_before,
        "live progress updates must not steal keyboard focus"
    );

    assert_rendered_appearance_contrasts(platform, window, focused_before);
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
}

fn assert_rendered_appearance_contrasts(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    focused_before: (usize, usize, usize, usize),
) {
    let w = SIZE.0 as usize;
    let h = SIZE.1 as usize;
    let schemes = [
        (
            slint::language::ColorScheme::Light,
            RING,
            Rgb8Pixel::new(0x63, 0x42, 0xD6),
            true,
        ),
        (
            slint::language::ColorScheme::Dark,
            DARK_RING,
            Rgb8Pixel::new(0xA7, 0x8B, 0xFA),
            false,
        ),
    ];

    for (scheme, ring_color, accent_color, is_light) in schemes {
        window
            .global::<studio_app::Palette>()
            .set_color_scheme(scheme);
        // Settle theme-transition background animations (`ActionButton`, `WorkspaceSwitch`).
        let frame = animate(platform, window);
        let ring_spots: Vec<(usize, usize)> = (focused_before.1..=focused_before.3)
            .flat_map(|y| (focused_before.0..=focused_before.2).map(move |x| (x, y)))
            .filter(|&(x, y)| frame[y * w + x] == ring_color)
            .collect();
        assert!(
            ring_spots.len() >= 100,
            "{scheme:?} focus ring should render around the exact same focused control, found {} pixels",
            ring_spots.len()
        );
        let (rl, rt, rr, rb) = (
            ring_spots.iter().map(|s| s.0).min().unwrap_or(0),
            ring_spots.iter().map(|s| s.1).min().unwrap_or(0),
            ring_spots.iter().map(|s| s.0).max().unwrap_or(0),
            ring_spots.iter().map(|s| s.1).max().unwrap_or(0),
        );

        // 1. Rendered focus-ring contrast (>= 3.0:1) against adjacent chrome pixels.
        let sample_coords = [
            (rl.saturating_sub(2), usize::midpoint(rt, rb)),
            ((rr + 2).min(w - 1), usize::midpoint(rt, rb)),
            (usize::midpoint(rl, rr), rt.saturating_sub(2)),
            (usize::midpoint(rl, rr), (rb + 2).min(h - 1)),
        ];
        let mut rendered_chrome_samples = 0_usize;
        for (sx, sy) in sample_coords {
            let bg = frame[sy * w + sx];
            if bg != ring_color {
                rendered_chrome_samples += 1;
                if is_light {
                    assert!(
                        srgb_luminance(bg) > 0.75,
                        "expected light rendered chrome pixel adjacent to focus ring at ({sx}, {sy}), got {bg:?}"
                    );
                } else {
                    assert!(
                        srgb_luminance(bg) < 0.1,
                        "expected dark rendered chrome pixel adjacent to focus ring at ({sx}, {sy}), got {bg:?}"
                    );
                }
                let ratio = contrast_ratio(ring_color, bg);
                assert!(
                    ratio >= 3.0,
                    "{scheme:?} focus ring contrast against rendered chrome pixel {bg:?} at ({sx}, {sy}) must be >= 3.0:1, got {ratio:.2}"
                );
            }
        }
        assert!(
            rendered_chrome_samples >= 3,
            "expected at least 3 rendered {scheme:?} chrome samples adjacent to focus ring, got {rendered_chrome_samples}"
        );

        // 2. Rendered control label text contrast (>= 4.5:1) against its button fill.
        let fill_bg = frame[(rt + 7) * w + (rl + 7)];
        let high_contrast_label_pixels = ((rt + 6)..(rb.saturating_sub(5)))
            .flat_map(|y| ((rl + 6)..(rr.saturating_sub(5))).map(move |x| (x, y)))
            .filter(|&(x, y)| contrast_ratio(frame[y * w + x], fill_bg) >= 4.5)
            .count();
        assert!(
            high_contrast_label_pixels >= 15,
            "expected readable >= 4.5:1 label text inside focused {scheme:?} toolbar control against fill {fill_bg:?}, found {high_contrast_label_pixels} pixels"
        );

        // 3. Rendered active accent control / indicator contrast (>= 3.0:1) against adjacent surface.
        let accent_px = frame
            .iter()
            .enumerate()
            .find_map(|(idx, &px)| {
                let y = idx / w;
                (px == accent_color && (10..120).contains(&y)).then_some((idx % w, y))
            })
            .unwrap_or_else(|| {
                unreachable!("expected rendered {scheme:?} accent indicator in top chrome")
            });
        let adj_bg = frame[accent_px.1.saturating_sub(3) * w + accent_px.0];
        let control_ratio = contrast_ratio(accent_color, adj_bg);
        assert!(
            control_ratio >= 3.0,
            "{scheme:?} active accent control contrast against adjacent rendered pixel {adj_bg:?} must be >= 3.0:1, got {control_ratio:.2}"
        );
    }
}

/// Verifies that a rendered `FocusRing` outline is completely unclipped on all
/// four sides (strict interior margin + continuous top, bottom, left, and right
/// border spans). Returns `Err` if any side is missing or clipped to an edge.
fn verify_complete_focus_outline(
    frame: &[Rgb8Pixel],
    width: usize,
    height: usize,
    ring_color: Rgb8Pixel,
    min_x_filter: usize,
) -> Result<(usize, usize, usize, usize), String> {
    let spots: Vec<(usize, usize)> = frame
        .iter()
        .enumerate()
        .filter(|(idx, p)| **p == ring_color && (*idx % width) >= min_x_filter)
        .map(|(idx, _)| (idx % width, idx / width))
        .collect();
    let (Some(left), Some(top), Some(right), Some(bottom)) = (
        spots.iter().map(|s| s.0).min(),
        spots.iter().map(|s| s.1).min(),
        spots.iter().map(|s| s.0).max(),
        spots.iter().map(|s| s.1).max(),
    ) else {
        return Err("no focus ring pixels found".into());
    };
    if left == 0 || top == 0 || right + 1 >= width || bottom + 1 >= height {
        return Err(format!(
            "focus ring touches or clips viewport boundary: ({left}, {top})..=({right}, {bottom}) in {width}x{height}"
        ));
    }
    let span_w = right.saturating_sub(left) + 1;
    let span_h = bottom.saturating_sub(top) + 1;
    if span_w < 16 || span_h < 16 {
        return Err(format!("focus ring outline too small: {span_w}x{span_h}"));
    }
    let inset_x = (span_w / 4).min(16);
    let inset_y = (span_h / 4).min(16);
    let top_cols: std::collections::BTreeSet<usize> = spots
        .iter()
        .filter(|&&(_, y)| y <= top + 2)
        .map(|&(x, _)| x)
        .collect();
    let bottom_cols: std::collections::BTreeSet<usize> = spots
        .iter()
        .filter(|&&(_, y)| y + 2 >= bottom)
        .map(|&(x, _)| x)
        .collect();
    let left_rows: std::collections::BTreeSet<usize> = spots
        .iter()
        .filter(|&&(x, _)| x <= left + 2)
        .map(|&(_, y)| y)
        .collect();
    let right_rows: std::collections::BTreeSet<usize> = spots
        .iter()
        .filter(|&&(x, _)| x + 2 >= right)
        .map(|&(_, y)| y)
        .collect();

    let top_missing = (left + inset_x..=right - inset_x).find(|x| !top_cols.contains(x));
    let bottom_missing = (left + inset_x..=right - inset_x).find(|x| !bottom_cols.contains(x));
    let left_missing = (top + inset_y..=bottom - inset_y).find(|y| !left_rows.contains(y));
    let right_missing = (top + inset_y..=bottom - inset_y).find(|y| !right_rows.contains(y));
    if top_missing.is_some()
        || bottom_missing.is_some()
        || left_missing.is_some()
        || right_missing.is_some()
    {
        return Err(format!(
            "discontinuous or clipped focus ring border (missing top={top_missing:?}, bottom={bottom_missing:?}, left={left_missing:?}, right={right_missing:?} for ({left},{top})..=({right},{bottom}))"
        ));
    }
    Ok((left, top, right, bottom))
}

fn assert_focus_outline_negative_checks() {
    // Negative self-check 1: a focus outline clipped on its right edge must be rejected.
    let mut clipped_frame = vec![Rgb8Pixel::new(255, 255, 255); 100 * 60];
    for x in 60..100 {
        clipped_frame[10 * 100 + x] = RING;
        clipped_frame[40 * 100 + x] = RING;
    }
    for y in 10..=40 {
        clipped_frame[y * 100 + 60] = RING;
    }
    assert!(
        verify_complete_focus_outline(&clipped_frame, 100, 60, RING, 0).is_err(),
        "verify_complete_focus_outline must reject a right-edge-clipped outline"
    );

    // Negative self-check 2: a 2px-thick interior outline with only the left half
    // of its top edge drawn (still > span_w/2 raw pixels) must be rejected.
    let mut partial_top = vec![Rgb8Pixel::new(255, 255, 255); 100 * 60];
    for x in 10..=50 {
        partial_top[10 * 100 + x] = RING;
        partial_top[11 * 100 + x] = RING;
    }
    for x in 10..=80 {
        partial_top[40 * 100 + x] = RING;
        partial_top[41 * 100 + x] = RING;
    }
    for y in 10..=41 {
        partial_top[y * 100 + 10] = RING;
        partial_top[y * 100 + 11] = RING;
        partial_top[y * 100 + 79] = RING;
        partial_top[y * 100 + 80] = RING;
    }
    assert!(
        verify_complete_focus_outline(&partial_top, 100, 60, RING, 0).is_err(),
        "verify_complete_focus_outline must reject a partly drawn top border"
    );
}

fn compact_long_path_and_nondefault_dpi(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    assert_focus_outline_negative_checks();

    let now = Instant::now();
    let long_path = PathBuf::from(
        "/home/user/Videos/2026-12-07-ultra-long-av2-verification-sequence-4k-sdr-drone-jetty-pass-final-revision-12.y4m",
    );
    let mut state = AppState::default();
    let mut effects = state
        .apply(Intent::FilesOpened(vec![long_path]), now)
        .effects;
    while let Some(effect) = effects.pop() {
        let answer = match effect {
            Effect::Probe { request } => Intent::ProbeAnswered {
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
    studio_app::render(window, &state, now);
    let expected_name = "2026-12-07-ultra-long-av2-verification-sequence-4k-sdr-drone-jetty-pass-final-revision-12.y4m";
    assert_eq!(
        window.get_source_name().as_str(),
        expected_name,
        "long source filename must remain exposed on the compact SourcePane"
    );
    assert!(
        window.get_source_path().contains(expected_name),
        "full long source path must remain exposed on AppWindow"
    );
    assert!(
        !window.get_destination_line().is_empty(),
        "destination summary line must remain exposed for the long-path source"
    );

    let change_clicks = Rc::new(Cell::new(0_usize));
    window.on_change_requested({
        let clicks = change_clicks.clone();
        move || clicks.set(clicks.get() + 1)
    });

    // Compact stress case (460x540) at non-default 1.5x DPI -> 690x810 physical.
    // Note: at 460px logical width (< 760px), Wordmark is hidden so DARK_RING (#5EE7FF)
    // appears exclusively on FocusRing.
    let (phys_w, phys_h) = (690_u32, 810_u32);
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.5 });
    window.window().set_size(PhysicalSize::new(phys_w, phys_h));

    // Align focus deterministically to WorkspaceSwitch (the wide pill switch in row 1).
    let mut on_switch = false;
    for _ in 0..20 {
        press(window, Key::Tab);
        let frame = pixels_sized(platform, window, phys_w, phys_h);
        if let Some(ring) = try_spot_in(&frame, phys_w as usize, RING)
            && ring.2.saturating_sub(ring.0) > 300
            && ring.1 < 140
        {
            on_switch = true;
            break;
        }
    }
    assert!(
        on_switch,
        "could not align focus to WorkspaceSwitch at compact 460x540 1.5x DPI"
    );

    verify_compact_above_the_fold_stops(platform, window, phys_w, phys_h, &change_clicks);

    // Restore default scale, size, and Light appearance.
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn verify_compact_above_the_fold_stops(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    phys_w: u32,
    phys_h: u32,
    change_clicks: &Cell<usize>,
) {
    // Check 6 deterministic above-the-fold controls in order across Light and Dark:
    // 0: WorkspaceSwitch, 1: Investigation, 2: Jobs, 3: Experiment,
    // 4: SourcePane Change… (paired with the 116-char long path), 5: Quality Segmented.
    // All 6 stay comfortably above the bottom fold of narrow-scroll across macOS and Linux.
    let mut expected_change_clicks = 0_usize;
    for (scheme, ring_color) in [
        (slint::language::ColorScheme::Light, RING),
        (slint::language::ColorScheme::Dark, DARK_RING),
    ] {
        window
            .global::<studio_app::Palette>()
            .set_color_scheme(scheme);
        let mut exp_bottom = 0_usize;
        for stop in 0..6_usize {
            if stop > 0 {
                press(window, Key::Tab);
            }
            let frame = pixels_sized(platform, window, phys_w, phys_h);
            let ring_box = verify_complete_focus_outline(
                &frame,
                phys_w as usize,
                phys_h as usize,
                ring_color,
                0,
            )
            .unwrap_or_else(|e| {
                unreachable!(
                    "focus ring clipped at compact 460x540 1.5x DPI ({scheme:?}, stop {stop}): {e}"
                )
            });
            if stop == 3 {
                exp_bottom = ring_box.3;
            }
            if stop == 4 {
                assert!(
                    ring_box.1 > exp_bottom,
                    "stop 4 must be SourcePane Change… below chrome-bar: change={ring_box:?} exp_bottom={exp_bottom}"
                );
                // Confirm elided long-path text visibly renders left of Change… inside the SourcePane card.
                let card_bg = frame[ring_box.1 * phys_w as usize + 40];
                let title_left = 48_usize;
                let title_right = ring_box.0.saturating_sub(12);
                assert!(
                    title_right > title_left + 120,
                    "long-path title area left of Change… was squeezed too narrow: {title_left}..{title_right}"
                );
                let high_contrast_text_pixels = (ring_box.1..=ring_box.3)
                    .flat_map(|y| (title_left..title_right).map(move |x| (x, y)))
                    .filter(|&(x, y)| {
                        contrast_ratio(frame[y * phys_w as usize + x], card_bg) >= 4.5
                    })
                    .count();
                assert!(
                    high_contrast_text_pixels >= 40,
                    "expected visible long-path text pixels beside Change… at compact 460x540 1.5x DPI ({scheme:?}), found {high_contrast_text_pixels}"
                );
                // Confirm the paired Change… action next to the long path is keyboard-reachable.
                press(window, Key::Return);
                expected_change_clicks += 1;
                assert_eq!(
                    change_clicks.get(),
                    expected_change_clicks,
                    "Return on Change… beside long path must invoke change_requested ({scheme:?})"
                );
            }
        }
        // Step back to WorkspaceSwitch so the next appearance starts from the exact same control.
        for _ in 0..5 {
            press(window, Key::Backtab);
        }
    }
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

fn modal_mutual_exclusion_scrim_blocking_and_update_guard(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));

    let workspace_clicks = Rc::new(Cell::new(0_usize));
    window.on_workspace_chosen({
        let n = workspace_clicks.clone();
        move |_| n.set(n.get() + 1)
    });
    let sheet_declined = Rc::new(Cell::new(0_usize));
    window.on_omissions_declined({
        let n = sheet_declined.clone();
        move || n.set(n.get() + 1)
    });
    let validation_cancelled = Rc::new(Cell::new(0_usize));
    window.on_validation_cancel({
        let n = validation_cancelled.clone();
        move || n.set(n.get() + 1)
    });

    // DS01-001: Opening a modal sets modal_open and update_draft_open, and
    // programmatic About / Updates / Investigation / Jobs calls cannot replace it.
    window.invoke_show_sheet();
    assert!(window.get_modal_open());
    assert!(window.get_update_draft_open());
    let sheet_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_investigation();
    window.invoke_show_jobs();
    assert_eq!(
        animate(platform, window),
        sheet_frame,
        "non-modal popups must never replace an active confirmation sheet"
    );
    assert!(window.get_sheet_open() && window.get_modal_open());
    press(window, Key::Escape);
    assert_eq!(
        sheet_declined.get(),
        1,
        "sheet must still receive Escape after blocked popup attempts"
    );
    window.invoke_close_sheet();
    assert!(!window.get_modal_open());

    // ValidationSetup also blocks About / Updates / Investigation / Jobs.
    window.invoke_show_validation_setup();
    assert!(window.get_modal_open() && window.get_update_draft_open());
    let val_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_investigation();
    window.invoke_show_jobs();
    assert_eq!(
        animate(platform, window),
        val_frame,
        "non-modal popups must never replace an active ValidationSetup modal"
    );
    press(window, Key::Escape);
    assert_eq!(validation_cancelled.get(), 1);
    window.invoke_close_validation_setup();
    assert!(!window.get_modal_open());

    assert_modal_scrim_blocks_workspace_switch(platform, window, &workspace_clicks);
}

fn assert_modal_scrim_blocks_workspace_switch(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    workspace_clicks: &Rc<Cell<usize>>,
) {
    // DS01-005: Experiment and Decisions set update_draft_open and cover the top
    // chrome bar with a full-window ModalScrim that blocks workspace clicks.
    window.global::<studio_app::Experiment>().set_shown(true);
    assert!(window.get_modal_open() && window.get_update_draft_open());
    let exp_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_jobs();
    window.invoke_show_investigation();
    assert_eq!(
        animate(platform, window),
        exp_frame,
        "About/Updates/Jobs/Investigation must not replace open Experiment modal"
    );
    click_at(window, 240.0, 22.0);
    click_at(window, 330.0, 22.0);
    assert_eq!(
        workspace_clicks.get(),
        0,
        "ModalScrim over Experiment must block clicks on top WorkspaceSwitch"
    );
    window.global::<studio_app::Experiment>().set_shown(false);
    assert!(!window.get_modal_open());

    window
        .global::<studio_app::EncoderDecisions>()
        .set_shown(true);
    assert!(window.get_modal_open() && window.get_update_draft_open());
    let dec_frame = animate(platform, window);
    window.invoke_show_about();
    window.invoke_show_updates();
    window.invoke_show_jobs();
    assert_eq!(
        animate(platform, window),
        dec_frame,
        "About/Updates/Jobs must not replace open Decisions modal"
    );
    click_at(window, 240.0, 22.0);
    click_at(window, 330.0, 22.0);
    assert_eq!(
        workspace_clicks.get(),
        0,
        "ModalScrim over Decisions must block clicks on top WorkspaceSwitch"
    );
    window
        .global::<studio_app::EncoderDecisions>()
        .set_shown(false);
    assert!(!window.get_modal_open());
}

fn setup_dialogs_safe_cancel_focus_and_confirm_first_parity(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let val_cancel = Rc::new(Cell::new(0_usize));
    let val_choose = Rc::new(Cell::new(0_usize));
    window.on_validation_cancel({
        let n = val_cancel.clone();
        move || n.set(n.get() + 1)
    });
    window.on_validation_choose_files({
        let n = val_choose.clone();
        move || n.set(n.get() + 1)
    });

    let export = window.global::<studio_app::DecodeExport>();
    let exp_cancel = Rc::new(Cell::new(0_usize));
    let exp_choose = Rc::new(Cell::new(0_usize));
    export.on_cancel({
        let n = exp_cancel.clone();
        move || n.set(n.get() + 1)
    });
    export.on_choose_destination({
        let n = exp_choose.clone();
        move |_| n.set(n.get() + 1)
    });
    export.set_purpose(studio_app::ExportPurpose::Frame);
    export.set_frame_details("Frame 1 · 1920x1080 · 10-bit 4:2:0".into());
    export.set_selected_count(1);
    export.set_busy(false);
    export.set_checking(false);

    let saved_confirm_first = window.get_confirm_first();
    for confirm_first in [false, true] {
        window.set_confirm_first(confirm_first);

        // ValidationSetup: Cancel owns safe initial focus; Tab reaches Choose Files…
        // under both macOS/Linux (confirm_first=false) and Windows (confirm_first=true).
        val_cancel.set(0);
        val_choose.set(0);
        window.set_validation_busy(false);
        window.invoke_show_validation_setup();
        press(window, Key::Return);
        press(window, " ");
        press(window, Key::Escape);
        assert_eq!(
            (val_cancel.get(), val_choose.get()),
            (3, 0),
            "ValidationSetup must default to Cancel (confirm_first={confirm_first})"
        );
        press(window, Key::Tab);
        press(window, Key::Return);
        assert_eq!(
            (val_cancel.get(), val_choose.get()),
            (3, 1),
            "ValidationSetup Tab+Enter must reach Choose Files… (confirm_first={confirm_first})"
        );
        window.invoke_close_validation_setup();
        window.set_validation_buffer(false);
        window.invoke_show_validation_setup();
        animate(platform, window);
        assert!(!window.get_validation_buffer());
        // From Cancel, tab through Choose Files and the strict policy.
        for _ in 0..3 {
            press(window, Key::Tab);
        }
        press(window, " ");
        assert!(window.get_validation_buffer());
        animate(platform, window);
        let (x, y, right, bottom) = find_item_rect(
            window,
            "Check the coded-data buffer",
            true,
            Some(AccessibleRole::Checkbox),
        )
        .unwrap_or_else(|| unreachable!("missing checked buffer control"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert!(!window.get_validation_buffer());
        window.invoke_close_validation_setup();

        // ExportSetup: Cancel owns safe initial focus; Tab reaches Choose Destination…
        // under both macOS/Linux and Windows button orderings.
        exp_cancel.set(0);
        exp_choose.set(0);
        window.invoke_show_export_setup();
        press(window, Key::Return);
        press(window, " ");
        press(window, Key::Escape);
        assert_eq!(
            (exp_cancel.get(), exp_choose.get()),
            (3, 0),
            "ExportSetup must default to Cancel (confirm_first={confirm_first})"
        );
        press(window, Key::Tab);
        press(window, Key::Return);
        assert_eq!(
            (exp_cancel.get(), exp_choose.get()),
            (3, 1),
            "ExportSetup Tab+Enter must reach Choose Destination… (confirm_first={confirm_first})"
        );
        window.invoke_close_export_setup();
    }
    window.set_confirm_first(saved_confirm_first);
    benchmark_stage_keys(platform, window);
}

fn benchmark_stage_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let export = window.global::<studio_app::DecodeExport>();
    let measured = Rc::new(Cell::new(None));
    let choice = measured.clone();
    export.on_choose_destination(move |form| choice.set(Some(form.measure_stages)));
    export.set_purpose(studio_app::ExportPurpose::Benchmark);
    window.invoke_show_export_setup();
    animate(platform, window);
    let (x, y, right, bottom) = find_item_rect(
        window,
        "Measure decoder stages",
        true,
        Some(AccessibleRole::Checkbox),
    )
    .unwrap_or_else(|| unreachable!("Missing decoder stage control"));
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(measured.get(), Some(false));
    for _ in 0..3 {
        press(window, Key::Backtab);
    }
    press(window, " ");
    for _ in 0..3 {
        press(window, Key::Tab);
    }
    press(window, Key::Return);
    assert_eq!(
        measured.get(),
        Some(true),
        "stage control at {x},{y} to {right},{bottom}"
    );
    window.invoke_close_export_setup();
}

fn ready_encode_state(now: Instant, omissions: Omissions) -> AppState {
    let mut state = AppState::default();
    state.apply(
        Intent::EngineAnswered(Ok(Capabilities {
            encode_outputs: OutputKind::ALL.to_vec(),
            media_tool: Some(MediaTool {
                version: "8.0".into(),
                origin: MediaToolOrigin::System,
            }),
            analysis_framings: Vec::new(),
            analysis_evidence: None,
            options: None,
            vmaf: None,
        })),
        now,
    );
    let mut source_facts = facts();
    source_facts.omissions = omissions;
    let mut effects = state
        .apply(
            Intent::FilesOpened(vec![PathBuf::from("/media/clip.mp4")]),
            now,
        )
        .effects;
    while let Some(effect) = effects.pop() {
        let answer = match effect {
            Effect::Probe { request } => Intent::ProbeAnswered {
                id: request.id,
                result: Ok(source_facts.clone()),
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

fn wire_encode_sheet_callbacks(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    pending_check: &Rc<RefCell<Option<(u64, studio_app::state::DestinationCheck)>>>,
    encode_hits: &Rc<Cell<usize>>,
    now: Instant,
) {
    window.on_encode_requested({
        let weak = window.as_weak();
        let hits = encode_hits.clone();
        let state = state.clone();
        let pending_check = pending_check.clone();
        move || {
            hits.set(hits.get() + 1);
            let mut s = state.borrow_mut();
            for effect in s.apply(Intent::ConvertRequested, now).effects {
                if let Effect::CheckDestinations { id, check } = effect {
                    *pending_check.borrow_mut() = Some((id, check));
                }
            }
            if let Some(w) = weak.upgrade() {
                studio_app::render(&w, &s, now);
            }
        }
    });
    window.on_omissions_declined({
        let weak = window.as_weak();
        let state = state.clone();
        move || {
            let mut s = state.borrow_mut();
            s.apply(Intent::OmissionsDeclined, now);
            if let Some(w) = weak.upgrade() {
                studio_app::render(&w, &s, now);
            }
        }
    });
}

fn modal_invokers_restore_focus_across_invocation_paths(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));

    // Path 1: Encode Convert CTA -> async destination check -> video-only sheet
    // -> Escape restores focus + ring to Convert CTA.
    let now = Instant::now();
    let state = Rc::new(RefCell::new(ready_encode_state(
        now,
        Omissions {
            audio: 1,
            ..Omissions::default()
        },
    )));
    studio_app::render(window, &state.borrow(), now);

    let encode_hits = Rc::new(Cell::new(0_usize));
    let pending_check: Rc<RefCell<Option<(u64, studio_app::state::DestinationCheck)>>> =
        Rc::new(RefCell::new(None));
    wire_encode_sheet_callbacks(window, &state, &pending_check, &encode_hits, now);

    // Tab until Return invokes Encode Convert CTA (which enters async destination check).
    let mut convert_ring = None;
    for _ in 0..40 {
        press(window, Key::Tab);
        let ring = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING);
        press(window, Key::Return);
        if encode_hits.get() > 0 {
            convert_ring = ring;
            break;
        }
    }
    let convert_ring =
        convert_ring.unwrap_or_else(|| unreachable!("Tab+Return did not reach Encode Convert CTA"));
    assert_eq!(encode_hits.get(), 1);
    assert!(
        !window.get_sheet_open() && state.borrow().convert_waits(),
        "Convert callback must return while awaiting async destination check"
    );

    // Complete the delayed destination check; the omissions sheet opens asynchronously.
    let (id, check) = pending_check
        .borrow_mut()
        .take()
        .unwrap_or_else(|| unreachable!("ConvertRequested must emit CheckDestinations"));
    {
        let mut s = state.borrow_mut();
        s.apply(
            Intent::DestinationsChecked {
                id,
                result: Ok(check.run(&NoFiles)),
            },
            now,
        );
        studio_app::render(window, &s, now);
    }
    assert!(
        window.get_sheet_open(),
        "delayed destination check must open the omissions confirmation sheet"
    );
    press(window, Key::Escape);
    assert!(!window.get_sheet_open());
    assert_eq!(
        spot(platform, window, RING),
        convert_ring,
        "Escape from delayed async sheet must restore FocusRing directly to Encode Convert CTA"
    );

    assert_non_sheet_convert_clears_cta_invoker(
        platform,
        window,
        &state,
        &pending_check,
        &encode_hits,
        convert_ring,
        now,
    );
    assert_analyze_modal_invokers_restore_focus(platform, window, &mut state.borrow_mut(), now);

    // Restore idle Encode workspace for downstream checks (so no indeterminate
    // running progress bar animation remains active).
    *state.borrow_mut() = AppState::default();
    workspace(&mut state.borrow_mut(), Workspace::Encode);
    studio_app::render(window, &state.borrow(), now);
}

fn assert_non_sheet_convert_clears_cta_invoker(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    pending_check: &Rc<RefCell<Option<(u64, studio_app::state::DestinationCheck)>>>,
    encode_hits: &Cell<usize>,
    convert_ring: (usize, usize, usize, usize),
    now: Instant,
) {
    // Starting a conversion whose destination check resolves without opening a sheet
    // must clear the CTA invoker so a later automatic confirmation does not steal focus back.
    *state.borrow_mut() = ready_encode_state(now, Omissions::default());
    studio_app::render(window, &state.borrow(), now);
    let hits_before = encode_hits.get();
    press(window, Key::Return);
    assert_eq!(encode_hits.get(), hits_before + 1);
    assert!(!window.get_sheet_open());
    if let Some((id, check)) = pending_check.borrow_mut().take() {
        let mut s = state.borrow_mut();
        s.apply(
            Intent::DestinationsChecked {
                id,
                result: Ok(check.run(&NoFiles)),
            },
            now,
        );
        studio_app::render(window, &s, now);
    }
    assert!(!window.get_sheet_open() && !state.borrow().convert_waits());
    press(window, Key::Tab);
    let away_ring = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING);
    assert_ne!(away_ring, Some(convert_ring));
    window.invoke_show_sheet();
    assert!(window.get_sheet_open());
    press(window, Key::Escape);
    assert!(!window.get_sheet_open());
    assert_ne!(
        try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING),
        Some(convert_ring),
        "automatic sheet after non-sheet Convert must not restore focus to stale Convert CTA"
    );
}

fn assert_analyze_modal_invokers_restore_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    state: &mut AppState,
    now: Instant,
) {
    workspace(state, Workspace::Analyze);
    studio_app::render(window, state, now);
    let analysis = window.global::<studio_app::Analysis>();
    analysis.set_state(studio_app::AnalysisState::Open);
    analysis.set_task(0);
    analysis.set_inspect_detail(0);

    let export = window.global::<studio_app::DecodeExport>();
    export.set_can_start(true);
    export.set_can_frame(true);
    export.set_selected_count(1);
    let weak = window.as_weak();
    export.on_cancel(move || {
        if let Some(w) = weak.upgrade() {
            w.invoke_close_export_setup();
        }
    });

    let decisions = window.global::<studio_app::EncoderDecisions>();
    decisions.set_can_open_in_analyze(true);
    decisions.set_attached(false);
    let decisions_hits = Rc::new(Cell::new(0_usize));
    let hits = decisions_hits.clone();
    let weak = window.as_weak();
    decisions.on_open_from_analyze(move || {
        hits.set(hits.get() + 1);
        if let Some(w) = weak.upgrade() {
            w.global::<studio_app::EncoderDecisions>().set_shown(true);
        }
    });
    let weak = window.as_weak();
    decisions.on_close(move || {
        if let Some(w) = weak.upgrade() {
            w.global::<studio_app::EncoderDecisions>().set_shown(false);
        }
    });

    for (target, name) in [
        (studio_app::ExportPurpose::Frame, "Frame…"),
        (studio_app::ExportPurpose::Benchmark, "Benchmark…"),
    ] {
        let hits = Rc::new(Cell::new(0_usize));
        let weak = window.as_weak();
        let opened = hits.clone();
        export.on_open(move |purpose| {
            if purpose == target
                && let Some(w) = weak.upgrade()
            {
                opened.set(opened.get() + 1);
                w.global::<studio_app::DecodeExport>().set_purpose(target);
                w.invoke_show_export_setup();
            }
        });
        assert_analyze_trigger_restores_focus(
            platform,
            window,
            &hits,
            || window.get_export_open(),
            || {
                if decisions.get_shown() {
                    press(window, Key::Escape);
                }
            },
            name,
        );
    }
    assert_analyze_trigger_restores_focus(
        platform,
        window,
        &decisions_hits,
        || decisions.get_shown(),
        || {
            if window.get_export_open() {
                press(window, Key::Escape);
            }
        },
        "Decisions",
    );
    atlas_origin(platform, window);
    extraction_controls(platform, window);
}

fn extraction_controls(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let analysis = window.global::<studio_app::Analysis>();
    let panel = window.global::<studio_app::References>();
    analysis.set_inspect_detail(4);
    panel.set_can_preview(true);
    let action = Rc::new(Cell::new(None));
    panel.on_preview_extraction({
        let action = action.clone();
        move || action.set(Some(0))
    });
    panel.on_step({
        let action = action.clone();
        move |step| action.set(Some(step))
    });
    panel.on_export_media({
        let action = action.clone();
        move || action.set(Some(2))
    });
    panel.on_reduce_case({
        let action = action.clone();
        move || action.set(Some(3))
    });
    panel.on_save_case({
        let action = action.clone();
        move || action.set(Some(4))
    });
    for (label, step) in [
        ("Preview extraction", 0),
        ("Previous", -1),
        ("Next", 1),
        ("Export clip…", 2),
        ("Find smaller case", 3),
        ("Stop search", 3),
        ("Save case…", 4),
    ] {
        panel.set_can_reduce(step >= 2);
        panel.set_reducing(label == "Stop search");
        panel.set_case_ready(matches!(step, 2 | 4));
        let _ = pixels(platform, window);
        let (x, y, right, bottom) =
            find_item_rect(window, label, false, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("Missing {label}"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert_eq!(action.take(), Some(step));
        let focused = (0..64).any(|_| {
            press(window, Key::Tab);
            try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING).is_some_and(
                |(left, top, _, _)| {
                    (f32::from(u16::try_from(left).unwrap_or_default()) - x).abs() <= 5.0
                        && (f32::from(u16::try_from(top).unwrap_or_default()) - y).abs() <= 5.0
                },
            )
        });
        assert!(focused, "Tab did not reach {label}");
        press(window, Key::Return);
        assert_eq!(action.take(), Some(step));
        if panel.get_case_ready() {
            window.invoke_show_extract(panel.get_range());
            let _ = pixels(platform, window);
            press(window, Key::Escape);
            let _ = pixels(platform, window);
            press(window, Key::Return);
            assert_eq!(action.take(), Some(step), "Return to {label}");
        }
        panel.set_range("Keep units 0–2".into());
        panel.set_previous(true);
        panel.set_next(true);
    }
    let confirmed = Rc::new(Cell::new(false));
    window.on_confirm_extract({
        let confirmed = confirmed.clone();
        move || confirmed.set(true)
    });
    for first in [false, true] {
        window.set_confirm_first(first);
        for (key, allow) in [(Key::Escape, false), (Key::Return, false), (Key::Tab, true)] {
            window.invoke_show_extract(panel.get_range());
            let _ = pixels(platform, window);
            assert!(window.get_modal_open());
            press(window, key);
            if allow {
                press(window, Key::Return);
            }
            assert_eq!(confirmed.take(), allow);
            assert!(!window.get_modal_open());
        }
    }
    window.set_confirm_first(cfg!(windows));
    panel.set_range(slint::SharedString::new());
    panel.set_can_preview(false);
    panel.set_can_reduce(false);
    panel.set_case_ready(false);
    analysis.set_inspect_detail(0);
}

fn atlas_origin(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let analysis = window.global::<studio_app::Analysis>();
    let panel = window.global::<studio_app::Layers>();
    let opened = Rc::new(Cell::new(None));
    panel.on_open_origin({
        let opened = opened.clone();
        move |index| opened.set(Some(index))
    });
    let canvas = Rc::new(Cell::new(None));
    panel.on_show_canvas({
        let canvas = canvas.clone();
        move |index| canvas.set(Some(index))
    });
    let label = "Show OBU at byte 37";
    panel.set_rows(
        Rc::new(VecModel::from(vec![studio_app::LayerDetail {
            label: "Atlas 5 · Canvas check".into(),
            value: "Verified · 144 × 64 · 8-bit · Nearest neighbor · Grain skipped".into(),
            context: "Global scope · Selected temporal unit".into(),
            origin: label.into(),
            can_show_canvas: true,
            can_request: false,
        }]))
        .into(),
    );
    analysis.set_inspect_detail(3);
    let _ = pixels(platform, window);
    let (x, y, right, bottom) = find_item_rect(window, label, false, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("Missing atlas source control"));
    click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
    assert_eq!(opened.get(), Some(0));
    let (x, y, right, bottom) =
        find_item_rect(window, "Show Canvas", false, Some(AccessibleRole::Button))
            .unwrap_or_else(|| unreachable!("Missing canvas control"));
    click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
    assert_eq!(canvas.get(), Some(0));
    let findings = Rc::new(Cell::new(false));
    panel.on_metadata_findings({
        let findings = findings.clone();
        move || findings.set(true)
    });
    panel.set_has_hdr(true);
    let _ = pixels(platform, window);
    let (x, y, right, bottom) = find_item_rect(
        window,
        "Show Metadata Findings",
        false,
        Some(AccessibleRole::Button),
    )
    .unwrap_or_else(|| unreachable!("Missing metadata findings control"));
    click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
    assert!(findings.take());
    panel.set_has_hdr(false);
    panel.set_rows(slint::ModelRc::default());
    analysis.set_inspect_detail(0);
    let playback = window.global::<studio_app::Playback>();
    let selected = Rc::new(Cell::new(None));
    playback.on_follow_canvas_input({
        let selected = selected.clone();
        move |mask| selected.set(Some(mask))
    });
    playback.set_canvas(true);
    playback.set_can_choose_input(true);
    playback.set_sample_text("Y (20, 8) = 47".into());
    let _ = pixels(platform, window);
    for (label, mask) in [("Show Texture", false), ("Show Mask", true)] {
        let (x, y, right, bottom) =
            find_item_rect(window, label, false, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("Missing {label}"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert_eq!(selected.take(), Some(mask));
    }
    playback.set_can_choose_input(false);
    let choice = Rc::new(Cell::new(None));
    playback.on_set_canvas({
        let choice = choice.clone();
        move |second| choice.set(Some(second))
    });
    playback.set_can_set_canvas(true);
    playback.set_canvas_anchor("Select a sample for A.".into());
    for (label, second) in [("Set A", false), ("Compare as B", true)] {
        let _ = pixels(platform, window);
        let (x, y, right, bottom) =
            find_item_rect(window, label, false, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("Missing {label}"));
        click_at(window, f32::midpoint(x, right), f32::midpoint(y, bottom));
        assert_eq!(choice.take(), Some(second));
        playback.set_canvas_anchor("A · Atlas 5 · Y (20, 8)".into());
        playback.set_can_compare_canvas(true);
    }
    playback.set_canvas_anchor(slint::SharedString::new());
    playback.set_can_set_canvas(false);
    playback.set_can_compare_canvas(false);
    playback.set_canvas(false);
    playback.set_sample_text(slint::SharedString::new());
}

fn assert_analyze_trigger_restores_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    hits: &Rc<Cell<usize>>,
    is_open: impl Fn() -> bool,
    dismiss_other: impl Fn(),
    name: &str,
) {
    let mut ring = None;
    for _ in 0..64 {
        press(window, Key::Tab);
        let candidate = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING);
        press(window, Key::Return);
        if is_open() {
            ring = candidate;
            break;
        }
        dismiss_other();
    }
    let ring = ring.unwrap_or_else(|| unreachable!("Tab+Return did not reach Analyze {name}"));
    let before = hits.get();
    press(window, Key::Escape);
    assert!(!is_open());
    assert_eq!(
        spot(platform, window, RING),
        ring,
        "Escape must restore FocusRing directly to Analyze {name} trigger"
    );
    press(window, Key::Return);
    assert!(is_open());
    assert_eq!(hits.get(), before + 1);
    press(window, Key::Escape);
    assert!(!is_open());
}

fn start_single_conversion_job(now: Instant) -> (AppState, u64) {
    let mut state = AppState::default();
    state.apply(
        Intent::EngineAnswered(Ok(Capabilities {
            encode_outputs: OutputKind::ALL.to_vec(),
            media_tool: None,
            analysis_framings: Vec::new(),
            analysis_evidence: None,
            options: None,
            vmaf: None,
        })),
        now,
    );
    let mut effects = state
        .apply(
            Intent::FilesOpened(vec![PathBuf::from("/media/clip-a.y4m")]),
            now,
        )
        .effects;
    while let Some(effect) = effects.pop() {
        let answer = match effect {
            Effect::Probe { request } => Intent::ProbeAnswered {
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
    let mut start_effects = state.apply(Intent::ConvertRequested, now).effects;
    let mut job_id = None;
    while let Some(effect) = start_effects.pop() {
        match effect {
            Effect::CheckDestinations { id, check } => {
                start_effects.extend(
                    state
                        .apply(
                            Intent::DestinationsChecked {
                                id,
                                result: Ok(check.run(&NoFiles)),
                            },
                            now,
                        )
                        .effects,
                );
            }
            Effect::Start { id, .. } => job_id = Some(id),
            _ => {}
        }
    }
    (
        state,
        job_id.unwrap_or_else(|| unreachable!("expected conversion job to start")),
    )
}

fn jobs_panel_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    benchmark_results_keys(platform, window);
    jobs_panel_background_updates_do_not_steal_focus(platform, window);
}

fn benchmark_results_keys(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let view = window.global::<studio_app::BenchmarkResults>();
    let action = Rc::new(Cell::new(-1));
    let opened = action.clone();
    view.on_open(move |i| opened.set(i));
    let visited = action.clone();
    view.on_visit(move |i| visited.set(i + 1));
    let back = action.clone();
    view.on_back(move || back.set(2));
    window.set_jobs(slint::ModelRc::new(slint::VecModel::from(vec![
        studio_app::JobRow {
            key: "export:9".into(),
            kind: "Decode benchmark".into(),
            name: "stream.ivf".into(),
            can_benchmark: true,
            can_show: true,
            can_remove: true,
            ..Default::default()
        },
    ])));
    window.invoke_show_jobs();
    animate(platform, window);
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(action.get(), 0);
    view.set_hot(slint::ModelRc::new(slint::VecModel::from(vec![
        studio_app::HotRow {
            location: "walk · Unit 0 + 7 B".into(),
            detail: "1 call".into(),
        },
    ])));
    view.set_observer("Partial".into());
    view.set_ready(true);
    view.set_active(true);
    animate(platform, window);
    let back_ring = try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING)
        .unwrap_or_else(|| unreachable!("Back to Jobs needs a visible focus ring"));
    assert!(back_ring.1 > 120 && back_ring.3 < 280, "{back_ring:?}");
    press(window, Key::Tab);
    press(window, Key::RightArrow);
    assert_eq!(view.get_page(), 1);
    animate(platform, window);
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(action.get(), 1);
    press(window, Key::Escape);
    assert_eq!(action.get(), 2);
    view.set_active(false);
    window.invoke_close_jobs();
    animate(platform, window);
}

fn jobs_panel_background_updates_do_not_steal_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    let (mut state, job_id) = start_single_conversion_job(now);
    let mut analysis = Analysis::new();

    let shown = Rc::new(RefCell::new(Vec::new()));
    window.on_job_show({
        let shown = shown.clone();
        move |idx| shown.borrow_mut().push(idx)
    });

    studio_app::render_jobs(window, &studio_app::jobs::list(&state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 1);
    window.invoke_show_jobs();
    // Initial focus is Close; Tab moves to row 0's Show button.
    press(window, Key::Tab);

    // Background job starts (Analyze read adds row 1, count 1 -> 2) and row 0 advances progress.
    state.apply(
        Intent::Job {
            id: job_id,
            input: JobInput::Event(Event::Stage {
                stage: Stage::Encoding,
            }),
        },
        now,
    );
    state.apply(
        Intent::Job {
            id: job_id,
            input: JobInput::Event(Event::Progress {
                progress: Progress {
                    frames_read: 6,
                    frames_encoded: 5,
                    bytes_written: 4096,
                    frames_coded_milli: 5000,
                },
            }),
        },
        now,
    );
    let _ = analysis.input(studio_app::analysis::Input::Open(vec![PathBuf::from(
        "/media/second.ivf",
    )]));
    studio_app::render_jobs(window, &studio_app::jobs::list(&state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 2);

    // DS01-004: Focus must stay on row 0's Show button, never stolen to Close.
    press(window, Key::Return);
    assert_eq!(
        &*shown.borrow(),
        &[0],
        "background job addition must not steal focus away from row 0 Show to Close"
    );
    press(window, Key::Escape);
    studio_app::render_jobs(window, &[]);

    jobs_panel_preserves_identity_and_non_row_focus(platform, window);
}

fn jobs_panel_preserves_identity_and_non_row_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    let empty_state = AppState::default();
    let mut analysis = Analysis::new();
    let _ = analysis.input(studio_app::analysis::Input::Open(vec![PathBuf::from(
        "/media/focused-read.ivf",
    )]));

    let shown = Rc::new(RefCell::new(Vec::new()));
    window.on_job_show({
        let shown = shown.clone();
        move |idx| shown.borrow_mut().push(idx)
    });
    let gen_pass = Rc::new(Cell::new(0_usize));
    window.on_job_generate_pass({
        let n = gen_pass.clone();
        move || n.set(n.get() + 1)
    });

    // Focus the Analyze read at row 0, then insert a conversion ahead of it (row 0 -> row 1).
    studio_app::render_jobs(window, &studio_app::jobs::list(&empty_state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 1);
    window.invoke_show_jobs();
    press(window, Key::Tab);

    let (conv_state, _) = start_single_conversion_job(now);
    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 2);

    // Pressing Enter must act on the shifted Analyze read (index 1), not the inserted conversion (0).
    press(window, Key::Return);
    assert_eq!(
        &*shown.borrow(),
        &[1],
        "inserting a conversion ahead of a focused Analyze read must keep focus on the read"
    );
    press(window, Key::Escape);

    // Non-row control ("Generate first pass…") must keep focus when a background job disappears.
    window.set_job_can_generate_pass(true);
    window.invoke_show_jobs();
    press(window, Key::Tab);
    let _ = analysis.input(studio_app::analysis::Input::Close);
    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    assert_eq!(window.get_jobs().row_count(), 1);
    press(window, Key::Return);
    assert_eq!(
        gen_pass.get(),
        1,
        "removing a job while focus is on a non-row Jobs control must not steal focus to Close"
    );
    press(window, Key::Escape);
    window.set_job_can_generate_pass(false);
    studio_app::render_jobs(window, &[]);

    jobs_panel_rescues_focus_when_focused_action_disappears(platform, window);
}

fn jobs_panel_rescues_focus_when_focused_action_disappears(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let now = Instant::now();
    let (mut conv_state, job_id) = start_single_conversion_job(now);
    let analysis = Analysis::new();
    let cancel_hits = Rc::new(Cell::new(0_usize));
    let remove_hits = Rc::new(Cell::new(0_usize));
    window.on_job_cancel({
        let n = cancel_hits.clone();
        move |_| n.set(n.get() + 1)
    });
    window.on_job_remove({
        let n = remove_hits.clone();
        move |_| n.set(n.get() + 1)
    });

    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    let closed_frame = pixels(platform, window);
    window.invoke_show_jobs();
    // Initial focus is Close -> Tab reaches Show -> Tab reaches Cancel.
    press(window, Key::Tab);
    press(window, Key::Tab);
    assert_eq!(
        window.get_focused_job_action().as_str(),
        "cancel",
        "second Tab in Jobs must focus the running conversion's Cancel action"
    );

    // Job finishes in place: row key stays stable, while Cancel disappears.
    conv_state.apply(
        Intent::Job {
            id: job_id,
            input: JobInput::Event(Event::Cancelled),
        },
        now,
    );
    studio_app::render_jobs(window, &studio_app::jobs::list(&conv_state, &analysis));
    assert!(
        window.get_focused_job_key().is_empty() && window.get_focused_job_action().is_empty(),
        "disappearing Cancel control must clear focused row tracking and rescue focus to Close"
    );
    let close_ring =
        try_spot_in(&pixels(platform, window), SIZE.0 as usize, RING).unwrap_or_else(|| {
            unreachable!("rescued focus on Jobs Close must keep keyboard FocusRing visible")
        });
    assert!(
        close_ring.1 >= 52 && close_ring.3 <= 160 && close_ring.0 >= 800,
        "rescued FocusRing must sit inside the right-anchored Jobs drawer header below the chrome bar, got {close_ring:?}"
    );
    // Return activates Close cleanly without triggering stale Cancel or newly added Remove.
    press(window, Key::Return);
    assert_eq!((cancel_hits.get(), remove_hits.get()), (0, 0));
    let after_close = pixels(platform, window);
    // Skip the top chrome bar (and in-window MenuBar on Linux/Windows) where
    // the Jobs button label updates from "Jobs · 1" to "Jobs".
    let body_start = 120 * SIZE.0 as usize;
    assert_ne!(
        try_spot_in(&after_close, SIZE.0 as usize, RING),
        Some(close_ring),
        "Return on rescued Jobs Close button must dismiss the Jobs popup and move focus out"
    );
    assert!(
        after_close[body_start..] == closed_frame[body_start..],
        "Return on rescued Jobs Close button must dismiss the Jobs popup"
    );
    studio_app::render_jobs(window, &[]);
}

fn bookmark_notes_at_the_scroll_boundary(window: &AppWindow) {
    let inv = window.global::<studio_app::Investigation>();
    let original = inv.get_bookmarks();
    let can_add = inv.get_can_bookmark();
    let edited = Rc::new(Cell::new(None));
    inv.on_edit_note({
        let edited = edited.clone();
        move |index, _| edited.set(Some(index))
    });
    inv.set_can_bookmark(true);
    let mark = studio_app::BookmarkRow {
        title: "a.ivf · Output 2".into(),
        state: "Verified. A stream with this content is open.".into(),
        workspace: "Analyze".into(),
        usable: true,
        ..Default::default()
    };
    inv.set_bookmarks(Rc::new(VecModel::from(vec![mark; 3])).into());
    // At 680 px on macOS, the third input starts at the lower scroll edge.
    // Tab through the controls before the smooth scroll finishes.
    for height in [679, 680, 681] {
        window.window().set_size(PhysicalSize::new(960, height));
        window.invoke_show_investigation();
        press(window, Key::Tab); // Add Bookmark
        for index in 0..3 {
            press(window, Key::Tab);
            press(window, "x");
            assert_eq!(edited.take(), Some(index), "window height {height}");
            press(window, Key::Tab); // Go to
            press(window, Key::Tab); // Remove
        }
        press(window, Key::Escape);
    }
    inv.set_bookmarks(original);
    inv.set_can_bookmark(can_add);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn assert_investigation_starts_at_top_and_edits_notes(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    edited: &Rc<RefCell<Vec<String>>>,
    over_popover: LogicalPosition,
    typed: &str,
) {
    edited.borrow_mut().clear();
    window.invoke_show_investigation();
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: over_popover,
    });
    let initial = animate(platform, window);

    // Scrolling up from the initial frame must be a no-op because the panel opened at content-y = 0.
    window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: over_popover,
            delta_x: 0.0,
            delta_y: 600.0,
        });
    let after_up = animate(platform, window);
    let up_diff = after_up
        .iter()
        .zip(&initial)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        up_diff, 0,
        "DS01-006: InvestigationPanel with Saved CLI result must open at top (content-y = 0)"
    );

    // Scrolling down over the Investigation popover body must move content and not be swallowed.
    window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: over_popover,
            delta_x: 0.0,
            delta_y: -300.0,
        });
    let scrolled_down = animate(platform, window);
    assert!(
        scrolled_down != initial,
        "DS01-006: InvestigationPanel with Saved CLI result must open scrolled to the top so scrolling down reveals lower content"
    );

    // Closing while scrolled down and reopening must reset scroll to content-y = 0.
    press(window, Key::Escape);
    window.invoke_show_investigation();
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: over_popover,
    });
    let reopened = animate(platform, window);
    let reopen_diff = reopened
        .iter()
        .zip(&initial)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        reopen_diff, 0,
        "DS01-006: reopening InvestigationPanel after scrolling must reset to top (content-y = 0)"
    );

    // Keyboard focus still resides in Notes for CLI handoff typing, and Escape closes cleanly.
    press(window, typed);
    assert!(
        edited.borrow().iter().any(|text| text.contains(typed)),
        "typing after opening InvestigationPanel must still edit Notes"
    );
    press(window, Key::Escape);
}

fn investigation_cli_result_starts_at_top_with_notes_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Dark);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));

    let inv = window.global::<studio_app::Investigation>();
    inv.set_result_verdict("FAIL — 1 regression above threshold".into());
    inv.set_result_trust("Saved CLI report · read-only".into());
    inv.set_result_record("Output A 1 · Output B 1".into());
    inv.set_result_detail("PSNR dropped by 2.40 dB on luma plane Y.".into());
    inv.set_result_position("Record 1 of 4".into());
    inv.set_result_summary(
        "Compared 120 frames at 1920x1080 10-bit 4:2:0 with deterministic native-plane metrics."
            .into(),
    );
    inv.set_result_build("splot-studio 0.2.0 · splot-core 0.2.0".into());
    inv.set_result_notes(
        "Long diagnostic note line 1.\nLong diagnostic note line 2.\nLong diagnostic note line 3.\nLong diagnostic note line 4."
            .into(),
    );
    inv.set_notes("Existing user note.".into());

    let edited = Rc::new(RefCell::new(Vec::new()));
    inv.on_edit_notes({
        let edited = edited.clone();
        move |text| edited.borrow_mut().push(text.to_string())
    });

    // Case 1: Desktop viewport where Notes already fits inside the visible viewport;
    // the first user wheel scroll must not be swallowed.
    assert_investigation_starts_at_top_and_edits_notes(
        platform,
        window,
        &edited,
        LogicalPosition::new(680.0, 260.0),
        "z",
    );

    // Case 2: Compact 460x540 viewport with ResultSourceRow so Notes sits below the fold
    // (exact DS01-006 condition): initial open must stay pinned at content-y = 0.
    inv.set_result_sources(
        Rc::new(VecModel::from(vec![studio_app::ResultSourceRow {
            label: "Side A · baseline-8bit.ivf".into(),
            identity: "sha256:c5a084eb6abdad5fa89c76d359e55147".into(),
            state: "Missing at recorded path — relink to inspect locally".into(),
            can_relink: true,
        }]))
        .into(),
    );
    window.window().set_size(PhysicalSize::new(460, 540));
    assert_investigation_starts_at_top_and_edits_notes(
        platform,
        window,
        &edited,
        LogicalPosition::new(230.0, 260.0),
        "q",
    );

    // Reset Investigation state and window size so subsequent checks run cleanly.
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    inv.set_result_sources(Rc::new(VecModel::from(Vec::new())).into());
    inv.set_result_verdict("".into());
    inv.set_result_trust("".into());
    inv.set_result_record("".into());
    inv.set_result_detail("".into());
    inv.set_result_position("".into());
    inv.set_result_summary("".into());
    inv.set_result_build("".into());
    inv.set_result_notes("".into());
    inv.set_notes("".into());
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
}

fn populate_sample_decisions(decisions: &studio_app::EncoderDecisions<'_>) {
    let schema = studio_app::trace::schema_label(studio_domain::trace::TRACE_SCHEMA_VERSION);
    decisions.set_title("Encoder Decisions · clip.ivf".into());
    decisions.set_status("Complete · 1 coding · 1 superblock · 2 events".into());
    decisions.set_attached(true);
    decisions.set_can_show_bytes(true);
    decisions.set_can_bookmark(true);
    decisions.set_can_filter_node(true);
    decisions.set_node("SB 0 (0,0)".into());
    decisions.set_explanation(
        format!("{schema}\nOutput: clip.ivf · Frame 0 · SB (0,0) · Partition SPLIT").into(),
    );
    decisions.set_codings(
        Rc::new(VecModel::from(vec![studio_app::DecisionRow {
            label: "Frame 0 · Key".into(),
            detail: "QP 32".into(),
            selected: true,
            position: 0,
        }]))
        .into(),
    );
    decisions.set_codings_range("1 of 1".into());
    decisions.set_codings_total(1);
    decisions.set_superblocks(
        Rc::new(VecModel::from(vec![studio_app::DecisionRow {
            label: "SB 0 (0,0)".into(),
            detail: "2 events".into(),
            selected: true,
            position: 0,
        }]))
        .into(),
    );
    decisions.set_superblocks_range("1 of 1".into());
    decisions.set_superblocks_total(1);
    decisions.set_events(
        Rc::new(VecModel::from(vec![studio_app::DecisionRow {
            label: "Committed SPLIT".into(),
            detail: "RD 1420".into(),
            selected: true,
            position: 0,
        }]))
        .into(),
    );
    decisions.set_events_range("1 of 1".into());
    decisions.set_events_total(1);
    decisions.set_identity(
        Rc::new(VecModel::from(vec![studio_app::DecisionFact {
            label: "Output".into(),
            value: "clip.ivf".into(),
            exact: true,
        }]))
        .into(),
    );
    decisions.set_not_recorded("Source pixels are never written to a trace.".into());
}

fn decisions_panel_compact_layout_and_cmd_c_copy(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    clipboard: &Rc<RefCell<String>>,
) {
    let (compact_w, compact_h) = (460_u32, 540_u32);
    window
        .window()
        .set_size(PhysicalSize::new(compact_w, compact_h));
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);

    let decisions = window.global::<studio_app::EncoderDecisions>();
    let explanation = "Trace schema 2\nOutput: clip.ivf · Frame 0 · SB (0,0) · Partition SPLIT";
    populate_sample_decisions(&decisions);

    let footer_hits = Rc::new(RefCell::new(Vec::new()));
    decisions.on_show_bytes({
        let h = footer_hits.clone();
        move || h.borrow_mut().push("bytes")
    });
    decisions.on_bookmark({
        let h = footer_hits.clone();
        move || h.borrow_mut().push("bookmark")
    });
    decisions.on_export({
        let h = footer_hits.clone();
        move || h.borrow_mut().push("export")
    });
    decisions.on_close({
        let weak = window.as_weak();
        let h = footer_hits.clone();
        move || {
            h.borrow_mut().push("close");
            if let Some(w) = weak.upgrade() {
                w.global::<studio_app::EncoderDecisions>().set_shown(false);
            }
        }
    });

    clipboard.borrow_mut().clear();
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    decisions.set_shown(true);
    let _ = pixels(platform, window);

    // Focus the wide coding list, verify Cmd+C copies, then resize across the
    // compact threshold (< 680px) and verify Cmd+C still works without pressing Tab.
    for _ in 0..12 {
        chord(window, Key::Meta, "c");
        if *clipboard.borrow() == explanation {
            break;
        }
        press(window, Key::Tab);
    }
    assert_eq!(
        *clipboard.borrow(),
        explanation,
        "DS01-014: Cmd+C (Meta+C) on wide DecisionList must copy decision explanation"
    );

    clipboard.borrow_mut().clear();
    window
        .window()
        .set_size(PhysicalSize::new(compact_w, compact_h));
    let _ = pixels_sized(platform, window, compact_w, compact_h);
    chord(window, Key::Meta, "c");
    assert_eq!(
        *clipboard.borrow(),
        explanation,
        "DS01-007/014: resizing DecisionsPanel from wide to compact must keep coding list focus so Cmd+C works without Tab"
    );

    // Also confirm Ctrl+C still copies cleanly at compact size.
    clipboard.borrow_mut().clear();
    chord(window, Key::Control, "c");
    assert_eq!(
        *clipboard.borrow(),
        explanation,
        "Ctrl+C on DecisionList must continue to copy decision explanation"
    );

    // DS01-007: At compact 460x540, Tab reaches all compact footer buttons including Close.
    for _ in 0..24 {
        press(window, Key::Tab);
        press(window, Key::Return);
        if !decisions.get_shown() {
            break;
        }
    }
    assert!(
        !decisions.get_shown(),
        "DS01-007: Close button must remain keyboard-reachable in compact 460x540 DecisionsPanel"
    );
    let hits = footer_hits.borrow();
    assert!(
        hits.contains(&"bytes")
            && hits.contains(&"bookmark")
            && hits.contains(&"export")
            && hits.contains(&"close"),
        "DS01-007: all compact footer actions must remain reachable at 460x540, saw: {hits:?}"
    );
    drop(hits);

    decisions_panel_resize_preserves_filter_and_close_focus(
        platform,
        window,
        &decisions,
        &footer_hits,
        compact_w,
        compact_h,
    );

    trace_pair_keyboard(platform, window, &decisions);
    decisions.set_can_show_bytes(false);
    decisions.set_can_bookmark(false);
    decisions.set_can_open_in_analyze(false);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn decisions_panel_resize_preserves_filter_and_close_focus(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    decisions: &studio_app::EncoderDecisions<'_>,
    footer_hits: &Rc<RefCell<Vec<&'static str>>>,
    compact_w: u32,
    compact_h: u32,
) {
    let kind_toggles = Rc::new(RefCell::new(Vec::<String>::new()));
    decisions.on_set_kind({
        let toggles = kind_toggles.clone();
        move |kind, _| toggles.borrow_mut().push(kind.to_string())
    });

    // Wide layout: Tab from codings -> superblocks -> Partition trials filter, resize to
    // compact, then press Space immediately without Tab to confirm filter focus survived.
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    decisions.set_shown(true);
    let _ = pixels(platform, window);
    press(window, Key::Tab);
    press(window, Key::Tab);
    window
        .window()
        .set_size(PhysicalSize::new(compact_w, compact_h));
    let _ = pixels_sized(platform, window, compact_w, compact_h);
    press(window, " ");
    assert!(
        kind_toggles
            .borrow()
            .iter()
            .any(|k| k == "partition_trials"),
        "resizing DecisionsPanel from wide to compact must preserve filter CheckField focus, saw: {:?}",
        kind_toggles.borrow()
    );

    // Wide layout: focus Close (Backtab from first focusable control codings), resize to
    // compact, and verify Return activates Close immediately without Tab.
    decisions.set_shown(false);
    let _ = pixels_sized(platform, window, compact_w, compact_h);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    footer_hits.borrow_mut().clear();
    decisions.set_shown(true);
    let _ = pixels(platform, window);
    press(window, Key::Backtab);
    window
        .window()
        .set_size(PhysicalSize::new(compact_w, compact_h));
    let _ = pixels_sized(platform, window, compact_w, compact_h);
    press(window, Key::Return);
    assert!(
        !decisions.get_shown() && footer_hits.borrow().contains(&"close"),
        "resizing DecisionsPanel from wide to compact while Close is focused must preserve Return activation"
    );

    // Wide layout: focus Close again, resize to compact, and verify Escape dismisses the panel.
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    footer_hits.borrow_mut().clear();
    decisions.set_shown(true);
    let _ = pixels(platform, window);
    press(window, Key::Backtab);
    window
        .window()
        .set_size(PhysicalSize::new(compact_w, compact_h));
    let _ = pixels_sized(platform, window, compact_w, compact_h);
    press(window, Key::Escape);
    assert!(
        !decisions.get_shown() && footer_hits.borrow().contains(&"close"),
        "resizing DecisionsPanel from wide to compact while Close is focused must keep Escape dismissal working"
    );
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
    // Pointer click on an already-keyboard-focused Segmented control clears the FocusRing,
    // and subsequent keyboard navigation restores it (DS11 pointer-used parity).
    let click_x = f32::from(u16::try_from(quality.0 + 40).unwrap_or_else(|e| unreachable!("{e}")));
    let click_y = f32::from(u16::try_from(quality.1 + 10).unwrap_or_else(|e| unreachable!("{e}")));
    click_at(window, click_x, click_y);
    animate(platform, window);
    let after_pointer_click = pixels(platform, window);
    assert!(
        try_spot_in(&after_pointer_click, SIZE.0 as usize, RING).is_none(),
        "pointer click on an already-keyboard-focused Segmented control must clear FocusRing"
    );
    press(window, Key::Home);
    animate(platform, window);
    let _ = spot(platform, window, RING);
    chosen.borrow_mut().clear();

    press(window, Key::Backtab);
    animate(platform, window);
    click_at_page_end(platform, window, quality.0 + 40, quality.1 + 3);
    press(window, Key::End);
    assert_eq!(
        chosen.borrow_mut().drain(..).collect::<Vec<_>>(),
        [("quality", 0), ("quality", 3)]
    );
}

fn find_control_bounds(window: &AppWindow, label: &str) -> Option<(f32, f32, String)> {
    fn visit(item: &ItemRc, label: &str) -> Option<(f32, f32, String)> {
        if !item.is_visible() {
            return None;
        }
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            let rect = item.geometry();
            let start = item.map_to_window(rect.origin);
            let end = item.map_to_window(rect.max());
            if end.x > start.x && end.y > start.y {
                let description = item
                    .accessible_string_property(AccessibleStringProperty::Description)
                    .map_or_else(String::new, |s| s.to_string());
                return Some((start.x, end.x, description));
            }
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node, label) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    let inner = WindowInner::from_pub(window.window());
    for popup in inner.active_popups().iter() {
        let root = ItemRc::new_root(popup.component.clone());
        if let Some((x0, x1, description)) = visit(&root, label) {
            let popup_w = root.geometry().width();
            assert!(
                popup_w <= 460.0,
                "popup root exceeded 460px compact window width: {popup_w}"
            );
            assert!(
                x0 >= 0.0 && x1 <= popup_w,
                "popup control {label:?} overflowed popup width {popup_w}: x=[{x0}, {x1}]"
            );
            return Some((x0, x1, description));
        }
    }
    let root = ItemRc::new_root(inner.component());
    visit(&root, label)
}

fn investigation_offline_evidence_compact_bounds(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let inv = window.global::<studio_app::Investigation>();
    inv.set_offline_status("Offline report loaded · SHA-256 unverified.".into());
    inv.set_can_relink_report(true);
    inv.set_result_relinking(true);
    inv.set_has_report_element(true);
    inv.set_has_report_finding(true);
    inv.set_has_report_sample(true);

    window.window().set_size(PhysicalSize::new(460, 540));
    window.invoke_show_investigation();
    let _ = pixels_sized(platform, window, 460, 540);
    let _ = pixels_sized(platform, window, 460, 540);

    for label in [
        "Relink…",
        "Stop check",
        "Element",
        "Finding",
        "Sample",
        "Close",
    ] {
        let (x0, x1, description) = find_control_bounds(window, label).unwrap_or_else(|| {
            unreachable!("DS11 OfflineEvidence control {label:?} must be visible at 460x540")
        });
        assert!(
            x0 >= 0.0 && x1 <= 460.0,
            "DS11 OfflineEvidence control {label:?} overflowed 460px width: x=[{x0}, {x1}]"
        );
        assert!(
            !description.trim().is_empty(),
            "DS11 OfflineEvidence control {label:?} must expose an accessible description"
        );
    }

    // Verify ReportPreview footer buttons expose accessible descriptions and fit 460x540.
    inv.set_preview_text("Investigation report preview".into());
    inv.set_html_fits(true);
    let _ = pixels_sized(platform, window, 460, 540);
    for label in ["Cancel", "Save Text…", "Save HTML…"] {
        let (x0, x1, description) = find_control_bounds(window, label).unwrap_or_else(|| {
            unreachable!("DS11 ReportPreview control {label:?} must be visible at 460x540")
        });
        assert!(
            x0 >= 0.0 && x1 <= 460.0,
            "DS11 ReportPreview control {label:?} overflowed 460px width: x=[{x0}, {x1}]"
        );
        assert!(
            !description.trim().is_empty(),
            "DS11 ReportPreview control {label:?} must expose an accessible description"
        );
    }

    inv.set_preview_text("".into());
    inv.set_offline_status("".into());
    inv.set_can_relink_report(false);
    inv.set_result_relinking(false);
    inv.set_has_report_element(false);
    inv.set_has_report_finding(false);
    inv.set_has_report_sample(false);
    press(window, Key::Escape);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    let _ = pixels(platform, window);
}

fn press_with_ctrl(window: &AppWindow, key: &str) {
    let ctrl: SharedString = Key::Control.into();
    let text: SharedString = key.into();
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: ctrl.clone() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: ctrl });
}

fn ds2_shell_shortcuts_appearance_drawers_and_file_drag(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    window.set_workspace(WorkspaceView::Encode);
    window.set_workspace_index(0);
    window.set_can_add(true);
    window.set_advanced_open(false);

    // Ensure keyboard focus sits inside the window so window-level FocusScope receives Ctrl shortcuts.
    press(window, Key::Tab);

    // Cmd/Ctrl+1/2/3 workspace shortcuts.
    let chosen_ws = Rc::new(RefCell::new(Vec::new()));
    window.on_workspace_chosen({
        let chosen_ws = chosen_ws.clone();
        move |i| chosen_ws.borrow_mut().push(i)
    });
    press_with_ctrl(window, "2");
    press_with_ctrl(window, "3");
    press_with_ctrl(window, "1");
    assert_eq!(
        &*chosen_ws.borrow(),
        &[1, 2, 0],
        "Ctrl+1/2/3 must request Analyze (1), Compare (2), and Encode (0) workspaces"
    );

    // Cmd/Ctrl+O open shortcut.
    let open_hits = Rc::new(Cell::new(0_usize));
    window.on_open_requested({
        let open_hits = open_hits.clone();
        move || open_hits.set(open_hits.get() + 1)
    });
    press_with_ctrl(window, "o");
    assert_eq!(
        open_hits.get(),
        1,
        "Ctrl+O must fire open_requested when can_add is true"
    );

    // Shortcuts must be blocked while a modal confirmation sheet is open.
    chosen_ws.borrow_mut().clear();
    window.invoke_show_sheet();
    press_with_ctrl(window, "2");
    press_with_ctrl(window, "o");
    assert!(
        chosen_ws.borrow().is_empty() && open_hits.get() == 1,
        "Ctrl+1/2/3 and Ctrl+O must be blocked while modal_open is true"
    );
    window.invoke_close_sheet();

    // Cmd/Ctrl+F focuses Encode Advanced search field when advanced_open is true.
    let queries = Rc::new(RefCell::new(Vec::new()));
    window.on_advanced_search({
        let queries = queries.clone();
        move |q| queries.borrow_mut().push(q.to_string())
    });
    window.set_advanced_open(true);
    let _ = pixels(platform, window);
    press(window, Key::Tab);
    press_with_ctrl(window, "f");
    press(window, "q");
    assert!(
        queries.borrow().iter().any(|q| q.contains('q')),
        "Ctrl+F in Encode Advanced must focus the search field so typing edits the query"
    );
    window.set_advanced_open(false);
    ds2_appearance_file_drag_and_about_scrim(platform, window, &chosen_ws);
}

fn ds2_appearance_file_drag_and_about_scrim(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    chosen_ws: &Rc<RefCell<Vec<i32>>>,
) {
    // Appearance mode cycling (System -> Light -> Dark -> System) updates the real
    // workspace background surface pixels (far from the top-right appearance icon).
    window.invoke_set_appearance(1);
    assert_eq!(window.get_appearance_mode(), 1);
    let light_frame = animate(platform, window);
    let bg_idx = 240 * SIZE.0 as usize + 24;
    assert_eq!(
        light_frame[bg_idx],
        Rgb8Pixel::new(0xF4, 0xF5, 0xF8),
        "Light appearance must paint Tokens.background (#F4F5F8) on the workspace canvas"
    );
    window.invoke_cycle_appearance();
    assert_eq!(window.get_appearance_mode(), 2);
    let dark_frame = animate(platform, window);
    assert_eq!(
        dark_frame[bg_idx],
        Rgb8Pixel::new(0x0D, 0x0E, 0x13),
        "Dark appearance must paint Tokens.background (#0D0E13) on the workspace canvas"
    );
    window.invoke_cycle_appearance();
    assert_eq!(window.get_appearance_mode(), 0);
    // Returning to System on an OS-dark desktop must resolve Tokens.dark via
    // Appearance.system_dark and follow live OS theme changes.
    window
        .global::<studio_app::Appearance>()
        .set_system_dark(true);
    let system_dark_frame = animate(platform, window);
    assert_eq!(
        system_dark_frame[bg_idx],
        Rgb8Pixel::new(0x0D, 0x0E, 0x13),
        "System appearance on an OS-dark desktop must paint dark Tokens.background (#0D0E13)"
    );
    window
        .global::<studio_app::Appearance>()
        .set_system_dark(false);
    let system_light_frame = animate(platform, window);
    assert_eq!(
        system_light_frame[bg_idx],
        Rgb8Pixel::new(0xF4, 0xF5, 0xF8),
        "System appearance must track live OS light-mode switches (#F4F5F8)"
    );
    window.invoke_set_appearance(1);

    // Live tokenized file-drag drop target state on empty Encode workspace.
    let empty_idle = animate(platform, window);
    window.set_file_drag_active(true);
    let empty_drag = animate(platform, window);
    assert!(
        empty_idle != empty_drag,
        "file_drag_active must visually highlight the Encode empty drop-target card"
    );
    window.set_file_drag_active(false);

    // About modal uses ModalScrim, sets overlay_open to block background shortcuts,
    // and dismisses cleanly on outside scrim click.
    chosen_ws.borrow_mut().clear();
    let before_about = animate(platform, window);
    window.invoke_show_about();
    assert!(
        window.get_overlay_open(),
        "About modal must set overlay_open so background shortcuts and drops are blocked"
    );
    press_with_ctrl(window, "2");
    assert!(
        chosen_ws.borrow().is_empty(),
        "Ctrl+2 must be blocked while About modal scrim is open"
    );
    let about_open = animate(platform, window);
    assert!(before_about != about_open, "About modal must render");
    click_at(window, 16.0, 340.0);
    assert!(
        !window.get_overlay_open(),
        "dismissing About via scrim click must clear overlay_open"
    );
    let after_scrim_click = animate(platform, window);
    assert!(
        after_scrim_click == before_about,
        "clicking outside About card on ModalScrim must dismiss About cleanly"
    );

    // Replacing About with Updates must clear the stale About flag so Escape clears overlay_open.
    window.invoke_show_about();
    window.invoke_show_updates();
    assert!(window.get_overlay_open());
    press(window, Key::Escape);
    assert!(
        !window.get_overlay_open(),
        "dismissing Updates after sibling replacement from About must clear overlay_open"
    );

    ds2_motion_freeze_determinism(platform, window);
}

fn ds2_motion_freeze_determinism(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let motion = window.global::<studio_app::Motion>();
    let was_frozen = motion.get_freeze();
    motion.set_freeze(true);
    let base_frame = pixels(platform, window);

    // About DialogCard renders visibly and immediately at final resting state
    // (frame 0 == post-animate, and two independent opens produce byte-identical frames).
    window.invoke_show_about();
    assert!(
        window.get_overlay_open(),
        "About DialogCard must report overlay_open under Motion.freeze=true"
    );
    let about_t0 = pixels(platform, window);
    assert_ne!(
        about_t0, base_frame,
        "About DialogCard must visibly render over the workspace under Motion.freeze=true"
    );
    let about_settled = animate(platform, window);
    assert_eq!(
        about_t0, about_settled,
        "DialogCard with Motion.freeze=true must settle on frame 0 with zero entrance drift"
    );
    press(window, Key::Escape);

    window.invoke_show_about();
    let about_pass2 = pixels(platform, window);
    assert_eq!(
        about_t0, about_pass2,
        "DialogCard with Motion.freeze=true must be 100% byte-identical across passes"
    );
    press(window, Key::Escape);

    // Jobs DrawerSheet renders visibly at final resting state and stays byte-identical.
    window.invoke_show_jobs();
    let jobs_t0 = pixels(platform, window);
    assert_ne!(
        jobs_t0, base_frame,
        "Jobs DrawerSheet must visibly render over the workspace under Motion.freeze=true"
    );
    let jobs_settled = animate(platform, window);
    assert_eq!(
        jobs_t0, jobs_settled,
        "DrawerSheet with Motion.freeze=true must settle on frame 0 with zero slide/opacity drift"
    );
    press(window, Key::Escape);

    window.invoke_show_jobs();
    let jobs_pass2 = pixels(platform, window);
    assert_eq!(
        jobs_t0, jobs_pass2,
        "DrawerSheet with Motion.freeze=true must be 100% byte-identical across passes"
    );
    press(window, Key::Escape);

    // Converting FileRow indeterminate progress bar renders in ViewMode::List and
    // stays completely frozen when Motion.freeze=true.
    let prev_mode = window.get_view_mode();
    let prev_rows = window.get_rows();
    window.set_view_mode(studio_app::ViewMode::List);
    window.set_rows(
        Rc::new(VecModel::from(vec![studio_app::QueueRow {
            name: "motion-check.mp4".into(),
            line: "1080p · 12 MB".into(),
            state: studio_app::RowState::Converting,
            state_text: "Converting…".into(),
            progress_known: false,
            progress: 0.0,
            ..studio_app::QueueRow::default()
        }]))
        .into(),
    );
    let bar_t0 = pixels(platform, window);
    assert_ne!(
        bar_t0, base_frame,
        "converting FileRow with frozen indeterminate progress must render visibly in ViewMode::List"
    );
    let bar_after = animate(platform, window);
    assert_eq!(
        bar_t0, bar_after,
        "indeterminate FileRow progress bar must remain byte-identical under Motion.freeze=true"
    );
    window.set_rows(prev_rows);
    window.set_view_mode(prev_mode);

    motion.set_freeze(was_frozen);
}

fn find_item_rect(
    window: &AppWindow,
    label: &str,
    in_popups: bool,
    role_filter: Option<AccessibleRole>,
) -> Option<(f32, f32, f32, f32)> {
    fn visit(
        item: &ItemRc,
        label: &str,
        role_filter: Option<AccessibleRole>,
    ) -> Option<(f32, f32, f32, f32)> {
        if !item.is_visible() {
            return None;
        }
        let label_matches = item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label);
        let role_matches = role_filter.is_none_or(|role| item.accessible_role() == role);
        if label_matches && role_matches {
            let rect = item.geometry();
            let start = item.map_to_native_window(rect.origin);
            let end = item.map_to_native_window(rect.max());
            if end.x > start.x && end.y > start.y {
                return Some((start.x, start.y, end.x, end.y));
            }
        }
        let mut child = item.first_child();
        while let Some(node) = child {
            if let Some(found) = visit(&node, label, role_filter) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }
    let inner = WindowInner::from_pub(window.window());
    if in_popups {
        for popup in inner.active_popups().iter() {
            let root = ItemRc::new_root(popup.component.clone());
            if let Some(rect) = visit(&root, label, role_filter) {
                return Some(rect);
            }
        }
        None
    } else {
        let root = ItemRc::new_root(inner.component());
        visit(&root, label, role_filter)
    }
}

fn analyze_file_drag_drop_target_feedback(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.window().set_size(PhysicalSize::new(1320, 840));
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.set_workspace(WorkspaceView::Analyze);
    let analysis = window.global::<studio_app::Analysis>();
    analysis.set_state(studio_app::AnalysisState::Empty);
    window.set_file_drag_active(false);

    // 1. Empty AnalyzeView state: drop highlight renders ONLY when file_drag_active && !modal_open.
    let empty_idle = pixels_sized(platform, window, 1320, 840);
    assert!(
        find_item_rect(window, "Release to analyze AV2 stream", false, None).is_none(),
        "AnalyzeView empty drop prompt must be hidden when file_drag_active=false"
    );

    window.set_file_drag_active(true);
    let empty_drag = pixels_sized(platform, window, 1320, 840);
    assert_ne!(empty_idle, empty_drag);
    assert!(
        find_item_rect(window, "Release to analyze AV2 stream", false, None).is_some(),
        "AnalyzeView empty StateCard must display drop prompt when file_drag_active=true"
    );

    // Modal open suppresses AnalyzeView empty drop highlight.
    window.invoke_show_sheet();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        find_item_rect(window, "Release to analyze AV2 stream", false, None).is_none(),
        "modal_open must suppress AnalyzeView empty drop highlight"
    );
    window.invoke_close_sheet();
    window.set_file_drag_active(false);
    assert_eq!(
        pixels_sized(platform, window, 1320, 840),
        empty_idle,
        "clearing file_drag_active must restore empty AnalyzeView pixels identically"
    );

    // 2. Open AnalyzeView state: full-pane drop overlay renders ONLY when file_drag_active && !modal_open.
    analysis.set_state(studio_app::AnalysisState::Open);
    analysis.set_task(0);
    let open_idle = pixels_sized(platform, window, 1320, 840);
    assert!(find_item_rect(window, "Drop to analyze AV2 stream", false, None).is_none());

    window.set_file_drag_active(true);
    let open_drag = pixels_sized(platform, window, 1320, 840);
    assert_ne!(open_idle, open_drag);
    assert!(
        find_item_rect(window, "Drop to analyze AV2 stream", false, None).is_some(),
        "open AnalyzeView must render drop overlay when file_drag_active=true"
    );
    assert!(
        find_item_rect(
            window,
            "Drop an .ivf or .obu file to open it in Analyze.",
            false,
            None,
        )
        .is_some()
    );

    window.invoke_show_sheet();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        find_item_rect(window, "Drop to analyze AV2 stream", false, None).is_none(),
        "modal_open must suppress open AnalyzeView drop overlay"
    );
    window.invoke_close_sheet();
    window.set_file_drag_active(false);
    assert_eq!(
        pixels_sized(platform, window, 1320, 840),
        open_idle,
        "clearing file_drag_active must restore open AnalyzeView pixels identically"
    );

    overlay_open_clears_file_drag_active(platform, window);

    analysis.set_state(studio_app::AnalysisState::Empty);
    window.set_workspace(WorkspaceView::Encode);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn overlay_open_clears_file_drag_active(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    window.set_file_drag_active(true);
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(find_item_rect(window, "Drop to analyze AV2 stream", false, None).is_some());
    window.invoke_show_about();
    slint::platform::update_timers_and_animations();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        !window.get_file_drag_active(),
        "opening About (overlay_open = true) must clear file_drag_active"
    );
    assert!(find_item_rect(window, "Drop to analyze AV2 stream", false, None).is_none());
    press(window, Key::Escape);
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(!window.get_file_drag_active());
    assert!(find_item_rect(window, "Drop to analyze AV2 stream", false, None).is_none());

    window.set_workspace(WorkspaceView::Compare);
    window.set_file_drag_active(true);
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        find_item_rect(
            window,
            "Release to load into Side A or stage reference",
            false,
            None,
        )
        .is_some()
    );
    window.invoke_show_about();
    slint::platform::update_timers_and_animations();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        !window.get_file_drag_active(),
        "overlay_open = true in CompareView must clear file_drag_active"
    );
    assert!(
        find_item_rect(
            window,
            "Release to load into Side A or stage reference",
            false,
            None,
        )
        .is_none()
    );
    press(window, Key::Escape);
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(!window.get_file_drag_active());
}

fn hover_rect_center(window: &AppWindow, rect: (f32, f32, f32, f32)) {
    let position =
        LogicalPosition::new(f32::midpoint(rect.0, rect.2), f32::midpoint(rect.1, rect.3));
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
}

fn diff_bounds(
    a: &[Rgb8Pixel],
    b: &[Rgb8Pixel],
    width: usize,
) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    let mut any = false;
    for (at, (pa, pb)) in a.iter().zip(b.iter()).enumerate() {
        if pa != pb {
            let x = at % width;
            let y = at / width;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            any = true;
        }
    }
    any.then_some((min_x, min_y, max_x, max_y))
}

#[allow(clippy::too_many_lines)]
fn delayed_non_focus_stealing_toolbar_tooltips(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    clock: &HeadlessClock,
) {
    let ts = window.global::<TooltipState>();
    let motion = window.global::<studio_app::Motion>();
    let prev_freeze = motion.get_freeze();
    motion.set_freeze(false);
    window.invoke_set_appearance(1);
    window.window().set_size(PhysicalSize::new(1320, 840));
    window.set_workspace(WorkspaceView::Analyze);

    let analysis = window.global::<studio_app::Analysis>();
    analysis.set_state(studio_app::AnalysisState::Open);
    analysis.set_task(0);
    analysis.set_documents(Rc::new(VecModel::from(vec![SharedString::from("clip.ivf")])).into());
    analysis.set_document_index(0);
    analysis.set_navigator_open(true);
    analysis.set_inspector_open(true);
    analysis.set_dock_open(true);
    window
        .global::<studio_app::FilmstripUi>()
        .set_available(true);
    let _ = pixels_sized(platform, window, 1320, 840);
    let _ = pixels_sized(platform, window, 1320, 840);

    // Focus the WorkspaceSwitch via Tab and keep a workspace callback to prove tooltips
    // never steal keyboard focus or insert a Tab stop.
    window.set_workspace_index(1);
    let chosen_ws = Rc::new(Cell::new(-1_i32));
    window.on_workspace_chosen({
        let chosen_ws = chosen_ws.clone();
        move |idx| chosen_ws.set(idx)
    });
    let mut focused_switch = false;
    for _ in 0..96 {
        press(window, Key::Tab);
        chosen_ws.set(-1);
        press(window, Key::LeftArrow);
        if chosen_ws.get() >= 0 {
            focused_switch = true;
            break;
        }
    }
    assert!(
        focused_switch,
        "could not focus WorkspaceSwitch for tooltip non-focus-stealing check"
    );

    clock.freeze();
    let tick = |ms: u64| {
        clock.advance(Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
    };
    let move_away = || {
        window.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(12.0, 820.0),
        });
    };

    // 1. All 5 opt-in toolbar buttons: <500ms does not show, >=500ms shows matching label,
    // and never steals keyboard focus.
    for label in [
        "Appearance: Light",
        "Navigator",
        "Inspector",
        "Dock",
        "Reset Layout",
    ] {
        move_away();
        ts.invoke_clear("".into());
        let rect = find_item_rect(window, label, false, Some(AccessibleRole::Button))
            .unwrap_or_else(|| unreachable!("expected visible toolbar IconButton {label:?}"));
        hover_rect_center(window, rect);
        assert!(
            ts.get_pending(),
            "{label}: hover must mark TooltipState.pending"
        );
        assert!(!ts.get_visible(), "{label}: tooltip must not show at 0ms");

        tick(400);
        assert!(
            !ts.get_visible(),
            "{label}: tooltip must stay hidden before 500ms (400ms elapsed)"
        );

        tick(150);
        assert!(
            ts.get_visible(),
            "{label}: tooltip must reveal at >=500ms (550ms elapsed)"
        );
        assert_eq!(ts.get_label().as_str(), label);

        // Keyboard focus must remain on WorkspaceSwitch while tooltip is visible.
        chosen_ws.set(-1);
        press(window, Key::LeftArrow);
        assert_eq!(
            chosen_ws.get(),
            0,
            "{label}: visible tooltip must NOT steal keyboard focus from WorkspaceSwitch"
        );
    }

    // 1b. Mutating Appearance mode while Appearance is hovered must still clear TooltipState
    // cleanly on hover-exit via its stable tooltip-id ("appearance").
    move_away();
    ts.invoke_clear("".into());
    let app_rect = find_item_rect(
        window,
        "Appearance: Light",
        false,
        Some(AccessibleRole::Button),
    )
    .unwrap_or_else(|| unreachable!("Appearance button"));
    hover_rect_center(window, app_rect);
    tick(550);
    assert!(ts.get_visible() && ts.get_label().as_str() == "Appearance: Light");
    window.invoke_set_appearance(2);
    let _ = pixels_sized(platform, window, 1320, 840);
    move_away();
    slint::platform::update_timers_and_animations();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        !ts.get_visible() && !ts.get_pending(),
        "hover-exit after Appearance label mutation must clear tooltip via stable tooltip-id"
    );
    window.invoke_set_appearance(1);
    let _ = pixels_sized(platform, window, 1320, 840);

    // 2. Adjacent ControlGroup transition (Navigator -> Inspector):
    // a) Moving from a visible Navigator tooltip (>=500ms) directly to Inspector hides the bubble
    // immediately (!TooltipState.visible and zero visible bubble pixels) until Inspector's 500ms expires.
    move_away();
    ts.invoke_clear("".into());
    tick(250);
    let toolbar_idle = pixels_sized(platform, window, 1320, 840);
    let nav_rect = find_item_rect(window, "Navigator", false, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("Navigator button"));
    let insp_rect = find_item_rect(window, "Inspector", false, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("Inspector button"));
    let toolbar_bottom = nav_rect.3.max(insp_rect.3) + 2.0;
    let has_bubble_pixels_below_toolbar = |frame: &[Rgb8Pixel]| -> bool {
        toolbar_idle
            .as_chunks::<1320>()
            .0
            .iter()
            .zip(frame.as_chunks::<1320>().0.iter())
            .enumerate()
            .any(|(y, (a, b))| {
                u16::try_from(y).is_ok_and(|py| f32::from(py) > toolbar_bottom) && a != b
            })
    };

    hover_rect_center(window, nav_rect);
    tick(550);
    assert!(ts.get_visible() && ts.get_label().as_str() == "Navigator");
    tick(250);
    let nav_bubble_frame = pixels_sized(platform, window, 1320, 840);
    assert!(
        has_bubble_pixels_below_toolbar(&nav_bubble_frame),
        "Navigator tooltip bubble must paint below toolbar once revealed"
    );

    hover_rect_center(window, insp_rect);
    tick(0);
    assert!(
        ts.get_pending() && !ts.get_visible() && ts.get_label().as_str() == "Inspector",
        "moving Navigator -> Inspector must hide visible tooltip immediately while Inspector pends"
    );
    let immediately_after_move = pixels_sized(platform, window, 1320, 840);
    assert!(
        !has_bubble_pixels_below_toolbar(&immediately_after_move),
        "TooltipOverlay bubble must show zero pixels immediately after moving to Inspector"
    );
    tick(250);
    let mid_delay_frame = pixels_sized(platform, window, 1320, 840);
    assert!(
        !ts.get_visible() && !has_bubble_pixels_below_toolbar(&mid_delay_frame),
        "Inspector tooltip must remain hidden with zero bubble pixels before 500ms (250ms elapsed)"
    );
    tick(300);
    assert!(
        ts.get_visible() && ts.get_label().as_str() == "Inspector",
        "Inspector tooltip must reveal after >=500ms on Inspector"
    );

    // b) Moving during pending delay (<500ms) restarts the 500ms timer from 0ms.
    move_away();
    ts.invoke_clear("".into());
    hover_rect_center(window, nav_rect);
    tick(350);
    assert!(!ts.get_visible());
    hover_rect_center(window, insp_rect);
    assert!(
        ts.get_pending() && !ts.get_visible(),
        "adjacent Inspector hover must stay pending after Navigator hover-exit"
    );
    assert_eq!(ts.get_label().as_str(), "Inspector");
    tick(250);
    assert!(
        !ts.get_visible(),
        "moving Navigator -> Inspector must restart the 500ms timer (250ms on Inspector, 600ms total)"
    );
    tick(300);
    assert!(
        ts.get_visible() && ts.get_label().as_str() == "Inspector",
        "Inspector tooltip must reveal after 550ms on Inspector"
    );

    // 3. Motion.freeze == true suppresses both active and new tooltips.
    motion.set_freeze(true);
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        !ts.get_visible(),
        "enabling Motion.freeze must clear currently visible tooltip"
    );
    move_away();
    hover_rect_center(window, nav_rect);
    tick(600);
    assert!(
        !ts.get_visible(),
        "Motion.freeze == true must suppress tooltips even after >=500ms hover"
    );
    motion.set_freeze(false);
    move_away();
    ts.invoke_clear("".into());

    // 4. Clicking, opening an overlay, and switching workspace each clear the tooltip.
    let dock_rect = find_item_rect(window, "Dock", false, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("Dock button"));
    hover_rect_center(window, dock_rect);
    tick(550);
    assert!(ts.get_visible());
    let dock_center = LogicalPosition::new(
        f32::midpoint(dock_rect.0, dock_rect.2),
        f32::midpoint(dock_rect.1, dock_rect.3),
    );
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: dock_center,
        button: PointerEventButton::Left,
    });
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: dock_center,
            button: PointerEventButton::Left,
        });
    assert!(
        !ts.get_visible() && !ts.get_pending(),
        "pressing/clicking toolbar IconButton must clear its tooltip"
    );

    move_away();
    hover_rect_center(window, nav_rect);
    tick(550);
    assert!(ts.get_visible());
    window.invoke_show_about();
    slint::platform::update_timers_and_animations();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        !ts.get_visible() && !ts.get_pending(),
        "opening an overlay (overlay-open = true) must clear tooltip"
    );
    press(window, Key::Escape);
    assert!(!window.get_overlay_open());

    // Opening a modal (validation-active / modal-open = true) while a tooltip is visible
    // must clear and suppress TooltipState.
    move_away();
    hover_rect_center(window, nav_rect);
    tick(550);
    assert!(ts.get_visible());
    window.set_validation_active(true);
    window.invoke_show_validation_setup();
    slint::platform::update_timers_and_animations();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        window.get_modal_open(),
        "show_validation_setup must set modal_open=true"
    );
    assert!(
        !ts.get_visible() && !ts.get_pending(),
        "opening modal (modal-open = true) must clear visible tooltip"
    );
    ts.invoke_request(
        "ModalSuppressed".into(),
        "Navigator".into(),
        "".into(),
        nav_rect.0,
        nav_rect.1,
        nav_rect.2 - nav_rect.0,
        nav_rect.3 - nav_rect.1,
    );
    tick(600);
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        !ts.get_visible(),
        "modal-open = true must keep TooltipState suppressed after >=500ms"
    );
    ts.invoke_clear("".into());
    window.invoke_close_validation_setup();
    window.set_validation_active(false);
    slint::platform::update_timers_and_animations();
    assert!(!window.get_modal_open());

    move_away();
    hover_rect_center(window, nav_rect);
    tick(550);
    assert!(ts.get_visible());
    window.set_workspace(WorkspaceView::Encode);
    slint::platform::update_timers_and_animations();
    let _ = pixels_sized(platform, window, 1320, 840);
    assert!(
        !ts.get_visible() && !ts.get_pending(),
        "switching workspace must clear tooltip"
    );

    // 5. PopupWindow close IconButtons (DrawerSheet, ExperimentPanel, DecisionsPanel) have
    // show-tooltip: false and must NOT trigger TooltipState on >=500ms hover.
    window.invoke_show_jobs();
    let _ = pixels_sized(platform, window, 1320, 840);
    let jobs_close = find_item_rect(window, "Close", true, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("Jobs DrawerSheet Close IconButton"));
    assert!(
        jobs_close.0 > 872.0,
        "find_item_rect must return native window coordinates for DrawerSheet Close, got {jobs_close:?}"
    );
    hover_rect_center(window, jobs_close);
    tick(600);
    assert!(
        !ts.get_pending() && !ts.get_visible(),
        "DrawerSheet close IconButton must have show-tooltip: false"
    );
    press(window, Key::Escape);

    let exp = window.global::<studio_app::Experiment>();
    exp.set_shown(true);
    let _ = pixels_sized(platform, window, 1320, 840);
    let exp_close = find_item_rect(window, "Close", true, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("ExperimentPanel Close IconButton"));
    hover_rect_center(window, exp_close);
    tick(600);
    assert!(
        !ts.get_pending() && !ts.get_visible(),
        "ExperimentPanel close IconButton must have show-tooltip: false"
    );
    exp.set_shown(false);

    let dec = window.global::<studio_app::EncoderDecisions>();
    dec.set_shown(true);
    let _ = pixels_sized(platform, window, 1320, 840);
    let dec_close = find_item_rect(window, "Close", true, Some(AccessibleRole::Button))
        .unwrap_or_else(|| unreachable!("DecisionsPanel Close IconButton"));
    hover_rect_center(window, dec_close);
    tick(600);
    assert!(
        !ts.get_pending() && !ts.get_visible(),
        "DecisionsPanel close IconButton must have show-tooltip: false"
    );
    dec.set_shown(false);
    let _ = pixels_sized(platform, window, 1320, 840);

    // 6. TooltipState.request with non-empty shortcut renders the shortcut keycap pill in
    // TooltipOverlay and clamps/flips cleanly near viewport edges.
    move_away();
    ts.invoke_clear("".into());
    window.set_workspace(WorkspaceView::Analyze);
    tick(250);
    let idle = pixels_sized(platform, window, 1320, 840);

    ts.invoke_request(
        "ShortcutTest".into(),
        "Navigator".into(),
        "".into(),
        900.0,
        48.0,
        28.0,
        26.0,
    );
    tick(0);
    tick(550);
    assert!(ts.get_visible());
    tick(250);
    let without_shortcut = pixels_sized(platform, window, 1320, 840);
    let without_box = diff_bounds(&idle, &without_shortcut, 1320)
        .unwrap_or_else(|| unreachable!("TooltipOverlay without shortcut must paint pixels"));

    ts.invoke_request(
        "ShortcutTest".into(),
        "Navigator".into(),
        "Ctrl+1".into(),
        900.0,
        48.0,
        28.0,
        26.0,
    );
    tick(0);
    assert!(ts.get_pending() && !ts.get_visible());
    tick(550);
    assert!(ts.get_visible());
    assert_eq!(ts.get_shortcut().as_str(), "Ctrl+1");
    tick(250);
    let with_shortcut = pixels_sized(platform, window, 1320, 840);
    assert_ne!(
        with_shortcut, without_shortcut,
        "TooltipOverlay with non-empty shortcut must render the shortcut keycap hint"
    );
    let with_box = diff_bounds(&idle, &with_shortcut, 1320)
        .unwrap_or_else(|| unreachable!("TooltipOverlay with shortcut must paint pixels"));
    assert!(
        (with_box.2 - with_box.0) > (without_box.2 - without_box.0),
        "shortcut keycap must widen TooltipOverlay bubble (without={without_box:?}, with={with_box:?})"
    );

    // Near bottom-right corner, TooltipOverlay clamps horizontally and flips above anchor.
    ts.invoke_request(
        "EdgeTest".into(),
        "Reset Layout".into(),
        "Ctrl+R".into(),
        1292.0,
        812.0,
        24.0,
        24.0,
    );
    tick(0);
    tick(550);
    tick(250);
    let edge_frame = pixels_sized(platform, window, 1320, 840);
    let edge_box = diff_bounds(&idle, &edge_frame, 1320)
        .unwrap_or_else(|| unreachable!("edge-flipped TooltipOverlay must paint pixels"));
    assert!(
        edge_box.2 < 1320 && edge_box.1 < 790 && edge_box.3 < 840,
        "TooltipOverlay near bottom-right must clamp inside width and flip above anchor, got {edge_box:?}"
    );

    ts.invoke_clear("".into());
    tick(250);
    clock.unfreeze();
    motion.set_freeze(prev_freeze);
    analysis.set_state(studio_app::AnalysisState::Empty);
    window
        .global::<studio_app::FilmstripUi>()
        .set_available(false);
    window.set_workspace(WorkspaceView::Encode);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

struct TempDataDir(PathBuf);

impl TempDataDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("studio-shell-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        Self(dir)
    }
}

impl Drop for TempDataDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open_headless_studio(data_dir: &Path) -> studio_app::Studio {
    let Opening::Owner(prepared) = studio_app::prepare(Ok(data_dir.to_path_buf())) else {
        unreachable!("temp data directory locked unexpectedly");
    };
    studio_app::build_with_engine(*prepared, Vec::new(), Err("no engine in shell test".into()))
        .unwrap_or_else(|e| unreachable!("build_with_engine failed: {e}"))
}

fn analyze_task_survives_restart() {
    use studio_app::analysis::AnalyzeTask::{Bitstream, Findings, Inspect, Statistics};

    let dir = TempDataDir::new("analyze-task");
    {
        let studio = open_headless_studio(&dir.0);
        let window = studio.window();
        window.invoke_workspace_chosen(1);
        window
            .global::<studio_app::TimelineUi>()
            .invoke_layout(true, true);
        let analysis = window.global::<studio_app::Analysis>();
        assert_eq!(analysis.get_task(), Statistics.as_index());
        analysis.invoke_choose_task(Inspect.as_index());
    }
    // The timeline stays expanded even when Inspect omits its default preferences.
    for (expected, next) in [
        (Inspect, Statistics),
        (Statistics, Bitstream),
        (Bitstream, Findings),
        (Findings, Inspect),
    ] {
        let studio = open_headless_studio(&dir.0);
        let window = studio.window();
        assert_eq!(window.get_workspace(), WorkspaceView::Analyze);
        assert!(window.global::<studio_app::TimelineUi>().get_expanded());
        let analysis = window.global::<studio_app::Analysis>();
        assert_eq!(analysis.get_task(), expected.as_index());
        analysis.invoke_choose_task(next.as_index());
    }
}

fn reduce_motion_mode_persists_and_controls_motion_freeze(platform: &MinimalSoftwareWindow) {
    let dir = TempDataDir::new("reduce-motion");

    // 1. Default mode is System (0); switching to On (1) forces Motion.freeze = true and persists.
    {
        let studio = open_headless_studio(&dir.0);
        let win = studio.window();
        assert_eq!(win.get_reduce_motion_mode(), 0);
        win.invoke_set_reduce_motion_mode(1);
        assert_eq!(win.get_reduce_motion_mode(), 1);
        assert!(
            win.global::<studio_app::Motion>().get_freeze(),
            "reduce-motion-mode=1 (On) must force Motion.freeze=true"
        );
    }

    // 2. Reload restores On (1) and Motion.freeze = true; switching to Off (2) sets Motion.freeze = false.
    {
        let studio = open_headless_studio(&dir.0);
        let win = studio.window();
        assert_eq!(
            win.get_reduce_motion_mode(),
            1,
            "Session persistence must restore reduce-motion-mode=1 (On) across reload"
        );
        assert!(
            win.global::<studio_app::Motion>().get_freeze(),
            "restored reduce-motion-mode=1 must apply Motion.freeze=true"
        );
        win.invoke_set_reduce_motion_mode(2);
        assert_eq!(win.get_reduce_motion_mode(), 2);
        assert!(
            !win.global::<studio_app::Motion>().get_freeze(),
            "reduce-motion-mode=2 (Off) must set Motion.freeze=false"
        );
    }

    // 3. Reload restores Off (2) and Motion.freeze = false; switching back to System (0) persists.
    {
        let studio = open_headless_studio(&dir.0);
        let win = studio.window();
        assert_eq!(
            win.get_reduce_motion_mode(),
            2,
            "Session persistence must restore reduce-motion-mode=2 (Off) across reload"
        );
        assert!(!win.global::<studio_app::Motion>().get_freeze());
        win.invoke_set_reduce_motion_mode(0);
        assert_eq!(win.get_reduce_motion_mode(), 0);
        #[cfg(target_os = "macos")]
        assert_eq!(
            win.global::<studio_app::Motion>().get_freeze(),
            studio_app::motion::detect_os_reduce_motion()
        );
    }

    // 4. Reload restores System (0).
    {
        let studio = open_headless_studio(&dir.0);
        assert_eq!(
            studio.window().get_reduce_motion_mode(),
            0,
            "Session persistence must restore reduce-motion-mode=0 (System) across reload"
        );
    }

    platform.set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn trace_pair_keyboard(
    platform: &MinimalSoftwareWindow,
    window: &studio_app::AppWindow,
    decisions: &studio_app::EncoderDecisions<'_>,
) {
    let moves = Rc::new(Cell::new(0));
    decisions.on_step_match({
        let moves = moves.clone();
        move |by| moves.set(moves.get() + by)
    });
    let sides = Rc::new(Cell::new(0));
    decisions.on_analyze_side({
        let sides = sides.clone();
        move |b| sides.set(sides.get() | if b { 2 } else { 1 })
    });
    decisions.set_paired(true);
    decisions.set_next_match(true);
    decisions.set_can_analyze_a(true);
    decisions.set_can_analyze_b(true);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    decisions.set_shown(true);
    let _ = pixels(platform, window);
    // The coding list gets focus first. Match navigation precedes it.
    press(window, Key::Backtab);
    press(window, Key::Return);
    for _ in 0..28 {
        press(window, Key::Tab);
        press(window, Key::Return);
        if !decisions.get_shown() {
            break;
        }
    }
    assert_eq!(moves.get(), 1);
    assert_eq!(sides.get(), 3);
    decisions.set_shown(false);
    decisions.set_paired(false);
    decisions.set_attached(false);
}
