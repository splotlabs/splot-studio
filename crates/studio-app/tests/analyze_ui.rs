// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Fast headless UI regression checks for DS09 Analyze (`DS01-008` `>= 180px`
//! compact picture stage visibility, dock splitter synchronization, bounded
//! long notices, `DS01-014` `Cmd+C` copy across `Inspector`, `EvidenceList`,
//! and `SymbolTable`, pointer/keyboard evidence return focus restoration, and
//! live UI responsiveness during real in-flight `studio-engine` Analyze and
//! decode work).

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, Image, LogicalPosition, Model, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedPixelBuffer, SharedString, VecModel,
};
use studio_app::analysis::{BlockOverlayInput, Input as AnalysisInput};
use studio_app::engine::ENGINE_NAME;
use studio_app::preview::{
    Dirty as PreviewDirty, FilmstripInput, Input as PreviewInput, StageState as PreviewStageState,
};
use studio_app::session::Session;
use studio_app::state::{AppState, Intent};
use studio_app::workspace::Workspace;
use studio_app::{
    Activity, Analysis, AnalysisState, AppWindow, BlockOverlay, EntropyTableRow, EntropyView,
    EvidenceRow, FilmstripCellState, FilmstripItem, FilmstripUi, NavStep, Palette, Playback,
    Property, ReferenceLinkRow, References, StageState, TimelineUi, WorkspaceView,
};
use studio_domain::preview::{PictureBox, PictureView};

const TIMED_10BIT: &[u8] = include_bytes!(
    "../../studio-engine/tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"
);
const DENSE_8BIT: &[u8] =
    include_bytes!("../../studio-engine/tests/inspect/fixtures/syn-gdf-xtile-lr-512x256-q190.ivf");

const RING: Rgb8Pixel = Rgb8Pixel::new(0x0B, 0x72, 0xA8);

struct Headless(Rc<MinimalSoftwareWindow>, Rc<RefCell<String>>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            text.clone_into(&mut self.1.borrow_mut());
        }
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

fn click(window: &AppWindow, x: usize, y: usize) {
    let x = f32::from(u16::try_from(x).unwrap_or_else(|e| unreachable!("{e}")));
    let y = f32::from(u16::try_from(y).unwrap_or_else(|e| unreachable!("{e}")));
    click_at(window, LogicalPosition::new(x, y));
}

fn click_at(window: &AppWindow, position: LogicalPosition) {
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

fn chord(window: &AppWindow, modifier: Key, key: &str) {
    let modifier_text: SharedString = modifier.into();
    let key_text: SharedString = key.into();
    window.window().dispatch_event(WindowEvent::KeyPressed {
        text: modifier_text.clone(),
    });
    window.window().dispatch_event(WindowEvent::KeyPressed {
        text: key_text.clone(),
    });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: key_text });
    window.window().dispatch_event(WindowEvent::KeyReleased {
        text: modifier_text,
    });
}

fn pixels(platform: &MinimalSoftwareWindow, window: &AppWindow) -> Vec<Rgb8Pixel> {
    let size = window.window().size();
    let width = size.width as usize;
    let mut buf = vec![Rgb8Pixel::default(); width * size.height as usize];
    window.window().request_redraw();
    assert!(platform.draw_if_needed(|renderer| {
        renderer.render(&mut buf, width);
    }));
    buf
}

fn ring_box(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) -> Option<(usize, usize, usize, usize)> {
    let width = window.window().size().width as usize;
    let spots: Vec<(usize, usize)> = pixels(platform, window)
        .into_iter()
        .enumerate()
        .filter(|(_, p)| *p == RING)
        .map(|(at, _)| (at % width, at / width))
        .collect();
    Some((
        spots.iter().map(|s| s.0).min()?,
        spots.iter().map(|s| s.1).min()?,
        spots.iter().map(|s| s.0).max()?,
        spots.iter().map(|s| s.1).max()?,
    ))
}

fn render_once(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let _ = pixels(platform, window);
}

fn sample_picture() -> Image {
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(64, 36);
    for px in buf.make_mut_slice() {
        *px = Rgb8Pixel::new(0x48, 0x62, 0x7A);
    }
    Image::from_rgb8(buf)
}

fn sample_filmstrip() -> Vec<FilmstripItem> {
    (0..4)
        .map(|ordinal| FilmstripItem {
            ordinal,
            label: format!("#{}", ordinal + 1).into(),
            time_text: format!("0:00.{:02}", ordinal * 4).into(),
            rap: ordinal == 0,
            redisplay: false,
            committed: ordinal == 0,
            pending: false,
            state: FilmstripCellState::Picture,
            image: sample_picture(),
            accessible: format!("Frame {}", ordinal + 1).into(),
        })
        .collect()
}

fn setup_open_inspect(window: &AppWindow) -> Rc<RefCell<usize>> {
    window.set_workspace(WorkspaceView::Analyze);
    let analysis = window.global::<Analysis>();
    analysis.set_state(AnalysisState::Open);
    analysis.set_task(0);
    analysis.set_documents(Rc::new(VecModel::from(vec![SharedString::from("clip.ivf")])).into());
    analysis.set_document_index(0);
    analysis.set_summary_line("IVF · 4 outputs · 64×36".into());
    analysis.set_outcome_line("Every byte belongs to a parsed element.".into());
    analysis.set_can_playback(true);
    analysis.set_dock_open(true);
    analysis.set_dock_height(188);
    analysis.set_notice(SharedString::default());

    let playback = window.global::<Playback>();
    playback.set_state(StageState::Picture);
    playback.set_image(sample_picture());
    playback.set_transport(true);
    playback.set_frames(4);
    playback.set_navigable(true);

    let filmstrip = window.global::<FilmstripUi>();
    filmstrip.set_available(true);
    filmstrip.set_total(4);
    filmstrip.set_first_visible(0);
    filmstrip.set_following(true);
    filmstrip.set_status("Outputs 1–4 of 4".into());
    filmstrip.set_items(Rc::new(VecModel::from(sample_filmstrip())).into());

    let selection_events = Rc::new(RefCell::new(0_usize));
    filmstrip.on_pick({
        let count = selection_events.clone();
        move |_| *count.borrow_mut() += 1
    });
    filmstrip.on_step({
        let count = selection_events.clone();
        move |_| *count.borrow_mut() += 1
    });
    filmstrip.on_jump({
        let count = selection_events.clone();
        move |_| *count.borrow_mut() += 1
    });

    let timeline = window.global::<TimelineUi>();
    timeline.set_available(true);
    timeline.set_built(true);
    selection_events
}

fn check_compact_inspect_stage_and_resize_stability(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let selection_events = setup_open_inspect(window);
    let analysis = window.global::<Analysis>();

    // DS01-008 + DESIGN.md: 460x540 Analyze Inspect preserves >= 180px live stage.
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    let compact_stage_h = window.get_stage_px_height();
    assert!(
        compact_stage_h >= 180,
        "DS01-008: 460x540 Analyze Inspect picture stage must stay >= 180px, got {compact_stage_h}px"
    );

    // A long Analysis.notice in compact Inspect stays single-line and keeps >= 180px stage.
    let long_notice = format!(
        "“0x{}…” is not a byte of this file. Type 0 to 899 or 0x0 to 0x383.",
        "F".repeat(300)
    );
    analysis.set_notice(long_notice.into());
    render_once(platform, window);
    render_once(platform, window);
    let notice_stage_h = window.get_stage_px_height();
    assert!(
        notice_stage_h >= 180,
        "460x540 Analyze Inspect with long InlineNotice must stay >= 180px, got {notice_stage_h}px"
    );
    analysis.set_notice(SharedString::default());

    // Resizing 460x540 -> 1320x840 -> 460x540 expands cleanly and never changes frame selection.
    window.window().set_size(PhysicalSize::new(1320, 840));
    render_once(platform, window);
    render_once(platform, window);
    assert!(
        window.get_stage_px_height() >= 360,
        "1320x840 Analyze Inspect stage should expand, got {}px",
        window.get_stage_px_height()
    );

    check_playback_repaint(platform, window);
    check_playback_keeps_the_layout(platform, window);
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    assert!(
        window.get_stage_px_height() >= 180,
        "returning to 460x540 must preserve >= 180px stage, got {}px",
        window.get_stage_px_height()
    );
    assert_eq!(
        *selection_events.borrow(),
        0,
        "resizing Analyze Inspect must not silently change the selected frame"
    );
}

// What changes with each played picture must not reach the layout of the panes.
// Slint does not compare: it would draw each cached pane again for each picture.
fn check_playback_keeps_the_layout(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    use slint::private_unstable_api::re_exports::{
        AccessibleStringProperty, ItemRc, PropertyTracker, WindowInner,
    };

    fn find(item: &ItemRc, label: &str) -> Option<ItemRc> {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|found| found.starts_with(label))
        {
            return Some(item.clone());
        }
        let mut child = item.first_child();
        while let Some(at) = child {
            if let Some(found) = find(&at, label) {
                return Some(found);
            }
            child = at.next_sibling();
        }
        None
    }

    let playback = window.global::<Playback>();
    let strip = window.global::<FilmstripUi>();
    playback.set_playing(true);
    let show = |at: u8| {
        playback.set_position(f32::from(at));
        playback.set_frame_text(format!("Output {} / 4", at + 1).into());
        playback.set_output_number(format!("{}", at + 1).into());
        playback.set_time_text(format!("0:00.0{}", at * 4).into());
        playback.set_frame_room("Output 0 / 0".into());
        playback.set_number_room("0".into());
        playback.set_time_room("0:00.00".into());
        strip.set_status(format!("Output {} of 4", at + 1).into());
        let items = strip.get_items();
        for (row, mut item) in items.iter().enumerate() {
            item.committed = row == usize::from(at);
            items.set_row_data(row, item);
        }
    };
    show(0);
    render_once(platform, window);
    render_once(platform, window);

    let root = ItemRc::new_root(WindowInner::from_pub(window.window()).component());
    let labels = [
        "Document",
        "Contextual inspector",
        "Picture surface",
        "Frame order",
    ];
    let panes = labels.map(|label| {
        let item = find(&root, label).unwrap_or_else(|| unreachable!("no {label}"));
        let layout = Box::pin(PropertyTracker::<false>::default());
        layout.as_ref().evaluate_as_dependency_root(|| {
            item.map_to_window(item.geometry().origin);
        });
        assert!(!layout.is_dirty());
        (label, layout)
    });
    show(1);
    for (label, layout) in &panes {
        assert!(!layout.is_dirty(), "a new picture moves {label}");
    }
    playback.set_playing(false);
    show(0);
}

// A new picture and new byte offsets must not resize the stage or leave
// stale pixels while the neighboring panes are cached.
fn check_playback_repaint(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let playback = window.global::<Playback>();
    playback.set_playing(true);
    playback.set_output_unit("byte 0x10".into());
    let first = pixels(platform, window);
    let extent = (window.get_stage_px_width(), window.get_stage_px_height());
    let color = Rgb8Pixel::new(0x20, 0xA0, 0x50);
    let mut next = SharedPixelBuffer::new(64, 36);
    next.make_mut_slice().fill(color);
    playback.set_image(Image::from_rgb8(next));
    playback.set_output_unit("byte 0x1234".into());
    let second = pixels(platform, window);
    assert!(!first.contains(&color));
    assert!(second.contains(&color));
    assert_eq!(
        extent,
        (window.get_stage_px_width(), window.get_stage_px_height())
    );
    playback.set_playing(false);
    playback.set_output_unit(SharedString::default());
    playback.set_image(sample_picture());
}

fn check_dock_splitter_sync_in_short_wide_viewport(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let analysis = window.global::<Analysis>();
    analysis.set_dock_height(188);
    let resize_deltas = Rc::new(RefCell::new(Vec::<i32>::new()));
    analysis.on_resize_dock({
        let weak = window.as_weak();
        let log = resize_deltas.clone();
        move |delta| {
            log.borrow_mut().push(delta);
            if let Some(w) = weak.upgrade() {
                let a = w.global::<Analysis>();
                let next = (a.get_dock_height() + delta).clamp(120, 280);
                a.set_dock_height(next);
            }
        }
    });

    // At 960x540 (wide + short), dock-max clamps below stored 188px (~159px).
    // UpArrow at the cap must not mutate stored height; DownArrow must lower it immediately.
    window.window().set_size(PhysicalSize::new(960, 540));
    render_once(platform, window);
    let mut hit_splitter = false;
    for _ in 0..48 {
        press(window, Key::Tab);
        render_once(platform, window);
        let before = analysis.get_dock_height();
        press(window, Key::UpArrow);
        assert_eq!(
            analysis.get_dock_height(),
            before,
            "UpArrow at short-viewport dock cap must not mutate stored dock_height"
        );
        press(window, Key::DownArrow);
        if !resize_deltas.borrow().is_empty() {
            hit_splitter = true;
            assert!(
                analysis.get_dock_height() < 159 && analysis.get_dock_height() >= 120,
                "first DownArrow on clamped splitter must visibly shrink dock_height below cap, got {}",
                analysis.get_dock_height()
            );
            break;
        }
    }
    assert!(
        hit_splitter,
        "Tab navigation must reach HorizontalSplitter in 960x540 Inspect view"
    );
    analysis.set_dock_height(188);
}

fn tab_until_copy(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    clipboard: &Rc<RefCell<String>>,
    modifier: Key,
    expected: &str,
    context: &str,
) {
    clipboard.borrow_mut().clear();
    render_once(platform, window);
    for _ in 0..48 {
        press(window, Key::Tab);
        render_once(platform, window);
        chord(window, modifier, "c");
        if clipboard.borrow().as_str() == expected {
            return;
        }
    }
    unreachable!(
        "{context} did not copy {expected:?} via {modifier:?}+C; last clipboard={:?}",
        clipboard.borrow().as_str()
    );
}

fn check_cmd_c_copy_across_analyze_tables(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    clipboard: &Rc<RefCell<String>>,
) {
    window.window().set_size(PhysicalSize::new(1320, 840));
    let analysis = window.global::<Analysis>();
    analysis.set_state(AnalysisState::Open);

    // 1. Inspector (Bitstream -> Properties)
    analysis.set_task(1);
    analysis.set_evidence_tab(0);
    analysis.set_properties(
        Rc::new(VecModel::from(vec![Property {
            label: "Type".into(),
            value: "OBU_SEQUENCE_HEADER".into(),
            note: "signaled".into(),
        }]))
        .into(),
    );
    tab_until_copy(
        platform,
        window,
        clipboard,
        Key::Meta,
        "OBU_SEQUENCE_HEADER",
        "Inspector",
    );
    clipboard.borrow_mut().clear();
    chord(window, Key::Control, "c");
    assert_eq!(clipboard.borrow().as_str(), "OBU_SEQUENCE_HEADER");

    // 2. EvidenceList (Findings)
    analysis.set_task(3);
    analysis.set_evidence_tab(2);
    analysis.set_evidence_rows(
        Rc::new(VecModel::from(vec![EvidenceRow {
            depth: 0,
            label: "Error · trailing-bits/missing-one-bit".into(),
            detail: "trailing_one_bit must be equal to 1".into(),
            accessible: "Error trailing-bits/missing-one-bit".into(),
        }]))
        .into(),
    );
    analysis.set_evidence_total(1);
    analysis.set_evidence_selected(0);
    analysis.set_evidence_copy("trailing-bits/missing-one-bit".into());
    tab_until_copy(
        platform,
        window,
        clipboard,
        Key::Meta,
        "trailing-bits/missing-one-bit",
        "EvidenceList",
    );
    clipboard.borrow_mut().clear();
    chord(window, Key::Control, "c");
    assert_eq!(clipboard.borrow().as_str(), "trailing-bits/missing-one-bit");

    // 3. SymbolTable (Inspect -> Entropy)
    analysis.set_task(0);
    analysis.set_inspector_open(true);
    analysis.set_inspect_detail(7);
    let entropy = window.global::<EntropyView>();
    entropy.set_rows(
        Rc::new(VecModel::from(vec![EntropyTableRow {
            ordinal: "0".into(),
            operation: "intra_mode".into(),
            value: "DC".into(),
            cost: "1.25 b".into(),
            accessible: "Symbol 0 intra_mode DC".into(),
        }]))
        .into(),
    );
    entropy.set_copied_symbol("0\tintra_mode\tDC\t1.25 b".into());
    tab_until_copy(
        platform,
        window,
        clipboard,
        Key::Meta,
        "0\tintra_mode\tDC\t1.25 b",
        "SymbolTable",
    );
    clipboard.borrow_mut().clear();
    chord(window, Key::Control, "c");
    assert_eq!(clipboard.borrow().as_str(), "0\tintra_mode\tDC\t1.25 b");
}

fn check_pointer_and_keyboard_evidence_and_return_restore(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    window.window().set_size(PhysicalSize::new(1320, 840));
    let analysis = window.global::<Analysis>();
    analysis.set_state(AnalysisState::Open);
    analysis.set_task(3);
    analysis.set_evidence_tab(2);

    let selected_row = Rc::new(RefCell::new(0_i32));
    let sync_rows = {
        let weak = window.as_weak();
        let sel = selected_row.clone();
        move |idx: i32| {
            *sel.borrow_mut() = idx;
            if let Some(w) = weak.upgrade() {
                w.global::<Analysis>().set_evidence_total(2);
                w.global::<Analysis>().set_evidence_selected(idx);
                w.global::<Analysis>().set_evidence_rows(
                    Rc::new(VecModel::from(vec![
                        EvidenceRow {
                            depth: 0,
                            label: "Error · rule/first".into(),
                            detail: "byte 4".into(),
                            accessible: "First finding".into(),
                        },
                        EvidenceRow {
                            depth: 0,
                            label: "Warning · rule/second".into(),
                            detail: "byte 12".into(),
                            accessible: "Second finding".into(),
                        },
                    ]))
                    .into(),
                );
            }
        }
    };
    sync_rows(0);
    analysis.on_evidence_move({
        let sync = sync_rows.clone();
        let sel = selected_row.clone();
        move |step| {
            let cur = *sel.borrow();
            let next = match step {
                NavStep::Down => (cur + 1).min(1),
                NavStep::Up => (cur - 1).max(0),
                _ => cur,
            };
            sync(next);
        }
    });
    analysis.on_evidence_pick({
        let sync = sync_rows.clone();
        move |idx| sync(idx)
    });

    // Keyboard reaches row 1, then pointer click on row 1 reaches the exact same evidence row.
    let mut reached_row1 = false;
    for _ in 0..32 {
        press(window, Key::Tab);
        render_once(platform, window);
        press(window, Key::DownArrow);
        if *selected_row.borrow() == 1 {
            reached_row1 = true;
            break;
        }
    }
    assert!(reached_row1, "Tab+DownArrow did not reach row 1");
    sync_rows(0);
    let frame = pixels(platform, window);
    let width = window.window().size().width as usize;
    let height = window.window().size().height as usize;
    let is_accent = |x: usize, y: usize| frame[y * width + x] == Rgb8Pixel::new(0x63, 0x42, 0xD6);
    let (ev_x, ev_y) = (180..height.saturating_sub(40))
        .flat_map(|y| (1..120).map(move |x| (x, y)))
        .find(|&(x, y)| {
            !is_accent(x - 1, y) && !is_accent(x + 4, y) && (0..18).all(|d| is_accent(x, y + d))
        })
        .unwrap_or_else(|| unreachable!("EvidenceList row 0 accent bar not found"));
    click(window, ev_x + 40, ev_y + 24 + 12);
    assert_eq!(
        *selected_row.borrow(),
        1,
        "pointer click on row 1 must reach the same evidence item as keyboard navigation"
    );
}

fn wire_reference_follow_history(window: &AppWindow) -> Rc<RefCell<i32>> {
    let analysis = window.global::<Analysis>();
    analysis.set_task(0);
    analysis.set_inspector_open(true);
    analysis.set_inspect_detail(4);
    analysis.set_can_back(false);
    let refs = window.global::<References>();
    refs.set_frame("Coded frame 4 (byte 128)".into());
    refs.set_context("Active reference list".into());
    refs.set_links(
        Rc::new(VecModel::from(vec![ReferenceLinkRow {
            index: 0,
            label: "Picture 1".into(),
            detail: "3 pictures earlier".into(),
            available: true,
        }]))
        .into(),
    );

    let history = Rc::new(RefCell::new(Vec::<i32>::new()));
    let current_frame = Rc::new(RefCell::new(4_i32));
    refs.on_follow({
        let weak = window.as_weak();
        let hist = history.clone();
        let cur = current_frame.clone();
        move |_| {
            let prev = *cur.borrow();
            hist.borrow_mut().push(prev);
            *cur.borrow_mut() = 1;
            if let Some(w) = weak.upgrade() {
                w.global::<Analysis>().set_can_back(true);
                w.global::<References>()
                    .set_frame("Coded frame 1 (byte 32)".into());
            }
        }
    });
    analysis.on_back({
        let weak = window.as_weak();
        let hist = history.clone();
        let cur = current_frame.clone();
        move || {
            let popped = hist.borrow_mut().pop();
            if let Some(prev) = popped {
                *cur.borrow_mut() = prev;
                if let Some(w) = weak.upgrade() {
                    w.global::<Analysis>()
                        .set_can_back(!hist.borrow().is_empty());
                    w.global::<References>()
                        .set_frame("Coded frame 4 (byte 128)".into());
                }
            }
        }
    });
    current_frame
}

fn check_reference_follow_and_back_focus_restore(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let current_frame = wire_reference_follow_history(window);

    // Keyboard Follow -> focuses Back WITH focus ring -> Return restores frame 4 AND returns
    // focus (with ring) to the originating Follow button.
    let mut follow_box = None;
    for _ in 0..48 {
        press(window, Key::Tab);
        let box_now = ring_box(platform, window);
        press(window, Key::Return);
        if *current_frame.borrow() == 1 {
            follow_box = box_now;
            break;
        }
    }
    let follow_rect =
        follow_box.unwrap_or_else(|| unreachable!("Tab+Return did not activate Follow"));
    assert!(
        ring_box(platform, window).is_some(),
        "keyboard Follow must focus Back with a visible focus ring"
    );
    press(window, Key::Return);
    assert_eq!(
        *current_frame.borrow(),
        4,
        "pressing Return after keyboard Follow must activate focused Back and restore frame 4"
    );
    let restored_ring = ring_box(platform, window).unwrap_or_else(|| {
        unreachable!("Back after keyboard Follow must restore focus with a visible ring")
    });
    assert!(
        restored_ring.0.abs_diff(follow_rect.0) <= 4
            && restored_ring.1.abs_diff(follow_rect.1) <= 4,
        "Back must restore focus to the originating Follow button: expected {follow_rect:?}, got {restored_ring:?}"
    );
    press(window, Key::Return);
    assert_eq!(
        *current_frame.borrow(),
        1,
        "restored Follow button must activate directly on Return without re-tabbing"
    );
    render_once(platform, window);
    press(window, Key::Return);
    assert_eq!(*current_frame.borrow(), 4);

    // Pointer click on Follow -> focuses Back WITHOUT a keyboard focus ring -> Return restores frame 4.
    render_once(platform, window);
    click(
        window,
        usize::midpoint(follow_rect.0, follow_rect.2),
        usize::midpoint(follow_rect.1, follow_rect.3),
    );
    assert_eq!(*current_frame.borrow(), 1);
    assert!(
        ring_box(platform, window).is_none(),
        "pointer Follow must not draw a keyboard focus ring on Back"
    );
    press(window, Key::Return);
    assert_eq!(
        *current_frame.borrow(),
        4,
        "pressing Return after pointer Follow must activate focused Back and restore frame 4"
    );
}

fn has_sample_picture(platform: &MinimalSoftwareWindow, window: &AppWindow) -> bool {
    let target = Rgb8Pixel::new(0x18, 0x8C, 0x5A);
    pixels(platform, window).into_iter().any(|p| p == target)
}

fn check_compact_dock_graph_tab_persists_across_pane_switches(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let analysis = window.global::<Analysis>();
    analysis.set_state(AnalysisState::Open);
    analysis.set_task(0);
    analysis.set_focus_viewer(false);
    let mut distinct = SharedPixelBuffer::<Rgb8Pixel>::new(64, 36);
    for px in distinct.make_mut_slice() {
        *px = Rgb8Pixel::new(0x18, 0x8C, 0x5A);
    }
    window
        .global::<Playback>()
        .set_image(Image::from_rgb8(distinct));
    let timeline = window.global::<TimelineUi>();
    timeline.set_available(true);
    timeline.set_built(false);
    timeline.set_can_build(true);
    let builds = Rc::new(RefCell::new(0_usize));
    timeline.on_build({
        let builds = builds.clone();
        move || *builds.borrow_mut() += 1
    });

    // At 460x540 (compact + short), switch Inspect pane to Dock, pick Graph, switch back to
    // Picture, then return to Dock and confirm Graph stays selected ("Build Timeline" mounted).
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    assert!(
        has_sample_picture(platform, window),
        "compact Inspect must start on the Picture pane"
    );

    // Tab one stop at a time until End switches the compact "Inspect pane" tabs from Picture
    // to Dock (unmounting ViewerPane and its sample picture).
    let mut pane_tabs_rect = None;
    for _ in 0..32 {
        press(window, Key::Tab);
        let box_now = ring_box(platform, window);
        press(window, Key::End);
        if !has_sample_picture(platform, window) {
            pane_tabs_rect = box_now;
            break;
        }
    }
    let pane_rect = pane_tabs_rect
        .unwrap_or_else(|| unreachable!("could not switch compact Inspect pane to Dock"));

    // Next Tab focuses NavigationDock's ["Thumbnails", "Graph"] tabs; switch to Graph and
    // confirm "Build Timeline" activates.
    press(window, Key::Tab);
    press(window, Key::RightArrow);
    render_once(platform, window);
    for _ in 0..8 {
        press(window, Key::Tab);
        press(window, Key::Return);
        if *builds.borrow() > 0 {
            break;
        }
    }
    assert_eq!(
        *builds.borrow(),
        1,
        "selecting Graph inside compact Dock must mount Build Timeline"
    );

    // Click Picture (leftmost quarter of Inspect pane tabs), then Dock (rightmost quarter).
    let tab_y = usize::midpoint(pane_rect.1, pane_rect.3);
    let tab_w = pane_rect.2 - pane_rect.0;
    click(window, pane_rect.0 + tab_w / 8, tab_y);
    assert!(
        has_sample_picture(platform, window),
        "clicking Picture in Inspect pane tabs must remount ViewerPane"
    );
    click(window, pane_rect.0 + (tab_w * 7) / 8, tab_y);
    assert!(
        !has_sample_picture(platform, window),
        "clicking Dock in Inspect pane tabs must remount NavigationDock"
    );

    // Without touching NavigationDock's Thumbnails/Graph tabs again, "Build Timeline" in the
    // Graph sub-tab must still be mounted and reachable by Tab + Return.
    let before = *builds.borrow();
    for _ in 0..16 {
        press(window, Key::Tab);
        press(window, Key::Return);
        if *builds.borrow() > before {
            break;
        }
    }
    assert!(
        *builds.borrow() > before,
        "compact Dock must preserve the Graph sub-tab when switching away to Picture and back"
    );
    click(window, pane_rect.0 + tab_w / 8, tab_y);
    render_once(platform, window);
    timeline.set_built(true);
    timeline.set_can_build(false);
}

fn check_slow_analyze_work_responsiveness(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let analysis = window.global::<Analysis>();
    let cancelled_read = Rc::new(RefCell::new(0_usize));
    let cancelled_decode = Rc::new(RefCell::new(0_usize));
    analysis.on_cancel({
        let weak = window.as_weak();
        let hits = cancelled_read.clone();
        move || {
            *hits.borrow_mut() += 1;
            if let Some(w) = weak.upgrade() {
                let a = w.global::<Analysis>();
                a.set_can_cancel_read(false);
                a.set_reading(false);
                a.set_outcome_line("Stopped reading after 64 KB.".into());
                a.set_outcome_problem(true);
            }
        }
    });
    let activity = window.global::<Activity>();
    activity.on_stop({
        let weak = window.as_weak();
        let hits = cancelled_decode.clone();
        move || {
            *hits.borrow_mut() += 1;
            if let Some(w) = weak.upgrade() {
                w.global::<Activity>().set_text(SharedString::default());
            }
        }
    });

    // Simulate a deliberately slow stream read + slow picture decode running simultaneously.
    analysis.set_state(AnalysisState::Open);
    analysis.set_task(0);
    analysis.set_reading(true);
    analysis.set_can_cancel_read(true);
    analysis.set_outcome_line("Reading stream… 64 KB parsed".into());
    analysis.set_outcome_problem(false);
    activity.set_text("Decoding to output 42…".into());
    activity.set_can_stop(true);

    // While slow work is in flight, compact 460x540 resize stays responsive and >= 180px stage.
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    assert!(
        window.get_stage_px_height() >= 180,
        "slow Analyze work with Cancel Scan visible must keep >= 180px stage, got {}px",
        window.get_stage_px_height()
    );

    // Keyboard reaches Cancel Scan cleanly while slow work is in flight.
    for _ in 0..40 {
        press(window, Key::Tab);
        render_once(platform, window);
        press(window, Key::Return);
        if *cancelled_read.borrow() > 0 {
            break;
        }
    }
    assert_eq!(
        *cancelled_read.borrow(),
        1,
        "Cancel Scan must remain keyboard-reachable during deliberately slow stream reading"
    );
    assert!(!analysis.get_reading());
    assert!(analysis.get_outcome_problem());
    assert_eq!(
        *cancelled_decode.borrow(),
        1,
        "The keyboard must reach Stop beside the activity indicator"
    );
    assert!(activity.get_text().is_empty());
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("studio-app-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{e}"));
        Self(dir)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn engine_binary() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "build studio-engine first (`cargo build -p studio-engine`): missing {}",
        path.display()
    );
    path
}

fn render_session_window(platform: &MinimalSoftwareWindow, window: &AppWindow, session: &Session) {
    studio_app::render_analysis(window, session.analysis());
    studio_app::render_preview(
        window,
        session.state(),
        session.preview(),
        PreviewDirty {
            picture: true,
            view: true,
            thumbs: true,
        },
    );
    let strip = window.global::<FilmstripUi>();
    let rows = strip.get_items();
    studio_app::render_filmstrip(window, session.preview());
    assert!(
        rows == strip.get_items(),
        "an unchanged filmstrip must retain its row model"
    );
    render_once(platform, window);
}

fn open_real_engine_session(
    timed: PathBuf,
    dense: PathBuf,
) -> (
    Session,
    mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
) {
    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let mut session = Session::new(AppState::default(), Ok(engine_binary()), post, None);
    let _ = session.dispatch(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );
    let _ = session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(640, 400),
        thumb: PictureBox::clamped(64, 36),
    });
    let _ = session.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 8,
    });
    let _ = session.analysis_input(AnalysisInput::Open(vec![timed, dense]));
    let _ = session.analysis_input(AnalysisInput::Validate);
    (session, rx)
}

fn check_real_engine_in_flight_responsiveness(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
    let scratch = ScratchDir::new("analyze-ui-inflight");
    let timed = scratch.0.join("timed-10bit.ivf");
    let dense = scratch.0.join("dense-8bit.ivf");
    fs::write(&timed, TIMED_10BIT).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&dense, DENSE_8BIT).unwrap_or_else(|e| unreachable!("{e}"));
    let (mut session, rx) = open_real_engine_session(timed, dense.clone());

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut in_flight_renders = 0_usize;
    let mut max_ui_step = Duration::ZERO;
    let mut picked_frame_one = false;

    loop {
        let busy = session.analysis().waiting()
            || session.preview().waiting()
            || session.preview().view().state != PreviewStageState::Picture;
        let step_start = Instant::now();
        let compact = in_flight_renders % 2 == 1;
        let size = if compact { (460, 540) } else { (1320, 840) };
        window.window().set_size(PhysicalSize::new(size.0, size.1));
        render_session_window(platform, window, &session);
        press(window, Key::Tab);
        render_once(platform, window);
        let step_elapsed = step_start.elapsed();
        if busy {
            in_flight_renders += 1;
            max_ui_step = max_ui_step.max(step_elapsed);
            if compact && session.preview().view().state == PreviewStageState::Picture {
                assert!(
                    window.get_stage_px_height() >= 180,
                    "real in-flight work at 460x540 collapsed stage to {}px",
                    window.get_stage_px_height()
                );
            }
        }
        if !picked_frame_one
            && session.preview().filmstrip().available
            && session.preview().filmstrip().items.len() >= 2
        {
            let _ = session.filmstrip_input(FilmstripInput::Pick(1));
            let _ = session.block_overlay_input(BlockOverlayInput::Mode(1));
            picked_frame_one = true;
        }
        let frame_one_committed = session
            .preview()
            .filmstrip()
            .items
            .iter()
            .any(|cell| cell.ordinal == 1 && cell.committed);
        if picked_frame_one && !busy && frame_one_committed {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = rx
            .recv_timeout(left)
            .unwrap_or_else(|e| unreachable!("real engine did not finish Analyze work: {e}"));
        let delivery_start = Instant::now();
        let _ = session.deliver(route, delivery, Instant::now());
        max_ui_step = max_ui_step.max(delivery_start.elapsed());
    }
    while let Ok((route, delivery)) = rx.try_recv() {
        let delivery_start = Instant::now();
        let _ = session.deliver(route, delivery, Instant::now());
        max_ui_step = max_ui_step.max(delivery_start.elapsed());
    }

    eprintln!(
        "analyze_ui real in-flight responsiveness: {in_flight_renders} renders, max UI step {} ms",
        max_ui_step.as_millis()
    );
    assert!(
        in_flight_renders > 0,
        "expected UI interaction while real engine Analyze/decode work was in flight"
    );
    assert!(
        max_ui_step < Duration::from_secs(2),
        "UI step blocked during real engine Analyze/decode work: {max_ui_step:?}"
    );
    assert!(
        session
            .preview()
            .filmstrip()
            .items
            .iter()
            .any(|cell| cell.ordinal == 1 && cell.committed),
        "late-arriving engine deliveries must preserve explicitly picked frame ordinal 1"
    );
    check_real_distant_block_evidence_and_return(
        platform,
        window,
        &mut session,
        &rx,
        deadline,
        &dense,
    );
    check_playback_holds_the_picture_facts(window, &mut session, &rx, &scratch);
    check_playback_keeps_the_time_still(window, &mut session, &rx, &scratch);
    check_pq_fallback(platform, window, &mut session, &rx, &scratch);
}

/// The second packet of this stream holds two units and has one time, so its
/// pictures have none. The row beside the slider stays still.
fn check_playback_keeps_the_time_still(
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
    scratch: &ScratchDir,
) {
    let path = scratch.0.join("still.ivf");
    let clip = include_bytes!(
        "../../studio-engine/tests/preview/fixtures/syn-frame-sef-families-64x64.ivf"
    );
    fs::write(&path, clip).unwrap_or_else(|e| unreachable!("{e}"));
    session.analysis_input(AnalysisInput::Open(vec![path]));
    let deadline = Instant::now() + Duration::from_secs(30);
    let ordinal = |s: &Session| s.preview().view().output.map(|output| output.ordinal);
    settle_session(session, rx, deadline, |s| {
        !s.analysis().waiting() && !s.preview().waiting() && ordinal(s) == Some(0)
    });
    let play = window.global::<Playback>();
    let row = |s: &Session| {
        let dirty = PreviewDirty {
            picture: true,
            view: true,
            thumbs: true,
        };
        studio_app::render_preview(window, s.state(), s.preview(), dirty);
        (play.get_time_text(), play.get_time_room())
    };
    let (first, room) = row(session);
    assert_eq!((first.as_str(), &room), ("0:00.00", &first));
    session.preview_input(PreviewInput::PlayPause);
    let mut untimed = 0;
    for at in 1..4 {
        settle_session(session, rx, deadline, |s| ordinal(s) >= Some(at));
        let view = session.preview().view();
        untimed += usize::from(view.picture.is_some_and(|p| p.header.time.is_none()));
        let (time, width) = row(session);
        assert!(time.starts_with("0:00."), "picture {at} shows {time}");
        assert!(!play.get_assumes_rate());
        assert!(
            !view.playing || width == room,
            "the row moves at picture {at}"
        );
    }
    assert!(untimed > 0, "the stream has no picture without a time");
    settle_session(session, rx, deadline, |s| !s.preview().view().playing);

    // A stop at a picture without a time says so, in the same width.
    session.preview_input(PreviewInput::SeekOutput(2));
    settle_session(session, rx, deadline, |s| {
        !s.preview().waiting() && ordinal(s) == Some(1)
    });
    let (time, width) = row(session);
    assert_eq!((time.as_str(), width.len()), ("no time", room.len()));
}

/// The headline and the file location change together, after playback.
fn check_playback_holds_the_picture_facts(
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
    scratch: &ScratchDir,
) {
    let path = scratch.0.join("play.ivf");
    let clip = include_bytes!(
        "../../studio-engine/tests/preview/fixtures/syn-frame-sef-families-64x64.ivf"
    );
    fs::write(&path, clip).unwrap_or_else(|e| unreachable!("{e}"));
    session.analysis_input(AnalysisInput::Open(vec![path]));
    let deadline = Instant::now() + Duration::from_secs(30);
    let ordinal = |s: &Session| s.preview().view().output.map(|output| output.ordinal);
    let panel = |s: &Session| {
        studio_app::render_picture(window, s.analysis(), s.preview());
        let title = window.global::<studio_app::PictureFacts>().get_title();
        (title, window.global::<Playback>().get_output_unit())
    };
    settle_session(session, rx, deadline, |s| {
        !s.analysis().waiting() && !s.preview().waiting() && ordinal(s) == Some(0)
    });
    let first = panel(session);
    let play = window.global::<Playback>();
    let texts = |s: &Session| {
        let dirty = PreviewDirty {
            picture: true,
            view: true,
            thumbs: true,
        };
        studio_app::render_preview(window, s.state(), s.preview(), dirty);
        (play.get_output_number(), play.get_number_room())
    };
    let strip = window.global::<FilmstripUi>();
    assert_eq!(texts(session), ("1".into(), "1".into()));
    assert!(
        first.0.starts_with("Picture 1") && !first.1.is_empty(),
        "{first:?}"
    );
    session.preview_input(PreviewInput::PlayPause);
    settle_session(session, rx, deadline, |s| {
        s.preview().view().playing && ordinal(s).is_some_and(|at| at > 0)
    });
    assert_eq!(panel(session), first);
    let (number, room) = texts(session);
    assert!(number != "1" && room == "1", "the width stays in playback");
    assert_eq!(number, (strip.get_playing_cell() + 1).to_string());
    settle_session(session, rx, deadline, |s| !s.preview().view().playing);
    assert_eq!(texts(session), ("4".into(), "4".into()));
    assert_eq!(strip.get_playing_cell(), -1);
    let last = panel(session);
    assert!(
        last.0.starts_with("Picture 4") && last.1 != first.1,
        "{last:?}"
    );
    // The other panels go to the picture where the playback stopped.
    let selected = |s: &Session| {
        let doc = s.analysis().shown()?;
        doc.timeline().selection()?.output_ordinal
    };
    settle_session(session, rx, deadline, |s| selected(s) == Some(3));

    // A switch of the workspace also stops the playback, but the user did not
    // stop at a picture.
    session.preview_input(PreviewInput::PlayPause);
    assert!(session.preview().view().playing);
    for workspace in [Workspace::Encode, Workspace::Analyze] {
        session.dispatch(Intent::WorkspaceRequested(workspace), Instant::now());
        assert!(!session.preview().view().playing);
        settle_session(session, rx, deadline, |s| {
            !s.analysis().waiting() && !s.preview().waiting()
        });
        assert_eq!(selected(session), Some(3), "{workspace:?}");
    }

    // A byte link stops the playback and goes to its bytes, not to the picture.
    session.preview_input(PreviewInput::PlayPause);
    assert!(session.preview().view().playing);
    let link = session.preview().output_byte(3);
    assert_ne!(link, session.preview().output_byte(1));
    session.preview_show_bytes(3);
    assert!(!session.preview().view().playing);
    settle_session(session, rx, deadline, |s| {
        !s.analysis().waiting() && !s.preview().waiting()
    });
    let cursor = session
        .analysis()
        .shown()
        .map(|doc| (doc.id(), doc.bytes().cursor));
    assert_eq!(cursor, link);
}

fn check_pq_fallback(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
    scratch: &ScratchDir,
) {
    use slint::Model;
    use studio_domain::preview::PictureSurface;
    let path = scratch.0.join("PQ.ivf");
    fs::write(
        &path,
        include_bytes!("../../studio-engine/tests/preview/fixtures/syn-pq-420-10bit-64x64.ivf"),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    session.analysis_input(AnalysisInput::Open(vec![path]));
    let show = |s: &mut Session| {
        settle_session(s, rx, Instant::now() + Duration::from_secs(30), |session| {
            // Foreground completion excludes background thumbnails.
            !session.analysis().waiting()
                && !session.preview().waiting()
                && !session
                    .preview()
                    .filmstrip()
                    .items
                    .iter()
                    .any(|cell| cell.state == studio_app::preview::FilmstripCellState::Decoding)
        });
        render_session_window(platform, window, s);
    };
    show(session);
    let play = window.global::<Playback>();
    assert_eq!(play.get_state(), StageState::Unavailable);
    assert!(
        play.get_message()
            .contains("RGB preview is unavailable for PQ")
    );
    assert!(play.get_accessible().contains("Select Y luma"));
    assert!(play.get_badge().is_empty());
    let first = || window.global::<FilmstripUi>().get_items().row_data(0);
    assert!(first().is_some_and(|cell| {
        cell.state == FilmstripCellState::Unavailable
            && !cell.pending
            && cell.accessible.contains("thumbnail unavailable")
            && !cell.accessible.contains("loading")
    }));

    assert!((0..120).any(|_| {
        press(window, Key::Tab);
        accessibility::focused(window, "Picture surface")
    }));
    let selected = Rc::new(std::cell::Cell::new(None));
    studio_app::bind_picture_surface(&play, {
        let selected = selected.clone();
        move |input| selected.set(Some(input))
    });
    press(window, Key::DownArrow);
    assert_eq!(play.get_surface(), 1);
    let input = selected
        .take()
        .unwrap_or_else(|| unreachable!("No surface selection"));
    assert_eq!(input, PreviewInput::Surface(PictureSurface::Y));
    let outcome = session.preview_input(input);
    assert_eq!(session.preview().view().viewer.surface, 1);
    assert!(outcome.preview.thumbs);
    studio_app::render_preview(window, session.state(), session.preview(), outcome.preview);
    assert!(first().is_some_and(|cell| cell.pending && cell.state == FilmstripCellState::Queued));
    show(session);
    assert_eq!(play.get_state(), StageState::Picture);
    // Without playback, each control has the width of its own text.
    assert!(!play.get_number_room().is_empty());
    assert_eq!(play.get_number_room(), play.get_output_number());
    assert_eq!(play.get_frame_room(), play.get_frame_text());
    assert_eq!(play.get_time_room(), play.get_time_text());
    assert!(play.get_badge().contains("PQ diagnostic"));
    assert!(
        play.get_viewer_policy()
            .contains("16-bit little-endian words")
    );
    assert!(
        play.get_viewer_policy()
            .contains("Y4M cannot preserve the signaled color description")
    );
    assert!(play.get_accessible().contains("PQ diagnostic"));
    assert!(
        play.get_viewer_policy()
            .contains("HDR output and tone mapping are off")
    );
    assert!(play.get_message().is_empty());
    assert!(
        first().is_some_and(|cell| cell.state == FilmstripCellState::Picture && cell.committed)
    );
}

fn settle_session(
    session: &mut Session,
    rx: &mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
    deadline: Instant,
    ready: impl Fn(&Session) -> bool,
) {
    while !ready(session) {
        let left = deadline.saturating_duration_since(Instant::now());
        let (route, delivery) = rx
            .recv_timeout(left)
            .unwrap_or_else(|e| unreachable!("real engine did not settle Analyze work: {e}"));
        let _ = session.deliver(route, delivery, Instant::now());
    }
}

fn check_real_live_session_resize(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
    deadline: Instant,
) {
    let expected_output = session.preview().view().output;
    assert!(
        expected_output.is_some(),
        "expected committed output identity for picked frame ordinal 1"
    );
    for (w, h) in [(460_u32, 540_u32), (1320_u32, 840_u32)] {
        window.window().set_size(PhysicalSize::new(w, h));
        render_session_window(platform, window, session);
        let _ = session.preview_input(PreviewInput::Resized {
            stage: PictureBox::clamped(
                u32::try_from(window.get_stage_px_width()).unwrap_or(1),
                u32::try_from(window.get_stage_px_height()).unwrap_or(1),
            ),
            thumb: PictureBox::clamped(64, 36),
        });
        settle_session(session, rx, deadline, |s| {
            !s.analysis().waiting()
                && !s.preview().waiting()
                && s.preview().view().state == PreviewStageState::Picture
        });
        assert_eq!(
            session.preview().view().output,
            expected_output,
            "resizing Analyze Inspect to {w}x{h} must not change the selected frame in Session"
        );
        assert!(
            session
                .preview()
                .filmstrip()
                .items
                .iter()
                .any(|cell| cell.ordinal == 1 && cell.committed),
            "filmstrip ordinal 1 must stay committed after resizing to {w}x{h}"
        );
    }
}

fn check_large_viewport_zoom(
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
    deadline: Instant,
) {
    let resize = |width, height| PreviewInput::Resized {
        stage: PictureBox::viewport(width, height),
        thumb: PictureBox::clamped(64, 36),
    };
    let _ = session.preview_input(resize(2728, 1176));
    // No engine replies are delivered between these inputs. The old picture
    // and its sample mapping must stay on screen throughout the wheel burst.
    let playback = window.global::<Playback>();
    for zoom in [2, 4, 8] {
        let _ = session.preview_input(PreviewInput::Zoom(zoom));
        assert!(session.preview().waiting());
        studio_app::render_preview(
            window,
            session.state(),
            session.preview(),
            PreviewDirty {
                picture: true,
                view: true,
                thumbs: false,
            },
        );
        assert_eq!(playback.get_state(), StageState::Picture);
        assert_eq!(playback.get_magnification(), 0);
        let size = playback.get_image().size();
        assert_eq!((size.width, size.height), (512, 256));
    }
    settle_session(session, rx, deadline, |s| !s.preview().waiting());
    // Consecutive steps anchor on the displayed center sample (256, 128).
    assert_eq!(
        session.preview().view().picture.map(|p| p.header.view),
        Some(PictureView::Zoom {
            x: 256 - 170,
            y: 128 - 73,
            factor: 8
        })
    );
    // A nested drag is relative to that displayed crop. At 16× the 2728×1176
    // viewport covers 171×74 samples, centered on (86 + 130, 55 + 50).
    let _ = session.preview_input(PreviewInput::ZoomRegion([80, 30, 100, 40]));
    settle_session(session, rx, deadline, |s| !s.preview().waiting());
    assert_eq!(
        session.preview().view().picture.map(|p| p.header.view),
        Some(PictureView::Zoom {
            x: 131,
            y: 68,
            factor: 16
        })
    );
    // A direct jump from Fit centers the whole viewport instead.
    let _ = session.preview_input(PreviewInput::Zoom(0));
    settle_session(session, rx, deadline, |s| !s.preview().waiting());
    let _ = session.preview_input(PreviewInput::Zoom(8));
    for left in [85, 86] {
        settle_session(session, rx, deadline, |s| !s.preview().waiting());
        let view = session.preview().view();
        let header = &view
            .picture
            .unwrap_or_else(|| unreachable!("expected zoomed output"))
            .header;
        assert_eq!((header.width, header.height), (341, 147));
        assert_eq!(
            header.view,
            PictureView::Zoom {
                x: left,
                y: 54,
                factor: 8
            }
        );
        if left == 85 {
            let _ = session.preview_input(PreviewInput::Pan { dx: 8, dy: 0 });
        }
    }
    // Finish background thumbnails first. Preempting a pending thumbnail
    // legitimately changes the filmstrip once, moving a settled view does not.
    settle_session(session, rx, deadline, |s| {
        s.preview()
            .filmstrip()
            .items
            .iter()
            .all(|cell| cell.state == studio_app::preview::FilmstripCellState::Picture)
    });
    // Give the engine no opportunity to deliver a picture during a drag.
    for _ in 0..32 {
        let outcome = session.preview_input(PreviewInput::Pan { dx: 8, dy: 0 });
        assert!(!outcome.analysis && !outcome.preview.thumbs);
    }
    let left = |s: &Session| match s.preview().view().picture?.header.view {
        PictureView::Zoom { x, .. } => Some(x),
        _ => None,
    };
    settle_session(session, rx, deadline, |s| left(s) != Some(86));
    assert_eq!(left(session), Some(87));
    assert!(session.preview().waiting());
    settle_session(session, rx, deadline, |s| !s.preview().waiting());
    assert_eq!(left(session), Some(118));
    let _ = session.preview_input(resize(512, 256));
    let _ = session.preview_input(PreviewInput::Zoom(0));
    settle_session(session, rx, deadline, |s| {
        s.preview()
            .view()
            .picture
            .is_some_and(|f| f.header.view == PictureView::Fit)
    });
}

fn check_real_distant_block_evidence_and_return(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    session: &mut Session,
    rx: &mpsc::Receiver<(studio_app::session::Route, studio_app::engine::Delivery)>,
    deadline: Instant,
    dense_path: &std::path::Path,
) {
    check_real_live_session_resize(platform, window, session, rx, deadline);

    // Complete real picture journey on dense 512x256 stream: select distant far-corner
    // block -> zoom/inspect -> follow linked coded-frame byte evidence -> return.
    let _ = session.block_overlay_input(BlockOverlayInput::Mode(0));
    while session.analysis().shown().is_some() {
        let _ = session.analysis_input(AnalysisInput::Close);
    }
    let _ = session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(512, 256),
        thumb: PictureBox::clamped(64, 36),
    });
    let _ = session.analysis_input(AnalysisInput::Open(vec![dense_path.to_path_buf()]));
    settle_session(session, rx, deadline, |s| {
        !s.analysis().waiting()
            && s.preview().view().state == PreviewStageState::Picture
            && s.preview().view().viewer.can_sample
    });
    check_large_viewport_zoom(window, session, rx, deadline);
    let _ = session.block_overlay_input(BlockOverlayInput::Mode(1));
    settle_session(session, rx, deadline, |s| !s.analysis().waiting());
    let _ = session.block_overlay_input(BlockOverlayInput::Pick {
        x: 480,
        y: 220,
        width: 512,
        height: 256,
    });
    settle_session(session, rx, deadline, |s| !s.analysis().waiting());
    render_session_window(platform, window, session);
    assert!(
        window.global::<BlockOverlay>().get_has_selected(),
        "distant far-corner block (480, 220) in 512x256 stream must select"
    );

    let _ = session.zoom_selection();
    settle_session(session, rx, deadline, |s| {
        s.preview().view().picture.is_some_and(
            |f| matches!(f.header.view, PictureView::Zoom { factor, .. } if factor >= 4),
        )
    });
    let zoomed_view = session.preview().view().picture.map_or_else(
        || unreachable!("expected zoomed far-corner picture"),
        |f| f.header.view,
    );
    let PictureView::Zoom { x, y, .. } = zoomed_view else {
        unreachable!("expected Zoom view around distant block");
    };
    assert!(
        x >= 300 && y >= 100,
        "zoomed viewport must center on the distant far-corner block, got ({x}, {y})"
    );

    // Follow linked Coded Frame byte evidence (link 1) and verify the target document + byte cursor.
    let expected_coded = session
        .preview()
        .output_byte(1)
        .unwrap_or_else(|| unreachable!("expected Coded Frame byte link for inspected frame"));
    let seq_link = session.preview().output_byte(3);
    assert_ne!(
        Some(expected_coded),
        seq_link,
        "Coded Frame link must target a distinct byte offset from Sequence Header"
    );
    let _ = session.preview_show_bytes(1);
    settle_session(session, rx, deadline, |s| !s.analysis().waiting());
    render_session_window(platform, window, session);
    let doc = session.analysis().shown().unwrap_or_else(|| {
        unreachable!("expected shown document after following Coded Frame link")
    });
    assert_eq!(
        (doc.id(), doc.bytes().cursor),
        expected_coded,
        "following linked Coded Frame evidence must jump to the exact frame byte offset"
    );
    assert!(
        doc.selected().is_some(),
        "following linked Coded Frame evidence must select the frame OBU"
    );
    let _ = session.analysis_input(AnalysisInput::ChooseTask(1));
    let _ = session.analysis_input(AnalysisInput::ChooseTask(0));
    settle_session(session, rx, deadline, |s| !s.analysis().waiting());
    render_session_window(platform, window, session);
    assert!(
        window.global::<BlockOverlay>().get_has_selected(),
        "returning to Inspect after following evidence must preserve the selected block"
    );
    assert_eq!(
        session.preview().view().picture.map(|f| f.header.view),
        Some(zoomed_view),
        "returning to Inspect must preserve the zoomed far-corner view"
    );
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

fn check_long_technical_labels_in_dense_inspector(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
    clipboard: &Rc<RefCell<String>>,
) {
    let analysis = window.global::<Analysis>();
    analysis.set_state(AnalysisState::Open);

    let long_label = "operating_point_idc[0..31] · decoder_model_present_for_this_op";
    let long_value = "seq_level_idx=13 (Level 5.1) · tier=1 (High) · initial_display_delay_minus_1=7 · buffer_removal_time_length_minus_1=23";
    let long_note = "AV2 §6.4.2 sequence_header_obu() signaled operating point configuration";
    analysis.set_documents(
        Rc::new(VecModel::from(vec![SharedString::from(
            "av2_conformance_main10_420_512x256_operating_point_0_multi_layer_long_filename.ivf",
        )]))
        .into(),
    );
    analysis.set_summary_line(
        "IVF · 4 outputs · 512×256 · 10-bit 4:2:0 · Main Profile Level 5.1 High Tier".into(),
    );
    analysis.set_inspector_title(
        "OBU_SEQUENCE_HEADER · operating_point_idc[0..31] · color_config()".into(),
    );

    // Compact 460x540 Inspect must keep >= 180px stage even with long technical chrome strings.
    analysis.set_task(0);
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    assert!(
        window.get_stage_px_height() >= 180,
        "long technical chrome labels must keep >= 180px compact Inspect stage, got {}px",
        window.get_stage_px_height()
    );

    // Dense Bitstream Inspector at 460x540: long technical labels/values/notes stay unclipped
    // horizontally (right vertical FocusRing edge fully rendered inside the 460px viewport)
    // and Cmd+C copies the full untruncated technical value.
    analysis.set_task(1);
    analysis.set_evidence_tab(0);
    analysis.set_properties(
        Rc::new(VecModel::from(vec![
            Property {
                label: long_label.into(),
                value: long_value.into(),
                note: long_note.into(),
            },
            Property {
                label: "cdf_update::coeff_base_eob_multi_ctx[plane=0][tx_size=TX_32X32]".into(),
                value: "ctx=11 · base_prob=24576/32768 · update_rate=4".into(),
                note: "AV2 §8.3.2 symbol decoding".into(),
            },
        ]))
        .into(),
    );
    tab_until_copy(
        platform,
        window,
        clipboard,
        Key::Meta,
        long_value,
        "dense Inspector with long technical labels",
    );
    // The page scrolls to the focused Inspector.
    let deadline = Instant::now() + Duration::from_secs(5);
    while window.window().has_active_animations() {
        assert!(Instant::now() < deadline, "The page is still moving");
        std::thread::sleep(Duration::from_millis(10));
        slint::platform::update_timers_and_animations();
        render_once(platform, window);
    }
    let buf = pixels(platform, window);
    let width = window.window().size().width as usize;
    let inspector_ring = ring_box(platform, window)
        .unwrap_or_else(|| unreachable!("expected focus ring on dense Inspector"));
    assert!(
        ring_right_edge_unclipped(&buf, width, inspector_ring),
        "dense Inspector right FocusRing border must render cleanly inside 460px viewport: {inspector_ring:?}"
    );
    // Negative control: confirm a ring whose right edge is clipped at the viewport fails the check.
    let mut clipped = vec![Rgb8Pixel::default(); 100 * 40];
    for x in 10..100 {
        clipped[5 * 100 + x] = RING;
        clipped[35 * 100 + x] = RING;
    }
    for y in 5..=35 {
        clipped[y * 100 + 10] = RING;
    }
    assert!(
        !ring_right_edge_unclipped(&clipped, 100, (10, 5, 99, 35)),
        "ring_right_edge_unclipped must reject a FocusRing clipped off the right viewport edge"
    );

    // Restore standard summary/documents for subsequent checks.
    analysis.set_documents(Rc::new(VecModel::from(vec![SharedString::from("clip.ivf")])).into());
    analysis.set_summary_line("IVF · 4 outputs · 64×36".into());
    analysis.set_task(0);
}

#[test]
fn ds09_analyze_compact_stage_and_cmd_c_copy_invariants() {
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clipboard = Rc::new(RefCell::new(String::new()));
    slint::platform::set_platform(Box::new(Headless(platform.clone(), clipboard.clone())))
        .unwrap_or_else(|e| unreachable!("{e}"));
    let window = studio_app::new_window().unwrap_or_else(|e| unreachable!("{e}"));
    window
        .global::<Palette>()
        .set_color_scheme(slint::language::ColorScheme::Light);
    window.show().unwrap_or_else(|e| unreachable!("{e}"));

    check_compact_inspect_stage_and_resize_stability(&platform, &window);
    check_dock_splitter_sync_in_short_wide_viewport(&platform, &window);
    check_cmd_c_copy_across_analyze_tables(&platform, &window, &clipboard);
    check_long_technical_labels_in_dense_inspector(&platform, &window, &clipboard);
    check_pointer_and_keyboard_evidence_and_return_restore(&platform, &window);
    check_reference_follow_and_back_focus_restore(&platform, &window);
    check_compact_dock_graph_tab_persists_across_pane_switches(&platform, &window);
    check_slow_analyze_work_responsiveness(&platform, &window);
    check_real_engine_in_flight_responsiveness(&platform, &window);
    stages::inspect(&platform, &window);
    tables::check(&platform, &window);
}

#[path = "analyze/accessibility.rs"]
mod accessibility;
#[path = "analyze_ui/stages.rs"]
mod stages;
#[path = "analyze_ui/tables.rs"]
mod tables;
