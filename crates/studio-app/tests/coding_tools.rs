// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Keyboard navigation, compact `460×540` layout bounds, long match detail
//! wrapping, and accessible descriptions in the compiled Coding Tools pane.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use slint::platform::Key;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::private_unstable_api::re_exports::{AccessibleStringProperty, ItemRc, WindowInner};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel, VecModel};
use studio_app::analysis::{Input, InspectDetail, StatisticsInput};
use studio_app::state::{AppState, Intent};
use studio_app::workspace::Workspace;
use studio_app::{AppWindow, HitRow, StatisticsUi, TimelineBar, TimelineRow, TimelineUi};

mod window;
use window::press;

const SIZE: (u32, u32) = (900, 680);
const COMPACT: (u32, u32) = (460, 540);
const COMPACT_WIDTH: f32 = 460.0;
const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);

fn render_pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    let size = window.window().size();
    let width = size.width as usize;
    let mut frame = vec![Rgb8Pixel::default(); width * size.height as usize];
    slint::platform::update_timers_and_animations();
    window.window().request_redraw();
    platform.draw_if_needed(|renderer| {
        renderer.render(&mut frame, width);
    });
    frame
}

fn ring_box(buf: &[Rgb8Pixel], width: usize) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0_usize;
    let mut max_y = 0_usize;
    let mut count = 0_usize;
    for (at, px) in buf.iter().enumerate() {
        if *px == RING {
            let x = at % width;
            let y = at / width;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            count += 1;
        }
    }
    (count >= 12).then_some((min_x, min_y, max_x, max_y))
}

fn ring_right_edge_unclipped(
    buf: &[Rgb8Pixel],
    width: usize,
    ring: (usize, usize, usize, usize),
) -> bool {
    let height = ring.3.saturating_sub(ring.1);
    if height < 12 || ring.2 + 2 >= width {
        return false;
    }
    let y0 = ring.1 + 4;
    let y1 = ring.3.saturating_sub(4);
    let right_col_hits = (y0..=y1)
        .filter(|&y| buf[y * width + ring.2] == RING || buf[y * width + ring.2 - 1] == RING)
        .count();
    let total = y1.saturating_sub(y0) + 1;
    right_col_hits * 4 >= total * 3
}

struct ControlInfo {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    description: String,
}

fn find_control(window: &AppWindow, label: &str) -> Option<ControlInfo> {
    fn visit(item: &ItemRc, label: &str) -> Option<ControlInfo> {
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
                return Some(ControlInfo {
                    x0: start.x,
                    y0: start.y,
                    x1: end.x,
                    y1: end.y,
                    description,
                });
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
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    visit(&root, label)
}

fn assert_within_compact(window: &AppWindow, label: &str) -> ControlInfo {
    let info = find_control(window, label)
        .unwrap_or_else(|| unreachable!("expected visible control {label:?} at 460x540"));
    assert!(
        info.x0 >= 0.0 && info.x1 <= COMPACT_WIDTH,
        "control {label:?} clipped horizontally at 460x540: x=[{}, {}]",
        info.x0,
        info.x1
    );
    info
}

fn check_compact_busy_cancel_state(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    actions: &Rc<RefCell<Vec<StatisticsInput>>>,
) {
    window
        .window()
        .set_size(PhysicalSize::new(COMPACT.0, COMPACT.1));
    let ui = window.global::<StatisticsUi>();

    ui.set_busy(true);
    ui.set_can_cancel(true);
    ui.set_can_save(true);
    ui.set_progress(0.25);
    ui.set_status("Read 1,250 of 5,000 coded frames".into());
    ui.set_retained(0);
    ui.set_frame("".into());
    ui.set_bytes("".into());
    ui.set_usage("".into());
    ui.set_costs("".into());
    ui.set_matches("".into());
    ui.set_hits(Rc::new(VecModel::<HitRow>::default()).into());
    let _ = render_pixels(platform, window);
    let _ = render_pixels(platform, window);

    for label in [
        "Match coding tool",
        "Coded frames",
        "Block costs",
        "Coded frames read",
    ] {
        let _ = assert_within_compact(window, label);
    }
    let cancel = assert_within_compact(window, "Stop");
    assert!(
        !cancel.description.trim().is_empty(),
        "Cancel button must expose a non-empty accessible description"
    );

    actions.borrow_mut().clear();
    let mut reached_cancel = false;
    for _ in 0..40 {
        press(window, Key::Tab);
        let buf = render_pixels(platform, window);
        let before = actions.borrow().len();
        press(window, Key::Return);
        if actions.borrow().len() > before
            && actions.borrow().last() == Some(&StatisticsInput::Cancel)
        {
            let ring = ring_box(&buf, COMPACT.0 as usize)
                .unwrap_or_else(|| unreachable!("Cancel must draw a FocusRing at 460x540"));
            assert!(
                ring_right_edge_unclipped(&buf, COMPACT.0 as usize, ring),
                "Cancel FocusRing clipped at 460x540: {ring:?}"
            );
            reached_cancel = true;
            break;
        }
    }
    assert!(
        reached_cancel,
        "Cancel button must be reachable by keyboard at 460x540"
    );
}

fn check_compact_results_and_wrapping(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let ui = window.global::<StatisticsUi>();
    let long_spaced = "Coded 31 · output 31 · byte 12345678 · Shared 128×128 at 1920, 1080 · Q 214 · about 987,654,321 bits across an extended coding-tool replay of the complete stream".to_owned();
    let long_unspaced = format!("Coded 32 · token_{}", "0123456789abcdef".repeat(6));
    ui.set_busy(false);
    ui.set_can_cancel(false);
    ui.set_can_run(true);
    ui.set_can_resume(true);
    ui.set_retained(3);
    ui.set_selected(1);
    ui.set_picture(true);
    ui.set_frame("Hit 2 · Coded 32 · output 32 · byte 207 · Shared 64×16 at 0, 0".into());
    ui.set_status("".into());
    ui.set_result(
        "Stopped after 1,250 of 5,000 coded frames. Select Continue to read the rest. Default · Partial · Adaptive MVD."
            .into(),
    );
    ui.set_hits(
        Rc::new(VecModel::from(vec![
            HitRow {
                index: 5,
                label: "Hit 1".into(),
                detail: long_spaced.clone().into(),
            },
            HitRow {
                index: 1,
                label: "Hit 2".into(),
                detail: long_unspaced.clone().into(),
            },
        ]))
        .into(),
    );
    let _ = render_pixels(platform, window);
    let _ = render_pixels(platform, window);

    for label in [
        "Match coding tool",
        "Coded frames",
        "Block costs",
        "Continue",
        "Run Again",
        "Save JSON…",
        "Previous",
        "Next",
        "Timeline",
        "Block",
        "Symbols",
        "Hit 1",
        "Hit 2",
    ] {
        let info = assert_within_compact(window, label);
        if !matches!(label, "Match coding tool" | "Coded frames" | "Block costs") {
            assert!(
                !info.description.trim().is_empty(),
                "button {label:?} must expose a non-empty accessible description"
            );
        }
    }

    for detail in [&long_spaced, &long_unspaced] {
        let info = assert_within_compact(window, detail);
        let height = info.y1 - info.y0;
        assert!(
            height > 28.0,
            "long hit.detail should wrap onto multiple lines at 460x540 (height={height}px, x=[{}, {}])",
            info.x0,
            info.x1
        );
    }
    for hit_btn in ["Hit 1", "Hit 2"] {
        let info = assert_within_compact(window, hit_btn);
        let height = info.y1 - info.y0;
        assert!(
            height <= 34.0,
            "{hit_btn} button should keep compact height beside wrapped detail, got {height}px"
        );
    }

    ui.set_frame("".into());
    let _ = render_pixels(platform, window);
    let retry = assert_within_compact(window, "Retry");
    assert!(
        !retry.description.trim().is_empty(),
        "Retry button must expose a non-empty accessible description"
    );
}

fn check_compact_keyboard_reachability(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    actions: &Rc<RefCell<Vec<StatisticsInput>>>,
    saves: &Rc<RefCell<usize>>,
) {
    let ui = window.global::<StatisticsUi>();
    ui.set_frame("Hit 2 · Coded 32 · output 32 · byte 207 · Shared 64×16 at 0, 0".into());
    let _ = render_pixels(platform, window);
    actions.borrow_mut().clear();
    *saves.borrow_mut() = 0;

    let mut reached = [false; 9];
    let names = [
        "Continue",
        "Run Again",
        "Save JSON…",
        "Previous",
        "Next",
        "Timeline",
        "Block",
        "Symbols",
        "Hit 1",
    ];

    for _ in 0..56 {
        press(window, Key::Tab);
        let buf = render_pixels(platform, window);
        let before_actions = actions.borrow().len();
        let before_saves = *saves.borrow();
        press(window, Key::Return);
        let slot = if *saves.borrow() > before_saves {
            Some(2)
        } else if actions.borrow().len() > before_actions {
            match actions.borrow().last().copied() {
                Some(StatisticsInput::Continue) => Some(0),
                Some(StatisticsInput::Configure(..)) => Some(1),
                Some(StatisticsInput::Select(0)) => Some(3),
                Some(StatisticsInput::Select(2)) => Some(4),
                Some(StatisticsInput::Timeline) => Some(5),
                Some(StatisticsInput::Inspect(InspectDetail::Summary)) => Some(6),
                Some(StatisticsInput::Inspect(InspectDetail::Entropy)) => Some(7),
                Some(StatisticsInput::Select(5)) => Some(8),
                _ => None,
            }
        } else {
            None
        };
        if let Some(i) = slot {
            let name = names[i];
            let ring = ring_box(&buf, COMPACT.0 as usize)
                .unwrap_or_else(|| unreachable!("{name} must draw FocusRing"));
            assert!(
                ring_right_edge_unclipped(&buf, COMPACT.0 as usize, ring),
                "{name} FocusRing clipped at 460x540: {ring:?}"
            );
            reached[i] = true;
            if reached.iter().all(|&ok| ok) {
                break;
            }
        }
    }

    for (ok, name) in reached.into_iter().zip(names) {
        assert!(ok, "{name} must be keyboard-reachable at 460x540");
    }
}

fn check_compact_layout_wrapping_keyboard_and_descriptions(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    actions: &Rc<RefCell<Vec<StatisticsInput>>>,
    saves: &Rc<RefCell<usize>>,
) {
    check_compact_busy_cancel_state(platform, window, actions);
    check_compact_results_and_wrapping(platform, window);
    check_compact_keyboard_reachability(platform, window, actions, saves);
}

/// The indexes of the table rows that exist.
fn rows_made(window: &AppWindow) -> Vec<i32> {
    fn visit(item: &ItemRc, rows: &mut Vec<i32>) {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        let index = label.as_deref().and_then(|label| {
            let (index, _) = label.strip_prefix("Picture ")?.split_once('.')?;
            index.parse::<i32>().ok()
        });
        rows.extend(index);
        let mut child = item.first_child();
        while let Some(node) = child {
            visit(&node, rows);
            child = node.next_sibling();
        }
    }
    let mut rows = Vec::new();
    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    visit(&root, &mut rows);
    rows
}

/// The graph asks for a bar for each picture that fits, and the table makes
/// only the rows in view.
fn check_long_timeline(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let room = Rc::new(Cell::new(0));
    studio_app::bind_analysis(window, {
        let room = room.clone();
        move |input| {
            if let Input::TimelineBars(bars) = input {
                room.set(bars);
            }
        }
    });
    window.global::<StatisticsUi>().set_shown(false);
    window.window().set_size(PhysicalSize::new(1600, 1000));
    let ui = window.global::<TimelineUi>();
    ui.set_built(true);
    ui.set_show_table(true);
    ui.set_page_id("long".into());
    ui.set_bars(Rc::new(VecModel::from(vec![TimelineBar::default(); 300])).into());
    ui.set_rows(
        Rc::new(VecModel::from_iter((0..5_000).map(|index| TimelineRow {
            label: format!("Picture {index}").into(),
            ..TimelineRow::default()
        })))
        .into(),
    );
    let _ = render_pixels(platform, window);
    let _ = render_pixels(platform, window);
    assert!(room.get() > 300, "the graph has room for {}", room.get());

    let rows = rows_made(window);
    assert!(rows.starts_with(&[0, 1]) && rows.len() < 100, "{rows:?}");
    ui.set_selected_row(4_321);
    let _ = render_pixels(platform, window);
    let _ = render_pixels(platform, window);
    let rows = rows_made(window);
    assert!(rows.contains(&4_321) && rows.len() < 100, "{rows:?}");
}

#[test]
fn coding_tools_accept_keyboard_cancellation() {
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
    let saves = Rc::new(RefCell::new(0_usize));
    window.global::<StatisticsUi>().on_save({
        let saves = saves.clone();
        move || *saves.borrow_mut() += 1
    });
    let analysis = window.global::<studio_app::Analysis>();
    analysis.set_state(studio_app::AnalysisState::Open);
    analysis.set_task(2);
    window
        .global::<studio_app::TimelineUi>()
        .set_available(true);
    let ui = window.global::<StatisticsUi>();
    ui.set_shown(true);
    ui.set_busy(true);
    ui.set_can_cancel(true);
    ui.set_status("Read 1 of 5,000 coded frames".into());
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
    let frame = render_pixels(&platform, &window);
    assert!(frame.contains(&RING));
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

    check_compact_layout_wrapping_keyboard_and_descriptions(&platform, &window, &actions, &saves);
    check_long_timeline(&platform, &window);
}
