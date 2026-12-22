// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use serde_json::Value;
use studio_domain::compare::metrics::StructuralMetric;

use super::*;

const A: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/c03-ui-metrics-a.ivf");
const B: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/c03-ui-metrics-b.ivf");
const TINY: &[u8] =
    include_bytes!("../../../studio-engine/tests/inspect/fixtures/c03-ui-metrics-tiny.ivf");

fn open_pair(rig: &mut Rig, a: &Path, b: &Path) {
    rig.picks.extend([a.to_path_buf(), b.to_path_buf()]);
    for side in [Side::A, Side::B] {
        rig.inputs
            .borrow_mut()
            .push(Sent::Compare(CompareInput::Pick(side)));
        // A new side A over an accepted pair is read before side B can change.
        rig.settle("the comparison input", ANSWER_TIMEOUT, |s| {
            s.compare().running().is_none()
        });
    }
    rig.compared("the structural metric pair");
    assert!(matches!(rig.session.compare().status(), Status::Ready(_)));
}

fn sent(rig: &Rig) -> Vec<Sent> {
    rig.inputs.borrow_mut().drain(..).collect()
}

fn keyboard_choose(rig: &mut Rig, metric: StructuralMetric) {
    let target = match metric {
        StructuralMetric::SsimWang2004Gaussian11V1 => 1,
        StructuralMetric::MsSsimWang2003Gaussian11V1 => 2,
    };
    for _ in 0..64 {
        // Only the metric ComboBox emits ChooseIndex on DownArrow / UpArrow.
        let before = rig.metrics().get_metric_choice();
        let probe_key = if before == 0 {
            Key::DownArrow
        } else {
            Key::UpArrow
        };
        rig.press(probe_key);
        let at_selector = matches!(
            rig.inputs.borrow().as_slice(),
            [Sent::Metrics(Input::ChooseIndex(_))]
        );
        if at_selector {
            rig.settle("the metric probe", ANSWER_TIMEOUT, |_| true);
            while rig.metrics().get_metric_choice() != target {
                let current = rig.metrics().get_metric_choice();
                rig.press(if current < target {
                    Key::DownArrow
                } else {
                    Key::UpArrow
                });
                rig.settle("the metric step", ANSWER_TIMEOUT, |_| true);
            }
            assert_eq!(rig.session.metrics().structural(), Some(metric));
            return;
        }
        rig.inputs.borrow_mut().clear();
        rig.press(Key::Tab);
    }
    unreachable!("The keyboard could not focus the metric selector.");
}

fn keyboard_measure(rig: &Rig) {
    rig.press(Key::Tab);
    rig.press(Key::Return);
    assert_eq!(
        rig.inputs.borrow().as_slice(),
        [Sent::Metrics(Input::Measure)]
    );
}

fn keyboard_cancel(rig: &mut Rig, metric: StructuralMetric) {
    keyboard_choose(rig, metric);
    keyboard_measure(rig);
    // Display the running state before the test delivers any worker events.
    assert_eq!(sent(rig), [Sent::Metrics(Input::Measure)]);
    assert!(rig.session.metrics_input(Input::Measure).compare);
    studio_app::render_metrics(&rig.window, rig.session.compare(), rig.session.metrics());
    assert!(rig.metrics().get_running());
    rig.press(Key::Return);
    assert_eq!(rig.inputs.borrow().as_slice(), [Sent::Metrics(Input::Stop)]);
    rig.measured("the structural cancellation", &[]);
    let measurement = rig
        .session
        .metrics()
        .measurement()
        .unwrap_or_else(|| unreachable!());
    assert_eq!(measurement.request().structural, Some(metric));
    match measurement.end() {
        Some(MetricEnd::Cancelled) => {
            assert!(rig.metrics().get_status().starts_with("Stopped after"));
            assert!(!rig.metrics().get_can_select_lowest());
            assert!(rig.metrics().get_partial() || measurement.rows().is_empty());
        }
        // A worker can finish before the cancel command arrives.
        Some(MetricEnd::Complete) => assert!(!rig.metrics().get_partial()),
        other => unreachable!("{other:?}"),
    }
}

fn display(value: &Value) -> String {
    format!(
        "{:.6}",
        value.as_f64().unwrap_or_else(|| unreachable!("{value}"))
    )
}

fn verify_reports(rig: &mut Rig, scratch: &Scratch, metric: StructuralMetric) {
    let json = scratch.report(&format!("{}.json", metric.id()));
    let csv = scratch.report(&format!("{}.csv", metric.id()));
    assert!(
        rig.export(MetricReportFormat::Json, &json)
            .starts_with("The report was exported:")
    );
    assert!(
        rig.export(MetricReportFormat::Csv, &csv)
            .starts_with("The report was exported:")
    );
    let text = fs::read_to_string(&json).unwrap_or_else(|e| unreachable!("{e}"));
    let data: Value = serde_json::from_str(&text).unwrap_or_else(|e| unreachable!("{e}"));
    let csv = fs::read_to_string(csv).unwrap_or_else(|e| unreachable!("{e}"));
    let (meta, table) = csv
        .split_once("\n\n")
        .unwrap_or_else(|| unreachable!("No CSV table."));
    let scope = &data["metadata"]["coverage"];
    assert_eq!(scope["scope"], "whole_streams");
    assert_eq!(scope["measured"], 3);
    assert_eq!(data["metadata"]["metric"]["structural"]["id"], metric.id());
    assert!(meta.contains(&format!("metric.structural.id,{}", metric.id())));
    assert!(meta.contains("coverage.scope,whole_streams"));
    assert!(
        rig.metrics()
            .get_policy()
            .iter()
            .any(|line| line.contains(metric.id()))
    );
    assert!(
        rig.metrics()
            .get_scope()
            .contains("all 3 pictures of both sides")
    );
    assert!(!rig.metrics().get_partial());

    let json_rows = data["frames"].as_array().unwrap_or_else(|| unreachable!());
    assert_eq!(json_rows.len(), 3);
    assert_eq!(table.lines().count(), 4);
    assert!(table.lines().next().is_some_and(|header| {
        header.ends_with("structural_y,structural_u,structural_v,structural_all")
    }));
    let measurement = rig
        .session
        .metrics()
        .measurement()
        .unwrap_or_else(|| unreachable!());
    let shown_rows = rig.metrics().get_frames();
    for (at, (json, line)) in json_rows.iter().zip(table.lines().skip(1)).enumerate() {
        let row = &measurement.rows()[at];
        let shown = shown_rows.row_data(at).unwrap_or_else(|| unreachable!());
        assert_eq!(json["a"], row.a);
        assert_eq!(json["b"], row.b);
        assert_eq!(shown.a, (row.a + 1).to_string());
        assert_eq!(shown.b, (row.b + 1).to_string());
        let shown = [shown.y, shown.u, shown.v, shown.all];
        let csv_values: Vec<_> = line.rsplit(',').take(4).collect();
        let scores = row.structural.unwrap_or_else(|| unreachable!());
        let engine_values = scores.planes.into_iter().chain([Some(scores.all)]);
        for (((plane, shown), csv), engine) in ["y", "u", "v", "all"]
            .into_iter()
            .zip(shown)
            .zip(csv_values.into_iter().rev())
            .zip(engine_values)
        {
            let engine = engine.unwrap_or_else(|| unreachable!()).value();
            let csv: f64 = csv.parse().unwrap_or_else(|e| unreachable!("{e}"));
            assert_eq!(shown, display(&json["structural"][plane]));
            assert!((engine - csv).abs() <= f64::EPSILON);
            assert_eq!(shown, format!("{engine:.6}"));
        }
    }

    let aggregate = rig.metrics().get_aggregate();
    let json_aggregate = &data["metadata"]["aggregate"]["structural"];
    for (shown, plane) in aggregate.iter().zip(["y", "u", "v", "all"]) {
        assert_eq!(shown.structural, display(&json_aggregate[plane]));
    }
    let report = rig.session.investigation_report();
    let all = display(&json_aggregate["all"]);
    assert!(report.contains(metric.id()) && report.contains(&all));
    assert!(meta.contains("aggregate.structural.all,"));
    assert!(
        rig.export(MetricReportFormat::Csv, &json)
            .starts_with("The report was not exported.")
    );
    assert_eq!(fs::read_to_string(&json).ok(), Some(text));
}

fn verify_navigation(rig: &mut Rig) {
    // From Measure Again, move past Export JSON, Export CSV and the table.
    for _ in 0..4 {
        rig.press(Key::Tab);
    }
    rig.press(Key::Return);
    assert_eq!(
        rig.inputs.borrow().as_slice(),
        [Sent::Metrics(Input::SelectLowest)]
    );
    rig.settle("the worst frame", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.session.compare_position(), Some(pair(1, 1)));
    assert_eq!(rig.metrics().get_selected(), 1);
    assert!((rig.metrics().get_graph_marker() - 0.5).abs() < f32::EPSILON);

    rig.send("the first frame", Input::Select(0));
    rig.metrics().invoke_select_at(0.5);
    rig.settle("the structural graph point", ANSWER_TIMEOUT, |_| true);
    assert_eq!(rig.session.compare_position(), Some(pair(1, 1)));
}

fn verify_policy(rig: &Rig, metric: StructuralMetric) {
    let summary = rig.metrics().get_policy_summary();
    assert!(summary.starts_with(metric.name()), "{summary}");
    assert!(summary.contains("352 × 352 · 8-bit 4:2:0"), "{summary}");

    // Tab from Go to Lowest Score to the policy control.
    rig.press(Key::Tab);
    let collapsed = animate_window(rig);
    rig.press(Key::Return);
    assert_ne!(animate_window(rig), collapsed);
    rig.press(" ");
    assert_eq!(animate_window(rig), collapsed);
    assert!(rig.inputs.borrow().is_empty());
    rig.press(Key::Backtab);
    rig.press(Key::Return);
    assert_eq!(sent(rig), [Sent::Metrics(Input::SelectLowest)]);
}

fn verify_reopen(rig: &mut Rig, scratch: &Scratch) {
    let path = scratch.report("structural.splot-investigation.json");
    investigation::save(&path, rig.session.investigation_snapshot(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let load = || investigation::load(&path).unwrap_or_else(|e| unreachable!("{e}"));
    let aggregate: Vec<_> = rig.metrics().get_aggregate().iter().collect();
    let policy: Vec<_> = rig.metrics().get_policy().iter().collect();
    let saved = rig.session.metrics().saved().cloned();
    let loaded = load();
    assert_eq!(loaded.view.metrics, saved);

    let data = fs::read(&path).unwrap_or_else(|e| unreachable!("{e}"));
    let mut invalid: Value = serde_json::from_slice(&data).unwrap_or_else(|e| unreachable!("{e}"));
    invalid["view"]["metrics"]["end"] = serde_json::json!({
        "kind": "failed",
        "code": "source_changed",
        "message": "A source changed during measurement."
    });
    let inconsistent = scratch.report("source-changed.splot-investigation.json");
    fs::write(&inconsistent, invalid.to_string()).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(matches!(
        investigation::load(&inconsistent),
        Err(investigation::FileError::Limit(
            "a quality measurement that is not valid"
        ))
    ));

    rig.session.investigation_opened(loaded, Instant::now());
    rig.compared("the reopened structural metric");
    assert_eq!(
        rig.metrics().get_aggregate().iter().collect::<Vec<_>>(),
        aggregate
    );
    assert_eq!(
        rig.metrics().get_policy().iter().collect::<Vec<_>>(),
        policy
    );
    assert_eq!(rig.session.compare_position(), Some(pair(1, 1)));
    assert_eq!(rig.metrics().get_frames().row_count(), 0);
    assert!(!rig.metrics().get_can_export());
}

pub(super) fn check(rig: &mut Rig, scratch: &Scratch) {
    use StructuralMetric::{
        MsSsimWang2003Gaussian11V1 as MsSsim, SsimWang2004Gaussian11V1 as Ssim,
    };

    let (a, b, tiny) = (
        scratch.media("a.ivf"),
        scratch.media("b.ivf"),
        scratch.media("tiny.ivf"),
    );
    for (path, data) in [(&a, A), (&b, B), (&tiny, TINY)] {
        fs::write(path, data).unwrap_or_else(|e| unreachable!("{e}"));
    }
    open_pair(rig, &a, &b);
    keyboard_cancel(rig, Ssim);

    for (metric, label) in [(Ssim, "SSIM"), (MsSsim, "MS-SSIM")] {
        keyboard_choose(rig, metric);
        if metric == MsSsim {
            // The new choice does not change the earlier result's identity.
            assert_eq!(rig.metrics().get_result_metric(), "SSIM");
            assert!(
                rig.session
                    .metrics()
                    .saved()
                    .is_some_and(|s| s.request.structural == Some(Ssim))
            );
        }
        keyboard_measure(rig);
        rig.measured("the structural measurement", &[]);
        let measurement = rig
            .session
            .metrics()
            .measurement()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(measurement.request().structural, Some(metric));
        assert_eq!(measurement.end(), Some(&MetricEnd::Complete));
        assert_eq!(rig.metrics().get_result_metric(), label);
        assert!(rig.metrics().get_graph_caption().starts_with(label));
        assert_eq!(
            rig.metrics()
                .get_graph_commands()
                .matches(['M', 'L'])
                .count(),
            3
        );
        verify_navigation(rig);
        verify_policy(rig, metric);
        if metric == MsSsim {
            rig.window
                .global::<studio_app::Palette>()
                .set_color_scheme(slint::language::ColorScheme::Dark);
            let _ = animate_window(rig);
            rig.snapshot(
                slint::language::ColorScheme::Dark,
                2.0,
                "ms-ssim-dark-2x.ppm",
            );
        }
        verify_reports(rig, scratch, metric);
    }
    verify_reopen(rig, scratch);

    open_pair(rig, &tiny, &tiny);
    for metric in [MsSsim, Ssim] {
        keyboard_choose(rig, metric);
        assert!(!rig.metrics().get_can_measure());
        assert!(rig.metrics().get_status().contains(&format!(
            "Each plane must be at least {}",
            metric.minimum_plane_side()
        )));
        assert_eq!(rig.metrics().get_aggregate().row_count(), 0);
        assert!(!rig.session.measuring());
    }

    open_pair(rig, &a, &b);
    assert_eq!(rig.session.metrics().structural(), Some(Ssim));
    assert_eq!(rig.metrics().get_result_metric(), "MS-SSIM");
    assert_eq!(rig.metrics().get_aggregate().row_count(), 4);
    assert!(
        rig.metrics()
            .get_policy()
            .iter()
            .any(|line| line.contains(MsSsim.id()))
    );

    fs::remove_file(b).unwrap_or_else(|e| unreachable!("{e}"));
    let file = scratch.report("structural.splot-investigation.json");
    let opened = investigation::load(&file).unwrap_or_else(|e| unreachable!("{e}"));
    rig.session.investigation_opened(opened, Instant::now());
    rig.compared("the missing comparison input");
    assert!(matches!(
        rig.session.compare().status(),
        Status::Failed { .. }
    ));
    assert_eq!(rig.metrics().get_aggregate().row_count(), 0);
    assert!(!rig.metrics().get_can_export());
    assert!(
        rig.session
            .investigation_report()
            .contains("Not verified. Studio cannot compare this pair")
    );
}
