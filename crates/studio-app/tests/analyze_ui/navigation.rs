// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Reopen observed operations from c10 prediction, transform and filter fixtures.

use super::*;

pub(super) fn inspect(
    platform: &MinimalSoftwareWindow,
    viewer: &mut Viewer<'_>,
    scratch: &ScratchDir,
) {
    use studio_domain::protocol::BuildIdentity;
    viewer.session.start_hello(
        BuildIdentity {
            name: "sample-test".into(),
            version: "0".into(),
        },
        Instant::now(),
    );
    settle_session(
        &mut viewer.session,
        &viewer.rx,
        Instant::now() + Duration::from_secs(30),
        |s| s.state().capabilities().is_some(),
    );
    let ui = viewer.window.global::<StageInspector>();
    for (name, byte, plane, x, y, stage, id) in [
        (
            "chroma",
            "7835",
            1,
            0,
            64,
            0,
            "prediction/7835/U/0/64/horizontal",
        ),
        (
            "transform",
            "62",
            0,
            65,
            58,
            1,
            "residual/62/Y/65/58/dct-dct",
        ),
        ("chroma", "7835", 0, 127, 50, 5, "ccso/7835/Y/127/50/edge"),
        (
            "chroma",
            "10422",
            0,
            63,
            50,
            2,
            "reconstruction/10422/Y/63/50/add",
        ),
    ] {
        viewer.session.analysis_input(AnalysisInput::Close);
        viewer.open(scratch.0.join(format!("{name}.ivf")), byte, plane);
        ui.invoke_choose_step(stage);
        ui.invoke_choose(false, stage);
        ui.invoke_show_calculation(true);
        viewer.pixel(x, y);
        if stage == 1 {
            ui.invoke_choose_input(1);
        }
        assert_eq!(viewer.operation().as_deref(), Some(id));
        reopen(viewer, scratch, stage, id);
    }
    render_once(platform, viewer.window);
}

/// What a saved operation has to bring back.
fn on_screen(ui: &StageInspector<'_>) -> (i32, [SharedString; 3], [i32; 4], bool) {
    (
        ui.get_plane(),
        [ui.get_x(), ui.get_y(), ui.get_formula()],
        [
            ui.get_step(),
            ui.get_input_row(),
            ui.get_first(),
            ui.get_second(),
        ],
        ui.get_calculation_open() && !ui.get_dim() && !ui.get_busy(),
    )
}

/// Leaves the operation, so only a saved one can bring it back.
fn leave(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<StageInspector>();
    ui.invoke_show_calculation(false);
    ui.invoke_show_advanced(true);
    ui.invoke_choose(false, 4);
    ui.invoke_show_advanced(false);
    ui.invoke_choose_step(7);
    ui.invoke_choose_plane(2);
    viewer.choose(3, 3);
    viewer.settle();
    viewer
        .session
        .analysis_input(AnalysisInput::GoTo("0".into()));
    viewer.settle();
    assert!(!ui.get_calculation_open() && ui.get_formula().is_empty());
}

fn reopen(viewer: &mut Viewer<'_>, scratch: &ScratchDir, stage: i32, id: &str) {
    use studio_app::investigation::{self, Input, offline::Visit};
    let ui = viewer.window.global::<StageInspector>();
    // The render of the technical details is only for the open tools.
    ui.invoke_show_advanced(true);
    viewer.settle();
    ui.invoke_show_advanced(false);
    viewer.settle();
    let original = on_screen(&ui);
    assert!(original.3, "{original:?}");
    viewer
        .session
        .investigation_input(Input::Add, Instant::now());
    let file = scratch.0.join(format!("op-{stage}.json"));
    investigation::save(&file, viewer.session.investigation_snapshot(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let bytes = fs::read_to_string(&file).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(bytes.contains(id));
    let loaded = investigation::load(&file).unwrap_or_else(|e| unreachable!("{e}"));
    let mut older: serde_json::Value =
        serde_json::from_str(&bytes).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(older["version"], 14);
    older["version"] = 13.into();
    fs::write(&file, older.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(investigation::load(&file).is_err());
    let report = viewer
        .session
        .offline_report()
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(report.text().contains(id) && report.text().contains(original.1[2].as_str()));
    assert!(report.text().contains("Offline report schema 2."));
    let path = scratch.0.join(format!("op-{stage}.html"));
    report
        .save(&path, None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    check_journal(viewer, scratch, stage);
    viewer.session.investigation_opened(loaded, Instant::now());
    viewer.settle();
    leave(viewer);
    let index = viewer.session.investigation().record().bookmarks.len() - 1;
    if stage == 0 {
        viewer
            .session
            .investigation_input(Input::Go(index), Instant::now());
        let (route, late) = viewer.hold(|event| matches!(event, Event::AnalysisLocated { .. }));
        viewer
            .session
            .analysis_input(AnalysisInput::EvidenceView(0));
        viewer.session.deliver(route, late, Instant::now());
        viewer.settle();
        let doc = viewer
            .session
            .analysis()
            .shown()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(doc.place().map(|p| p.offset), Some(0));
        assert!(!ui.get_calculation_open());
    }
    viewer
        .session
        .investigation_input(Input::Go(index), Instant::now());
    viewer.settle();
    assert_eq!(
        on_screen(&ui),
        original,
        "bookmark · {} {:?}",
        ui.get_calculation_problem(),
        viewer.session.investigation().status()
    );
    assert_eq!(viewer.operation().as_deref(), Some(id));
    leave(viewer);
    let opened = investigation::read_open(&path).unwrap_or_else(|e| unreachable!("{e}"));
    viewer
        .session
        .investigation_file_opened(opened, Instant::now());
    let check = viewer
        .session
        .prepare_report_visit(Visit::Element, None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let checked = check
        .run(&|| false)
        .unwrap_or_else(|e| unreachable!("{e:?}"));
    viewer.session.visit_report(checked, Instant::now());
    viewer.settle();
    assert_eq!(
        on_screen(&ui),
        original,
        "report · {} {:?}",
        ui.get_calculation_problem(),
        viewer.session.investigation().status()
    );
}

fn check_journal(viewer: &Viewer<'_>, scratch: &ScratchDir, stage: i32) {
    use studio_app::journal;
    let app = viewer.session.state();
    let view = viewer.session.investigation_snapshot().view;
    let mut entry = journal::snapshot(
        app.next_id(),
        app.option_request().clone(),
        app.items(),
        view,
    );
    entry.view.investigation.notes = "Keep these notes on rollback.".into();
    let path = scratch.0.join(format!("journal-{stage}.json"));
    let bytes = journal::encode(&entry).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(entry.version, 28);
    assert_eq!(journal::load(&path), journal::Loaded::Found(entry));
}
