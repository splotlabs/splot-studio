// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! End-to-end UX-WORKBENCH-02 verification in the compiled `AppWindow`
//! against the real inspect/preview engine: zero-click Analyze open with
//! decoded filmstrip, explicit user selection precedence, dominant Inspect
//! stage + splitters + Focus Viewer / Escape + Reset Layout, and Zoom to
//! Selection on a far-corner block of a dense 512×256 stream.

use std::cell::RefCell;
use std::fs;
use std::rc::Rc;

use slint::platform::Key;
use slint::{ComponentHandle, Model, PhysicalSize, Rgb8Pixel};
use studio_app::analysis::{BlockOverlayInput, Input, InspectDetail, WorkbenchLayout};
use studio_app::preview::{Dirty, FilmstripInput, Input as PreviewInput, StageState};
use studio_app::{
    BlockOverlay, Blocks, EntropyView, FilmstripCellState, FilmstripUi, Layers, References,
    StageInspector, TimelineUi,
};
use studio_domain::preview::{PictureBox, PictureView};

use super::{Rig, SIZE, Scratch};

const TIMED: &[u8] = include_bytes!(
    "../../../studio-engine/tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"
);
const DENSE: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-gdf-xtile-lr-512x256-q190.ivf"
);

pub(super) fn inspect(rig: &mut Rig, scratch: &Scratch) {
    let filmstrip_actions: Rc<RefCell<Vec<FilmstripInput>>> = Rc::default();
    studio_app::bind_filmstrip(&rig.window, {
        let filmstrip_actions = filmstrip_actions.clone();
        move |action| filmstrip_actions.borrow_mut().push(action)
    });

    zero_click_open_and_filmstrip(rig, scratch, &filmstrip_actions);
    explicit_selection_wins_over_auto(rig, scratch);
    dominant_stage_splitters_focus_and_tasks(rig);
    playback_toggle_multi_doc_bytes_and_compact_layouts(rig, scratch);
    each_inspect_tab_answers_in_plain_words(rig, scratch);
    zoom_to_far_corner_selection(rig, scratch);
}

/// Each tab reads its data when it opens and starts with a sentence about the
/// shown picture. Codec terms stay in Technical details.
fn each_inspect_tab_answers_in_plain_words(rig: &mut Rig, scratch: &Scratch) {
    rig.session.block_overlay_input(BlockOverlayInput::Mode(0));
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    let path = scratch.0.join("workbench answers.ivf");
    fs::write(&path, TIMED).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.settle("the first picture of the answers", |session| {
        session.preview().view().state == StageState::Picture && !session.analysis().waiting()
    });
    let mut answers = Vec::new();
    for detail in [
        InspectDetail::Layers,
        InspectDetail::References,
        InspectDetail::Blocks,
        InspectDetail::Stages,
        InspectDetail::Entropy,
    ] {
        rig.session
            .analysis_input(Input::ChooseInspectDetail(detail.as_index()));
        rig.settle("the answer of an Inspect tab", |session| {
            !session.analysis().waiting()
        });
        render_all(rig);
        let window = &rig.window;
        let (title, summary) = match detail {
            InspectDetail::Layers => {
                let ui = window.global::<Layers>();
                (ui.get_title(), ui.get_summary())
            }
            InspectDetail::References => {
                let ui = window.global::<References>();
                (ui.get_title(), ui.get_summary())
            }
            InspectDetail::Blocks => {
                let ui = window.global::<Blocks>();
                (ui.get_title(), ui.get_summary())
            }
            InspectDetail::Stages => {
                let ui = window.global::<StageInspector>();
                (ui.get_title(), ui.get_summary())
            }
            _ => {
                let ui = window.global::<EntropyView>();
                (ui.get_title(), ui.get_summary())
            }
        };
        for term in ["OBU", "byte", "admitted", "qindex", "CDF"] {
            assert!(
                !title.contains(term) && !summary.contains(term),
                "{detail:?} answers with \"{term}\": {title} / {summary}"
            );
        }
        answers.push(title.to_string());
    }
    assert_eq!(
        answers,
        [
            "One picture layer",
            "Uses no other picture",
            "60 coding blocks",
            "How this area was decoded",
            "19 symbols, about 22 bits",
        ]
    );
    rig.session.analysis_input(Input::ChooseInspectDetail(0));
}

fn render_all(rig: &Rig) {
    studio_app::render_analysis(&rig.window, rig.session.analysis());
    studio_app::render_preview(
        &rig.window,
        rig.session.state(),
        rig.session.preview(),
        Dirty {
            picture: true,
            view: true,
            thumbs: true,
        },
    );
    studio_app::render_filmstrip(&rig.window, rig.session.preview());
}

fn draw_at(rig: &Rig, width: u32, height: u32) {
    rig.window.window().request_redraw();
    let mut buffer = vec![Rgb8Pixel::default(); (width * height) as usize];
    rig.platform.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, width as usize);
    });
}

fn zero_click_open_and_filmstrip(
    rig: &mut Rig,
    scratch: &Scratch,
    filmstrip_actions: &RefCell<Vec<FilmstripInput>>,
) {
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(640, 400),
        thumb: PictureBox::clamped(64, 36),
    });
    rig.session.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 8,
    });

    let path = scratch.0.join("workbench zero click.ivf");
    fs::write(&path, TIMED).unwrap_or_else(|e| unreachable!("{e}"));
    // Zero-click open: only `Input::Open`, no `TogglePlayback`, no `TimelineBuild`.
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.settle(
        "zero-click paused picture, built timeline, and decoded filmstrip",
        |session| {
            let preview_ready = session.preview().view().state == StageState::Picture
                && !session.preview().view().playing
                && session.preview().view().output.map(|o| o.ordinal) == Some(0);
            let timeline_ready = session.analysis().shown().is_some_and(|doc| {
                doc.timeline()
                    .page()
                    .is_some_and(|page| page.complete && page.verified)
            });
            let strip = session.preview().filmstrip();
            let strip_ready = strip.available
                && strip.items.len() == 3
                && strip
                    .items
                    .iter()
                    .all(|cell| cell.state == studio_app::preview::FilmstripCellState::Picture);
            preview_ready && timeline_ready && strip_ready && !session.analysis().waiting()
        },
    );
    render_all(rig);

    assert!(!rig.session.preview().view().playing);
    assert_eq!(
        rig.session.preview().view().output.map(|o| o.ordinal),
        Some(0)
    );
    assert!(rig.window.global::<TimelineUi>().get_built());

    let strip = rig.window.global::<FilmstripUi>();
    assert!(strip.get_available());
    let items = strip.get_items();
    assert_eq!(items.row_count(), 3);
    for idx in 0..3 {
        let item = items
            .row_data(idx)
            .unwrap_or_else(|| unreachable!("filmstrip item {idx}"));
        assert_eq!(item.state, FilmstripCellState::Picture);
        assert!(item.image.size().width > 0 && item.image.size().height > 0);
        assert_eq!(item.committed, idx == 0);
    }
    // The timeline marks the picture on the stage before any step.
    let timeline = rig.window.global::<TimelineUi>();
    assert_eq!(timeline.get_selected_index(), "1");
    assert!(
        timeline
            .get_bars()
            .iter()
            .next()
            .is_some_and(|bar| bar.selected)
    );
    assert!(
        timeline
            .get_rows()
            .iter()
            .next()
            .is_some_and(|row| row.selected)
    );

    // Picking output 2 from the filmstrip synchronizes preview and timeline selection.
    strip.invoke_pick(2);
    for action in filmstrip_actions.borrow_mut().drain(..) {
        rig.session.filmstrip_input(action);
    }
    rig.settle("filmstrip pick synchronizes output 2", |session| {
        session.preview().view().output.map(|o| o.ordinal) == Some(2)
            && !session.analysis().waiting()
    });
    render_all(rig);

    let items_after = rig.window.global::<FilmstripUi>().get_items();
    assert!(
        items_after
            .row_data(2)
            .is_some_and(|item| item.committed && !item.pending)
    );
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_index(), "3");
}

fn explicit_selection_wins_over_auto(rig: &mut Rig, scratch: &Scratch) {
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    let path = scratch.0.join("workbench explicit selection.ivf");
    fs::write(&path, TIMED).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    // Wait only for the open structure, then immediately assert an explicit GoTo.
    rig.settle("stream structure ready for explicit GoTo", |session| {
        session
            .analysis()
            .shown()
            .and_then(studio_app::analysis::Document::summary)
            .is_some()
    });
    rig.session.analysis_input(Input::GoTo("2410".into()));
    rig.settle(
        "explicit user selection retained after auto-init",
        |session| {
            let timeline_done = session
                .analysis()
                .shown()
                .is_some_and(|doc| doc.timeline().page().is_some_and(|page| page.complete));
            let preview_done = session.preview().view().state == StageState::Picture;
            timeline_done && preview_done && !session.analysis().waiting()
        },
    );
    render_all(rig);

    let doc = rig
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!("open document"));
    assert!(doc.user_selected());
    assert_eq!(rig.global().get_selected_offset(), "2410");
}

fn dominant_stage_splitters_focus_and_tasks(rig: &mut Rig) {
    let desktop = PhysicalSize::new(1320, 840);
    rig.window.window().set_size(desktop);
    rig.session.analysis_input(Input::ResetLayout);
    render_all(rig);
    draw_at(rig, desktop.width, desktop.height);

    assert!(!rig.global().get_navigator_open());
    assert!(rig.global().get_inspector_open());
    assert!(rig.global().get_dock_open());
    assert!(!rig.global().get_bytes_shown());
    let default_stage_height = rig.window.get_stage_px_height();
    assert!(
        default_stage_height > 360,
        "expected dominant Inspect stage (>360px), got {default_stage_height}px"
    );

    // Splitter resizing is bounded to safe layout limits.
    rig.session.analysis_input(Input::ResizeInspector(5000));
    rig.session.analysis_input(Input::ResizeDock(5000));
    render_all(rig);
    assert_eq!(
        rig.global().get_inspector_width(),
        i32::from(WorkbenchLayout::INSPECTOR_RANGE.1)
    );
    assert_eq!(
        rig.global().get_dock_height(),
        i32::from(WorkbenchLayout::DOCK_RANGE.1)
    );

    // Focus Viewer expands the stage and Escape exits cleanly.
    rig.session.analysis_input(Input::SetFocusViewer(true));
    render_all(rig);
    draw_at(rig, desktop.width, desktop.height);
    assert!(rig.global().get_focus_viewer());
    assert!(rig.window.get_stage_px_height() > default_stage_height);

    rig.inputs.borrow_mut().clear();
    rig.press(Key::Escape);
    for input in rig.inputs.borrow_mut().drain(..) {
        rig.session.analysis_input(input);
    }
    render_all(rig);
    assert!(!rig.global().get_focus_viewer());

    // Reset Layout restores default widths and pane visibility.
    rig.session.analysis_input(Input::ResetLayout);
    render_all(rig);
    let defaults = WorkbenchLayout::default();
    assert_eq!(
        rig.global().get_inspector_width(),
        i32::from(defaults.inspector_width)
    );
    assert_eq!(
        rig.global().get_dock_height(),
        i32::from(defaults.dock_height)
    );

    // Outer window size stays fixed across all 4 Analyze tasks.
    for task in [0, 1, 2, 3, 0] {
        rig.session.analysis_input(Input::ChooseTask(task));
        rig.idle("switch Analyze task");
        render_all(rig);
        assert_eq!(rig.global().get_task(), task);
        draw_at(rig, desktop.width, desktop.height);
        assert_eq!(
            rig.window.window().size(),
            desktop,
            "switching to Analyze task {task} resized the window"
        );
    }

    rig.window
        .window()
        .set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}

fn zoom_to_far_corner_selection(rig: &mut Rig, scratch: &Scratch) {
    rig.session.block_overlay_input(BlockOverlayInput::Mode(0));
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    rig.session.preview_input(PreviewInput::Resized {
        stage: PictureBox::clamped(512, 256),
        thumb: PictureBox::clamped(64, 36),
    });
    let path = scratch.0.join("workbench dense far corner.ivf");
    fs::write(&path, DENSE).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.analysis_input(Input::Open(vec![path]));
    rig.settle("dense fixture opened paused", |session| {
        session.preview().view().state == StageState::Picture
            && session.preview().view().viewer.can_sample
            && !session.analysis().waiting()
    });
    rig.session.block_overlay_input(BlockOverlayInput::Mode(1));
    rig.settle("dense partition overlay refined", |session| {
        !session.analysis().waiting()
    });
    rig.session.block_overlay_input(BlockOverlayInput::Pick {
        x: 480,
        y: 220,
        width: 512,
        height: 256,
    });
    rig.settle("far-corner block selected", |session| {
        !session.analysis().waiting()
    });
    render_all(rig);
    assert!(rig.window.global::<BlockOverlay>().get_has_selected());

    rig.session.zoom_selection();
    rig.settle("zoomed to far-corner selection", |session| {
        session.preview().view().picture.is_some_and(
            |frame| matches!(frame.header.view, PictureView::Zoom { factor, .. } if factor >= 4),
        )
    });
    let picture = rig
        .session
        .preview()
        .view()
        .picture
        .unwrap_or_else(|| unreachable!("zoomed picture"));
    let PictureView::Zoom { factor, x, y } = picture.header.view else {
        unreachable!("expected Zoom view");
    };
    assert!(factor >= 4, "expected magnification >= 4, got {factor}");
    let right = x.saturating_add(u32::from(picture.header.width));
    let bottom = y.saturating_add(u32::from(picture.header.height));
    assert!(
        (x..right).contains(&480) && (y..bottom).contains(&220),
        "expected zoomed viewport ({x}..{right}, {y}..{bottom}) to frame (480, 220)"
    );
}

fn playback_toggle_multi_doc_bytes_and_compact_layouts(rig: &mut Rig, scratch: &Scratch) {
    while rig.session.analysis().shown().is_some() {
        rig.session.analysis_input(Input::Close);
    }
    let first = scratch.0.join("workbench doc a.ivf");
    let second = scratch.0.join("workbench doc b.ivf");
    fs::write(&first, TIMED).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&second, DENSE).unwrap_or_else(|e| unreachable!("{e}"));

    rig.session.analysis_input(Input::Open(vec![first]));
    rig.settle("doc a auto-opened paused", |session| {
        session.preview().view().state == StageState::Picture && !session.analysis().waiting()
    });
    // The open selects the paused picture, and Bitstream keeps its OBU.
    assert!(
        rig.session
            .analysis()
            .shown()
            .is_some_and(|doc| doc.selected().is_some())
    );
    rig.session.analysis_input(Input::ChooseTask(1));
    rig.idle("bitstream with the OBU of the paused picture");
    assert!(
        rig.session
            .analysis()
            .shown()
            .is_some_and(|doc| doc.selected().is_some())
    );

    // Hiding bytes in Bitstream does not hide Inspect's independent byte drawer,
    // and ToggleBytes restores bytes cleanly in Bitstream.
    rig.session.analysis_input(Input::ToggleBytes);
    render_all(rig);
    assert!(!rig.global().get_bytes_shown());
    rig.session.analysis_input(Input::ChooseTask(0));
    rig.session.analysis_input(Input::SetInspectBytesOpen(true));
    rig.idle("inspect byte drawer opened independently");
    render_all(rig);
    assert!(rig.global().get_bytes_shown());
    rig.session.analysis_input(Input::ChooseTask(1));
    render_all(rig);
    assert!(!rig.global().get_bytes_shown());
    rig.session.analysis_input(Input::ToggleBytes);
    rig.idle("bitstream bytes restored");
    render_all(rig);
    assert!(rig.global().get_bytes_shown());
    rig.session.analysis_input(Input::ChooseTask(0));
    rig.session
        .analysis_input(Input::SetInspectBytesOpen(false));

    // TogglePlayback closes auto-started playback immediately and reopens on second toggle.
    rig.session.analysis_input(Input::TogglePlayback);
    assert_eq!(rig.session.preview().view().state, StageState::None);
    rig.session.analysis_input(Input::TogglePlayback);
    rig.settle("doc a playback reopened", |session| {
        session.preview().view().state == StageState::Picture
    });

    // Opening doc b and switching back to doc a preserves doc a's open picture viewer.
    rig.session.analysis_input(Input::Open(vec![second]));
    rig.settle("doc b auto-opened paused", |session| {
        session.preview().view().state == StageState::Picture && !session.analysis().waiting()
    });
    rig.session.analysis_input(Input::Show(0));
    rig.settle("doc a viewer preserved after document switch", |session| {
        session.preview().view().state == StageState::Picture
    });

    // Compact desktop (900x700) and minimum window (460x540) render cleanly across tasks.
    for (w, h) in [(900_u32, 700_u32), (460_u32, 540_u32)] {
        rig.window.window().set_size(PhysicalSize::new(w, h));
        for task in [0, 1, 2, 3, 0] {
            rig.session.analysis_input(Input::ChooseTask(task));
            rig.idle("compact task layout");
            render_all(rig);
            draw_at(rig, w, h);
        }
    }
    rig.window
        .window()
        .set_size(PhysicalSize::new(SIZE.0, SIZE.1));
}
