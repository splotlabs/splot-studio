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
            "0",
            "64",
            0,
            "prediction/7835/U/0/64/horizontal",
        ),
        (
            "transform",
            "62",
            0,
            "65",
            "58",
            1,
            "residual/62/Y/65/58/dct-dct",
        ),
        (
            "chroma",
            "7835",
            0,
            "127",
            "50",
            5,
            "ccso/7835/Y/127/50/edge",
        ),
        (
            "chroma",
            "10422",
            0,
            "63",
            "50",
            2,
            "reconstruction/10422/Y/63/50/add",
        ),
    ] {
        viewer.session.analysis_input(AnalysisInput::Close);
        viewer.open(scratch.0.join(format!("{name}.ivf")), byte, plane);
        ui.invoke_choose(false, stage);
        ui.invoke_browse(x.into(), y.into(), "1".into(), "1".into());
        viewer.settle();
        ui.invoke_explain();
        viewer.settle();
        assert!(
            ui.get_provenance().contains(id),
            "{} {}",
            ui.get_status(),
            ui.get_explanation()
        );
        let comparison = ui.get_comparison();
        assert!(comparison.contains("B · Reference reconstruction"));
        if stage == 1 {
            assert!(comparison.contains("No compatible difference"));
            ui.invoke_dct_row(1);
            viewer.settle();
        } else {
            assert!(comparison.contains("B − A = "));
        }
        follow_and_return(platform, viewer, stage);
        reopen(viewer, scratch, stage, id);
        assert_eq!(ui.get_comparison(), comparison);
        if stage == 1 {
            assert_eq!(ui.get_selected_row(), 1);
            bounded_history(viewer);
        }
        if stage == 0 {
            assert!(ui.get_can_back());
            ui.invoke_step(false);
            viewer.settle();
            assert!(
                ui.get_explanation()
                    .starts_with("U (0, 64) · 10-bit prediction = 455")
            );
        }
    }
}

fn bounded_history(viewer: &mut Viewer<'_>) {
    let ui = viewer.window.global::<StageInspector>();
    for _ in 0..18 {
        // DCT and reconstruction each link to the other at index 1.
        ui.invoke_follow(1);
        viewer.settle();
        assert!(!ui.get_provenance().is_empty(), "{}", ui.get_explanation());
    }
    for _ in 0..16 {
        assert!(ui.get_can_back());
        ui.invoke_step(false);
        viewer.settle();
    }
    assert!(!ui.get_can_back() && ui.get_can_forward());
    ui.invoke_follow(1);
    viewer.settle();
    assert!(ui.get_can_back() && !ui.get_can_forward());
}

fn follow_and_return(platform: &MinimalSoftwareWindow, viewer: &mut Viewer<'_>, stage: i32) {
    let ui = viewer.window.global::<StageInspector>();
    let parent = ui.get_explanation();
    render_once(platform, viewer.window);
    if stage == 1 {
        focus_control(
            platform,
            viewer.window,
            "Sample destination",
            AccessibleRole::Combobox,
        );
        press(viewer.window, Key::DownArrow);
    }
    activate_button(platform, viewer.window, "Follow");
    viewer.settle();
    let followed = ui.get_explanation();
    match stage {
        0 => assert!(
            followed.contains("Reference list 0 · slot 0 · U") && followed.contains("425 × -2"),
            "{followed}"
        ),
        5 => assert!(
            followed.contains("Center · Y (127, 50)") && followed.contains("935"),
            "{followed}"
        ),
        1 => assert!(
            followed.contains("reconstruction =") && followed.contains("+ 3 ="),
            "{followed}"
        ),
        _ => assert!(
            followed.contains("Prediction operands unavailable")
                || followed.contains("prediction = 439"),
            "{followed}"
        ),
    }
    render_once(platform, viewer.window);
    activate_button(platform, viewer.window, "Back in sample history");
    viewer.settle();
    assert_eq!(ui.get_explanation(), parent);
    ui.invoke_step(true);
    viewer.settle();
    assert_eq!(ui.get_explanation(), followed);
    if stage != 0 {
        ui.invoke_step(false);
        viewer.settle();
    }
}

fn reopen(viewer: &mut Viewer<'_>, scratch: &ScratchDir, stage: i32, id: &str) {
    use studio_app::investigation::{self, Input, offline::Visit};
    let ui = viewer.window.global::<StageInspector>();
    let original = ui.get_explanation();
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
    assert!(report.text().contains(id) && report.text().contains(original.as_str()));
    assert!(report.text().contains("Partial chain"));
    assert!(report.text().contains("Offline report schema 2."));
    if studio_app::BUILD_COMMIT.is_none() {
        assert!(report.text().contains("build identity unverified"));
    }
    let path = scratch.0.join(format!("op-{stage}.html"));
    report
        .save(&path, None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    check_journal(
        viewer,
        scratch,
        viewer.session.investigation_snapshot().view,
        stage,
    );
    viewer.session.investigation_opened(loaded, Instant::now());
    viewer.settle();
    viewer
        .session
        .analysis_input(AnalysisInput::GoTo("0".into()));
    viewer.settle();
    assert!(ui.get_explanation().is_empty());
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
        assert!(ui.get_explanation().is_empty());
    }
    viewer
        .session
        .investigation_input(Input::Go(index), Instant::now());
    viewer.settle();
    assert_eq!(
        ui.get_explanation(),
        original,
        "bookmark · {} {:?}",
        ui.get_status(),
        viewer.session.investigation().status()
    );
    assert!(ui.get_provenance().contains(id));
    if stage == 1 {
        assert_eq!(ui.get_selected_row(), 1);
    }
    ui.invoke_explain();
    viewer.settle();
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
        ui.get_explanation(),
        original,
        "report · {} {:?}",
        ui.get_status(),
        viewer.session.investigation().status()
    );
    assert!(ui.get_provenance().contains(id));
}

fn check_journal(
    viewer: &Viewer<'_>,
    scratch: &ScratchDir,
    view: studio_app::journal::JournalView,
    stage: i32,
) {
    use studio_app::journal;
    let state = viewer.session.state();
    let mut entry = journal::snapshot(
        state.next_id(),
        state.option_request().clone(),
        state.items(),
        view,
    );
    entry.view.investigation.notes = "Keep these notes on rollback.".into();
    let path = scratch.0.join(format!("journal-{stage}.json"));
    let bytes = journal::encode(&entry).unwrap_or_else(|e| unreachable!("{e}"));
    fs::write(&path, bytes).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(entry.version, 28);
    assert_eq!(journal::load(&path), journal::Loaded::Found(entry));
}
