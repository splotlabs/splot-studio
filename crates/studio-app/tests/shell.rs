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

#[path = "shell/dialogs.rs"]
mod dialogs;
#[path = "shell/jobs.rs"]
mod jobs;
#[path = "shell/tooltips.rs"]
mod tooltips;
#[path = "shell/transients.rs"]
mod transients;
#[path = "shell/viewer.rs"]
mod viewer;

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
use studio_app::{AppWindow, Opening, RowState, StageState, TooltipState, WorkspaceView};
use studio_domain::job::{
    ChromaLayout, FailureCode, JobReport, Omissions, Progress, Rational, SourceColor, SourceFacts,
    SourceFingerprint, SourceReader, Stage, WirePath,
};
use studio_domain::protocol::{Capabilities, Event, MediaTool, MediaToolOrigin, OptionsIdentity};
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

    /// The cursor does not blink, so two pictures of one state are equal.
    fn cursor_flash_cycle(&self) -> Duration {
        Duration::ZERO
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

/// The number of pixels that differ and their box (left, top, right, bottom),
/// or `None` when the pictures are equal.
fn changed(
    a: &[Rgb8Pixel],
    b: &[Rgb8Pixel],
    width: u32,
) -> Option<(usize, (usize, usize, usize, usize))> {
    let width = width as usize;
    let at: Vec<_> = (0..a.len().max(b.len()))
        .filter(|&i| a.get(i) != b.get(i))
        .map(|i| (i % width, i / width))
        .collect();
    let columns = at.iter().map(|p| p.0);
    let left = columns.clone().min()?;
    Some((
        at.len(),
        (left, at.first()?.1, columns.max()?, at.last()?.1),
    ))
}

/// Runs the animations of the window, a smooth scroll among them, to their
/// end, and returns the last frame.
fn animate(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let size = window.window().size();
    loop {
        slint::platform::update_timers_and_animations();
        let frame = pixels_sized(platform, window, size.width, size.height);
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

    dialogs::update_controls_use_the_keyboard(&window);
    transients::transients_dismiss_on_escape_and_restore_invoker(&platform, &window);
    dialogs::modal_mutual_exclusion_scrim_blocking_and_update_guard(&platform, &window);
    dialogs::setup_dialogs_safe_cancel_focus_and_confirm_first_parity(&platform, &window);
    dialogs::modal_invokers_restore_focus_across_invocation_paths(&platform, &window);
    jobs::jobs_panel_keys(&platform, &window);
    bookmark_notes_at_the_scroll_boundary(&window);
    investigation_cli_result_starts_at_top_with_notes_focus(&platform, &window);
    investigation_offline_evidence_compact_bounds(&platform, &window);
    ds2_shell_shortcuts_appearance_drawers_and_file_drag(&platform, &window);
    decisions_panel_compact_layout_and_cmd_c_copy(&platform, &window, &clipboard);
    a_copy_keeps_the_exact_text(&window, &clipboard);
    probe_refusals_disable_convert(&window);
    live_progress_keeps_focus_and_dark_contrast(&platform, &window);
    add_and_remove_files(&platform, &window);
    analyze_file_drag_drop_target_feedback(&platform, &window);
    tooltips::delayed_non_focus_stealing_toolbar_tooltips(&platform, &window, &clock);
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
    viewer::analyze_fit_and_actual_pixels(platform, window);
    viewer::analyze_dropdowns(platform, window);
    viewer::scroll_thumbnails(platform, window);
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
        FailureCode::UnsupportedSource,
        &studio_domain::samples::Refusal::Depth(12).to_string(),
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
    assert!(
        window
            .get_source_facts()
            .iter()
            .any(|row| row.label == "Encode" && row.value == "Sample format accepted")
    );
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

    let clicks = Rc::new(RefCell::new(Vec::new()));
    window.on_remove_requested({
        let clicks = clicks.clone();
        move |row| clicks.borrow_mut().push(format!("remove {row}"))
    });
    window.on_open_requested({
        let clicks = clicks.clone();
        move || clicks.borrow_mut().push("add".into())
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

    verify_compact_above_the_fold_stops(platform, window, phys_w, phys_h, &clicks);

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
    clicks: &RefCell<Vec<String>>,
) {
    // Check 7 deterministic above-the-fold controls in order across Light and Dark:
    // 0: WorkspaceSwitch, 1: Investigation, 2: Jobs, 3: Experiment,
    // 4: SourcePane Remove (paired with the 116-char long path), 5: Add Video…,
    // 6: Quality Segmented.
    // All 7 stay comfortably above the bottom fold of narrow-scroll across macOS and Linux.
    for (scheme, ring_color) in [
        (slint::language::ColorScheme::Light, RING),
        (slint::language::ColorScheme::Dark, DARK_RING),
    ] {
        window
            .global::<studio_app::Palette>()
            .set_color_scheme(scheme);
        let mut exp_bottom = 0_usize;
        for stop in 0..7_usize {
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
                    "stop 4 must be SourcePane Remove below chrome-bar: remove={ring_box:?} exp_bottom={exp_bottom}"
                );
                // Confirm elided long-path text visibly renders left of Remove inside the SourcePane card.
                let card_bg = frame[ring_box.1 * phys_w as usize + 40];
                let title_left = 48_usize;
                let title_right = ring_box.0.saturating_sub(12);
                assert!(
                    title_right > title_left + 120,
                    "long-path title area left of Remove was squeezed too narrow: {title_left}..{title_right}"
                );
                let high_contrast_text_pixels = (ring_box.1..=ring_box.3)
                    .flat_map(|y| (title_left..title_right).map(move |x| (x, y)))
                    .filter(|&(x, y)| {
                        contrast_ratio(frame[y * phys_w as usize + x], card_bg) >= 4.5
                    })
                    .count();
                assert!(
                    high_contrast_text_pixels >= 40,
                    "expected visible long-path text pixels beside Remove at compact 460x540 1.5x DPI ({scheme:?}), found {high_contrast_text_pixels}"
                );
            }
            // Both actions next to the long path work from the keyboard.
            if let Some(wanted) = [(4, "remove 0"), (5, "add")]
                .iter()
                .find_map(|(at, wanted)| (*at == stop).then_some(*wanted))
            {
                press(window, Key::Return);
                assert_eq!(clicks.take(), [wanted], "{scheme:?}, stop {stop}");
            }
        }
        // Step back to WorkspaceSwitch so the next appearance starts from the exact same control.
        for _ in 0..6 {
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
    files_open_in_the_workspace_that_reads_them();
}

/// Also where the text looks like markup.
fn a_copy_keeps_the_exact_text(window: &AppWindow, clipboard: &RefCell<String>) {
    let exact = "# *a* _b_ `c` [l](u) <b> &amp; \\ {x}\n\n  - 1.\tβ\n> q  \n";
    window.invoke_copy_text(exact.into());
    assert_eq!(*clipboard.borrow(), exact);
}

fn files_open_in_the_workspace_that_reads_them() {
    use studio_app::WorkspaceView::{Analyze, Encode};

    for (files, expected) in [
        (vec!["clip.y4m"], Encode),
        (vec!["clip.ivf"], Analyze),
        (vec!["clip.y4m", "CLIP.OBU"], Analyze),
    ] {
        let studio = studio_app::build_with_engine(
            studio_app::Prepared {
                instance: None,
                journal: None,
                startup: studio_app::state::Startup::default(),
            },
            files.iter().map(Into::into).collect(),
            Err("No engine for this test.".into()),
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(studio.window().get_workspace(), expected, "{files:?}");
    }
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
    // On a later page the controls name the place in the whole list.
    inv.set_bookmark_first(100);
    inv.set_bookmark_after(47);
    let page = Rc::new(Cell::new(None));
    inv.on_bookmark_page({
        let page = page.clone();
        move |at| page.set(Some(at))
    });
    window.invoke_show_investigation();
    press(window, Key::Tab); // Add Bookmark
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(page.take(), Some(99), "previous page");
    press(window, Key::Tab);
    press(window, Key::Return);
    assert_eq!(page.take(), Some(103), "next page");
    press(window, Key::Tab);
    press(window, "x");
    assert_eq!(edited.take(), Some(100));
    press(window, Key::Escape);
    inv.set_bookmark_first(0);
    inv.set_bookmark_after(0);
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
    assert_eq!(
        changed(&after_up, &initial, SIZE.0),
        None,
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
    assert_eq!(
        changed(&reopened, &initial, SIZE.0),
        None,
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
    decisions.set_codings(one_decision("Frame 0 · Key", "QP 32"));
    decisions.set_superblocks(one_decision("SB 0 (0,0)", "2 events"));
    decisions.set_events(one_decision("Committed SPLIT", "RD 1420"));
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

fn one_decision(label: &str, detail: &str) -> studio_app::DecisionRows {
    let row = studio_app::DecisionRow {
        label: label.into(),
        detail: detail.into(),
    };
    studio_app::DecisionRows {
        total: 1,
        position: "Row 1 of 1".into(),
        rows: Rc::new(VecModel::from(vec![row])).into(),
        ..Default::default()
    }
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
    let explanation = "Trace schema 3\nOutput: clip.ivf · Frame 0 · SB (0,0) · Partition SPLIT";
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

fn report_parts_start_at_their_top(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let inv = window.global::<studio_app::Investigation>();
    // Each part of a long report starts at its first line.
    let show = |name: &str| {
        let lines: Vec<_> = (0..500).map(|line| format!("{name} {line}\n")).collect();
        inv.set_preview_text(lines.concat().into());
        animate(platform, window);
        pixels_sized(platform, window, 460, 540)
    };
    inv.set_preview_first(500);
    inv.set_preview_shown(500);
    inv.set_preview_after(7);
    let scroll = |delta_y| {
        window
            .window()
            .dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(230.0, 300.0),
                delta_x: 0.0,
                delta_y,
            });
    };
    // The pointer shows the scrollbar in each picture.
    scroll(0.0);
    let second = show("second");
    let first = show("first");
    scroll(-400.0);
    let _ = pixels_sized(platform, window, 460, 540);
    assert!(
        first != pixels_sized(platform, window, 460, 540),
        "the text scrolls"
    );
    assert_eq!(
        changed(&second, &show("second"), 460),
        None,
        "a new part starts at its top"
    );
    for label in ["Previous lines", "Next lines"] {
        let (x0, x1, _) = find_control_bounds(window, label)
            .unwrap_or_else(|| unreachable!("{label} must be visible at 460x540"));
        assert!(x0 >= 0.0 && x1 <= 460.0, "{label}");
    }
    inv.set_preview_first(0);
    inv.set_preview_shown(0);
    inv.set_preview_after(0);
}

fn long_notes_follow_the_cursor(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let inv = window.global::<studio_app::Investigation>();
    // The last line of long notes stays in view while the user types.
    let notes = inv.get_notes();
    inv.set_notes("".into());
    window.invoke_show_investigation();
    for _ in 0..30 {
        press(window, Key::Return);
    }
    let _ = pixels_sized(platform, window, 460, 540);
    let before = pixels_sized(platform, window, 460, 540);
    press(window, "MMMM");
    let _ = pixels_sized(platform, window, 460, 540);
    assert!(inv.get_notes().ends_with("MMMM"));
    assert!(
        before != pixels_sized(platform, window, 460, 540),
        "the typed text is in view"
    );
    inv.set_notes(notes);
    press(window, Key::Escape);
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
    inv.set_has_report_scope(true);

    window.window().set_size(PhysicalSize::new(460, 540));
    window.invoke_show_investigation();
    let _ = pixels_sized(platform, window, 460, 540);
    let _ = pixels_sized(platform, window, 460, 540);

    for label in [
        "Relink…",
        "Stop check",
        "Element",
        "Finding",
        "Repeat Scopes",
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

    report_parts_start_at_their_top(platform, window);
    inv.set_preview_text("".into());
    inv.set_offline_status("".into());
    inv.set_can_relink_report(false);
    inv.set_result_relinking(false);
    inv.set_has_report_element(false);
    inv.set_has_report_finding(false);
    inv.set_has_report_sample(false);
    inv.set_has_report_scope(false);
    press(window, Key::Escape);
    long_notes_follow_the_cursor(platform, window);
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

fn add_and_remove_files(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    compact_long_path_and_nondefault_dpi(platform, window);
    ended_rows_offer_remove(platform, window);
    add_video_stays_in_view(platform, window);
}

/// In a low window the picture leaves room for the file card and Add Video….
fn add_video_stays_in_view(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let playback = window.global::<studio_app::Playback>();
    let before = (
        window.get_view_mode(),
        window.get_omission_summary(),
        playback.get_state(),
    );
    window.set_view_mode(studio_app::ViewMode::Single);
    window.set_omission_summary(
        "Video only — 2 audio tracks will not be included. "
            .repeat(2)
            .into(),
    );
    playback.set_state(StageState::Picture);
    window.window().set_size(PhysicalSize::new(1216, 624));
    animate(platform, window);
    let (_, top, _, bottom) =
        find_item_rect(window, "Add Video…", false, Some(AccessibleRole::Button))
            .unwrap_or_else(|| unreachable!("no Add Video…"));
    assert!(top > 300.0 && bottom <= 608.0, "{top}..{bottom}");
    window.set_view_mode(before.0);
    window.set_omission_summary(before.1);
    playback.set_state(before.2);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

/// A file that ended keeps its own action and can leave the list with a click.
fn ended_rows_offer_remove(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let row = |state, action: &str| studio_app::QueueRow {
        name: "clip.mp4".into(),
        state,
        action: action.into(),
        ..studio_app::QueueRow::default()
    };
    let events = Rc::new(RefCell::new(Vec::new()));
    window.on_remove_requested({
        let events = events.clone();
        move |i| events.borrow_mut().push(("remove", i))
    });
    window.on_row_action({
        let events = events.clone();
        move |i| events.borrow_mut().push(("action", i))
    });
    let before = (window.get_view_mode(), window.get_rows());
    window.set_view_mode(studio_app::ViewMode::List);
    for (state, action) in [
        (RowState::Done, "Show in Folder"),
        (RowState::Failed, "Retry"),
        (RowState::Cancelled, "Retry"),
        (RowState::Interrupted, "Retry"),
    ] {
        window.set_rows(Rc::new(VecModel::from(vec![row(state, action)])).into());
        animate(platform, window);
        for label in [action, "Remove"] {
            let (left, top, right, bottom) =
                find_item_rect(window, label, false, Some(AccessibleRole::Button))
                    .unwrap_or_else(|| unreachable!("{state:?} has no {label}"));
            click_at(
                window,
                f32::midpoint(left, right),
                f32::midpoint(top, bottom),
            );
        }
        assert_eq!(events.take(), [("action", 0), ("remove", 0)], "{state:?}");
    }
    // A file that converts can only be cancelled.
    window.set_rows(Rc::new(VecModel::from(vec![row(RowState::Converting, "Cancel")])).into());
    animate(platform, window);
    assert_eq!(
        find_item_rect(window, "Remove", false, Some(AccessibleRole::Button)),
        None
    );
    window.set_view_mode(before.0);
    window.set_rows(before.1);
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
