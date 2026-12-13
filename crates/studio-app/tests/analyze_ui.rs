// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Fast headless UI regression checks for DS09 Analyze (`DS01-008` compact
//! picture stage visibility and `DS01-014` `Cmd+C` copy across `Inspector`,
//! `EvidenceList`, and `SymbolTable`) without spawning an external engine.

use std::cell::RefCell;
use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Clipboard, Key, Platform, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, Image, PhysicalSize, PlatformError, Rgb8Pixel, SharedPixelBuffer,
    SharedString, VecModel,
};
use studio_app::{
    Analysis, AnalysisState, AppWindow, EntropyTableRow, EntropyView, EvidenceRow,
    FilmstripCellState, FilmstripItem, FilmstripUi, Palette, Playback, Property, StageState,
    TimelineUi, WorkspaceView,
};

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

fn render_once(platform: &MinimalSoftwareWindow, window: &AppWindow) {
    let size = window.window().size();
    let width = size.width as usize;
    let mut buf = vec![Rgb8Pixel::default(); width * size.height as usize];
    window.window().request_redraw();
    assert!(platform.draw_if_needed(|renderer| {
        renderer.render(&mut buf, width);
    }));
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

fn check_compact_inspect_stage_visibility_and_resize_stability(
    platform: &MinimalSoftwareWindow,
    window: &AppWindow,
) {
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

    // DS01-008: 460x540 Analyze Inspect must keep a visible live picture stage.
    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    let compact_stage_h = window.get_stage_px_height();
    assert!(
        compact_stage_h >= 96,
        "DS01-008: 460x540 Analyze Inspect picture stage collapsed to {compact_stage_h}px"
    );

    // Non-empty Analysis.notice uses InlineNotice and keeps stage visible.
    analysis.set_notice("Partial stream read: trailing bytes remained unparsed.".into());
    render_once(platform, window);
    render_once(platform, window);
    let notice_stage_h = window.get_stage_px_height();
    assert!(
        notice_stage_h >= 60,
        "460x540 Analyze Inspect with InlineNotice collapsed stage to {notice_stage_h}px"
    );
    analysis.set_notice(SharedString::default());

    // Resizing 460x540 -> 1320x840 -> 460x540 must never alter frame selection.
    window.window().set_size(PhysicalSize::new(1320, 840));
    render_once(platform, window);
    render_once(platform, window);
    assert!(
        window.get_stage_px_height() >= 400,
        "1320x840 Analyze Inspect stage should expand, got {}px",
        window.get_stage_px_height()
    );

    window.window().set_size(PhysicalSize::new(460, 540));
    render_once(platform, window);
    render_once(platform, window);
    assert!(window.get_stage_px_height() >= 96);
    assert_eq!(
        *selection_events.borrow(),
        0,
        "resizing Analyze Inspect must not silently change the selected frame"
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
            selected: true,
            accessible: "Error trailing-bits/missing-one-bit".into(),
        }]))
        .into(),
    );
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
            selected: true,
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

    check_compact_inspect_stage_visibility_and_resize_stability(&platform, &window);
    check_cmd_c_copy_across_analyze_tables(&platform, &window, &clipboard);
}
