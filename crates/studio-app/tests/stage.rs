// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The picture area with real keys and pointer events, in the real compiled
//! window: press and hold, the O key, Space, the arrows, Home and End, and
//! where Tab goes from it.
//!
//! Runs headless on Slint's software renderer, so it needs no display: one
//! test function, because a process has one Slint platform.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, Image, LogicalPosition, LogicalSize, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedPixelBuffer, SharedString, VecModel,
};
use studio_app::{
    Analysis, AnalysisState, AppWindow, NavStep, Notice, Palette, StageState, Tone, ViewMode,
    WorkspaceView,
};

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn key_down(window: &AppWindow, key: impl Into<SharedString>) {
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
}

fn key_up(window: &AppWindow, key: impl Into<SharedString>) {
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
}

fn press(window: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    key_down(window, text.clone());
    key_up(window, text);
}

fn pointer(window: &AppWindow, x: f32, y: f32, down: bool) {
    let position = LogicalPosition::new(x, y);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    window.window().dispatch_event(if down {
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

#[test]
fn the_picture_area_answers_hold_keys_and_tab() {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(platform.clone())))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window.window().set_size(LogicalSize::new(464.0, 680.0));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    let log = Rc::new(RefCell::new(Vec::<String>::new()));
    let record = |what: &'static str| {
        let log = log.clone();
        move || log.borrow_mut().push(what.to_owned())
    };
    let playback = window.global::<studio_app::Playback>();
    playback.on_compare({
        let log = log.clone();
        move |held| log.borrow_mut().push(format!("compare {held}"))
    });
    playback.on_step({
        let log = log.clone();
        move |delta| log.borrow_mut().push(format!("step {delta}"))
    });
    playback.on_seek({
        let log = log.clone();
        move |frame| log.borrow_mut().push(format!("seek {frame}"))
    });
    playback.on_end(record("end"));
    playback.on_play_pause(record("play"));
    playback.on_toggle_native(record("native"));
    let take = || std::mem::take(&mut *log.borrow_mut());

    // A converted file's result, with stepping and compare offered.
    window.set_view_mode(ViewMode::Single);
    playback.set_state(StageState::Picture);
    playback.set_badge("AV2 result".into());
    playback.set_transport(true);
    playback.set_navigable(true);
    playback.set_can_play(true);
    playback.set_can_compare(true);
    playback.set_can_native(true);
    playback.set_frames(300);
    playback.set_frame_text("43 / 300".into());
    playback.set_frame_room("00 / 000".into());

    // The picture is the first thing in the card (the in-window menu bar,
    // when there is one, sits above it); 150 px down is inside it either way.
    let (x, y) = (232.0, 150.0);
    pointer(&window, x, y, true);
    assert_eq!(
        take(),
        ["compare true"],
        "press and hold shows the original"
    );
    pointer(&window, x, y, false);
    assert_eq!(take(), ["compare false"], "release returns");

    // The click focused the picture: its keys work.
    key_down(&window, "o");
    assert_eq!(take(), ["compare true"], "holding O shows the original");
    key_up(&window, "o");
    assert_eq!(take(), ["compare false"]);
    press(&window, " ");
    press(&window, Key::LeftArrow);
    press(&window, Key::RightArrow);
    press(&window, Key::Home);
    press(&window, Key::End);
    assert_eq!(take(), ["play", "step -1", "step 1", "seek 0", "end"]);

    // Losing focus while O is held lets go of the original.
    playback.set_comparing(true);
    press(&window, Key::Tab);
    assert_eq!(take(), ["compare false"]);
    playback.set_comparing(false);
    // Tab skips the step buttons (the picture's arrows do the same) and
    // lands on Play; Enter plays.
    press(&window, Key::Return);
    assert_eq!(take(), ["play"], "Tab from the picture reaches Play");
    // Then the scrubber: Right steps one frame from the position.
    playback.set_position(42.0);
    press(&window, Key::Tab);
    press(&window, Key::RightArrow);
    press(&window, Key::PageDown);
    assert_eq!(take(), ["seek 43", "seek 72"]);
    // Then actual pixels.
    press(&window, Key::Tab);
    press(&window, " ");
    assert_eq!(take(), ["native"]);

    // Nothing to compare or step (a source still loading): keys and holds
    // do nothing.
    playback.set_can_compare(false);
    playback.set_navigable(false);
    pointer(&window, x, y, true);
    pointer(&window, x, y, false);
    key_down(&window, "o");
    key_up(&window, "o");
    press(&window, " ");
    press(&window, Key::LeftArrow);
    assert_eq!(take(), [] as [String; 0]);

    presses_at_the_page_end_keep_the_page(&window, &platform, &take);
    sample_hits_use_the_painted_physical_rectangle(&window, &platform);
    an_output_byte_link_moves_keyboard_focus(&window);
}

const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);

fn pixels(window: &AppWindow, platform: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    let size = window.window().size();
    window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, size.width as usize);
    });
    buffer
}

fn animate(window: &AppWindow, platform: &MinimalSoftwareWindow) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        slint::platform::update_timers_and_animations();
        let _ = pixels(window, platform);
        if !window.window().has_active_animations() {
            return;
        }
        assert!(Instant::now() < deadline, "the animations did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn ring(window: &AppWindow, platform: &MinimalSoftwareWindow) -> (usize, usize, usize, usize) {
    let width = window.window().size().width as usize;
    let spots: Vec<(usize, usize)> = pixels(window, platform)
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == RING)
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

/// Scrolls the Encode page until the bottom edge of the window cuts the
/// focused control, moves focus away, clicks the visible top slice, and
/// checks that the page stayed still while the control took keyboard focus.
fn click_cut_at_page_end(
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
    (x, depth): (usize, usize),
    key: Key,
) {
    for stop in [Key::Backtab, Key::Tab] {
        animate(window, platform);
        press(window, stop);
    }
    animate(window, platform);
    let full = ring(window, platform);
    let at = |v: usize| i32::try_from(v).unwrap_or(i32::MAX);
    let height = at(window.window().size().height as usize);
    let point = at(full.1) + 3 + at(depth);
    let native = window.window();
    let wheel = |delta: i32| {
        #[allow(clippy::cast_precision_loss)]
        native.dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new((full.0 + 8) as f32, 300.0),
            delta_x: 0.0,
            delta_y: delta as f32,
        });
    };
    wheel((height - 10) - point);
    let cut = ring(window, platform);
    let moved = at(cut.1) - at(full.1);
    let y = point + moved;
    assert!(
        (cut.0, cut.2) == (full.0, full.2)
            && at(cut.1) < y
            && y < at(cut.3)
            && at(cut.3) < at(full.3) + moved,
        "the page does not cut the control: {full:?} moved by {moved} is {cut:?}"
    );
    wheel(-moved);
    press(window, Key::Backtab);
    animate(window, platform);
    wheel(moved);
    animate(window, platform);
    #[allow(clippy::cast_precision_loss)]
    let (px, py) = ((full.0 + 3 + x) as f32, y as f32);
    pointer(window, px, py, true);
    pointer(window, px, py, false);
    animate(window, platform);
    press(window, key);
    assert_eq!(ring(window, platform), cut, "the page scrolled");
}

/// Notices above the playback card make the Encode page taller than the
/// window. Pressing the picture or scrubber while the bottom edge cuts it
/// focuses the control without scrolling the page (#223).
fn presses_at_the_page_end_keep_the_page(
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
    take: &impl Fn() -> Vec<String>,
) {
    window
        .global::<Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    let playback = window.global::<studio_app::Playback>();
    playback.set_can_compare(false);
    playback.set_navigable(true);
    playback.set_can_play(true);
    playback.set_position(42.0);
    let notice = Notice {
        text: "Kept the converted output of a file that was not published.".into(),
        tone: Tone::Warning,
    };
    window.set_notices(Rc::new(VecModel::from(vec![notice; 32])).into());
    animate(window, platform);

    // Tab until the picture stage answers RightArrow with "step 1".
    let _ = take();
    let mut found_stage = false;
    for _ in 0..24 {
        press(window, Key::Tab);
        animate(window, platform);
        press(window, Key::RightArrow);
        if take().iter().any(|item| item == "step 1") {
            found_stage = true;
            break;
        }
    }
    assert!(found_stage, "could not Tab to Stage");
    click_cut_at_page_end(window, platform, (40, 20), Key::RightArrow);
    assert_eq!(take(), ["step 1"]);

    // Tab past Play to Scrubber (RightArrow logs "seek 43").
    let mut found_scrubber = false;
    for _ in 0..8 {
        press(window, Key::Tab);
        animate(window, platform);
        press(window, Key::RightArrow);
        if take().iter().any(|item| item == "seek 43") {
            found_scrubber = true;
            break;
        }
    }
    assert!(found_scrubber, "could not Tab to Scrubber");
    click_cut_at_page_end(window, platform, (40, 5), Key::RightArrow);
    let log = take();
    assert!(
        log.iter().any(|item| item == "seek 43"),
        "expected scrubber seek after click + RightArrow, got {log:?}"
    );

    window.set_notices(Rc::new(VecModel::<Notice>::default()).into());
    animate(window, platform);
}

fn an_output_byte_link_moves_keyboard_focus(window: &AppWindow) {
    window.set_workspace(WorkspaceView::Analyze);
    window.window().set_size(LogicalSize::new(800.0, 680.0));
    let analysis = window.global::<Analysis>();
    analysis.set_state(AnalysisState::Open);
    analysis.set_can_playback(true);
    analysis.set_bytes_shown(false);
    let playback = window.global::<studio_app::Playback>();
    playback.set_state(StageState::Picture);
    playback.set_navigable(true);
    playback.set_output_unit("byte 0x20".into());
    let link = Rc::new(RefCell::new(None));
    playback.on_show_bytes({
        let weak = window.as_weak();
        let link = link.clone();
        move |index| {
            *link.borrow_mut() = Some(index);
            if let Some(window) = weak.upgrade() {
                window.global::<Analysis>().set_bytes_shown(true);
            }
        }
    });
    let cursor_move = Rc::new(RefCell::new(None));
    analysis.on_cursor({
        let cursor_move = cursor_move.clone();
        move |step| *cursor_move.borrow_mut() = Some(step)
    });

    // Start on the picture. Tab to the temporal unit link and open its bytes.
    pointer(window, 400.0, 160.0, true);
    pointer(window, 400.0, 160.0, false);
    for _ in 0..16 {
        press(window, Key::Tab);
        press(window, Key::Return);
        if link.borrow().is_some() {
            break;
        }
        // Return also closes the group that holds the link.
        window
            .global::<studio_app::PictureFacts>()
            .set_file_open(true);
    }
    assert_eq!(*link.borrow(), Some(0));
    assert!(analysis.get_bytes_shown());
    press(window, Key::RightArrow);
    assert_eq!(*cursor_move.borrow(), Some(NavStep::Right));
}

fn sample_hits_use_the_painted_physical_rectangle(
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
) {
    window.set_workspace(WorkspaceView::Analyze);
    let analysis = window.global::<Analysis>();
    analysis.set_state(AnalysisState::Open);
    analysis.set_can_playback(true);
    let playback = window.global::<studio_app::Playback>();
    playback.set_state(StageState::Picture);
    playback.set_navigable(true);
    let pixels = [17_u8, 85, 131].repeat(64);
    playback.set_image(Image::from_rgb8(
        SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&pixels, 8, 8),
    ));
    playback.set_magnification(4);
    playback.set_can_sample(true);
    let pick = Rc::new(RefCell::new(None));
    playback.on_pick_sample({
        let pick = pick.clone();
        move |x, y, width, height| *pick.borrow_mut() = Some((x, y, width, height))
    });
    let overlay = window.global::<studio_app::BlockOverlay>();
    let overlay_pick = Rc::new(RefCell::new(None));
    overlay.on_pick({
        let overlay_pick = overlay_pick.clone();
        move |x, y, width, height| *overlay_pick.borrow_mut() = Some((x, y, width, height))
    });
    for scale in [1_u16, 2] {
        let width = 800 * scale;
        let height = 680 * scale;
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: f32::from(scale),
            });
        window
            .window()
            .set_size(PhysicalSize::new(u32::from(width), u32::from(height)));
        let width = usize::from(width);
        let mut pixels = vec![Rgb8Pixel::default(); width * usize::from(height)];
        window.window().request_redraw();
        platform.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width);
        });
        let origin = pixels
            .iter()
            .position(|p| (p.r, p.g, p.b) == (17, 85, 131))
            .unwrap_or_else(|| unreachable!("The zoomed picture was not drawn at {scale}x."));
        let to_logical =
            |at: usize| (f32::from(u16::try_from(at).unwrap_or(0)) + 0.5) / f32::from(scale);
        let x = to_logical(origin % width + 7);
        let y = to_logical(origin / width + 5);
        pointer(window, x, y, true);
        pointer(window, x, y, false);
        assert_eq!(
            pick.borrow_mut().take(),
            Some((7, 5, 32, 32)),
            "at {scale}x"
        );
        overlay.set_mode(1);
        overlay.set_can_pick(true);
        pointer(window, x, y, true);
        pointer(window, x, y, false);
        assert_eq!(overlay_pick.borrow_mut().take(), Some((7, 5, 32, 32)));
        assert_eq!(*pick.borrow(), None);
        overlay.set_mode(0);
        overlay.set_can_pick(false);
    }
    window
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.window().set_size(LogicalSize::new(800.0, 680.0));
    let read = Rc::new(RefCell::new(None));
    playback.on_read_sample({
        let read = read.clone();
        move |x, y| *read.borrow_mut() = Some((x, y))
    });
    playback.set_sample_x("7".into());
    playback.set_sample_y("5".into());
    for _ in 0..12 {
        press(window, Key::Tab);
        press(window, Key::Return);
        if read.borrow().is_some() {
            break;
        }
    }
    assert_eq!(*read.borrow(), Some(("7".into(), "5".into())));
    playback.set_can_sample(false);
}
