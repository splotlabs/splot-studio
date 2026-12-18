// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c17-decode-baseline. Expected visible bytes come from AVM.

use super::*;
use studio_domain::export::{BenchmarkSettings, BenchmarkSink};

fn report(path: &Path, sink: BenchmarkSink) -> ExportFormat {
    ExportFormat::Benchmark {
        path: WirePath::from_path(path),
        settings: BenchmarkSettings {
            sink,
            threads: 1,
            repetitions: 5,
        },
    }
}

#[test]
fn both_sinks_match_avm_and_report_the_selected_interval() -> TestResult {
    for (name, depth, frames, hash) in [
        (
            "syn-2sb-intra-128x64-q80",
            8,
            1,
            "18ba32ffb8d818689cbded3dbd5c44602bb091c1f9750c1bb062e6f80498540f",
        ),
        (
            "syn-2sb-intra-128x64-10bit-q80",
            10,
            1,
            "ceff974fde25c8d05c9010d2a7f414845dc3a626ab3c45a9dabb08634c29dd66",
        ),
        (
            "c16-closure-8",
            8,
            3,
            "2b4f716243d9f5c30a244ecc6f7fdcb5bef804d2ba353a21d670d686cfe63ff4",
        ),
        (
            "c16-closure-10",
            10,
            3,
            "7b63416de76f67af781247f878bebc9ad42bc5eabb043eda15a0fdde7eca5a9f",
        ),
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/inspect/fixtures/{name}.ivf"));
        for sink in [BenchmarkSink::Null, BenchmarkSink::Sha256] {
            for threads in [1, 4, 10] {
                check_report(&path, depth, frames, hash, sink, ExportRange::All, threads)?;
            }
            if frames == 3 {
                let last = if depth == 8 {
                    "c00f8963a73155a6c970e8a025332b0865a728c2b5915ab1ad75051f47a35d9e"
                } else {
                    "168b08202651f98ff9ef1095ad1dce5b160edf6ae271f46b8e619bdbb7c067d6"
                };
                check_report(
                    &path,
                    depth,
                    1,
                    last,
                    sink,
                    ExportRange::Inclusive { first: 2, last: 2 },
                    1,
                )?;
            }
        }
    }
    Ok(())
}

fn check_report(
    path: &Path,
    depth: u8,
    frames: u64,
    hash: &str,
    sink: BenchmarkSink,
    range: ExportRange,
    threads: u8,
) -> TestResult {
    let dir = tempfile::tempdir()?;
    let out = dir.path().join("private-result.json");
    let mut job = request(path, depth, ChromaLayout::Yuv420, report(&out, sink))?;
    job.range = range;
    if let ExportFormat::Benchmark { settings, .. } = &mut job.format {
        settings.threads = threads;
    }
    let outcome = run(job.clone())?;
    let ExportOutcome::Completed {
        benchmark: Some(stats),
        ..
    } = &outcome
    else {
        return Err(format!("{outcome:?}").into());
    };
    done(&outcome, frames, 1);
    let bytes = fs::read_to_string(&out)?;
    assert!(!bytes.contains("private-result") && !bytes.contains("fixtures"));
    let data: serde_json::Value = serde_json::from_str(&bytes)?;
    assert_eq!(data["source"]["sha256"], job.source.digest.sha256);
    assert_eq!(data["outputs"], frames);
    assert_eq!(
        data["prerequisite_outputs"],
        if range == ExportRange::All { 0 } else { 2 }
    );
    assert_eq!(data["settings"]["threads"], threads);
    assert_eq!(data["samples_sha256"], hash);
    assert_eq!(data["build"]["codec"], env!("SPLOT_CODEC_REVISION"));
    assert!(data["host"]["backend"].is_string());
    assert_eq!(data["settings"]["sink"], serde_json::to_value(sink)?);
    let runs = data["runs"].as_array().ok_or("runs")?;
    assert_eq!(runs.len(), 5);
    for pass in runs {
        let select = pass["selected_ns"].as_u64().ok_or("duration")?;
        assert!(
            select
                >= pass["decoder_calls_ns"].as_u64().ok_or("calls")?
                    + pass["sink_ns"].as_u64().ok_or("sink")?
        );
        assert!(pass["pass_wall_ns"].as_u64().ok_or("wall")? >= select);
        assert_eq!(pass["prerequisite_ns"] == 0, range == ExportRange::All);
    }
    assert_eq!(data["selected_wall"], serde_json::to_value(stats)?);
    eprintln!(
        "c17 {depth} {frames} {range:?} {threads} {sink:?} {stats:?} {}",
        data["host"]
    );
    refused(&run(job)?, FailureCode::DestinationExists);
    assert_eq!(fs::read_to_string(out)?, bytes);
    Ok(())
}

#[test]
fn failed_cancelled_and_interrupted_runs_publish_no_report() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = input(dir.path(), "source.ivf", IVF_10)?;
    let out = dir.path().join("report.json");
    let job = request(
        &path,
        10,
        ChromaLayout::Yuv420,
        report(&out, BenchmarkSink::Null),
    )?;
    let mut beyond = job.clone();
    beyond.range = ExportRange::Inclusive { first: 3, last: 4 };
    refused(&run(beyond)?, FailureCode::UnsupportedSource);
    let mut stale = job.clone();
    stale.source.digest.sha256 = "0".repeat(64);
    refused(&run(stale)?, FailureCode::SourceChanged);
    let mut invalid = job.clone();
    if let ExportFormat::Benchmark { settings, .. } = &mut invalid.format {
        settings.repetitions = 0;
    }
    refused(&run(invalid)?, FailureCode::InvalidSettings);
    let mut worker = Live::spawn()?;
    prepared(&mut worker, job.clone())?;
    worker.send(REQUEST, Command::ExportProceed)?;
    worker.send(REQUEST, Command::Cancel)?;
    assert_eq!(terminal(&mut worker)?, ExportOutcome::Cancelled);
    close(worker)?;
    assert_eq!(leftovers(dir.path(), &[&path]), Vec::<PathBuf>::new());
    let mut worker = Live::spawn()?;
    let temps = prepared(&mut worker, job)?;
    worker.child.kill()?;
    worker.child.wait()?;
    assert_eq!(temps.len(), 1);
    assert!(!out.exists());
    assert_eq!(fs::read(path)?, IVF_10);
    Ok(())
}
