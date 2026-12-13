// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Keyboard cancellation in the compiled Coding Tools pane.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use slint::platform::Key;
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};
use studio_app::state::{AppState, Intent};
use studio_app::workspace::Workspace;

mod window;
use window::press;

const SIZE: (u32, u32) = (900, 680);

#[test]
fn coding_tools_accept_keyboard_cancellation() {
    use studio_app::analysis::{Input, StatisticsInput};

    let platform = window::headless();
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window
        .global::<studio_app::Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.window().set_size(PhysicalSize::new(SIZE.0, SIZE.1));
    window.show().unwrap_or_else(|e| unreachable!("{e}"));
    let mut state = AppState::default();
    state.apply(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );
    studio_app::render(&window, &state, Instant::now());
    let actions = Rc::new(RefCell::new(Vec::new()));
    studio_app::bind_analysis(&window, {
        let actions = actions.clone();
        move |input| {
            if let Input::Statistics(action) = input {
                actions.borrow_mut().push(action);
            }
        }
    });
    let analysis = window.global::<studio_app::Analysis>();
    analysis.set_state(studio_app::AnalysisState::Open);
    analysis.set_task(2);
    window
        .global::<studio_app::TimelineUi>()
        .set_available(true);
    let ui = window.global::<studio_app::StatisticsUi>();
    ui.set_shown(true);
    ui.set_available(true);
    ui.set_busy(true);
    ui.set_can_cancel(true);
    ui.set_first("0".into());
    ui.set_status("Read 1 of 32 coded frames".into());
    for _ in 0..40 {
        press(&window, Key::Tab);
        press(&window, Key::Return);
        if actions.borrow().contains(&StatisticsInput::Cancel) {
            break;
        }
    }
    assert_eq!(
        actions.borrow().as_slice(),
        [StatisticsInput::Toggle, StatisticsInput::Cancel]
    );
    slint::platform::update_timers_and_animations();
    window.window().request_redraw();
    let mut frame = vec![Rgb8Pixel::default(); (SIZE.0 * SIZE.1) as usize];
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut frame, SIZE.0 as usize);
    });
    assert!(frame.contains(&Rgb8Pixel::new(0x0B, 0x72, 0xA8)));
    ui.set_can_cancel(false);
    actions.borrow_mut().clear();
    press(&window, Key::Return);
    assert!(actions.borrow().is_empty());

    // Even a single hit must be reachable after a page refusal.
    ui.set_busy(false);
    ui.set_retained(1);
    ui.set_status("Select Retry to read the matches.".into());
    for _ in 0..40 {
        press(&window, Key::Tab);
        press(&window, Key::Return);
        if actions.borrow().contains(&StatisticsInput::Select(0)) {
            break;
        }
    }
    assert!(actions.borrow().contains(&StatisticsInput::Select(0)));
}
