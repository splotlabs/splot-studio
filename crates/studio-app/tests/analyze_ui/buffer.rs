// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c12-buffer-events. The independent calculations are next to the engine fixtures.
use super::*;
use slint::Model;
use std::path::Path;
use studio_app::analysis::LayerInput;
use studio_app::{BarTone, BufferUi, ChartMove, Fact, Layers};
use studio_domain::analysis::{DocumentSummary, ObuTypeCount, Problem, ProblemKind, ScanOutcome};

const GRAPH: &str = "Bits in the buffer before each event. Left and Right select an event, Plus and Minus zoom. The list has the exact values.";

/// 0 the frames, 1 the coding tools, 2 the buffer.
fn choose_view(viewer: &Viewer<'_>, view: i32) {
    viewer
        .window
        .global::<TimelineUi>()
        .invoke_choose_view(view);
}

fn view(viewer: &Viewer<'_>) -> i32 {
    viewer.window.global::<TimelineUi>().get_view()
}

fn open(viewer: &mut Viewer<'_>, scratch: &ScratchDir, name: &str) {
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join(format!("{name}.obu"));
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../studio-engine/tests/inspect/fixtures")
        .join(format!("c12-{name}.obu"));
    fs::copy(fixture, &path).unwrap_or_else(|e| unreachable!("{e}"));
    viewer
        .session
        .analysis_input(AnalysisInput::Open(vec![path]));
    viewer.settle();
    viewer.session.analysis_input(AnalysisInput::ChooseTask(2));
    viewer.settle();
    let ui = viewer.window.global::<BufferUi>();
    choose_view(viewer, 2);
    viewer.settle();
    assert!(view(viewer) == 2, "{name} · {}", ui.get_status());
    ui.invoke_read();
    viewer.settle();
}

fn count(viewer: &Viewer<'_>) -> usize {
    viewer.window.global::<BufferUi>().get_rows().row_count()
}

fn value(facts: &slint::ModelRc<Fact>, label: &str) -> String {
    facts
        .iter()
        .find(|fact| fact.label == label)
        .map_or_default(|fact| fact.value.to_string())
}

/// A fact of the selected event.
fn event(viewer: &Viewer<'_>, label: &str) -> String {
    value(&viewer.window.global::<BufferUi>().get_event(), label)
}

fn select(viewer: &mut Viewer<'_>, event: i32) {
    viewer
        .window
        .global::<BufferUi>()
        .invoke_select_event(event);
    viewer.settle();
}

/// A link of the selected event, and the byte that it goes to.
type Link = (fn(&BufferUi<'_>), u64);

/// Follows each link and goes back.
fn check_links(viewer: &mut Viewer<'_>, links: &[Link]) {
    let ui = viewer.window.global::<BufferUi>();
    let selected = ui.get_selected();
    for (follow, byte) in links {
        follow(&ui);
        viewer.settle();
        assert_eq!(
            viewer.session.analysis().shown().map(|d| d.bytes().cursor),
            Some(*byte)
        );
        viewer.session.analysis_input(AnalysisInput::Back);
        viewer.settle();
        assert!(view(viewer) == 2 && ui.get_selected() == selected);
    }
}

pub(super) fn inspect(
    platform: &MinimalSoftwareWindow,
    viewer: &mut Viewer<'_>,
    scratch: &ScratchDir,
) {
    let window = viewer.window;
    let ui = window.global::<BufferUi>();
    let analysis = window.global::<Analysis>();
    let size = window.window().size();
    window.window().set_size(PhysicalSize::new(1320, 840));
    open(viewer, scratch, "8bit");
    assert_eq!((count(viewer), ui.get_events()), (12, "12".into()));
    assert_eq!(ui.get_peak(), "1,688 bits, 0.1% of capacity");
    assert_eq!(ui.get_capacity(), "1,500,000 bits");
    assert!(ui.get_problems().is_empty() && ui.get_underflow().is_empty());
    assert!(ui.get_peak_marked());
    check_rows(viewer);
    render_once(platform, window);
    activate_button(platform, window, &ui.get_peak());
    viewer.settle();
    assert_eq!(ui.get_selected(), 5);
    focus_control(platform, window, GRAPH);
    press(window, Key::RightArrow);
    viewer.settle();
    assert_eq!(ui.get_selected(), 6);
    assert_eq!(event(viewer, "Time"), "0.5 s (1/2)");
    assert_eq!(event(viewer, "Group size"), "1,248 bits");
    assert_eq!(event(viewer, "Length prefixes"), "40 bits of the group");
    ui.invoke_follow_timing();
    viewer.settle();
    assert_eq!(analysis.get_task(), 1);
    assert_eq!(analysis.get_evidence_tab(), 1);
    assert_eq!(
        viewer.session.analysis().shown().map(|d| d.bytes().cursor),
        Some(51)
    );
    let slot = analysis.get_evidence_selected() - analysis.get_evidence_first();
    assert!(
        usize::try_from(slot)
            .ok()
            .and_then(|slot| analysis.get_evidence_rows().row_data(slot))
            .is_some_and(|row| row.label == "br_time"),
        "{} {:?}",
        analysis.get_evidence_note(),
        analysis
            .get_evidence_rows()
            .iter()
            .map(|r| r.label)
            .collect::<Vec<_>>()
    );
    viewer.session.analysis_input(AnalysisInput::Back);
    viewer.settle();
    assert_eq!(analysis.get_task(), 2);
    assert!(view(viewer) == 2 && ui.get_selected() == 6 && ui.get_can_show_picture());
    check_links(
        viewer,
        &[
            (|ui| ui.invoke_follow_sequence(), 3),
            (|ui| ui.invoke_follow_content(), 37),
            (|ui| ui.invoke_follow_frame(), 53),
        ],
    );
    // Return on the chart opens the picture, as a double click does.
    render_once(platform, window);
    activate_button(platform, window, GRAPH);
    viewer.settle();
    assert_eq!(analysis.get_task(), 0);
    assert_eq!(
        viewer
            .session
            .analysis()
            .shown()
            .and_then(|d| d.timeline().selection())
            .map(|s| (s.coded_offset, s.output_ordinal)),
        Some((53, Some(0)))
    );
    viewer.session.analysis_input(AnalysisInput::Back);
    viewer.settle();
    assert!(view(viewer) == 2 && ui.get_selected() == 6);
    replace_link(viewer);

    open(viewer, scratch, "10bit");
    assert!(ui.get_peak().starts_with("2,488 bits"));
    select(viewer, 8);
    assert_eq!(event(viewer, "Time"), "0.54 s (27/50)");
    assert_eq!(event(viewer, "Before"), "336 bits");
    assert_eq!(event(viewer, "After"), "168 bits");
    check_links(
        viewer,
        &[
            (|ui| ui.invoke_follow_timing(), 273),
            (|ui| ui.invoke_follow_frame(), 275),
        ],
    );
    extremes(platform, viewer, scratch);
    all_pages(platform, viewer, scratch);
    stale(viewer);
    layer_and_partial(viewer, scratch);
    viewer
        .session
        .analysis_input(AnalysisInput::SetInspectBytesOpen(false));
    window.window().set_size(size);
}

fn extremes(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let ui = viewer.window.global::<BufferUi>();
    open(viewer, scratch, "underflow");
    assert_eq!(ui.get_problems(), "Underflow");
    assert_eq!(ui.get_underflow(), "Event 2");
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Event 2");
    viewer.settle();
    assert_eq!(ui.get_selected(), 1);
    assert_eq!(event(viewer, "Action"), "Underflow");
    assert_eq!(event(viewer, "Time"), "0.000011 s (1/90000)");
    assert_eq!(event(viewer, "Before"), "16.667 bits (50/3)");
    assert_eq!(event(viewer, "After"), "16.667 bits (50/3)");
    check_links(
        viewer,
        &[
            (|ui| ui.invoke_follow_timing(), 47),
            (|ui| ui.invoke_follow_frame(), 49),
        ],
    );
    open(viewer, scratch, "overflow");
    assert_eq!(ui.get_problems(), "Overflow");
    assert!(
        !ui.get_peak_marked(),
        "the peak has the colour of the overflow"
    );
    assert_eq!(ui.get_peak(), "1,501,272 bits, 100.1% of capacity");
    assert_eq!(ui.get_peak_event(), 2);
    // The bars come near the capacity, so the chart has its line.
    let chart = ui.get_chart();
    assert!((chart.capacity - 0.75).abs() < 0.001, "{}", chart.capacity);
    assert!(
        chart
            .bars
            .row_data(3)
            .is_some_and(|bar| bar.tone == BarTone::Problem)
    );
    assert!(
        ui.get_rows()
            .row_data(1)
            .is_some_and(|row| row.action.starts_with("Removal must wait"))
    );
    select(viewer, 3);
    assert_eq!(event(viewer, "Action"), "Removal, overflow");
    assert_eq!(event(viewer, "Time"), "1.04 s (26/25)");
    assert_eq!(event(viewer, "Before"), "1,501,272 bits");
    assert_eq!(event(viewer, "After"), "0 bits");
    check_links(
        viewer,
        &[
            (|ui| ui.invoke_follow_timing(), 51),
            (|ui| ui.invoke_follow_frame(), 187_556),
        ],
    );
    open(viewer, scratch, "missing");
    assert_eq!(
        ui.get_status(),
        "The stream does not have decoder timing for each frame, so its buffer is unknown."
    );
    assert!(count(viewer) == 0 && ui.get_event().row_count() == 0);
    assert!(!ui.get_busy() && !ui.get_can_run());
}

fn all_pages(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let window = viewer.window;
    let ui = window.global::<BufferUi>();
    // A new clock starts a new page, its time and its groups at zero.
    open(viewer, scratch, "reset");
    assert_eq!((count(viewer), ui.get_clocks()), (16, 2));
    let row = |at| ui.get_rows().row_data(at).unwrap_or_default();
    assert_eq!((row(11).clock, row(12).clock), ("1".into(), "2".into()));
    assert_eq!(
        (row(12).time, row(12).group),
        ("0.000000".into(), "1".into())
    );
    select(viewer, 12);
    assert_eq!(value(&ui.get_clock(), "Clock"), "2 of 2");
    assert_eq!(value(&ui.get_clock(), "Starts at"), "Event 13");
    assert_eq!(
        value(&ui.get_clock(), "Decoder delay"),
        "30,000 ticks at 90 kHz"
    );
    check_links(viewer, &[(|ui| ui.invoke_follow_sequence(), 214)]);

    // Nothing shows until the last page is here.
    open(viewer, scratch, "dense");
    ui.invoke_read();
    let second =
        |e: &Event| matches!(e, Event::AnalysisBufferReady { report } if report.first == 64);
    let (route, next) = viewer.hold(second);
    viewer.flush();
    assert!(ui.get_busy() && count(viewer) == 0 && !ui.get_status().is_empty());
    viewer.session.deliver(route, next, Instant::now());
    viewer.settle();
    assert_eq!((count(viewer), ui.get_peak_event()), (96, 47));
    assert!(ui.get_peak().starts_with("5,192 bits"));
    select(viewer, 64);
    assert_eq!(event(viewer, "Time"), "0.82 s (41/50)");
    assert_eq!(event(viewer, "Before"), "2,624 bits");
    assert_eq!(event(viewer, "After"), "2,456 bits");
    check_links(viewer, &[(|ui| ui.invoke_follow_timing(), 325)]);

    // The chart and the list have the same selection.
    ui.invoke_move_chart(ChartMove::Zoom, 4.0, -1.0);
    viewer.settle();
    let zoomed = ui.get_chart();
    assert!((zoomed.view_size - 0.25).abs() < 0.001 && ui.get_selected() == 64);
    render_once(platform, window);
    focus_control(platform, window, GRAPH);
    press(window, Key::End);
    viewer.settle();
    let end = ui.get_chart();
    assert_eq!(ui.get_selected(), 95);
    assert!((end.view_start + end.view_size - 1.0).abs() < 0.001);
    assert!(end.bars.iter().any(|bar| bar.selected && bar.item == 95));
    press(window, Key::RightArrow);
    press(window, Key::Home);
    viewer.settle();
    assert_eq!(ui.get_selected(), 0);

    // A page of another clock does not continue these events.
    ui.invoke_read();
    let (route, mut wrong) = viewer.hold(second);
    if let Delivery::Event(reply) = &mut wrong
        && let Event::AnalysisBufferReady { report } = &mut reply.body
        && let Ok(page) = &mut report.result
    {
        page.clock.layer += 1;
    }
    viewer.session.deliver(route, wrong, Instant::now());
    viewer.settle();
    assert!(ui.get_status().contains("does not match") && count(viewer) == 0);
    assert!(ui.get_can_run());
}

fn stale(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<BufferUi>();
    ui.invoke_read();
    let (route, late) = viewer.hold(|e| matches!(e, Event::Hello { .. }));
    ui.invoke_cancel();
    viewer.flush();
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(ui.get_status().contains("stopped"));
    ui.invoke_read();
    let (route, late) = viewer.hold(|e| matches!(e, Event::AnalysisBufferReady { .. }));
    ui.invoke_cancel();
    viewer.flush();
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert!(ui.get_status().contains("stopped") && count(viewer) == 0);
    ui.invoke_read();
    let (route, mut wrong) = viewer.hold(|e| matches!(e, Event::AnalysisBufferReady { .. }));
    if let Delivery::Event(reply) = &mut wrong
        && let Event::AnalysisBufferReady { report } = &mut reply.body
    {
        report.key.schema += 1;
    }
    viewer.session.deliver(route, wrong, Instant::now());
    viewer.settle();
    assert!(ui.get_status().contains("does not match") && count(viewer) == 0);
    ui.invoke_read();
    let (route, pending) = viewer.hold(|e| matches!(e, Event::AnalysisBufferReady { .. }));
    let Delivery::Event(mut reply) = pending else {
        unreachable!()
    };
    let Event::AnalysisBufferReady { report } = reply.body else {
        unreachable!()
    };
    reply.body = Event::AnalysisFailed {
        document: report.key.document,
        code: studio_domain::analysis::AnalysisFailure::SourceChanged,
        message: "The source changed.".into(),
        file: None,
    };
    viewer
        .session
        .deliver(route, Delivery::Event(reply), Instant::now());
    viewer.flush();
    assert_eq!((view(viewer), count(viewer)), (0, 0));
    assert!(
        viewer
            .session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::source_changed)
    );
}

/// Opens a stream as if it had decoder timing. No test stream has both timing
/// and operating points.
fn open_with_timing(viewer: &mut Viewer<'_>, path: &Path, change: impl Fn(&mut DocumentSummary)) {
    viewer
        .session
        .analysis_input(AnalysisInput::Open(vec![path.to_owned()]));
    let (route, mut opened) = viewer.hold(|e| matches!(e, Event::AnalysisOpened { .. }));
    if let Delivery::Event(reply) = &mut opened
        && let Event::AnalysisOpened { summary, .. } = &mut reply.body
    {
        summary.obu_types.push(ObuTypeCount {
            obu_type: 15,
            type_name: "OBU_BUFFER_REMOVAL_TIMING".into(),
            frame_bearing: false,
            count: 1,
        });
        change(summary);
    }
    viewer.session.deliver(route, opened, Instant::now());
    viewer.settle();
}

fn layer_and_partial(viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let ui = viewer.window.global::<BufferUi>();
    viewer.session.analysis_input(AnalysisInput::Close);
    let path = scratch.0.join("points.obu");
    fs::write(
        &path,
        include_bytes!(
            "../../../studio-engine/tests/preview/fixtures/syn-msdo-ops-random-access.obu"
        ),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    viewer
        .session
        .analysis_input(AnalysisInput::Open(vec![path.clone()]));
    viewer.settle();
    viewer.session.analysis_input(AnalysisInput::ChooseTask(2));
    viewer.settle();
    // A stream without decoder timing has no Buffer, also not from a key.
    let views = viewer.window.global::<TimelineUi>();
    assert!(!views.get_has_buffer());
    choose_view(viewer, 2);
    ui.invoke_read();
    viewer.settle();
    assert_eq!(view(viewer), 0);
    viewer.session.analysis_input(AnalysisInput::Close);

    open_with_timing(viewer, &path, |_| {});
    viewer.session.analysis_input(AnalysisInput::ChooseTask(2));
    viewer.settle();
    assert!(views.get_has_buffer());
    ui.invoke_read();
    let (route, late) = viewer.hold(|e| matches!(e, Event::AnalysisBufferReady { .. }));
    viewer
        .session
        .analysis_input(AnalysisInput::GoTo("208".into()));
    viewer
        .session
        .analysis_input(AnalysisInput::EvidenceView(3));
    settle_session(
        &mut viewer.session,
        &viewer.rx,
        Instant::now() + Duration::from_secs(30),
        |s| {
            studio_app::render_analysis(viewer.window, s.analysis());
            viewer
                .window
                .global::<Layers>()
                .get_rows()
                .iter()
                .any(|r| r.can_request)
        },
    );
    let row = viewer
        .window
        .global::<Layers>()
        .get_rows()
        .iter()
        .position(|r| r.label == "Operating-point set 0, point 1" && r.can_request)
        .unwrap_or_else(|| unreachable!("Missing point"));
    viewer
        .session
        .analysis_input(AnalysisInput::Layer(LayerInput::Decode(
            i32::try_from(row).unwrap_or(-1),
        )));
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    viewer.session.analysis_input(AnalysisInput::ChooseTask(2));
    viewer.settle();
    choose_view(viewer, 2);
    viewer.settle();
    assert!(ui.get_status().contains("operating point") && count(viewer) == 0);
    viewer.session.analysis_input(AnalysisInput::Close);
    open_with_timing(viewer, &path, |summary| {
        summary.outcome = ScanOutcome::Stopped {
            problem: Problem {
                kind: ProblemKind::Cancelled,
                offset: 208,
                message: "Index stopped".into(),
            },
        };
        let prefix = summary
            .digest
            .as_mut()
            .unwrap_or_else(|| unreachable!("Missing digest"));
        prefix.bytes = 208;
    });
    viewer.session.analysis_input(AnalysisInput::ChooseTask(2));
    viewer.settle();
    choose_view(viewer, 2);
    viewer.settle();
    ui.invoke_read();
    viewer.flush();
    assert!(!viewer.session.analysis().waiting());
    assert!(ui.get_status().contains("part of the stream") && count(viewer) == 0);
}

fn check_rows(viewer: &Viewer<'_>) {
    let ui = viewer.window.global::<BufferUi>();
    let rows = ui.get_rows();
    let row = |at| rows.row_data(at).unwrap_or_default();
    assert_eq!(
        (row(1).action, row(1).group),
        ("Last bit arrives".into(), "1".into())
    );
    assert_eq!(
        (row(2).action, row(2).group),
        ("First bit arrives".into(), "2".into())
    );
    assert_eq!(
        (row(6).time, row(6).before, row(6).after),
        ("0.500000".into(), "1,688".into(), "440".into())
    );
    assert_eq!(row(1).time, row(2).time);
    assert_eq!(row(7).time, "0.500741");
    let chart = ui.get_chart();
    assert_eq!((chart.scale_top, chart.capacity), ("2 kbit".into(), 0.0));
    let bar = |at| chart.bars.row_data(at).unwrap_or_default();
    assert_eq!((bar(5).tone, bar(6).tone), (BarTone::Key, BarTone::Normal));
    assert!((bar(5).height - 0.844).abs() < 0.001, "{}", bar(5).height);
    assert_eq!(bar(6).title, "Event 7");
    assert_eq!(bar(6).detail, "Removal · 1,688 → 440 bits · 0.500000 s");
}

fn replace_link(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<BufferUi>();
    let document = viewer
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!())
        .id();
    choose_view(viewer, 0);
    viewer.flush();
    viewer.session.analysis_input(AnalysisInput::TimelineBuild);
    viewer.settle();
    choose_view(viewer, 2);
    viewer.settle();
    assert!(view(viewer) == 2 && ui.get_selected() == 6 && count(viewer) == 12);
    for (input, expected) in [
        (
            AnalysisInput::PlaybackByte {
                document,
                offset: 162,
            },
            162,
        ),
        (AnalysisInput::SyncTimelineOutput(2), 194),
    ] {
        ui.invoke_follow_timing();
        let (route, late) = viewer.hold(|e| matches!(e, Event::AnalysisLocated { .. }));
        viewer.session.analysis_input(input);
        viewer.session.deliver(route, late, Instant::now());
        viewer.settle();
        let doc = viewer
            .session
            .analysis()
            .shown()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(doc.bytes().cursor, expected, "{:?}", doc.notice());
        viewer.session.analysis_input(AnalysisInput::Back);
        viewer.settle();
        assert!(view(viewer) == 2 && ui.get_selected() == 6);
    }
    ui.invoke_follow_timing();
    let (route, late) = viewer.hold(|e| {
        let Event::AnalysisSyntaxPage { events, .. } = e else { return false; };
        events.iter().any(|event| matches!(event,studio_domain::syntax::SyntaxEvent::Signaled{name,..} if name=="br_time"))
    });
    viewer
        .session
        .analysis_input(AnalysisInput::Cursor(studio_app::analysis::Step::Home));
    viewer.session.deliver(route, late, Instant::now());
    viewer.settle();
    assert_eq!(
        viewer.session.analysis().shown().map(|d| d.bytes().cursor),
        Some(0)
    );
    viewer.session.analysis_input(AnalysisInput::Back);
    viewer.settle();
    assert!(view(viewer) == 2 && ui.get_selected() == 6);
}
