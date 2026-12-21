// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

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
pub(super) fn delayed_non_focus_stealing_toolbar_tooltips(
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
