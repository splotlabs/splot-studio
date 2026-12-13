// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::process::Command;

use serde_json::Value;
use studio_app::metrics::MetricChoice;
use studio_domain::compare::metrics::{VmafCapability, VmafModel, VmafRequest};

use super::*;

fn open_pair(rig: &mut Rig, a: &Path, b: &Path) {
    rig.inputs
        .borrow_mut()
        .push(Sent::Compare(CompareInput::Close));
    rig.settle("close previous comparison", ANSWER_TIMEOUT, |_| true);
    rig.picks.extend([a.to_path_buf(), b.to_path_buf()]);
    for side in [Side::A, Side::B] {
        rig.inputs
            .borrow_mut()
            .push(Sent::Compare(CompareInput::Pick(side)));
        rig.settle("the comparison input", ANSWER_TIMEOUT, |s| {
            s.compare().running().is_none()
        });
    }
    rig.compared("the VMAF metric pair");
    assert!(matches!(rig.session.compare().status(), Status::Ready(_)));
}

fn encode_reference_ivf(yuv_path: &Path, bit_depth: u8, out_dir: &Path, stem: &str) -> PathBuf {
    let raw = fs::read(yuv_path).unwrap_or_else(|e| unreachable!("read fixture: {e}"));
    let sample_bytes = if bit_depth == 10 { 2 } else { 1 };
    let frame_bytes = 64 * 48 * 3 / 2 * sample_bytes;
    assert_eq!(raw.len(), 4 * frame_bytes);
    let colour = if bit_depth == 10 {
        "C420p10"
    } else {
        "C420jpeg"
    };
    let y4m = out_dir.join(format!("{stem}.y4m"));
    let mut buf = Vec::with_capacity(64 + raw.len() + 4 * 6);
    buf.extend_from_slice(format!("YUV4MPEG2 W64 H48 F24:1 Ip A1:1 {colour}\n").as_bytes());
    for chunk in raw.chunks_exact(frame_bytes) {
        buf.extend_from_slice(b"FRAME\n");
        buf.extend_from_slice(chunk);
    }
    fs::write(&y4m, buf).unwrap_or_else(|e| unreachable!("write y4m: {e}"));
    let ivf = out_dir.join(format!("{stem}.ivf"));
    let status = Command::new(engine())
        .args([
            "encode",
            y4m.to_str().unwrap_or_else(|| unreachable!()),
            ivf.to_str().unwrap_or_else(|| unreachable!()),
            "--preset",
            "10",
            "--option",
            "rate_control",
            r#"{"mode":"constant_qp","qp":0}"#,
        ])
        .status()
        .unwrap_or_else(|e| unreachable!("encode fixture: {e}"));
    assert!(status.success(), "lossless encode of {stem} failed");
    ivf
}

#[allow(clippy::too_many_lines)]
pub(super) fn check(rig: &mut Rig, scratch: &Scratch) {
    let vmaf_cap = rig.session.metrics().vmaf_capability().cloned();
    let choices: Vec<String> = rig
        .metrics()
        .get_metric_choices()
        .iter()
        .map(Into::into)
        .collect();

    let Some(cap) = vmaf_cap.filter(|cap| cap.available) else {
        // Unavailable VMAF lane: never expose an enabled dead VMAF option.
        assert_eq!(choices, ["MSE and PSNR", "SSIM", "MS-SSIM"]);
        let status = rig.metrics().get_vmaf_status();
        assert!(
            status.contains("VMAF unavailable:"),
            "expected actionable VMAF unavailability notice, got {status:?}"
        );
        return;
    };

    let expected_choices: Vec<String> = MetricChoice::available(Some(&cap))
        .into_iter()
        .map(|choice| choice.label().to_owned())
        .collect();
    assert_eq!(choices, expected_choices);
    if cap.available_models.len() == VmafModel::ALL.len() {
        assert_eq!(rig.metrics().get_vmaf_status(), "");
    } else {
        assert!(
            rig.metrics()
                .get_vmaf_status()
                .contains("Unavailable VMAF models")
        );
    }
    let Some(vmaf_v061_index) = MetricChoice::available(Some(&cap))
        .iter()
        .position(|choice| *choice == MetricChoice::Vmaf(VmafRequest::new(VmafModel::VmafV061)))
    else {
        return;
    };

    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/c04-vmaf-reference");
    let manifest: Value = serde_json::from_slice(
        &fs::read(fixtures.join("manifest.json")).unwrap_or_else(|e| unreachable!("{e}")),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    let simd_tol = manifest["tolerances"]["cross_isa_simd_8bit_abs_max"]
        .as_f64()
        .unwrap_or_else(|| unreachable!());
    let ref_ivf = encode_reference_ivf(&fixtures.join("ref-8bit.yuv"), 8, &scratch.0, "c04-ref8");
    let blur_ivf = encode_reference_ivf(
        &fixtures.join("blurred-edge-8bit.yuv"),
        8,
        &scratch.0,
        "c04-blur8",
    );
    open_pair(rig, &ref_ivf, &blur_ivf);

    // Choose VMAF v0.6.1 and measure through the real engine.
    rig.send("choose VMAF v0.6.1", Input::ChooseIndex(vmaf_v061_index));
    assert_eq!(
        rig.session.metrics().choice(),
        MetricChoice::Vmaf(VmafRequest::new(VmafModel::VmafV061))
    );
    assert_eq!(
        rig.metrics().get_metric_choice(),
        i32::try_from(vmaf_v061_index).unwrap_or(-1)
    );
    assert!(
        rig.metrics().get_can_measure(),
        "status={:?} refusal={:?} vmaf_status={:?}",
        rig.metrics().get_status(),
        rig.metrics().get_refusal(),
        rig.metrics().get_vmaf_status()
    );
    rig.measured("VMAF v0.6.1 reference pair", &[Input::Measure]);

    let measurement = rig
        .session
        .metrics()
        .measurement()
        .unwrap_or_else(|| unreachable!("VMAF measurement"));
    assert_eq!(measurement.end(), Some(&MetricEnd::Complete));
    let pooled = measurement
        .vmaf_scores()
        .unwrap_or_else(|| unreachable!("pooled VMAF"));
    let runtime = measurement
        .vmaf_runtime()
        .unwrap_or_else(|| unreachable!("VMAF runtime"));
    assert_eq!(runtime.model, VmafModel::VmafV061);
    assert_eq!(runtime.model_sha256, VmafModel::VmafV061.sha256());

    let ref_entry = manifest["reference_cases"]
        .as_array()
        .unwrap_or_else(|| unreachable!())
        .iter()
        .find(|case| case["id"] == "blurred-edge-8bit-vmaf_v0.6.1")
        .unwrap_or_else(|| unreachable!());
    let ref_mean = ref_entry["scalar_reference"]["pooled"]["mean"]
        .as_f64()
        .unwrap_or_else(|| unreachable!());
    let ref_frames = ref_entry["scalar_reference"]["per_frame"]
        .as_array()
        .unwrap_or_else(|| unreachable!());
    assert!(
        (pooled.mean.value() - ref_mean).abs() <= simd_tol,
        "UI VMAF mean {} != #290 reference {ref_mean} (tol {simd_tol})",
        pooled.mean.value()
    );

    // Verify rendered Slint UI state.
    assert_eq!(rig.metrics().get_result_metric(), "VMAF 0.6.1");
    assert!(rig.metrics().get_vmaf_result());
    assert!(!rig.metrics().get_chroma());
    assert!(rig.metrics().get_can_select_lowest());
    assert!(!rig.metrics().get_graph_commands().is_empty());
    assert!(
        rig.metrics()
            .get_graph_caption()
            .contains("VMAF v0.6.1 (1080p @ 3H) (luma Y)")
    );
    let summary = rig.metrics().get_policy_summary();
    assert!(
        summary.contains("VMAF v0.6.1")
            && summary.contains("luma Y")
            && summary.contains(&VmafModel::VmafV061.sha256()[..12])
            && summary.contains("Mean ")
            && summary.contains("Harmonic "),
        "{summary}"
    );
    let policy_lines: Vec<String> = rig.metrics().get_policy().iter().map(Into::into).collect();
    assert!(
        policy_lines
            .iter()
            .any(|line| line.contains(VmafModel::VmafV061.sha256())),
        "{policy_lines:?}"
    );
    assert!(
        policy_lines
            .iter()
            .any(|line| line.contains(&runtime.build.library_version)),
        "{policy_lines:?}"
    );

    let aggregate: Vec<_> = rig.metrics().get_aggregate().iter().collect();
    assert_eq!(aggregate[0].plane, "Y");
    assert_eq!(
        aggregate[0].structural,
        format!("{:.4}", pooled.mean.value())
    );
    assert_eq!(aggregate[1].structural, "–");
    assert_eq!(aggregate[2].structural, "–");
    assert_eq!(aggregate[3].structural, "–");

    let frames: Vec<_> = rig.metrics().get_frames().iter().collect();
    assert_eq!(frames.len(), ref_frames.len());
    for ((shown, row), exp) in frames.iter().zip(measurement.rows()).zip(ref_frames) {
        let got = row.vmaf.unwrap_or_else(|| unreachable!()).value();
        let want = exp.as_f64().unwrap_or_else(|| unreachable!());
        assert!(
            (got - want).abs() <= simd_tol,
            "UI frame VMAF {got} != #290 reference {want} (tol {simd_tol})"
        );
        assert_eq!(shown.all, format!("{got:.4}"));
    }

    // Select lowest jumps to the lowest-VMAF frame.
    let expected_lowest = measurement
        .rows()
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            a.vmaf
                .unwrap_or_else(|| unreachable!())
                .value()
                .total_cmp(&b.vmaf.unwrap_or_else(|| unreachable!()).value())
        })
        .map_or_else(|| unreachable!(), |(i, _)| i);
    rig.send("select lowest VMAF pair", Input::SelectLowest);
    assert_eq!(rig.session.metrics().selected(), Some(expected_lowest));

    // Export JSON and CSV and verify exact parity with UI and #290 reference.
    let json_path = scratch.report("vmaf.json");
    let csv_path = scratch.report("vmaf.csv");
    let json_notice = rig.export(MetricReportFormat::Json, &json_path);
    assert!(
        json_notice.starts_with("The report was exported: vmaf.json, "),
        "{json_notice}"
    );
    let json_report: Value = serde_json::from_str(
        &fs::read_to_string(&json_path).unwrap_or_else(|e| unreachable!("{e}")),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(json_report["metadata"]["schema"], 3);
    assert_eq!(
        json_report["metadata"]["metric"]["vmaf_runtime"]["model_sha256"],
        VmafModel::VmafV061.sha256()
    );
    assert!(
        (json_report["metadata"]["aggregate"]["vmaf"]["mean"]
            .as_f64()
            .unwrap_or_default()
            - pooled.mean.value())
        .abs()
            < 1e-12
    );
    let csv_notice = rig.export(MetricReportFormat::Csv, &csv_path);
    assert!(
        csv_notice.starts_with("The report was exported: vmaf.csv, "),
        "{csv_notice}"
    );
    let csv_text = fs::read_to_string(&csv_path).unwrap_or_else(|e| unreachable!("{e}"));
    assert!(csv_text.contains(VmafModel::VmafV061.sha256()));
    assert!(csv_text.contains(",vmaf"));

    // Save and reopen investigation file (format 12): never silently alters model,
    // refuses older format version, and keeps saved scores.
    let inv_path = scratch.report("vmaf.splot-investigation.json");
    let saved_before = rig
        .session
        .metrics()
        .saved()
        .cloned()
        .unwrap_or_else(|| unreachable!("saved VMAF"));
    investigation::save(&inv_path, rig.session.investigation_snapshot(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let inv_text = fs::read_to_string(&inv_path).unwrap_or_else(|e| unreachable!("{e}"));
    let mut inv_value: Value =
        serde_json::from_str(&inv_text).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(inv_value["version"], 12);
    assert_eq!(
        inv_value["view"]["metrics"]["vmaf_runtime"]["model_sha256"],
        VmafModel::VmafV061.sha256()
    );
    // Format 11 must reject VMAF metrics.
    inv_value["version"] = serde_json::json!(11);
    let bad_inv = scratch.report("vmaf-v11.splot-investigation.json");
    fs::write(
        &bad_inv,
        serde_json::to_vec_pretty(&inv_value).unwrap_or_else(|e| unreachable!("{e}")),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(investigation::load(&bad_inv).is_err());

    let loaded = investigation::load(&inv_path).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(loaded.view.metrics.as_ref(), Some(&saved_before));

    // Reopening a saved VMAF measurement when VMAF is unavailable preserves the pinned
    // model without silently changing it, marks can_measure false, and shows actionable refusal.
    let mut unavailable_metrics =
        studio_app::metrics::Metrics::restored(Some(saved_before.clone()), Vec::new());
    unavailable_metrics.set_vmaf_capability(Some(VmafCapability {
        available: false,
        runtime: None,
        available_models: Vec::new(),
        unavailable_reason: Some(
            "Pinned VMAF model files were not found. MSE, PSNR, SSIM and MS-SSIM remain available."
                .into(),
        ),
    }));
    let unavailable_view =
        studio_app::present::metrics::view(rig.session.compare(), &unavailable_metrics);
    assert_eq!(unavailable_metrics.vmaf(), Some(VmafModel::VmafV061));
    assert!(!unavailable_view.can_measure);
    assert!(unavailable_view.refusal.contains("Pinned VMAF model files"));
    assert!(unavailable_view.vmaf_status.contains("VMAF unavailable:"));
    assert_eq!(unavailable_view.vmaf, Some(VmafModel::VmafV061));

    // Verify CLI JSON report import into Studio's investigation task_result agrees on values/identity.
    let cli_report = scratch.report("cli-vmaf.json");
    let cli_status = Command::new(engine())
        .args([
            "measure",
            ref_ivf.to_str().unwrap_or_else(|| unreachable!()),
            blur_ivf.to_str().unwrap_or_else(|| unreachable!()),
            "--metric",
            "vmaf",
            "--report",
            cli_report.to_str().unwrap_or_else(|| unreachable!()),
        ])
        .status()
        .unwrap_or_else(|e| unreachable!("cli measure: {e}"));
    assert!(cli_status.success(), "CLI VMAF measure failed");
    let opened = investigation::read_open(&cli_report)
        .unwrap_or_else(|e| unreachable!("open CLI VMAF report: {e}"));
    let investigation::OpenFile::Result(imported) = opened else {
        unreachable!("expected imported CLI result");
    };
    assert!(
        imported
            .summary()
            .contains(&format!("{:.4}", pooled.mean.value())),
        "CLI imported summary missing pooled mean: {}",
        imported.summary()
    );

    // Source mutation invalidates the VMAF measurement cleanly with zero scores kept.
    let mutated = scratch.0.join("c04-mutated.ivf");
    fs::copy(&blur_ivf, &mutated).unwrap_or_else(|e| unreachable!("{e}"));
    open_pair(rig, &ref_ivf, &mutated);
    rig.send(
        "choose VMAF for mutation check",
        Input::ChooseIndex(vmaf_v061_index),
    );
    let mut altered = fs::read(&mutated).unwrap_or_else(|e| unreachable!("{e}"));
    if let Some(last) = altered.last_mut() {
        *last ^= 0x01;
    }
    fs::write(&mutated, altered).unwrap_or_else(|e| unreachable!("{e}"));
    rig.measured("mutated source VMAF", &[Input::Measure]);
    assert!(rig.session.metrics().measurement().is_none());
    assert!(
        rig.metrics()
            .get_notice()
            .contains("A file changed after Studio read it."),
        "expected changed-file notice, got {:?}",
        rig.metrics().get_notice()
    );
    assert_eq!(rig.metrics().get_aggregate().row_count(), 0);
    assert_eq!(rig.metrics().get_frames().row_count(), 0);

    // Cancellation on VMAF never leaks partial VMAF scores.
    open_pair(rig, &ref_ivf, &blur_ivf);
    rig.send(
        "choose VMAF for cancel check",
        Input::ChooseIndex(vmaf_v061_index),
    );
    rig.measured("cancel VMAF", &[Input::Measure, Input::Stop]);
    let cancelled_m = rig
        .session
        .metrics()
        .measurement()
        .unwrap_or_else(|| unreachable!("cancelled measurement"));
    match cancelled_m.end() {
        Some(MetricEnd::Cancelled) => {
            assert_eq!(cancelled_m.rows(), []);
            assert!(cancelled_m.vmaf_scores().is_none());
            assert!(cancelled_m.vmaf_runtime().is_none());
        }
        Some(MetricEnd::Complete) => {
            assert!(cancelled_m.vmaf_scores().is_some());
            assert!(cancelled_m.vmaf_runtime().is_some());
        }
        other => unreachable!("unexpected cancel outcome: {other:?}"),
    }

    // Verify 10-bit #290 reference pair with vmaf_v0.6.1neg in the compiled UI.
    if let Some(neg_index) = MetricChoice::available(Some(&cap))
        .iter()
        .position(|choice| *choice == MetricChoice::Vmaf(VmafRequest::new(VmafModel::VmafV061Neg)))
    {
        let ref10 = encode_reference_ivf(
            &fixtures.join("ref-10bit-le.yuv"),
            10,
            &scratch.0,
            "c04-ref10",
        );
        let blur10 = encode_reference_ivf(
            &fixtures.join("blurred-edge-10bit-le.yuv"),
            10,
            &scratch.0,
            "c04-blur10",
        );
        open_pair(rig, &ref10, &blur10);
        rig.send("choose VMAF v0.6.1 NEG", Input::ChooseIndex(neg_index));
        rig.measured("10-bit VMAF NEG reference pair", &[Input::Measure]);
        let m10 = rig
            .session
            .metrics()
            .measurement()
            .unwrap_or_else(|| unreachable!("10-bit VMAF measurement"));
        assert_eq!(m10.end(), Some(&MetricEnd::Complete));
        let p10 = m10.vmaf_scores().unwrap_or_else(|| unreachable!());
        let rt10 = m10.vmaf_runtime().unwrap_or_else(|| unreachable!());
        assert_eq!(rt10.model, VmafModel::VmafV061Neg);
        assert_eq!(rt10.model_sha256, VmafModel::VmafV061Neg.sha256());
        let tol10 = manifest["tolerances"]["cross_isa_simd_10bit_abs_max"]
            .as_f64()
            .unwrap_or_else(|| unreachable!());
        let case10 = manifest["reference_cases"]
            .as_array()
            .unwrap_or_else(|| unreachable!())
            .iter()
            .find(|case| case["id"] == "blurred-edge-10bit-vmaf_v0.6.1neg")
            .unwrap_or_else(|| unreachable!());
        let want10 = case10["scalar_reference"]["pooled"]["mean"]
            .as_f64()
            .unwrap_or_else(|| unreachable!());
        assert!(
            (p10.mean.value() - want10).abs() <= tol10,
            "10-bit UI VMAF NEG mean {} != {want10} (tol {tol10})",
            p10.mean.value()
        );
    }

    // Verify tiny (< 34x34) clips refuse VMAF with actionable size message.
    let tiny = scratch.0.join("c04-tiny.ivf");
    fs::write(
        &tiny,
        include_bytes!("../../../studio-engine/tests/inspect/fixtures/c03-ui-metrics-tiny.ivf"),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    open_pair(rig, &tiny, &tiny);
    rig.send(
        "choose VMAF on tiny clip",
        Input::ChooseIndex(vmaf_v061_index),
    );
    assert!(!rig.metrics().get_can_measure());
    assert!(
        rig.metrics().get_status().contains("34 × 34"),
        "{}",
        rig.metrics().get_status()
    );
    // Switching back to MSE/PSNR makes the tiny clip measurable again.
    rig.send("choose MSE/PSNR", Input::ChooseIndex(0));
    assert!(rig.metrics().get_can_measure());
}
