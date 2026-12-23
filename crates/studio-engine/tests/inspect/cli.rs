// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! File commands through the engine executable.

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, Event};
use studio_domain::validation::{BatchOutcome, ValidationSettings};

use super::{BIN, Framing, Inspect, Process, TestResult};

const IVF: &[u8] = include_bytes!("fixtures/syn-hrect-intra-64x64-q120.ivf");
const ANNEX_B: &[u8] = include_bytes!("../preview/fixtures/syn-mlayer2-crossref-10bit.obu");
const IVF_SHA256: &str = "0f85478c9dd5ad50bf4b5523be73b3213c8fd10e0d5b5f1c11997a46e9d21257";
const OBU_SHA256: &str = "5e9110a00ed5c7cba80dc11dbc8af196ce8a0533054745e9b9e21a43539fcc8b";

fn write_fixture(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_hours(262_968)))
}

pub(super) fn run(command: &str, path: &Path, flags: &[&str]) -> io::Result<Output> {
    Process::new(BIN)
        .arg(command)
        .arg(path)
        .arg("--json")
        .args(flags)
        .output()
}

fn exit(output: &Output, code: i32) {
    assert_eq!(
        output.status.code(),
        Some(code),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(super) fn evidence(
    output: &Output,
    command: &str,
    code: i32,
    status: &str,
) -> Result<Value, serde_json::Error> {
    exit(output, code);
    let response: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(response["schema"], 1);
    assert_eq!(response["command"], command);
    assert_eq!(response["status"], status);
    assert_eq!(response["engine_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(response["codec_revision"], env!("SPLOT_CODEC_REVISION"));
    Ok(response)
}

#[test]
fn cli_validation_golden_stdout() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("klip-żółć-片.ivf");
    write_fixture(&source, IVF)?;
    let output = run("validate", &source, &[])?;
    let result = evidence(&output, "validate", 0, "complete")?;
    let mut golden: Value = serde_json::from_str(include_str!("fixtures/c02-cli-validation.json"))?;
    golden["engine_version"] = json!(env!("CARGO_PKG_VERSION"));
    golden["codec_revision"] = json!(env!("SPLOT_CODEC_REVISION"));
    golden["result"]["outcome"]["validation"]["engine_version"] = json!(env!("CARGO_PKG_VERSION"));
    golden["result"]["outcome"]["validation"]["codec_revision"] =
        json!(env!("SPLOT_CODEC_REVISION"));
    assert_eq!(result, golden);
    assert_eq!(fs::read(source)?, IVF);
    Ok(())
}

fn missing_vector(advertised: &[Framing], covered: &[Framing]) -> Option<Framing> {
    advertised.iter().copied().find(|f| !covered.contains(f))
}

#[test]
fn c18_coverage_gate_inspection() -> TestResult {
    let advertised = studio_engine::capabilities().analysis_framings;
    let cases = [
        (Framing::Ivf, truncated_ivf as fn() -> TestResult),
        (Framing::AnnexB, cli_and_inspect_report_the_same_evidence),
    ];
    let covered = cases.map(|(framing, _)| framing);
    if let Some(new) = missing_vector(&advertised, &covered) {
        return Err(format!("supported-unverified: add an inspection vector for {new:?}").into());
    }
    for (framing, check) in cases {
        assert!(
            advertised.contains(&framing),
            "{framing:?} is no longer advertised"
        );
        check()?;
    }
    Ok(())
}

#[test]
fn c18_coverage_gate_detects_an_advertised_framing_without_a_vector() {
    assert_eq!(
        missing_vector(&[Framing::Ivf, Framing::AnnexB], &[Framing::Ivf]),
        Some(Framing::AnnexB)
    );
}

fn truncated_ivf() -> TestResult {
    let dir = tempfile::tempdir()?;
    let truncated = dir.path().join("truncated.ivf");
    // The single record declares 29 payload bytes after the file and frame headers.
    assert_eq!(u32::from_le_bytes(IVF[32..36].try_into()?), 29);
    assert_eq!(IVF.len(), 32 + 12 + 29);
    write_fixture(&truncated, &IVF[..IVF.len() - 1])?;
    let checked = evidence(&run("validate", &truncated, &[])?, "validate", 4, "partial")?;
    let outcome = &checked["result"]["outcome"];
    assert_eq!(outcome["kind"], "validated");
    assert_eq!(
        outcome["digest"],
        json!({
            "bytes": 72,
            "sha256": "400bc3ac2f5533f7e07bd0698771c82ba2bcdff22e70443192f183098944439a"
        })
    );
    let validation = &outcome["validation"];
    assert_eq!(validation["completion"]["kind"], "malformed_input");
    assert_eq!(validation["checked_obus"], 0);
    assert_eq!(validation["last_checked_obu_end"], Value::Null);
    assert_eq!(validation["malformed_units"], 1);
    assert_eq!(validation["finalized"], false);
    assert_eq!(validation["errors"], 1);
    let finding = &checked["result"]["findings"][0];
    assert_eq!(finding["rule_id"], "ivf/truncated-frame-payload");
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["file_offset"], 72);

    let scanned = evidence(&run("analyze", &truncated, &[])?, "analyze", 4, "partial")?;
    let analysis = &scanned["result"]["analysis"];
    assert_eq!(analysis["framing"], "ivf");
    assert_eq!(analysis["obus"], 0);
    assert_eq!(analysis["unparsed"], 1);
    println!(
        "c18-coverage-gate validate+analyze truncated IVF supported-tested {} {} {}",
        outcome["digest"]["sha256"], finding["rule_id"], checked["codec_revision"]
    );
    Ok(())
}

#[test]
fn cli_recognizes_missing_input() -> TestResult {
    let dir = tempfile::tempdir()?;
    let missing = dir.path().join("missing.ivf");
    let checked = evidence(
        &run("validate", &missing, &[])?,
        "validate",
        1,
        "infrastructure_failure",
    )?;
    assert_eq!(checked["result"]["outcome"]["kind"], "failed");
    assert_eq!(checked["result"]["outcome"]["code"], "missing");
    assert_eq!(checked["result"]["findings"], json!([]));
    let scanned = evidence(
        &run("analyze", &missing, &[])?,
        "analyze",
        1,
        "infrastructure_failure",
    )?;
    assert_eq!(scanned["result"]["failure"]["code"], "missing");
    assert_eq!(scanned["result"]["analysis"], Value::Null);
    Ok(())
}

#[test]
fn cli_policy_preserves_native_findings() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("standalone.ivf");
    write_fixture(&source, include_bytes!("fixtures/syn-lcr-64x64.ivf"))?;
    let rejected = evidence(
        &run("validate", &source, &[])?,
        "validate",
        3,
        "policy_failed",
    )?;
    let outcome = &rejected["result"]["outcome"];
    assert_eq!(outcome["validation"]["completion"]["kind"], "end_of_input");
    assert_eq!(outcome["validation"]["finalized"], true);
    assert_eq!(outcome["policy_failed"], true);
    let finding = &rejected["result"]["findings"][0];
    assert_eq!(finding["rule_id"], "lcr/global-lcr-unavailable");
    assert_eq!(finding["file_offset"], 47);
    assert_eq!(finding["severity"], "error");

    let source = dir.path().join("trailing.ivf");
    let mut trailing = IVF.to_vec();
    trailing.push(0);
    write_fixture(&source, &trailing)?;
    let default = evidence(&run("validate", &source, &[])?, "validate", 4, "partial")?;
    let strict = evidence(
        &run("validate", &source, &["--strict"])?,
        "validate",
        4,
        "partial",
    )?;
    assert_eq!(default["result"]["outcome"]["policy_failed"], false);
    assert_eq!(strict["result"]["outcome"]["policy_failed"], true);
    let findings = &default["result"]["findings"];
    assert_eq!(findings, &strict["result"]["findings"]);
    assert_eq!(findings[0]["rule_id"], "ivf/trailing-partial-frame-header");
    assert_eq!(findings[0]["severity"], "warning");
    Ok(())
}

#[test]
fn cli_refuses_unsupported_context_and_bad_options() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("clip.ivf");
    let context = dir.path().join("context.obu");
    write_fixture(&source, IVF)?;
    write_fixture(&context, &[1, 8])?;
    let with_context = || {
        Process::new(BIN)
            .arg("validate")
            .arg(&source)
            .args(["--json", "--external-hls"])
            .arg(&context)
            .output()
    };
    let unsupported = evidence(&with_context()?, "validate", 5, "unsupported")?;
    assert_eq!(unsupported["result"]["outcome"]["kind"], "failed");
    assert_eq!(unsupported["result"]["outcome"]["code"], "unsupported");
    assert_eq!(unsupported["result"]["findings"], json!([]));

    write_fixture(&context, &[2, 8])?;
    exit(&with_context()?, 2);
    for command in ["analyze", "validate"] {
        for options in [&["--unknown"][..], &["--report"], &["--json"]] {
            let output = run(command, &source, options)?;
            exit(&output, 2);
            assert_eq!(output.stdout.as_slice(), b"");
            assert_ne!(output.stderr.as_slice(), b"");
        }
    }
    Ok(())
}

fn cli_and_inspect_report_the_same_evidence() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("clip.obu");
    write_fixture(&path, ANNEX_B)?;

    let mut inspect = Inspect::spawn()?;
    let scanned = evidence(&run("analyze", &path, &[])?, "analyze", 0, "complete")?;
    let analysis = &scanned["result"]["analysis"];
    assert_eq!(analysis, &serde_json::to_value(inspect.open(1, &path)?)?);
    assert_eq!(analysis["framing"], "annex_b");
    assert_eq!(analysis["obus"], 11);
    assert_eq!(analysis["digest"]["sha256"], OBU_SHA256);
    assert!(matches!(
        inspect.ask(Command::AnalysisClose { document: 1 })?,
        Event::AnalysisClosed { document: 1 },
    ));

    // At byte 1999 a one-byte length declares the last 34 payload bytes.
    assert_eq!(ANNEX_B[1999], 34);
    assert_eq!(ANNEX_B.len(), 1999 + 1 + 34);
    let truncated = &ANNEX_B[..ANNEX_B.len() - 1];
    for (bytes, code, status) in [(ANNEX_B, 0, "complete"), (truncated, 4, "partial")] {
        write_fixture(&path, bytes)?;
        let checked = evidence(
            &run("validate", &path, &["--strict"])?,
            "validate",
            code,
            status,
        )?;
        let id = inspect.next_id;
        inspect.send(vec![Command::BatchValidate {
            source: WirePath::from_path(&path),
            settings: ValidationSettings {
                strict: true,
                ..ValidationSettings::default()
            },
        }])?;
        let BatchOutcome::Validated {
            fingerprint,
            digest,
            summary,
            total,
        } = super::batch::outcome(&mut inspect, id)?
        else {
            return Err("Expected validation evidence.".into());
        };
        let Event::BatchFindings { findings, .. } = inspect.ask(Command::BatchFindings {
            validation: id,
            first: 0,
            count: 16,
        })?
        else {
            return Err("Expected retained findings.".into());
        };
        let outcome = &checked["result"]["outcome"];
        assert_eq!(outcome["fingerprint"], serde_json::to_value(fingerprint)?);
        assert_eq!(outcome["digest"], serde_json::to_value(digest)?);
        assert_eq!(outcome["validation"], serde_json::to_value(&summary)?);
        assert_eq!(outcome["policy_failed"], summary.policy_failed());
        assert_eq!(outcome["retained"], total);
        assert_eq!(
            checked["result"]["findings"],
            serde_json::to_value(findings)?
        );
        if code == 0 {
            assert_eq!(summary.checked_obus, 11);
            assert_eq!(summary.last_checked_obu_end, Some(2034));
            assert!(summary.finalized);
            assert_eq!(total, 0);
        } else {
            assert_eq!(summary.checked_obus, 10);
            assert_eq!(summary.last_checked_obu_end, Some(1999));
            assert!(!summary.finalized);
            assert_eq!(
                checked["result"]["findings"][0]["rule_id"],
                "bitstream/parse-error"
            );
        }
        println!(
            "c18-coverage-gate validate Annex B {status} supported-tested {} {}",
            outcome["digest"]["sha256"], checked["codec_revision"]
        );
    }
    Ok(())
}

#[test]
fn cli_output_collision_preserves_files() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("clip.ivf");
    let report = dir.path().join("report.json");
    write_fixture(&source, IVF)?;
    write_fixture(&report, b"existing report")?;
    for (command, key) in [("analyze", "analysis"), ("validate", "outcome")] {
        for (destination, diagnostic) in [
            (&source, "different from the source file"),
            (&report, "destination already exists"),
        ] {
            let output = Process::new(BIN)
                .arg(command)
                .arg(&source)
                .args(["--json", "--report"])
                .arg(destination)
                .output()?;
            let result = evidence(&output, command, 1, "infrastructure_failure")?;
            assert_eq!(result["result"][key]["digest"]["sha256"], IVF_SHA256);
            assert!(String::from_utf8_lossy(&output.stderr).contains(diagnostic));
            assert_eq!(fs::read(&source)?, IVF);
            assert_eq!(fs::read(&report)?, b"existing report");
            assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        }
    }
    Ok(())
}

#[test]
fn cli_broken_stdout_returns_failure() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("clip.ivf");
    write_fixture(&source, IVF)?;
    #[cfg(unix)]
    let stdout = {
        use std::net::Shutdown;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;

        // A parallel spawn can inherit the read descriptor before macOS sets
        // close-on-exec. Shutting down writes still produces EPIPE.
        let (reader, writer) = UnixStream::pair()?;
        writer.shutdown(Shutdown::Write)?;
        drop(reader);
        Stdio::from(OwnedFd::from(writer))
    };
    #[cfg(not(unix))]
    let stdout = {
        let (reader, writer) = io::pipe()?;
        drop(reader);
        Stdio::from(writer)
    };
    let output = Process::new(BIN)
        .arg("analyze")
        .arg(&source)
        .arg("--json")
        .stdout(stdout)
        .output()?;
    exit(&output, 1);
    let diagnostic = String::from_utf8_lossy(&output.stderr);
    assert!(
        diagnostic.contains("Cannot write the task result."),
        "{diagnostic}"
    );
    assert_eq!(fs::read(source)?, IVF);
    Ok(())
}

#[test]
fn cli_cancellation_keeps_json_and_skips_report_publication() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("long.obu");
    let report = dir.path().join("report.json");
    // Run enough framed OBUs to exercise cancellation without a timer or
    // a race with a tiny scan.
    write_fixture(&source, &[1, 8].repeat(200_000))?;
    let (reader, mut writer) = io::pipe()?;
    writer.write_all(b"c")?;
    for (command, args, stdin) in [
        ("analyze", &[][..], Stdio::null()),
        ("statistics", &["--statistics"][..], Stdio::null()),
        ("validate", &[][..], Stdio::from(reader)),
        ("validate", &["--buffer"][..], Stdio::null()),
    ] {
        let output = Process::new(BIN)
            .arg(if command == "statistics" {
                "analyze"
            } else {
                command
            })
            .arg(&source)
            .args(args)
            .args(["--json", "--cancel-stdin", "--report"])
            .arg(&report)
            .stdin(stdin)
            .output()?;
        evidence(&output, command, 130, "cancelled")?;
        assert!(!report.exists());
    }
    drop(writer);
    assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn cli_interrupt_and_worker_death_leave_no_report() -> TestResult {
    use super::task_process::{Disruption, disrupt};
    use std::os::unix::process::ExitStatusExt;

    let dir = tempfile::tempdir()?;
    let source = dir.path().join("long.obu");
    let report = dir.path().join("report.json");
    // Separate each 100-byte padding OBU with a temporal delimiter.
    let mut unit = [0; 103];
    unit[..4].copy_from_slice(&[1, 8, 100, 0x64]);
    unit[102] = 0x80;
    write_fixture(&source, &unit.repeat(130_000))?;

    for (disruption, flags) in [
        (Disruption::Interrupt, &[][..]),
        (Disruption::WorkerDeath, &[][..]),
        (Disruption::WorkerDeath, &["--buffer"][..]),
    ] {
        let output = disrupt(
            Process::new(BIN)
                .arg("validate")
                .arg(&source)
                .args(flags)
                .args(["--json", "--report"])
                .arg(&report),
            disruption,
        )?;
        match disruption {
            Disruption::Interrupt => assert_eq!(output.status.signal(), Some(2)),
            Disruption::WorkerDeath => {
                evidence(&output, "validate", 1, "infrastructure_failure")?;
            }
        }
        assert!(!report.exists());
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
    }
    Ok(())
}

#[test]
fn cli_guide_examples_execute() -> TestResult {
    let dir = tempfile::tempdir()?;
    write_fixture(&dir.path().join("clip.ivf"), IVF)?;
    write_fixture(&dir.path().join("clip.obu"), ANNEX_B)?;

    let guide = include_str!("../../../../docs/CLI.md");
    let (_, block) = guide
        .split_once("```sh\n")
        .ok_or("Expected the CLI examples.")?;
    let (examples, _) = block
        .split_once("```")
        .ok_or("Expected a complete example block.")?;
    let [analyze, validate] = examples
        .lines()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "Expected two CLI examples.")?;
    let run_example = |example: &str| {
        let arguments = example
            .strip_prefix("splot-studio-engine ")
            .ok_or("Expected an engine command.")?;
        Ok::<_, Box<dyn std::error::Error>>(
            Process::new(BIN)
                .current_dir(dir.path())
                .args(arguments.split_whitespace())
                .output()?,
        )
    };
    let analyzed = evidence(&run_example(analyze)?, "analyze", 0, "complete")?;
    assert_eq!(analyzed["result"]["analysis"]["framing"], "ivf");
    assert_eq!(
        analyzed["result"]["analysis"]["digest"]["sha256"],
        IVF_SHA256
    );
    let validated = evidence(&run_example(validate)?, "validate", 0, "complete")?;
    assert_eq!(validated["result"]["outcome"]["validation"]["strict"], true);
    assert_eq!(
        validated["result"]["outcome"]["digest"]["sha256"],
        OBU_SHA256
    );
    let saved: Value = serde_json::from_slice(&fs::read(dir.path().join("validation.json"))?)?;
    assert_eq!(saved, validated);
    Ok(())
}

#[cfg(unix)]
#[test]
fn cli_distinguishes_directory_sync_failure_from_a_report_collision() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    let source = dir.path().join("clip.ivf");
    write_fixture(&source, IVF)?;
    let reports = dir.path().join("reports");
    fs::create_dir(&reports)?;
    let report = reports.join("scan.json");

    let analyze = || {
        Process::new(BIN)
            .arg("analyze")
            .arg(&source)
            .args(["--json", "--report"])
            .arg(&report)
            .output()
    };
    // A write-and-search directory allows installation. Opening it for
    // synchronization requires read access on Unix.
    let permissions = reports.metadata()?.permissions();
    fs::set_permissions(&reports, fs::Permissions::from_mode(0o300))?;
    if fs::File::open(&reports).is_ok() {
        // Privileged users can open the directory without read permission.
        fs::set_permissions(&reports, permissions)?;
        return Ok(());
    }
    let unsynced = analyze();
    fs::set_permissions(&reports, permissions)?;
    let unsynced = unsynced?;
    let unsynced_evidence = evidence(&unsynced, "analyze", 1, "infrastructure_failure")?;
    assert_eq!(
        unsynced_evidence["publication_failure"],
        "directory_sync_failed"
    );
    let diagnostic = String::from_utf8_lossy(&unsynced.stderr);
    assert!(
        diagnostic.contains("The file was published, but its folder sync failed."),
        "{diagnostic}"
    );
    let installed = fs::read(&report)?;
    let result: Value = serde_json::from_slice(&installed)?;
    assert_eq!(result["status"], "complete");
    assert_eq!(result["publication_failure"], Value::Null);
    assert_eq!(result["result"]["analysis"]["digest"]["sha256"], IVF_SHA256);
    assert_eq!(unsynced_evidence["result"], result["result"]);

    let collision = analyze()?;
    let collision_evidence = evidence(&collision, "analyze", 1, "infrastructure_failure")?;
    assert_eq!(
        collision_evidence["publication_failure"],
        "installation_unconfirmed"
    );
    assert_eq!(collision_evidence["result"], result["result"]);
    let diagnostic = String::from_utf8_lossy(&collision.stderr);
    assert!(
        diagnostic.contains("the destination already exists"),
        "{diagnostic}"
    );
    assert!(
        !diagnostic.contains("its folder sync failed"),
        "{diagnostic}"
    );
    assert_eq!(fs::read(report)?, installed);
    assert_eq!(reports.read_dir()?.count(), 1);
    Ok(())
}

#[test]
fn statistics_reconcile_file_bytes_and_report_only_observed_costs() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("=hidden.ivf");
    write_fixture(
        &path,
        include_bytes!("fixtures/syn-2frame-sameref-compound-64x32-10bit-q150.ivf"),
    )?;
    let report = dir.path().join("observations.json");
    let flags = [
        "--statistics",
        "--costs",
        "--filter",
        r#"{"tool":"adaptive_mvd"}"#,
        "--report",
        report.to_str().ok_or("report path")?,
    ];
    let json = evidence(&run("analyze", &path, &flags)?, "statistics", 0, "complete")?;
    let saved = fs::read(&report)?;
    assert_eq!(json, serde_json::from_slice::<Value>(&saved)?);
    assert!(!json.to_string().contains("hidden.ivf"));
    let data = &json["result"];
    let stats = &data["statistics"];
    assert_eq!(stats["bytes"]["timeline"]["file"], 298);
    assert_eq!(stats["bytes"]["payloads"], 232);
    assert_eq!(stats["frames"][1]["cost"]["microbits"], 656_608_344);
    assert_eq!(stats["hits"]["matched"], 1);
    assert_eq!(data["page"]["hits"][0]["frame"]["coded_offset"], 207);
    exit(&run("analyze", &path, &flags)?, 1);
    assert_eq!(fs::read(&report)?, saved);

    let partial = evidence(
        &run(
            "analyze",
            &path,
            &["--statistics", "--filter", r#"{"min_block_microbits":1}"#],
        )?,
        "statistics",
        4,
        "partial",
    )?;
    assert_eq!(partial["result"]["cost_coverage"], "not_requested");
    assert_eq!(partial["result"]["hit_coverage"], "partial");
    let plain = evidence(
        &run(
            "analyze",
            &path,
            &["--statistics", "--first", "1", "--hit", "1"],
        )?,
        "statistics",
        0,
        "complete",
    )?;
    assert_eq!(plain["result"]["cost_coverage"], "not_requested");
    assert_eq!(plain["result"]["selected"], 1);
    assert_eq!(
        plain["result"]["statistics"]["frames"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    for args in [
        &["--first", "1"][..],
        &["--statistics", "--filter", "{}", "--filter", "{}"],
        &["--statistics", "--filter", r#"{"unknown":0}"#],
        &["--statistics", "--costs", "--costs"],
        &["--costs"][..],
        &["--statistics", "--frames", "0"],
    ] {
        exit(&run("analyze", &path, args)?, 2);
    }
    Ok(())
}

#[test]
fn statistics_text_identifies_the_capture_without_the_path() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("confidential.ivf");
    write_fixture(&path, IVF)?;
    let output = Process::new(BIN)
        .arg("analyze")
        .arg(&path)
        .args(["--statistics", "--filter", r#"{"tool":"intra"}"#])
        .output()?;
    exit(&output, 0);
    let text = std::str::from_utf8(&output.stdout)?;
    assert!(!text.contains("confidential"));
    for field in [
        IVF_SHA256,
        env!("SPLOT_CODEC_REVISION"),
        "selection",
        "costs",
        "intra",
    ] {
        assert!(text.contains(field), "{text}");
    }
    Ok(())
}

#[test]
fn cli_bd_rate_refuses_invalid_or_unreadable_inputs_before_publication() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("bad.json");
    let out = dir.path().join("out.csv");
    let flags = ["--csv", out.to_str().ok_or("non-UTF-8 path")?];
    let check = |code, status| -> TestResult {
        evidence(&run("bd-rate", &source, &flags)?, "bd-rate", code, status)?;
        assert!(!out.exists());
        Ok(())
    };
    check(1, "infrastructure_failure")?;
    fs::write(&source, b"{}")?;
    check(2, "usage_error")?;
    fs::File::create(&source)?.set_len(16 * 1024 * 1024 + 1)?;
    check(1, "infrastructure_failure")?;
    for args in [
        vec!["--json", "--json"],
        vec!["--csv", "a", "--report", "b"],
        vec!["--report"],
    ] {
        exit(&run("bd-rate", &source, &args)?, 2);
    }
    Ok(())
}
