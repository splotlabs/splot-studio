// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Execute the public comparison, measurement and regression commands.

#[path = "common/metric_vector.rs"]
mod metric_vector;

#[cfg(unix)]
#[path = "common/task_process.rs"]
mod task_process;

use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use sha2::{Digest, Sha256};
use studio_domain::compare::baseline::{PsnrValue, Regression};
use studio_domain::compare::metrics::{MetricRow, Scope, StructuralMetric};
use studio_domain::compare::task::{MetricDiagnostic, MetricResult};
use studio_domain::task::{PublicationFailure, TaskReport, TaskStatus};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const ENGINE: &str = env!("CARGO_BIN_EXE_splot-studio-engine");
const REFERENCE: &str = "wzór.ivf";
const CHANGED: &str = "zmiana.ivf";
const SHORT: &str = "short.ivf";

fn command(dir: &Path) -> Command {
    let mut command = Command::new(ENGINE);
    command.current_dir(dir).stdin(Stdio::null());
    command
}

fn run(dir: &Path, args: &[&str], code: u8) -> TestResult<Output> {
    let out = command(dir).args(args).output()?;
    assert_eq!(
        out.status.code(),
        Some(i32::from(code)),
        "{args:?}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    Ok(out)
}

fn report(out: &Output, status: TaskStatus) -> TestResult<MetricResult> {
    Ok(read_report(out, status)?.result)
}

fn read_report(out: &Output, status: TaskStatus) -> TestResult<TaskReport<MetricResult>> {
    let report: TaskReport<MetricResult> = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report.status, status);
    assert_eq!(out.status.code(), Some(i32::from(status.exit_code())));
    assert_ne!(report.codec_revision, "");
    Ok(report)
}

fn encode(dir: &Path, depth: u8, name: &str, frames: usize, delta: bool, sha: &str) -> TestResult {
    let source = dir.join("source.y4m");
    metric_vector::write_source(&source, depth, frames, delta)?;
    encode_source(dir, name, sha)
}

fn encode_source(dir: &Path, name: &str, sha: &str) -> TestResult {
    let source = dir.join("source.y4m");
    let mut digest = String::new();
    for byte in Sha256::digest(fs::read(source)?) {
        write!(digest, "{byte:02x}")?;
    }
    assert_eq!(digest, sha);
    run(
        dir,
        &[
            "encode",
            "source.y4m",
            name,
            "--preset",
            "10",
            "--option",
            "rate_control",
            r#"{"mode":"constant_qp","qp":0}"#,
        ],
        0,
    )?;
    Ok(())
}

fn vector(dir: &Path, depth: u8) -> TestResult {
    let [reference, changed, short] = match depth {
        8 => [
            "07b25c4ed864d4b961b313c542258f5de7f43eeb3a6822efff628e76e5da0b16",
            "23262d4ad406d674055e1cff62fcfc3fcfca1aa69c91a842c881a42c10144f1a",
            "0ea5b5d7aa9f4cb6ed8f0921af1a5fe5482133057a878e058bf7460786abbf02",
        ],
        _ => [
            "d958a644e16cb5a291a22a7033fd57b8162d0beaa3dbc34282b4666689afbe9b",
            "7f67daf400b1e63b41ad06fa03e2ff0a36febffa41dd88e590be269c5e1c512a",
            "19f8ff0d1cb33a40d3db3b2af9b94a5a641aaaa9fcc2f0b789cb6b19f837d282",
        ],
    };
    encode(dir, depth, REFERENCE, 2, false, reference)?;
    encode(dir, depth, CHANGED, 2, true, changed)?;
    encode(dir, depth, SHORT, 1, false, short)
}

#[test]
fn native_mse_psnr_and_unmatched_coverage_at_both_depths() -> TestResult {
    for (depth, expected_psnr) in [(8, 89.0256_f64), (10, 101.0923_f64)] {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        vector(path, depth)?;
        for (candidate, sse) in [(REFERENCE, 0), (CHANGED, 1)] {
            let args = &["measure", REFERENCE, candidate, "--json"];
            let out = run(path, args, 0)?;
            assert_eq!(out.stdout, run(path, args, 0)?.stdout);
            let MetricResult::Measurement { measurement, rows } =
                report(&out, TaskStatus::Complete)?
            else {
                return Err("Expected a measurement".into());
            };
            let scores = &measurement.scores.all;
            assert_eq!(measurement.scope, Scope::WholeStreams);
            assert_eq!(measurement.identity.format.bit_depth, depth);
            assert_eq!((scores.samples, scores.sse), (12_288, sse));
            assert_eq!(
                scores.mse,
                Some(if sse == 0 { 0.0 } else { 1.0 / 12_288.0 })
            );
            let last = MetricRow {
                a: 1,
                b: 1,
                sse: [u64::from(sse != 0), 0, 0],
                structural: None,
                vmaf: None,
            };
            assert_eq!(
                rows,
                [
                    MetricRow {
                        a: 0,
                        b: 0,
                        sse: [0; 3],
                        structural: None,
                        vmaf: None,
                    },
                    last
                ]
            );
            match (&scores.psnr, sse) {
                (PsnrValue::Infinite, 0) => {}
                (PsnrValue::Decibels { decibels }, 1) => {
                    assert!((*decibels - expected_psnr).abs() < 0.001, "{decibels}");
                }
                _ => return Err("Unexpected PSNR representation".into()),
            }
            let stdout = std::str::from_utf8(&out.stdout)?;
            assert!(!stdout.contains(REFERENCE));
            assert!(!stdout.contains(CHANGED));
        }
        let out = run(path, &["compare", REFERENCE, SHORT, "--json"], 4)?;
        let MetricResult::Comparison { comparison } = report(&out, TaskStatus::Partial)? else {
            return Err("Expected a comparison".into());
        };
        let coverage = comparison.coverage.ok_or("Expected alignment coverage")?;
        assert_eq!(
            (coverage.pairs, coverage.only_a, coverage.only_b),
            (1, 1, 0)
        );
        let out = run(path, &["measure", REFERENCE, SHORT, "--json"], 4)?;
        let MetricResult::Measurement { measurement, .. } = report(&out, TaskStatus::Partial)?
        else {
            return Err("Expected a matched-pairs measurement".into());
        };
        assert_eq!(measurement.scope, Scope::MatchedPairs);
        assert_eq!(measurement.scores.all.samples, 6144);
        assert_eq!(measurement.scores.all.sse, 0);
        let out = run(
            path,
            &[
                "measure", REFERENCE, CHANGED, "--metric", "ms-ssim", "--json",
            ],
            5,
        )?;
        assert!(matches!(
            report(&out, TaskStatus::Unsupported)?,
            MetricResult::Failure {
                diagnostic: MetricDiagnostic::StructuralSize { minimum: 176 },
            }
        ));
    }
    Ok(())
}

#[test]
fn structural_variants_match_native_flat_field_oracle_at_both_depths() -> TestResult {
    use StructuralMetric::{MsSsimWang2003Gaussian11V1, SsimWang2004Gaussian11V1};

    for (depth, reference, changed, expected_ssim, expected_ms_ssim) in [
        (
            8,
            "82ce334b87b48bf4dbad0d9a2a503409e2f4d0d5fc895637593f301d4faabff0",
            "e864393d3866d50f5f7a332aab17fccd1296c5358411401cc29508fafc19597b",
            0.960_040_599_375_400_2,
            0.994_578_813_361_075_7,
        ),
        (
            10,
            "5d3b00b67bff6840e74357d76bf18d61c42ccbe9addff1d87772416ede304c2c",
            "305f0b7bd6a16bcf458e4a34e9e3a99b6e0ba377c6d76902dd2c00869f57f44e",
            0.960_040_838_302_277_7,
            0.994_578_846_355_816,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        for (name, luma, sha) in [(REFERENCE, 64, reference), (CHANGED, 48, changed)] {
            metric_vector::write_flat_structural_source(&path.join("source.y4m"), depth, luma)?;
            encode_source(path, name, sha)?;
        }

        for (variant, metric, y) in [
            ("ssim", SsimWang2004Gaussian11V1, expected_ssim),
            ("ms-ssim", MsSsimWang2003Gaussian11V1, expected_ms_ssim),
        ] {
            let args = ["measure", REFERENCE, CHANGED, "--metric", variant, "--json"];
            let out = run(path, &args, 0)?;
            assert_eq!(out.stdout, run(path, &args, 0)?.stdout);
            let MetricResult::Measurement { measurement, rows } =
                report(&out, TaskStatus::Complete)?
            else {
                return Err("Expected a structural measurement.".into());
            };
            assert_eq!(measurement.identity.structural, Some(metric));
            assert_eq!(
                measurement.identity.structural_policy,
                Some(serde_json::to_value(
                    metric.policy(&measurement.identity.format)
                )?)
            );
            assert!(measurement.identity.native_domains.is_some());
            assert_eq!(measurement.identity.format.bit_depth, depth);
            assert_eq!(measurement.scope, Scope::WholeStreams);
            measurement.validate_rows(&rows)?;
            let scores = measurement.structural.ok_or("Missing structural scores.")?;
            assert_eq!(scores.metric, metric);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].structural, Some(scores));
            for (actual, expected) in scores.planes.into_iter().zip([y, 1.0, 1.0]) {
                let actual = actual.ok_or("Missing plane score.")?.value();
                assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
            }
            assert!((scores.all.value() - (2.0 * y + 1.0) / 3.0).abs() < 1e-10);
        }
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn structural_baseline_requires_the_same_metric() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    for (command, metric) in [("compare", "ssim"), ("measure", "unknown")] {
        run(path, &[command, REFERENCE, CHANGED, "--metric", metric], 2)?;
    }
    vector(path, 8)?;

    run(
        path,
        &[
            "measure",
            REFERENCE,
            CHANGED,
            "--metric",
            "ssim",
            "--write-baseline",
            "ssim.json",
            "--max-mse-increase",
            "0",
        ],
        0,
    )?;

    for (flags, requested) in [
        (&[][..], None),
        (
            &["--metric", "ms-ssim"][..],
            Some(StructuralMetric::MsSsimWang2003Gaussian11V1),
        ),
    ] {
        let mut args = vec![
            "regress",
            REFERENCE,
            CHANGED,
            "--baseline",
            "ssim.json",
            "--json",
        ];
        args.extend_from_slice(flags);
        let out = run(path, &args, 5)?;
        assert!(matches!(
            report(&out, TaskStatus::Incomparable)?,
            MetricResult::Failure {
                diagnostic: MetricDiagnostic::BaselineMetric {
                    expected: Some(StructuralMetric::SsimWang2004Gaussian11V1),
                    requested: actual,
                    expected_vmaf: None,
                    requested_vmaf: None,
                }
            } if actual == requested
        ));
    }
    let args = [
        "regress",
        REFERENCE,
        CHANGED,
        "--baseline",
        "ssim.json",
        "--json",
        "--metric",
        "ssim",
    ];
    let out = run(path, &args, 0)?;
    let MetricResult::Regression {
        regression,
        measurement,
        rows,
        ..
    } = report(&out, TaskStatus::Complete)?
    else {
        return Err("Expected a structural regression report.".into());
    };
    assert_eq!(regression, Regression::Pass);
    assert_eq!(measurement.scores.all.sse, 1);
    assert!(measurement.structural.is_some());
    measurement.validate_rows(&rows)?;

    let mut invalid_policy: serde_json::Value =
        serde_json::from_slice(&fs::read(path.join("ssim.json"))?)?;
    invalid_policy["identity"]["structural_policy"]["window_side"] = serde_json::json!(9);
    fs::write(
        path.join("invalid.json"),
        serde_json::to_vec(&invalid_policy)?,
    )?;
    let out = run(
        path,
        &[
            "regress",
            REFERENCE,
            CHANGED,
            "--baseline",
            "invalid.json",
            "--json",
            "--metric",
            "ssim",
        ],
        1,
    )?;
    assert!(matches!(
        report(&out, TaskStatus::InfrastructureFailure)?,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::InvalidBaseline
        }
    ));
    Ok(())
}

#[test]
fn baseline_policy_and_no_clobber_publication() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    vector(path, 8)?;
    for (baseline, expected_sse, code, status, expected) in [
        ("pass.json", "1", 0, TaskStatus::Complete, Regression::Pass),
        (
            "fail.json",
            "0",
            3,
            TaskStatus::PolicyFailed,
            Regression::MetricRegression,
        ),
    ] {
        let define = [
            "measure",
            REFERENCE,
            CHANGED,
            "--write-baseline",
            baseline,
            "--max-mse-increase",
            "0",
            "--expected-sse",
            expected_sse,
            "--json",
        ];
        run(path, &define, 0)?;
        let contents = fs::read(path.join(baseline))?;
        let out = run(path, &define, 1)?;
        let envelope = read_report(&out, TaskStatus::InfrastructureFailure)?;
        assert_eq!(
            envelope.publication_failure,
            Some(PublicationFailure::InstallationUnconfirmed)
        );
        let MetricResult::Measurement { measurement, rows } = envelope.result else {
            return Err("Baseline publication failed without measurement evidence.".into());
        };
        assert_eq!(measurement.scope, Scope::WholeStreams);
        assert_eq!(measurement.scores.all.sse, 1);
        assert_eq!(rows.len(), 2);
        assert_ne!(out.stderr.as_slice(), b"");
        assert_eq!(fs::read(path.join(baseline))?, contents);
        let out = run(
            path,
            &[
                "regress",
                REFERENCE,
                CHANGED,
                "--baseline",
                baseline,
                "--json",
            ],
            code,
        )?;
        let MetricResult::Regression { regression, .. } = report(&out, status)? else {
            return Err("Expected a regression result".into());
        };
        assert_eq!(regression, expected);
    }
    let status = TaskStatus::Incomparable;
    for (candidate, flags) in [
        (SHORT, &[][..]),
        (CHANGED, &["--range", "0:0"][..]),
        (CHANGED, &["--grain", "skip"][..]),
    ] {
        let mut args = vec![
            "regress",
            REFERENCE,
            candidate,
            "--baseline",
            "pass.json",
            "--json",
        ];
        args.extend_from_slice(flags);
        let out = run(path, &args, status.exit_code())?;
        assert!(matches!(
            report(&out, status)?,
            MetricResult::Regression {
                regression: Regression::Incomparable,
                ..
            }
        ));
    }
    let mut obsolete: serde_json::Value =
        serde_json::from_slice(&fs::read(path.join("pass.json"))?)?;
    obsolete["identity"]["metric_schema"] = serde_json::json!(999);
    fs::write(path.join("obsolete.json"), serde_json::to_vec(&obsolete)?)?;
    let out = run(
        path,
        &[
            "regress",
            REFERENCE,
            CHANGED,
            "--baseline",
            "obsolete.json",
            "--json",
        ],
        status.exit_code(),
    )?;
    report(&out, status)?;

    assert_report_publication(path)
}

#[cfg(unix)]
#[test]
fn directory_sync_failure_reports_installation_and_keeps_measurement() -> TestResult {
    use std::io;
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir()?;
    let path = dir.path();
    vector(path, 8)?;
    let restricted = path.join("restricted");
    fs::create_dir(&restricted)?;
    let original = fs::metadata(&restricted)?.permissions();
    fs::set_permissions(&restricted, fs::Permissions::from_mode(0o300))?;
    let read = fs::File::open(&restricted);
    if !matches!(&read, Err(error) if error.kind() == io::ErrorKind::PermissionDenied) {
        fs::set_permissions(&restricted, original)?;
        read?;
        eprintln!("This account can read a write-only directory.");
        return Ok(());
    }

    let output = command(path)
        .args([
            "measure",
            REFERENCE,
            CHANGED,
            "--json",
            "--write-baseline",
            "restricted/baseline.json",
            "--max-mse-increase",
            "0",
        ])
        .output();
    fs::set_permissions(&restricted, original)?;
    let output = output?;
    let report = read_report(&output, TaskStatus::InfrastructureFailure)?;
    assert_eq!(
        report.publication_failure,
        Some(PublicationFailure::DirectorySyncFailed)
    );
    let MetricResult::Measurement { measurement, rows } = report.result else {
        return Err("Directory sync failed without measurement evidence.".into());
    };
    assert_eq!(measurement.scope, Scope::WholeStreams);
    assert_eq!(measurement.scores.all.sse, 1);
    assert_eq!(rows.len(), 2);
    assert!(String::from_utf8_lossy(&output.stderr).contains("could not sync the directory"));
    run(
        path,
        &[
            "regress",
            REFERENCE,
            CHANGED,
            "--baseline",
            "restricted/baseline.json",
            "--json",
        ],
        0,
    )?;
    Ok(())
}

fn assert_report_publication(path: &Path) -> TestResult {
    let file = "result.json";
    let args = [
        "regress",
        REFERENCE,
        CHANGED,
        "--baseline",
        "pass.json",
        "--json",
        "--report",
        file,
    ];
    let out = run(path, &args, 0)?;
    let saved = fs::read(path.join(file))?;
    assert_eq!(out.stdout, saved);
    run(path, &args, 1)?;
    assert_eq!(fs::read(path.join(file))?, saved);
    Ok(())
}

#[test]
fn baseline_and_report_cannot_be_requested_together() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    fs::create_dir(path.join("alias"))?;
    fs::write(path.join("existing.json"), b"keep")?;
    for report in ["baseline.json", "alias/../baseline.json", "existing.json"] {
        let out = run(
            path,
            &[
                "measure",
                REFERENCE,
                CHANGED,
                "--write-baseline",
                "baseline.json",
                "--max-mse-increase",
                "0",
                "--report",
                report,
            ],
            2,
        )?;
        assert!(
            std::str::from_utf8(&out.stderr)?.contains("Use either --report or --write-baseline.")
        );
        assert!(!path.join("baseline.json").exists());
        assert_eq!(fs::read(path.join("existing.json"))?, b"keep");
    }
    Ok(())
}

#[test]
fn explicit_partial_policy_and_invalid_baselines_are_distinct() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    vector(path, 10)?;
    let mut define = vec![
        "measure",
        REFERENCE,
        SHORT,
        "--write-baseline",
        "baseline.json",
        "--max-psnr-loss",
        "0",
        "--json",
    ];
    let out = run(path, &define, 4)?;
    report(&out, TaskStatus::Partial)?;
    assert!(!path.join("baseline.json").exists());
    define.extend(["--coverage", "matched-pairs"]);
    run(path, &define, 4)?;
    let args = [
        "regress",
        REFERENCE,
        SHORT,
        "--baseline",
        "baseline.json",
        "--json",
    ];
    let out = run(path, &args, 0)?;
    let MetricResult::Regression {
        measurement,
        regression: Regression::Pass,
        ..
    } = report(&out, TaskStatus::Complete)?
    else {
        return Err("Expected acceptance of matched pairs".into());
    };
    assert_eq!(measurement.scope, Scope::MatchedPairs);
    fs::remove_file(path.join("baseline.json"))?;
    report(&run(path, &args, 6)?, TaskStatus::MissingBaseline)?;
    fs::write(
        path.join("baseline.json"),
        b"{\"schema\": 1, \"version\": null}",
    )?;
    report(&run(path, &args, 1)?, TaskStatus::InfrastructureFailure)?;
    let out = run(
        path,
        &[
            "measure",
            REFERENCE,
            CHANGED,
            "--write-baseline",
            "impossible.json",
            "--max-mse-increase",
            "0",
            "--expected-sse",
            "9999999999999999999999",
            "--json",
        ],
        2,
    )?;
    assert!(matches!(
        report(&out, TaskStatus::UsageError)?,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::BaselineExpectation
        }
    ));
    assert!(!path.join("impossible.json").exists());
    for value in ["NaN", "inf", "-1", "1e9999"] {
        run(
            path,
            &[
                "measure",
                REFERENCE,
                SHORT,
                "--write-baseline",
                "bad.json",
                "--max-psnr-loss",
                value,
            ],
            2,
        )?;
    }
    run(path, &["measure", REFERENCE, SHORT, "--range", "1:0"], 2)?;
    run(path, &["compare", REFERENCE, SHORT, "--unknown"], 2)?;
    let out = run(
        path,
        &["measure", REFERENCE, SHORT, "--json", "--cancel-stdin"],
        130,
    )?;
    report(&out, TaskStatus::Cancelled)?;
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn vmaf_cli_measures_reference_pair_enforces_baselines_and_handles_corrupt_models() -> TestResult {
    use studio_domain::compare::metrics::VmafModel;

    let version_out = Command::new(ENGINE).arg("--version").output()?;
    assert!(version_out.status.success());
    let version_text = String::from_utf8_lossy(&version_out.stdout);
    let vmaf_available = version_text.contains("vmaf: libvmaf ");

    let dir = tempfile::tempdir()?;
    let path = dir.path();

    // Reject --max-vmaf-loss without a VMAF --metric.
    run(
        path,
        &[
            "measure",
            REFERENCE,
            CHANGED,
            "--write-baseline",
            "bad.json",
            "--max-vmaf-loss",
            "0.5",
        ],
        2,
    )?;

    if !vmaf_available {
        assert!(
            version_text.contains("vmaf: unavailable ("),
            "unexpected --version output: {version_text}"
        );
        return Ok(());
    }

    assert!(
        version_text.contains(
            "4 verified models: vmaf_v0.6.1, vmaf_v0.6.1neg, vmaf_4k_v0.6.1, vmaf_4k_v0.6.1neg"
        ),
        "missing verified models in --version: {version_text}"
    );

    // Encode #290's pinned 8-bit 64x48 reference pair lossless into IVF files.
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/c04-vmaf-reference");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(fixtures.join("manifest.json"))?)?;
    let simd_tol = manifest["tolerances"]["cross_isa_simd_8bit_abs_max"]
        .as_f64()
        .ok_or("tolerance")?;
    let encode_raw = |yuv: &str, name: &str| -> TestResult<std::path::PathBuf> {
        let raw = fs::read(fixtures.join(yuv))?;
        let y4m = path.join(format!("{name}.y4m"));
        let frame_bytes = 64 * 48 * 3 / 2;
        assert_eq!(raw.len(), 4 * frame_bytes);
        let mut buf = Vec::with_capacity(64 + raw.len() + 4 * 6);
        buf.extend_from_slice(b"YUV4MPEG2 W64 H48 F24:1 Ip A1:1 C420jpeg\n");
        for chunk in raw.chunks_exact(frame_bytes) {
            buf.extend_from_slice(b"FRAME\n");
            buf.extend_from_slice(chunk);
        }
        fs::write(&y4m, buf)?;
        let ivf = path.join(format!("{name}.ivf"));
        let status = Command::new(ENGINE)
            .args([
                "encode",
                y4m.to_str().ok_or("utf8")?,
                ivf.to_str().ok_or("utf8")?,
                "--preset",
                "10",
                "--option",
                "rate_control",
                r#"{"mode":"constant_qp","qp":0}"#,
            ])
            .status()?;
        assert!(status.success(), "lossless encode of {yuv} failed");
        Ok(ivf)
    };
    let ref_ivf = encode_raw("ref-8bit.yuv", "ref8")?;
    let blur_ivf = encode_raw("blurred-edge-8bit.yuv", "blur8")?;

    // Measure with pinned vmaf_v0.6.1 and verify exact agreement with #290 reference scores.
    let out = run(
        path,
        &[
            "measure",
            ref_ivf.to_str().ok_or("utf8")?,
            blur_ivf.to_str().ok_or("utf8")?,
            "--metric",
            "vmaf",
            "--json",
        ],
        0,
    )?;
    let MetricResult::Measurement { measurement, rows } = report(&out, TaskStatus::Complete)?
    else {
        return Err("Expected VMAF measurement report".into());
    };
    let rt = measurement
        .identity
        .vmaf_runtime
        .as_ref()
        .ok_or("missing vmaf_runtime")?;
    assert_eq!(rt.model, VmafModel::VmafV061);
    assert_eq!(rt.model_sha256, VmafModel::VmafV061.sha256());
    let pooled = measurement.vmaf.ok_or("missing pooled VMAF")?;
    let ref_entry = manifest["reference_cases"]
        .as_array()
        .ok_or("reference_cases")?
        .iter()
        .find(|case| case["id"] == "blurred-edge-8bit-vmaf_v0.6.1")
        .ok_or("blurred-edge-8bit-vmaf_v0.6.1 case")?;
    let ref_mean = ref_entry["scalar_reference"]["pooled"]["mean"]
        .as_f64()
        .ok_or("expected mean")?;
    assert!(
        (pooled.mean.value() - ref_mean).abs() <= simd_tol,
        "CLI VMAF mean {} diverged from #290 reference {ref_mean} (tol {simd_tol})",
        pooled.mean.value()
    );
    let ref_frames = ref_entry["scalar_reference"]["per_frame"]
        .as_array()
        .ok_or("expected frames")?;
    assert_eq!(rows.len(), ref_frames.len());
    for (row, exp) in rows.iter().zip(ref_frames) {
        let got = row.vmaf.ok_or("missing frame VMAF")?.value();
        let want = exp.as_f64().ok_or("frame score")?;
        assert!(
            (got - want).abs() <= simd_tol,
            "frame VMAF {got} != {want} (tol {simd_tol})"
        );
    }

    // Write a VMAF NEG baseline and test pass + mismatched metric refusal.
    run(
        path,
        &[
            "measure",
            ref_ivf.to_str().ok_or("utf8")?,
            blur_ivf.to_str().ok_or("utf8")?,
            "--metric",
            "vmaf-neg",
            "--write-baseline",
            "vmaf-neg.json",
            "--max-vmaf-loss",
            "0.0",
            "--json",
        ],
        0,
    )?;
    let pass = run(
        path,
        &[
            "regress",
            ref_ivf.to_str().ok_or("utf8")?,
            blur_ivf.to_str().ok_or("utf8")?,
            "--baseline",
            "vmaf-neg.json",
            "--metric",
            "vmaf-neg",
            "--json",
        ],
        0,
    )?;
    assert!(matches!(
        report(&pass, TaskStatus::Complete)?,
        MetricResult::Regression {
            regression: Regression::Pass,
            ..
        }
    ));
    let wrong_model = run(
        path,
        &[
            "regress",
            ref_ivf.to_str().ok_or("utf8")?,
            blur_ivf.to_str().ok_or("utf8")?,
            "--baseline",
            "vmaf-neg.json",
            "--metric",
            "vmaf",
            "--json",
        ],
        5,
    )?;
    assert!(matches!(
        report(&wrong_model, TaskStatus::Incomparable)?,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::BaselineMetric {
                expected_vmaf: Some(VmafModel::VmafV061Neg),
                requested_vmaf: Some(VmafModel::VmafV061),
                ..
            }
        }
    ));

    // Corrupt model directory refuses VMAF cleanly while MSE/PSNR & SSIM still pass.
    let corrupt_dir = path.join("corrupt-models");
    fs::create_dir(&corrupt_dir)?;
    fs::write(corrupt_dir.join("vmaf_v0.6.1.json"), b"{}")?;
    let corrupt_out = command(path)
        .env("SPLOT_STUDIO_VMAF_MODELS_DIR", &corrupt_dir)
        .args([
            "measure",
            ref_ivf.to_str().ok_or("utf8")?,
            blur_ivf.to_str().ok_or("utf8")?,
            "--metric",
            "vmaf",
            "--json",
        ])
        .output()?;
    assert_ne!(corrupt_out.status.code(), Some(0));
    let ssim_out = command(path)
        .env("SPLOT_STUDIO_VMAF_MODELS_DIR", &corrupt_dir)
        .args([
            "measure",
            ref_ivf.to_str().ok_or("utf8")?,
            blur_ivf.to_str().ok_or("utf8")?,
            "--metric",
            "ssim",
            "--json",
        ])
        .output()?;
    assert_eq!(ssim_out.status.code(), Some(0));
    Ok(())
}

#[test]
fn explicit_ranges_distinguish_partial_coverage_from_an_incomparable_pair() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    vector(path, 8)?;
    for (candidate, range) in [(CHANGED, "1:2"), (CHANGED, "2:2"), (SHORT, "1:1")] {
        let out = run(
            path,
            &["measure", REFERENCE, candidate, "--range", range, "--json"],
            4,
        )?;
        assert!(matches!(
            report(&out, TaskStatus::Partial)?,
            MetricResult::Failure {
                diagnostic: MetricDiagnostic::RangeIncomplete
            }
        ));
    }
    let no_pairs = run(
        path,
        &["measure", REFERENCE, CHANGED, "--offset", "2", "--json"],
        5,
    )?;
    assert!(matches!(
        report(&no_pairs, TaskStatus::Incomparable)?,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::MeasurementRefused
        }
    ));
    Ok(())
}

#[cfg(unix)]
mod signals {
    use std::os::unix::process::ExitStatusExt as _;

    use super::task_process::{Disruption, disrupt};
    use super::*;

    fn long_input(path: &Path) -> TestResult {
        const FRAME: &[u8] =
            include_bytes!("preview/fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf");
        const FRAMES: u32 = 150_000;
        let mut ivf = FRAME[..32].to_vec();
        ivf[24..28].copy_from_slice(&FRAMES.to_le_bytes());
        for timestamp in 0..FRAMES {
            ivf.extend_from_slice(&FRAME[32..36]);
            ivf.extend_from_slice(&u64::from(timestamp).to_le_bytes());
            ivf.extend_from_slice(&FRAME[44..]);
        }
        fs::write(path.join("long.ivf"), ivf)?;
        Ok(())
    }

    #[test]
    fn interruption_and_worker_loss_cannot_create_a_baseline() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        long_input(path)?;
        for kind in [Disruption::WorkerDeath, Disruption::Interrupt] {
            let out = disrupt(
                command(path).args([
                    "measure",
                    "long.ivf",
                    "long.ivf",
                    "--json",
                    "--write-baseline",
                    "blocked.json",
                    "--max-mse-increase",
                    "0",
                ]),
                kind,
            )?;
            match kind {
                Disruption::Interrupt => assert_eq!(out.status.signal(), Some(2)),
                Disruption::WorkerDeath => {
                    report(&out, TaskStatus::InfrastructureFailure)?;
                }
            }
            assert!(!path.join("blocked.json").exists());
        }
        Ok(())
    }
}
