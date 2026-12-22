// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::cell::Cell;
use std::fs;

use serde_json::{Value, json};

use super::*;
use crate::testing::Scratch;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const SHA_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn report() -> Value {
    let codec = "a".repeat(40);
    json!({
        "schema": 1,
        "engine_version": "0.1.0",
        "codec_revision": codec,
        "command": "validate",
        "status": "partial",
        "result": {
            "source": "検査.ivf",
            "outcome": {
                "kind": "validated",
                "fingerprint": {"len": 3, "modified": null},
                "digest": {"sha256": SHA_ABC, "bytes": 3},
                "validation": {
                    "schema": 2,
                    "spec_revision": "AV2 v1.0.0",
                    "codec_revision": codec,
                    "engine_version": "0.1.0",
                    "strict": true,
                    "context": null,
                    "scope": "Native validation.",
                    "completion": {"kind": "malformed_input"},
                    "checked_obus": 1,
                    "last_checked_obu_end": 2,
                    "malformed_units": 1,
                    "finalized": false,
                    "errors": 1,
                    "warnings": 0,
                    "info": 0,
                    "finding_limit": 4096,
                    "omitted": 0,
                },
                "policy_failed": true,
                "retained": 1,
            },
            "findings": [{
                "rule_id": "ivf/truncated-frame-payload",
                "severity": "error",
                "message": "Truncated payload.",
                "spec_section": null,
                "file_offset": 3,
                "stream_offset": null,
                "bit_offset": null,
                "extended_layer_id": null,
            }],
        }
    })
}

#[test]
fn header_scan_checks_cancellation_before_late_identity_fields() -> TestResult {
    let mut bytes = br#"{"result":{"message":""#.to_vec();
    bytes.resize(
        usize::try_from(crate::investigation::MAX_FILE_BYTES)? + READ_CHUNK_BYTES,
        b'a',
    );
    bytes.extend_from_slice(br#""},"schema":1,"command":"analyze"}"#);
    let header = read_header(&bytes, &|| false)?;
    assert_eq!(header.schema, Some(u32::from(TASK_REPORT_SCHEMA)));
    assert_eq!(header.command.as_deref(), Some("analyze"));

    let reads = Cell::new(0);
    let cancelled = || {
        let prior = reads.get();
        reads.set(prior + 1);
        prior >= 2
    };
    assert!(matches!(
        read_header(&bytes, &cancelled),
        Err(FileError::File(error)) if error.kind() == io::ErrorKind::Interrupted
    ));
    Ok(())
}

#[test]
fn task_payload_checks_native_coverage_counts_build_identity_and_paths() -> TestResult {
    let scratch = Scratch::new("task-report");
    let path = scratch.path("report.json");
    fs::write(&path, serde_json::to_vec(&report())?)?;
    assert!(matches!(read_open(&path)?, OpenFile::Result(_)));
    let renamed = scratch.path("result.html");
    fs::copy(&path, &renamed)?;
    assert!(matches!(read_open(&renamed)?, OpenFile::Result(_)));
    let limit = "/result/outcome/validation/finding_limit";
    let mut current = report();
    *current.pointer_mut(limit).ok_or("report field missing")? = MAX_VALIDATION_FINDINGS.into();
    fs::write(&path, serde_json::to_vec(&current)?)?;
    assert!(matches!(read_open(&path)?, OpenFile::Result(_)));

    for (pointer, value) in [
        ("/schema", 9.into()),
        ("/status", "complete".into()),
        ("/result/source", "../outside.ivf".into()),
        ("/result/outcome/digest/bytes", 1.into()),
        ("/result/outcome/digest/bytes", 4.into()),
        ("/result/outcome/retained", 2.into()),
        ("/result/outcome/validation/checked_obus", 0.into()),
        (limit, (MAX_VALIDATION_FINDINGS + 1).into()),
        (
            "/result/outcome/validation/last_checked_obu_end",
            Value::Null,
        ),
        (
            "/result/outcome/validation/codec_revision",
            "b".repeat(40).into(),
        ),
        ("/result/findings/0/file_offset", 4.into()),
        ("/result/findings/0/bit_offset", 8.into()),
    ] {
        let mut changed = report();
        *changed.pointer_mut(pointer).ok_or("report field missing")? = value;
        fs::write(&path, serde_json::to_vec(&changed)?)?;
        assert!(read_open(&path).is_err(), "accepted {pointer}");
    }
    let mut extra = report();
    extra["result"]["outcome"]["path"] = "https://example.test/stream.ivf".into();
    fs::write(&path, serde_json::to_vec(&extra)?)?;
    assert!(read_open(&path).is_err());
    Ok(())
}

#[test]
fn a_backslash_in_a_source_label_stays_display_only() -> TestResult {
    let scratch = Scratch::new("task-source-label");
    let path = scratch.path("report.json");
    let label = r"a\b.ivf";
    let mut json = report();
    json["command"] = "analyze".into();
    json["status"] = "unsupported".into();
    json["notes"] = "Review the scan.".into();
    json["result"] = json!({
        "source": label,
        "analysis": null,
        "failure": {"code": "unsupported", "reason": "Unsupported input."},
    });
    fs::write(&path, serde_json::to_vec(&json)?)?;
    let OpenFile::Result(imported) = read_open(&path)? else {
        return Err("not a task result".into());
    };
    assert_eq!(imported.sources()[0].label, label);
    assert!(imported.reference(0).is_none());
    assert_eq!(imported.report_notes(), "Review the scan.");
    Ok(())
}

#[test]
fn analyze_shows_the_saved_problem_and_its_file_offset() -> TestResult {
    let scratch = Scratch::new("task-analysis-problem");
    let path = scratch.path("report.json");
    let problem = |offset| {
        json!({
            "kind": "malformed",
            "offset": offset,
            "message": "Incomplete \u{202e}frame.",
        })
    };
    for (outcome, coverage, diagnostic) in [
        (
            json!({"type": "stopped", "problem": problem(0)}),
            "Scan stopped.",
            "Problem · malformed · file byte 0 (0x0).",
        ),
        (
            json!({"type": "damaged", "first": problem(12)}),
            "Damaged input.",
            "First problem · malformed · file byte 12 (0xC).",
        ),
    ] {
        let mut json = report();
        json["command"] = "analyze".into();
        json["result"] = json!({
            "source": "work.obu",
            "analysis": {
                "fingerprint": {"len": 72, "modified": null},
                "digest": null,
                "framing": "annex_b",
                "ivf_header": null,
                "elements": 1,
                "packets": 0,
                "obus": 0,
                "unparsed": 1,
                "obu_types": [],
                "layers": [],
                "outcome": outcome,
            },
            "failure": null,
        });
        fs::write(&path, serde_json::to_vec(&json)?)?;
        let OpenFile::Result(imported) = read_open(&path)? else {
            return Err("not a task result".into());
        };
        assert_eq!(imported.verdict(), "Analyze · Partial");
        assert_eq!(
            imported.summary(),
            format!(
                "{coverage} 1 elements, 0 packets, 0 OBUs, 1 unparsed regions.\n{diagnostic}\nIncomplete frame."
            )
        );
    }
    Ok(())
}

#[test]
fn zero_checked_obus_without_an_end_keep_the_saved_finding() -> TestResult {
    let scratch = Scratch::new("task-finding");
    let path = scratch.path("report.json");
    let mut json = report();
    let validation = &mut json["result"]["outcome"]["validation"];
    validation["checked_obus"] = 0.into();
    validation["last_checked_obu_end"] = Value::Null;
    fs::write(&path, serde_json::to_vec(&json)?)?;
    let OpenFile::Result(imported) = read_open(&path)? else {
        return Err("not a task result".into());
    };
    assert!(
        imported
            .detail()
            .ok_or("no selected record")?
            .description
            .ends_with("File byte 3.")
    );

    json["result"]["outcome"]["validation"]["checked_obus"] = 1.into();
    json["result"]["outcome"]["validation"]["last_checked_obu_end"] = 3.into();
    json["result"]["findings"][0]["extended_layer_id"] = 5.into();
    fs::write(&path, serde_json::to_vec(&json)?)?;
    let OpenFile::Result(imported) = read_open(&path)? else {
        return Err("not a task result".into());
    };
    assert!(
        imported
            .detail()
            .ok_or("no selected record")?
            .description
            .ends_with("File byte 3.\nExtended layer ID 5.")
    );
    Ok(())
}

#[test]
fn a_checked_obu_requires_a_positive_end_within_the_read_prefix() -> TestResult {
    let scratch = Scratch::new("task-validation-end");
    let path = scratch.path("report.json");
    let mut json = report();
    json["status"] = "complete".into();
    json["result"]["findings"] = json!([]);
    let outcome = &mut json["result"]["outcome"];
    outcome["retained"] = 0.into();
    outcome["policy_failed"] = false.into();
    let validation = &mut outcome["validation"];
    validation["completion"] = json!({"kind": "end_of_input"});
    validation["finalized"] = true.into();
    validation["malformed_units"] = 0.into();
    validation["errors"] = 0.into();
    for invalid_end in [0, 4] {
        json["result"]["outcome"]["validation"]["last_checked_obu_end"] = invalid_end.into();
        fs::write(&path, serde_json::to_vec(&json)?)?;
        assert!(matches!(
            read_open(&path),
            Err(FileError::Result("inconsistent validation evidence"))
        ));
    }
    json["result"]["outcome"]["validation"]["last_checked_obu_end"] = 3.into();
    fs::write(&path, serde_json::to_vec(&json)?)?;
    let OpenFile::Result(imported) = read_open(&path)? else {
        return Err("not a task result".into());
    };
    assert_eq!(imported.verdict(), "Validate · Complete");
    Ok(())
}

#[test]
fn validation_stops_show_the_recorded_limits() -> TestResult {
    let scratch = Scratch::new("task-validation-stop");
    let path = scratch.path("report.json");
    let mut json = report();
    json["result"]["findings"] = json!([]);
    let outcome = &mut json["result"]["outcome"];
    outcome["policy_failed"] = false.into();
    outcome["retained"] = 0.into();
    outcome["fingerprint"]["len"] = 1_000_000.into();
    outcome["digest"]["bytes"] = 1_000_000.into();
    outcome["validation"]["errors"] = 0.into();
    outcome["validation"]["malformed_units"] = 0.into();
    for (completion, count, end, expected) in [
        (
            json!({"kind": "unit_too_large", "offset": 72, "declared": 67_108_865, "cap": 67_108_864}),
            1,
            Some(60),
            "Unit at file byte 72 exceeds the size limit. Declared size 67108865 bytes. Limit 67108864 bytes.",
        ),
        (
            json!({"kind": "unit_too_large", "offset": 0, "declared": 3, "cap": 2}),
            0,
            None,
            "Unit at file byte 0 exceeds the size limit. Declared size 3 bytes. Limit 2 bytes.",
        ),
        (
            json!({"kind": "obu_limit", "max_obus": 262_144}),
            262_144,
            Some(1_000_000),
            "Reached the limit of 262144 OBUs.",
        ),
    ] {
        let validation = &mut json["result"]["outcome"]["validation"];
        validation["completion"] = completion;
        validation["checked_obus"] = count.into();
        validation["last_checked_obu_end"] = json!(end);
        fs::write(&path, serde_json::to_vec(&json)?)?;
        let OpenFile::Result(imported) = read_open(&path)? else {
            return Err("not a task result".into());
        };
        let summary = imported.summary();
        assert_eq!(imported.verdict(), "Validate · Partial");
        assert!(summary.contains(expected), "{summary}");
    }
    for declared in [1, 2] {
        json["result"]["outcome"]["validation"]["completion"] =
            json!({"kind": "unit_too_large", "offset": 0, "declared": declared, "cap": 2});
        fs::write(&path, serde_json::to_vec(&json)?)?;
        assert!(matches!(
            read_open(&path),
            Err(FileError::Result("inconsistent validation evidence"))
        ));
    }
    Ok(())
}

#[test]
fn a_prefix_cannot_authorize_relink_and_a_copy_keeps_its_identity() -> TestResult {
    let scratch = Scratch::new("task-relink");
    let source = scratch.path("moved.ivf");
    let report_path = scratch.path("report.json");
    let mut json = report();
    json["result"]["outcome"]["digest"]["bytes"] = 2.into();
    fs::write(&report_path, serde_json::to_vec(&json)?)?;
    let OpenFile::Result(imported) = read_open(&report_path)? else {
        return Err("not a task result".into());
    };
    assert!(imported.reference(0).is_none());
    assert!(
        imported
            .detail()
            .ok_or("no selected record")?
            .description
            .contains("File byte 3")
    );

    let expected = SourceDigest {
        sha256: SHA_ABC.into(),
        bytes: 3,
    };
    assert_eq!(
        verify_source(&source, &expected, &|| false),
        Err(RelinkError::Missing)
    );
    fs::write(&source, b"abc")?;
    assert_eq!(verify_source(&source, &expected, &|| false), Ok(()));
    assert_eq!(
        verify_source(&source, &expected, &|| true),
        Err(RelinkError::Cancelled)
    );
    // Keep the length. Verification compares content rather than metadata.
    fs::write(&source, b"def")?;
    assert_eq!(
        verify_source(&source, &expected, &|| false),
        Err(RelinkError::Changed)
    );
    Ok(())
}

#[test]
fn cancelled_delivery_preserves_completed_coverage_without_a_pass() -> TestResult {
    let scratch = Scratch::new("task-cancelled-delivery");
    let path = scratch.path("stdout.json");
    let mut json = report();
    json["status"] = "cancelled".into();
    json["result"]["findings"] = json!([]);
    let outcome = &mut json["result"]["outcome"];
    outcome["policy_failed"] = false.into();
    outcome["retained"] = 0.into();
    let validation = &mut outcome["validation"];
    validation["completion"] = json!({ "kind": "end_of_input" });
    validation["finalized"] = true.into();
    validation["malformed_units"] = 0.into();
    validation["errors"] = 0.into();
    fs::write(&path, serde_json::to_vec(&json)?)?;

    let OpenFile::Result(imported) = read_open(&path)? else {
        return Err("not a task result".into());
    };
    let summary = imported.summary();
    assert_eq!(imported.verdict(), "Validate · Cancelled");
    assert!(
        summary.contains("Reached end of input. Checked 1 OBUs."),
        "{summary}"
    );
    assert!(summary.contains("Finalized yes."), "{summary}");
    assert_eq!(imported.reference(0).map(|digest| digest.bytes), Some(3));
    Ok(())
}

#[test]
fn build_identity_requires_the_same_clean_studio_commit() -> TestResult {
    let scratch = Scratch::new("task-build");
    let path = scratch.path("report.json");
    let codec = "a".repeat(40);
    let known = "b".repeat(40);
    let other = "c".repeat(40);
    let dirty = format!("{known}-dirty");
    for (saved, local, matches) in [
        (None, None, false),
        (None, Some(known.as_str()), false),
        (Some(known.as_str()), None, false),
        (Some(known.as_str()), Some(other.as_str()), false),
        (Some(dirty.as_str()), Some(dirty.as_str()), false),
        (Some(known.as_str()), Some(known.as_str()), true),
    ] {
        let mut json = report();
        if let Some(saved) = saved {
            json["studio_build_commit"] = saved.into();
        }
        fs::write(&path, serde_json::to_vec(&json)?)?;
        let OpenFile::Result(mut imported) = read_open(&path)? else {
            return Err("not a task result".into());
        };
        assert_eq!(
            imported.matches_build(Some("0.1.0"), Some(&codec), local),
            matches,
            "saved {saved:?}, local {local:?}"
        );
        imported.relinked(0, Ok(()));
        assert_eq!(
            imported.sources()[0].state(),
            "Verified at relink. The SHA-256 matches."
        );
    }
    Ok(())
}

#[test]
fn publication_failure_keeps_historical_evidence_and_explains_installation() -> TestResult {
    let scratch = Scratch::new("task-publication-failure");
    let path = scratch.path("stdout.json");
    for (failure, message) in [
        (
            "installation_unconfirmed",
            "The CLI could not confirm that it installed the file.",
        ),
        (
            "directory_sync_failed",
            "The CLI installed the file. The directory sync failed.",
        ),
    ] {
        let mut json = report();
        json["status"] = "infrastructure_failure".into();
        json["publication_failure"] = failure.into();
        fs::write(&path, serde_json::to_vec(&json)?)?;
        let OpenFile::Result(imported) = read_open(&path)? else {
            return Err("not a task result".into());
        };

        let summary = imported.summary();
        assert_eq!(imported.verdict(), "Validate · Infrastructure failure");
        assert!(summary.contains(message), "{summary}");
        assert!(
            summary.contains("Malformed input. Checked 1 OBUs."),
            "{summary}"
        );
        assert!(
            imported
                .detail()
                .ok_or("no selected record")?
                .description
                .contains("File byte 3.")
        );

        json["status"] = "partial".into();
        fs::write(&path, serde_json::to_vec(&json)?)?;
        assert!(read_open(&path).is_err());
    }
    Ok(())
}

#[test]
fn a_publication_failure_requires_publishable_evidence_or_the_encoding_fallback() -> TestResult {
    let scratch = Scratch::new("task-publication-eligibility");
    let path = scratch.path("stdout.json");
    let mut json = report();
    json["command"] = "measure".into();
    json["status"] = "infrastructure_failure".into();
    for (diagnostic, marker, accepted) in [
        ("baseline_expectation", "directory_sync_failed", false),
        ("cancelled", "installation_unconfirmed", false),
        ("worker", "installation_unconfirmed", false),
        ("result_encoding", "directory_sync_failed", false),
        ("result_encoding", "installation_unconfirmed", true),
    ] {
        json["publication_failure"] = marker.into();
        json["result"] = json!({"kind": "failure", "diagnostic": {"kind": diagnostic}});
        fs::write(&path, serde_json::to_vec(&json)?)?;
        assert_eq!(read_open(&path).is_ok(), accepted, "{diagnostic}, {marker}");
    }
    Ok(())
}
