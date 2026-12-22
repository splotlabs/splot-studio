// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

pub(super) fn analyze_fit_and_actual_pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) {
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
    check_scopes(platform, window);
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

    assert_eq!(
        drag(a, LogicalPosition::new(2000., 1200.), false),
        Some([50, 30, 291, 117])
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

pub(super) fn analyze_dropdowns(platform: &MinimalSoftwareWindow, window: &AppWindow) {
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

pub(super) fn scroll_thumbnails(platform: &MinimalSoftwareWindow, window: &AppWindow) {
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

fn check_scopes(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let weak = window.as_weak();
    window
        .global::<studio_app::Analysis>()
        .on_choose_inspect_detail(move |index| {
            if let Some(window) = weak.upgrade() {
                window
                    .global::<studio_app::Analysis>()
                    .set_inspect_detail(index);
            }
        });
    let ui = window.global::<studio_app::Scopes>();
    ui.set_columns(1280);
    ui.set_rows(720);
    ui.set_available(true);
    let measured = Rc::new(Cell::new(false));
    let flag = Rc::clone(&measured);
    ui.on_measure(move |x, y, w, h| {
        assert_eq!(
            (x.as_str(), y.as_str(), w.as_str(), h.as_str()),
            ("0", "0", "1280", "720")
        );
        flag.set(true);
    });
    let click = |label: &str| {
        let size = window.window().size();
        pixels_sized(platform, window, size.width, size.height);
        let (x, y, right, bottom) =
            find_item_rect(window, label, false, Some(AccessibleRole::Button))
                .unwrap_or_else(|| unreachable!("Missing {label}"));
        click_at(window, x.midpoint(right), y.midpoint(bottom));
    };
    click("Scopes");
    assert_eq!(
        window.global::<studio_app::Analysis>().get_inspect_detail(),
        8
    );
    click("Measure");
    assert!(measured.get());
    ui.set_running(true);
    let cancelled = Rc::new(Cell::new(false));
    let flag = Rc::clone(&cancelled);
    ui.on_cancel(move || flag.set(true));
    click("Cancel");
    assert!(cancelled.get());
    ui.set_running(false);
    click("Summary");
    assert_eq!(
        window.global::<studio_app::Analysis>().get_inspect_detail(),
        0
    );
    ui.set_available(false);
}
