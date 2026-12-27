// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c08-accounting and c08-query in the compiled Analyze workspace.

use slint::language::ColorScheme;
use slint::{ComponentHandle, Model, platform::Key};
use studio_app::analysis::{ChartInput, Input, StatisticsInput};
use studio_app::{EntropyView, StatisticsUi, TimelineUi};

use super::{Rig, Scratch, overlays};

const EIGHT: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/syn-output-ci-2frame-64x64.ivf");
const TEN: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-2frame-sameref-compound-64x32-10bit-q150.ivf"
);

fn open(rig: &mut Rig, scratch: &Scratch, name: &str, data: &[u8]) {
    overlays::open(rig, scratch, name, data);
    rig.session.analysis_input(Input::ChooseTask(2));
    rig.idle("the verified timeline");
    rig.window.global::<TimelineUi>().invoke_choose_view(1);
    rig.idle("the coding tools");
}

const COSTS: &str = "Estimated block costs";

fn coding_tools(rig: &Rig) -> bool {
    rig.window.global::<TimelineUi>().get_view() == 1
}

/// The value of one fact beside the matches.
fn fact(rig: &Rig, group: &str, label: &str) -> String {
    rig.window
        .global::<StatisticsUi>()
        .get_groups()
        .iter()
        .find(|shown| shown.title == group)
        .and_then(|group| group.facts.iter().find(|fact| fact.label == label))
        .map_or_default(|fact| fact.value.to_string())
}

/// The JSON file that Save would write.
fn saved(rig: &Rig) -> serde_json::Value {
    let report = rig
        .session
        .analysis()
        .shown()
        .and_then(studio_app::analysis::Document::coding_report)
        .and_then(|report| report.json().ok())
        .unwrap_or_else(|| unreachable!("no report to save"));
    serde_json::from_slice(&report).unwrap_or_else(|e| unreachable!("{e}"))
}

pub(super) fn inspect(rig: &mut Rig, scratch: &Scratch) {
    open(rig, scratch, "coding eight.ivf", EIGHT);
    rig.window
        .global::<StatisticsUi>()
        .invoke_configure(0, 1, 0);
    rig.idle("all eight-bit costs");
    let ui = rig.window.global::<StatisticsUi>();
    for (label, value) in [
        ("File", "118 B"),
        ("Container", "56 B"),
        ("Length prefixes", "6 B"),
        ("OBU headers", "6 B"),
        ("OBU payloads", "50 B"),
    ] {
        assert_eq!(fact(rig, "File bytes", label), value);
    }
    assert_eq!(fact(rig, COSTS, "All blocks"), "about 38 bits");
    assert_eq!(ui.get_hits().row_count(), 3);
    ui.invoke_select_hit(2);
    rig.idle("the third matched leaf");
    let json = saved(rig);
    assert_eq!(json["selected"], 2);
    assert_eq!(json["page"]["hits"][2]["ordinal"], 1);
    assert_eq!(json["statistics"]["bytes"]["timeline"]["file"], 118);
    assert_eq!(
        json["statistics"]["frames"][0]["cost"]["microbits"],
        31_823_100
    );
    rig.window.global::<StatisticsUi>().invoke_timeline();
    rig.idle("the exact graph bucket");
    let timeline = rig.window.global::<TimelineUi>();
    assert_eq!(timeline.get_selected_row(), 1);
    assert!(
        timeline
            .get_chart()
            .bars
            .row_data(1)
            .is_some_and(|b| b.selected && b.item == 1)
    );
    rig.session.analysis_input(Input::Back);
    rig.idle("the saved query selection");
    assert!(coding_tools(rig));
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 2);

    // A cancelled hit must leave the previous Forward destination available.
    for jump in [
        StatisticsInput::Timeline,
        StatisticsInput::Inspect(studio_app::analysis::InspectDetail::Summary),
    ] {
        rig.session
            .analysis_input(Input::Statistics(StatisticsInput::Select(0)));
        rig.session.analysis_input(Input::Statistics(jump));
        rig.session.analysis_input(Input::Back);
        rig.idle("Back with a previous Forward destination");
        assert!(coding_tools(rig));
        assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 0);
        assert!(
            rig.session
                .analysis()
                .shown()
                .is_some_and(studio_app::analysis::Document::can_go_forward)
        );
    }

    rig.session.analysis_input(Input::Back);
    rig.idle("Back to the selection before the cancelled hit");
    assert!(coding_tools(rig));
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 2);
    rig.session.analysis_input(Input::Forward);
    rig.idle("Forward to the cancelled hit's query");
    assert!(coding_tools(rig));
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 0);
    rig.session.analysis_input(Input::Forward);
    rig.idle("Forward to the matching timeline bucket");
    assert!(!coding_tools(rig));
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 1);
    unchanged_preview_after_supersession(rig);
    change_pending_hit(rig);
    replace_pending_jumps(rig);
    check_document_switch(rig, scratch);
    check_symbols(rig, scratch);
    check_viewport(rig);
    open(rig, scratch, "first query.ivf", TEN);
    rig.window
        .global::<StatisticsUi>()
        .invoke_configure(6, 1, 0);
    rig.idle("the first query before any navigation");
    assert!(
        !rig.session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::can_go_back)
    );
    check_viewport(rig);
    repeated(rig, scratch);
}

fn unchanged_preview_after_supersession(rig: &mut Rig) {
    use studio_app::analysis::InspectDetail;

    // Put output 1 in the query origin, with output 0 available via Forward.
    for action in [
        Input::StatisticsView(1),
        Input::Statistics(StatisticsInput::Select(0)),
        Input::Statistics(StatisticsInput::Timeline),
    ] {
        rig.session.analysis_input(action);
    }
    rig.idle("the first output in Forward history");
    rig.session.analysis_input(Input::Back);
    rig.idle("the query on output 1");
    let before = rig.selected();
    rig.session
        .analysis_input(Input::Statistics(StatisticsInput::Inspect(
            InspectDetail::Entropy,
        )));
    rig.session.analysis_input(Input::ChooseInspectDetail(
        InspectDetail::Summary.as_index(),
    ));
    rig.idle("the superseded Symbols reply");
    rig.session.analysis_input(Input::SyncTimelineOutput(1));
    rig.idle("the unchanged preview selection");
    assert_eq!(rig.selected(), before);
    assert!(
        rig.session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::can_go_forward)
    );
    rig.session.analysis_input(Input::Back);
    rig.idle("the query after a superseded Symbols request");
    assert!(coding_tools(rig));
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 0);
    rig.session.analysis_input(Input::Forward);
    rig.idle("Forward after preview synchronization");
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 0);
    rig.session.analysis_input(Input::Back);
    rig.idle("the query on output 1 again");
    rig.session.analysis_input(Input::StatisticsView(0));
    rig.idle("the frame timeline");
}

fn replace_pending_jumps(rig: &mut Rig) {
    use studio_domain::statistics::{BlockFilter, CapturePolicy};

    let before = rig.selected();
    let Some((_, super::Position::Row(position))) = before else {
        unreachable!("the second coded frame has a navigator row");
    };
    let Some(doc) = rig.session.analysis().shown() else {
        unreachable!("the document is open");
    };
    let slot = i32::try_from(position - doc.top()).unwrap_or_else(|_| unreachable!());
    // Replace both jumps before the session can receive a locate reply.
    for action in [
        Input::StatisticsView(1),
        Input::Statistics(StatisticsInput::Select(0)),
        Input::Statistics(StatisticsInput::Timeline),
        Input::StatisticsView(1),
        Input::Statistics(StatisticsInput::Read(
            CapturePolicy::default(),
            BlockFilter::default(),
        )),
    ] {
        rig.session.analysis_input(action);
    }
    rig.idle("the replacement capture");
    assert_eq!(rig.selected(), before);
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 1);
    assert_eq!(rig.window.global::<StatisticsUi>().get_retained(), 3);

    rig.session
        .analysis_input(Input::Statistics(StatisticsInput::Inspect(
            studio_app::analysis::InspectDetail::Summary,
        )));
    rig.session.analysis_input(Input::RowClicked(slot));
    rig.session.analysis_input(Input::Back);
    rig.idle("Back after a click on the same row");
    assert_eq!(rig.selected(), before);
    assert!(coding_tools(rig));
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 0);
    rig.session.analysis_input(Input::Forward);
    rig.idle("Forward to a manual row selection");
    assert_eq!(rig.selected(), before);
    assert_eq!(
        rig.session.analysis().workbench().task,
        studio_app::analysis::AnalyzeTask::Statistics
    );
}

fn change_pending_hit(rig: &mut Rig) {
    use studio_app::analysis::InspectDetail;

    let before = rig.selected();
    for action in [
        Input::StatisticsView(1),
        Input::Statistics(StatisticsInput::Select(0)),
        Input::Statistics(StatisticsInput::Timeline),
        Input::StatisticsView(1),
        Input::Statistics(StatisticsInput::Select(2)),
    ] {
        rig.session.analysis_input(action);
    }
    rig.idle("the stale locate for the first hit");
    assert_eq!(rig.selected(), before);
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 1);
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 2);
    rig.session.analysis_input(Input::Back);
    rig.idle("the query before the stale locate");
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 0);

    rig.session
        .analysis_input(Input::Statistics(StatisticsInput::Inspect(
            InspectDetail::Entropy,
        )));
    rig.session.analysis_input(Input::SyncTimelineOutput(1));
    rig.session.analysis_input(Input::SyncTimelineOutput(0));
    rig.session.analysis_input(Input::ChooseInspectDetail(
        InspectDetail::Summary.as_index(),
    ));
    rig.idle("the latest preview output after a refused Symbols jump");
    assert_eq!(
        rig.session
            .analysis()
            .shown()
            .and_then(|d| d.timeline().selection()?.output_ordinal),
        Some(0)
    );
    assert_ne!(rig.selected(), before);
    rig.session.analysis_input(Input::Back);
    rig.idle("the query before the preview moved");
    assert_eq!(rig.selected(), before);
    assert!(coding_tools(rig));
    rig.session.analysis_input(Input::StatisticsView(0));
    rig.idle("the restored timeline");
}

fn check_document_switch(rig: &mut Rig, scratch: &Scratch) {
    let before = rig.selected();
    for action in [
        Input::StatisticsView(1),
        Input::Statistics(StatisticsInput::Select(0)),
        Input::Statistics(StatisticsInput::Timeline),
    ] {
        rig.session.analysis_input(action);
    }
    overlays::append(rig, scratch, "second coding document.ivf", TEN);
    rig.session.analysis_input(Input::ChooseTask(2));
    rig.idle("the second timeline");
    rig.window.global::<TimelineUi>().invoke_choose_view(1);
    rig.idle("the second coding query");
    rig.window
        .global::<StatisticsUi>()
        .invoke_configure(6, 1, 0);
    rig.idle("the second document's draft");
    let ui = rig.window.global::<StatisticsUi>();
    assert_eq!((ui.get_tool(), ui.get_costs_choice()), (6, 1));
    rig.session.analysis_input(Input::Show(0));
    rig.idle("the first document after the cancelled jump");
    assert_eq!(rig.selected(), before);
    rig.session.analysis_input(Input::Back);
    rig.idle("the original query after reopening the document");
    let ui = rig.window.global::<StatisticsUi>();
    assert!(coding_tools(rig));
    assert_eq!(ui.get_selected(), 0);
    assert_eq!((ui.get_tool(), ui.get_costs_choice()), (0, 0));
    ui.invoke_configure(1, 1, 0);
    rig.idle("the first document's draft");
    for (index, settings) in [(1, (6, 1)), (0, (1, 1))] {
        rig.session.analysis_input(Input::Show(index));
        rig.idle("the requested document's own settings");
        let ui = rig.window.global::<StatisticsUi>();
        assert!(coding_tools(rig));
        assert_eq!((ui.get_tool(), ui.get_costs_choice()), settings);
    }
    // The result is for the settings that the controls show.
    assert_eq!(saved(rig)["statistics"]["key"]["filter"]["tool"], "intra");
    rig.window
        .global::<StatisticsUi>()
        .invoke_configure(0, 0, 0);
    rig.idle("the query of all blocks");

    rig.session
        .analysis_input(Input::Statistics(StatisticsInput::Timeline));
    rig.session.analysis_input(Input::Show(0));
    rig.idle("the jump in the same document");
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 0);
    rig.session.analysis_input(Input::TogglePlayback);
    rig.idle("the closed picture");
    assert!(
        !rig.session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::playback_open)
    );
    for action in [
        Input::StatisticsView(1),
        Input::Statistics(StatisticsInput::Select(2)),
        Input::Statistics(StatisticsInput::Timeline),
    ] {
        rig.session.analysis_input(action);
    }
    rig.idle("the other output");
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 1);
    rig.session.analysis_input(Input::Back);
    rig.idle("Back to the query with playback closed");
    assert!(
        !rig.session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::playback_open)
    );
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 0);
    rig.session.analysis_input(Input::Forward);
    rig.idle("Forward to the open picture");
    assert!(
        rig.session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::playback_open)
    );
    assert_eq!(rig.window.global::<TimelineUi>().get_selected_row(), 1);
}

/// The Entropy tab reads the symbols of the block when it is shown.
fn symbols_without_a_click(rig: &mut Rig) {
    rig.idle("symbols of the matched block");
    let entropy = rig.window.global::<EntropyView>();
    assert!(
        entropy.get_rows().row_count() > 0 && !entropy.get_can_read(),
        "{}",
        entropy.get_status()
    );
}

fn check_viewport(rig: &mut Rig) {
    use studio_app::preview::Input as PreviewInput;
    use studio_domain::preview::PictureView;

    let output = rig.session.preview().view().output.map(|o| o.ordinal);
    rig.session.preview_input(PreviewInput::Zoom(16));
    rig.settle("zoom on the original output", |session| {
        let view = session.preview().view();
        view.viewer.can_sample && view.viewer.magnification == 16
    });
    rig.session
        .preview_input(PreviewInput::Pan { dx: 0, dy: 1024 });
    rig.settle("the crop below the adaptive MVD block", |session| {
        let view = session.preview().view();
        view.viewer.can_sample
            && view
                .picture
                .is_some_and(|p| matches!(p.header.view, PictureView::Zoom {y, ..} if y >= 16))
    });
    let crop = rig.session.preview().view().picture.map(|p| p.header.view);
    if !coding_tools(rig) {
        rig.session.analysis_input(Input::ChooseTask(2));
        rig.session.analysis_input(Input::StatisticsView(1));
        rig.idle("the query over a cropped picture");
    }
    rig.window.global::<StatisticsUi>().invoke_symbols();
    rig.settle(
        "the adaptive MVD block outside the original viewport",
        |session| session.analysis().selected_block().is_some() && !session.analysis().waiting(),
    );
    symbols_without_a_click(rig);
    assert_eq!(
        rig.session.preview().view().picture.map(|p| p.header.view),
        Some(PictureView::Fit)
    );
    rig.session.analysis_input(Input::Back);
    rig.settle("the original zoom and crop", |session| {
        session.preview().view().picture.map(|p| p.header.view) == crop
            && session.preview().view().output.map(|o| o.ordinal) == output
            && !session.analysis().waiting()
    });
    assert!(coding_tools(rig));
    rig.session.analysis_input(Input::Forward);
    rig.settle("the visible block on Forward", |session| {
        session.analysis().selected_block().is_some() && !session.analysis().waiting()
    });
    symbols_without_a_click(rig);
}

fn check_symbols(rig: &mut Rig, scratch: &Scratch) {
    open(rig, scratch, "coding ten.ivf", TEN);
    rig.window
        .global::<StatisticsUi>()
        .invoke_configure(6, 1, 0);
    rig.idle("the adaptive MVD match");
    let ui = rig.window.global::<StatisticsUi>();
    assert_eq!(ui.get_retained(), 1);
    assert_eq!(
        fact(rig, "Blocks for luma and chroma", "Adaptive MVD"),
        "1 of 1 inter blocks"
    );
    assert!(ui.get_frame().contains("byte 207"));
    assert!(ui.get_frame().contains("64×16 at 0, 0"));
    assert_eq!(fact(rig, COSTS, "All blocks"), "about 1,556 bits");
    replace_pending_inspect(rig);
    // Back arrives before the session receives the locate reply.
    rig.session
        .analysis_input(Input::Statistics(StatisticsInput::Inspect(
            studio_app::analysis::InspectDetail::Entropy,
        )));
    rig.session.analysis_input(Input::Back);
    rig.idle("Back before the block locate completes");
    assert!(coding_tools(rig));
    assert!(
        rig.window
            .global::<StatisticsUi>()
            .get_frame()
            .contains("byte 207")
    );
    rig.tab_to(Key::Return, |input| {
        matches!(
            input,
            Input::Statistics(StatisticsInput::Inspect(
                studio_app::analysis::InspectDetail::Entropy
            ))
        )
    });
    rig.snapshot(ColorScheme::Light, 1.0, "coding-light.ppm");
    rig.snapshot(ColorScheme::Dark, 2.0, "coding-dark.ppm");
    rig.settle("the matched output", |session| {
        session
            .preview()
            .view()
            .output
            .is_some_and(|o| o.coded_offset == Some(207))
            && !session.analysis().waiting()
    });
    let selected = rig.session.analysis().selected_block();
    assert!(
        selected.is_some_and(|(byte, id)| byte == 207 && id.coded.height == 16 && id.coded.y == 0),
        "{selected:?}"
    );
    symbols_without_a_click(rig);
    rig.session.analysis_input(Input::Back);
    rig.idle("Back from the symbol inspector");
    assert!(
        rig.window
            .global::<StatisticsUi>()
            .get_frame()
            .contains("byte 207")
    );
    rig.session.analysis_input(Input::Forward);
    rig.settle("Forward to the matching block", |session| {
        session
            .preview()
            .view()
            .output
            .is_some_and(|o| o.coded_offset == Some(207))
            && !session.analysis().waiting()
    });
    symbols_without_a_click(rig);
    assert_eq!(rig.session.analysis().selected_block(), selected);
    assert_eq!(
        rig.session.analysis().workbench().task,
        studio_app::analysis::AnalyzeTask::Inspect
    );
    rig.session.analysis_input(Input::Back);
    rig.idle("the query before a preview sync");
    rig.session
        .analysis_input(Input::Statistics(StatisticsInput::Inspect(
            studio_app::analysis::InspectDetail::Summary,
        )));
    // Both the filmstrip and the preview use this input for the old output.
    rig.session.analysis_input(Input::SyncTimelineOutput(0));
    rig.settle(
        "the matched block despite an earlier preview output",
        |session| {
            session
                .preview()
                .view()
                .output
                .is_some_and(|o| o.ordinal == 1)
                && !session.analysis().waiting()
        },
    );
    assert_eq!(rig.session.analysis().selected_block(), selected);
    assert_eq!(
        rig.session.preview().view().output.map(|o| o.ordinal),
        Some(1)
    );
}

fn replace_pending_inspect(rig: &mut Rig) {
    use studio_app::analysis::InspectDetail;
    use studio_domain::statistics::{BlockFilter, CapturePolicy, Tool};

    let cursor = |rig: &Rig| rig.session.analysis().shown().map(|doc| doc.bytes().cursor);
    let before = (rig.selected(), cursor(rig));
    assert_ne!(before.1, Some(207));
    for detail in [InspectDetail::Summary, InspectDetail::Entropy] {
        rig.session
            .analysis_input(Input::Statistics(StatisticsInput::Inspect(detail)));
        assert_eq!(cursor(rig), before.1);
        assert_eq!(rig.session.analysis().selected_block_rect(), None);
        rig.session.analysis_input(Input::ChooseTask(2));
        rig.session.analysis_input(Input::StatisticsView(1));
        rig.session
            .analysis_input(Input::Statistics(StatisticsInput::Read(
                CapturePolicy {
                    costs: true,
                    ..CapturePolicy::default()
                },
                BlockFilter {
                    tool: Some(Tool::AdaptiveMvd),
                    ..BlockFilter::default()
                },
            )));
        rig.idle("the replacement capture after an Inspect jump");
        assert_eq!((rig.selected(), cursor(rig)), before);
        assert_eq!(rig.session.analysis().selected_block_rect(), None);
        assert_eq!(
            rig.session.preview().view().output.map(|o| o.ordinal),
            Some(0)
        );
        assert!(
            rig.window
                .global::<StatisticsUi>()
                .get_frame()
                .contains("byte 207")
        );
    }
}

/// [`TEN`] `count` times: two frames and eight blocks for each.
fn repeat(count: u32) -> Vec<u8> {
    let mut bytes = TEN[..32].to_vec();
    bytes[24..28].copy_from_slice(&(2 * count).to_le_bytes());
    for _ in 0..count {
        bytes.extend_from_slice(&TEN[32..]);
    }
    bytes
}

fn repeated(rig: &mut Rig, scratch: &Scratch) {
    open(rig, scratch, "coding long.ivf", &repeat(80));
    rig.window
        .global::<StatisticsUi>()
        .invoke_configure(0, 0, 0);
    rig.idle("the whole stream");
    let ui = rig.window.global::<StatisticsUi>();
    assert_eq!(ui.get_retained(), 640);
    assert!(ui.get_hits().row_count() >= 16);
    assert_eq!(ui.get_result(), "");
    for (label, value) in [
        ("Read", "160 of 160"),
        ("Coverage", "Complete"),
        ("Operating point", "Stream default"),
    ] {
        assert_eq!(fact(rig, "Frames", label), value);
    }
    assert!(!ui.get_can_resume() && !ui.get_can_run());
    let mut times = Vec::new();
    for index in [16, 128, 511, 639] {
        let start = std::time::Instant::now();
        rig.window.global::<StatisticsUi>().invoke_select_hit(index);
        rig.idle("next hit page");
        let _ = rig.pixels();
        times.push(start.elapsed());
        assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), index);
    }
    eprintln!("Statistics page selection through software redraw {times:?}");
    assert!(
        rig.window
            .global::<StatisticsUi>()
            .get_frame()
            .contains("Coded 160")
    );
    sampled_and_short(rig);
    // Long enough to stop twice before the end.
    open(rig, scratch, "coding stop.ivf", &repeat(4000));
    stop_and_continue(rig);
    rig.session.analysis_input(Input::ChooseTask(0));
}

/// A stop keeps the frames read so far, and Continue adds to them.
fn stop_and_continue(rig: &mut Rig) {
    let ui = rig.window.global::<StatisticsUi>();
    ui.invoke_configure(0, 1, 0);
    rig.settle("the first costs", |session| {
        session
            .analysis()
            .shown()
            .is_some_and(|doc| doc.coding_progress().0 > 0)
    });
    let mut before = 0;
    for step in 0..2 {
        rig.window.global::<StatisticsUi>().invoke_cancel();
        rig.idle("the stopped statistics");
        let ui = rig.window.global::<StatisticsUi>();
        assert!(!ui.get_busy() && ui.get_can_resume());
        assert!(ui.get_result().contains("Stopped after"));
        assert!(ui.get_result().contains("Select Continue"));
        assert!(fact(rig, COSTS, "All blocks").ends_with(" bits"));
        let report = saved(rig);
        assert_eq!(report["statistics"]["end"], "cancelled");
        assert_eq!(report["coverage"], "partial");
        let frames = report["statistics"]["frames"]
            .as_array()
            .map_or(0, Vec::len);
        assert!(frames > before, "{frames} after {before}");
        let ui = rig.window.global::<StatisticsUi>();
        assert!(ui.get_retained() > 0 && ui.get_hits().row_count() > 0);
        before = frames;
        if step == 0 {
            rig.window.global::<StatisticsUi>().invoke_timeline();
            rig.idle("the frame of the match");
            rig.session.analysis_input(Input::StatisticsView(1));
            rig.window.global::<StatisticsUi>().invoke_resume();
            rig.settle("the continued capture", |_| true);
            let ui = rig.window.global::<StatisticsUi>();
            assert!(ui.get_result().contains("Shows the first"));
            assert!(!ui.get_result().contains("Select Continue"));
            // Back to the match does not disturb the capture.
            rig.session.analysis_input(Input::Back);
            rig.settle("Back during the capture", |_| true);
            let ui = rig.window.global::<StatisticsUi>();
            assert!(coding_tools(rig) && ui.get_busy() && ui.get_can_cancel());
            rig.settle("the next costs", |session| {
                session
                    .analysis()
                    .shown()
                    .is_some_and(|doc| doc.coding_progress().0 > before as u64)
            });
        }
    }
}

fn sampled_and_short(rig: &mut Rig) {
    use studio_domain::statistics::{BlockFilter, CapturePolicy};
    let read = |policy| Input::Statistics(StatisticsInput::Read(policy, BlockFilter::default()));
    rig.session.analysis_input(read(CapturePolicy {
        stride: 2,
        ..CapturePolicy::default()
    }));
    rig.idle("the sampled range");
    let ui = rig.window.global::<StatisticsUi>();
    assert_eq!(ui.get_retained(), 480);
    ui.invoke_select_hit(191);
    rig.idle("sampled ordinal 62");
    rig.window.global::<StatisticsUi>().invoke_timeline();
    rig.idle("the exact sampled bucket");
    let timeline = rig.window.global::<TimelineUi>();
    assert_eq!(timeline.get_selected_row(), 62);
    assert!(
        timeline
            .get_chart()
            .bars
            .iter()
            .any(|b| b.selected && b.item == 62)
    );

    rig.session.analysis_input(Input::Chart(ChartInput::Zoom {
        factor: 4.0,
        at: Some(1.0),
    }));
    rig.idle("the frames after the selected frame");
    assert!(
        rig.window
            .global::<TimelineUi>()
            .get_chart()
            .bars
            .iter()
            .all(|bar| !bar.selected)
    );
    rig.session.analysis_input(Input::StatisticsView(1));
    rig.session
        .analysis_input(Input::Statistics(StatisticsInput::Select(0)));
    rig.session.analysis_input(Input::Back);
    rig.idle("the saved hit despite a superseded page");
    assert_eq!(rig.window.global::<StatisticsUi>().get_selected(), 191);
    assert!(
        rig.window
            .global::<StatisticsUi>()
            .get_frame()
            .contains("Coded 63")
    );

    rig.session.analysis_input(Input::Forward);
    rig.idle("Forward to the sampled bucket");
    let bars = rig.window.global::<TimelineUi>().get_chart().bars;
    assert!(bars.iter().any(|b| b.selected && b.item == 62));
    rig.session.analysis_input(Input::StatisticsView(1));
    // Frame 62 is selected, and the query still reads each second frame.
    let ui = rig.window.global::<StatisticsUi>();
    ui.invoke_configure(0, 0, 1);
    rig.idle("the selected frame and the rest");
    let ui = rig.window.global::<StatisticsUi>();
    assert_eq!(fact(rig, "Frames", "Read"), "49 of 160");
    assert_eq!(fact(rig, "Frames", "Not read"), "1–62, 160");
    ui.invoke_configure(0, 0, 2);
    rig.idle("only the selected frame");
    let ui = rig.window.global::<StatisticsUi>();
    assert_eq!(fact(rig, "Frames", "Read"), "1 of 160");
    assert_eq!(fact(rig, "Frames", "Not read"), "1–62, 64–160");
    assert!(ui.get_can_run() && !ui.get_can_resume());
    rig.session.analysis_input(Input::Back);
    rig.idle("Back to an expired query");
    assert!(
        rig.session
            .analysis()
            .shown()
            .and_then(|doc| doc.notice())
            .is_some_and(|text| text.contains("query expired"))
    );
}
