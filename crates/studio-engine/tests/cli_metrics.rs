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
use studio_domain::compare::metrics::{MetricRow, Scope};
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
            };
            assert_eq!(
                rows,
                [
                    MetricRow {
                        a: 0,
                        b: 0,
                        sse: [0; 3],
                        structural: None,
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
    }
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
