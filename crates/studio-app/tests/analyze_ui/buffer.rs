// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c12-buffer-events. The independent calculations are next to the engine fixtures.
use super::*;
use slint::Model;
use studio_app::analysis::LayerInput;
use studio_app::{BufferUi, Layers};
use studio_domain::analysis::{Problem, ProblemKind, ScanOutcome};

const GRAPH: &str =
    "Buffer fullness in bits. Use Left and Right for events and Page Up and Page Down for pages.";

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
    ui.invoke_toggle();
    viewer.settle();
    assert!(
        ui.get_shown() && ui.get_can_read(),
        "{name} · {}",
        ui.get_status()
    );
    ui.invoke_read();
    viewer.settle();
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
    assert_eq!(ui.get_total(), 12, "{}", ui.get_status());
    assert_eq!(ui.get_peak(), 5);
    assert!(ui.get_status().contains("Peak 1688 bits at 5"));
    check_rows(platform, viewer);
    render_once(platform, window);
    activate_button(platform, window, "Peak");
    viewer.settle();
    focus_control(platform, window, GRAPH);
    press(window, Key::RightArrow);
    viewer.settle();
    assert_eq!(ui.get_selected(), 6);
    assert!(
        ui.get_group()
            .contains("1248 bits including 40 prefix bits")
    );
    assert_eq!(ui.get_content(), "37");
    assert_eq!(ui.get_sequence(), "3");
    render_once(platform, window);
    activate_button(platform, window, "Timing 50");
    viewer.settle();
    assert_eq!(analysis.get_task(), 1);
    assert_eq!(analysis.get_evidence_tab(), 1);
    assert_eq!(
        viewer.session.analysis().shown().map(|d| d.bytes().cursor),
        Some(51)
    );
    assert!(
        analysis
            .get_evidence_rows()
            .iter()
            .any(|r| r.label == "br_time" && r.selected),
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
    assert!(ui.get_shown() && ui.get_selected() == 6 && ui.get_can_show_picture());
    ui.invoke_show_picture();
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
    assert!(ui.get_shown() && ui.get_selected() == 6);
    replace_link(viewer);
    ui.invoke_change_policy(1);
    viewer.settle();
    assert!(ui.get_status().contains("External timing") && ui.get_bars().row_count() == 0);
    // The stream has its own timing, so the check runs again without a click.
    ui.invoke_change_policy(0);
    viewer.settle();
    assert_eq!(ui.get_total(), 12);

    open(viewer, scratch, "10bit");
    assert!(ui.get_status().contains("Peak 2488 bits"));
    ui.invoke_select_event(8);
    viewer.settle();
    assert_eq!(ui.get_timing(), "272");
    assert_eq!(ui.get_frame(), "275");
    assert!(ui.get_detail().contains("27/50 s · 336 → 168 bits"));
    extremes(viewer, scratch);
    paging(platform, viewer, scratch);
    stale(viewer);
    layer_and_partial(viewer, scratch);
    viewer
        .session
        .analysis_input(AnalysisInput::SetInspectBytesOpen(false));
    window.window().set_size(size);
}

fn extremes(viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let ui = viewer.window.global::<BufferUi>();
    open(viewer, scratch, "underflow");
    assert_eq!(ui.get_underflow(), 1);
    ui.invoke_select_event(1);
    viewer.settle();
    assert!(
        ui.get_detail()
            .contains("Underflow · Group 0 · 1/90000 s · 50/3 → 50/3 bits")
    );
    assert_eq!(ui.get_timing(), "46");
    assert_eq!(ui.get_frame(), "49");
    ui.invoke_follow_timing();
    viewer.settle();
    assert_eq!(
        viewer.session.analysis().shown().map(|d| d.bytes().cursor),
        Some(47)
    );
    open(viewer, scratch, "overflow");
    assert_eq!(ui.get_peak(), 2);
    assert!(
        ui.get_bars()
            .row_data(1)
            .is_some_and(|r| r.label.contains("Deferred removal"))
    );
    ui.invoke_select_event(3);
    viewer.settle();
    assert!(
        ui.get_detail()
            .contains("Overflow · Group 0 · 26/25 s · 1501272 → 0 bits")
    );
    assert_eq!(ui.get_timing(), "50");
    assert_eq!(ui.get_frame(), "187556");
    ui.invoke_follow_frame();
    viewer.settle();
    assert_eq!(
        viewer.session.analysis().shown().map(|d| d.bytes().cursor),
        Some(187_556)
    );
    open(viewer, scratch, "missing");
    assert!(
        ui.get_status().contains("no usable buffer removal timing"),
        "{}",
        ui.get_status()
    );
    assert_eq!(ui.get_bars().row_count(), 0);
    assert!(ui.get_detail().is_empty());
}

fn paging(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, scratch: &ScratchDir) {
    let window = viewer.window;
    let ui = window.global::<BufferUi>();
    open(viewer, scratch, "reset");
    assert_eq!(ui.get_total(), 16);
    assert_eq!(ui.get_bars().row_count(), 12);
    ui.invoke_select_event(12);
    viewer.settle();
    assert!(ui.get_status().starts_with("Epoch 1"));
    assert_eq!(ui.get_sequence(), "214");
    assert!(ui.get_clock().contains("30000"));
    assert!(ui.get_detail().ends_with("0 s · 0 → 0 bits"));
    open(viewer, scratch, "dense");
    assert_eq!(ui.get_bars().row_count(), 64);
    assert_eq!(ui.get_total(), 96);
    render_once(platform, window);
    focus_control(platform, window, GRAPH);
    press(window, Key::PageDown);
    let (route, next) = viewer.hold(|e| matches!(e, Event::AnalysisBufferReady { .. }));
    viewer.flush();
    assert!(ui.get_paging());
    render_once(platform, window);
    press(window, Key::PageDown);
    press(window, Key::RightArrow);
    ui.invoke_select_event(0);
    viewer.flush();
    viewer.session.deliver(route, next, Instant::now());
    viewer.settle();
    assert_eq!(ui.get_selected(), 64);
    assert!(ui.get_detail().contains("41/50 s · 2624 → 2456 bits"));
    assert_eq!(ui.get_timing(), "324");
    assert_eq!(ui.get_peak(), 47);
    assert!(ui.get_status().contains("Peak 5192 bits"));
    press(window, Key::RightArrow);
    viewer.settle();
    assert_eq!(ui.get_selected(), 65);
    ui.invoke_select_event(47);
    viewer.settle();
    assert!(
        ui.get_bars()
            .row_data(47)
            .is_some_and(|r| r.selected && (r.maximum - 1.0).abs() < f32::EPSILON)
    );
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
    assert!(ui.get_status().contains("stopped") && ui.get_total() == 0);
    ui.invoke_read();
    let (route, mut wrong) = viewer.hold(|e| matches!(e, Event::AnalysisBufferReady { .. }));
    if let Delivery::Event(reply) = &mut wrong
        && let Event::AnalysisBufferReady { report } = &mut reply.body
    {
        report.key.schema += 1;
    }
    viewer.session.deliver(route, wrong, Instant::now());
    viewer.settle();
    assert!(ui.get_status().contains("does not match") && ui.get_total() == 0);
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
    assert!(!ui.get_shown() && ui.get_total() == 0);
    assert!(
        viewer
            .session
            .analysis()
            .shown()
            .is_some_and(studio_app::analysis::Document::source_changed)
    );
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
    ui.invoke_toggle();
    viewer.settle();
    assert!(
        !ui.get_can_read()
            && ui.get_status().contains("operating point")
            && ui.get_bars().row_count() == 0
    );
    viewer.session.analysis_input(AnalysisInput::Close);
    viewer
        .session
        .analysis_input(AnalysisInput::Open(vec![path]));
    let (route, mut partial) = viewer.hold(|e| matches!(e, Event::AnalysisOpened { .. }));
    if let Delivery::Event(reply) = &mut partial
        && let Event::AnalysisOpened { summary, .. } = &mut reply.body
    {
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
    }
    viewer.session.deliver(route, partial, Instant::now());
    viewer.settle();
    viewer.session.analysis_input(AnalysisInput::ChooseTask(2));
    viewer.settle();
    ui.invoke_toggle();
    viewer.settle();
    ui.invoke_read();
    viewer.flush();
    assert!(!viewer.session.analysis().waiting());
    assert!(
        !ui.get_can_read() && ui.get_status().contains("part of the stream") && ui.get_total() == 0
    );
}

fn check_rows(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>) {
    let window = viewer.window;
    let ui = window.global::<BufferUi>();
    assert!(
        ui.get_rows()
            .row_data(1)
            .is_some_and(|r| r.kind == "Last bit" && r.group == "0")
    );
    assert!(
        ui.get_rows()
            .row_data(2)
            .is_some_and(|r| r.kind == "First bit" && r.group == "1")
    );
    assert!(
        ui.get_rows()
            .row_data(6)
            .is_some_and(|r| r.time == "1/2" && r.before == "1688" && r.after == "440")
    );
    let bars = ui.get_bars();
    assert_eq!(
        bars.row_data(1).map(|r| r.detail),
        bars.row_data(2).map(|r| r.detail)
    );
    assert!(
        bars.row_data(5)
            .is_some_and(|r| (r.maximum - 1.0).abs() < f32::EPSILON && r.marker == "◆")
    );
    assert!(
        bars.row_data(6)
            .is_some_and(|r| r.detail == "1/2 s · 1688 → 440 bits")
    );
    assert!(
        bars.row_data(7)
            .is_some_and(|r| r.detail == "338/675 s · 440 → 440 bits")
    );
    render_once(platform, window);
    activate_button(platform, window, "1");
    viewer.settle();
    assert_eq!(ui.get_selected(), 1);
    press(window, Key::Tab);
    press(window, Key::Return);
    viewer.settle();
    assert_eq!(ui.get_selected(), 2);
}

fn replace_link(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<BufferUi>();
    let document = viewer
        .session
        .analysis()
        .shown()
        .unwrap_or_else(|| unreachable!())
        .id();
    ui.invoke_toggle();
    viewer.flush();
    viewer.session.analysis_input(AnalysisInput::TimelineBuild);
    viewer.settle();
    ui.invoke_toggle();
    viewer.settle();
    assert!(ui.get_shown() && ui.get_selected() == 6 && ui.get_total() == 12);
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
        assert!(ui.get_shown() && ui.get_selected() == 6);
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
    assert!(ui.get_shown() && ui.get_selected() == 6);
}
