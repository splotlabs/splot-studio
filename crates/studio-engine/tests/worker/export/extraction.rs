// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Real preview and publication for the independent c16-closure vectors.

use super::*;
use studio_domain::references::ReferenceQuery;

const EIGHT: &[u8] = include_bytes!("../../inspect/fixtures/c16-closure-8.ivf");
const TEN: &[u8] = include_bytes!("../../inspect/fixtures/c16-closure-10.ivf");

fn preview(path: &Path, coded_offset: u64) -> Answer<ExportRequest> {
    let source = inspected_source(path)?;
    let mut inspect = Live::spawn_mode("inspect")?;
    inspect.send(
        1,
        Command::AnalysisOpen {
            document: 1,
            source: source.path.clone(),
            expected: None,
        },
    )?;
    let opened = inspect.read_until(|_| true)?;
    assert!(
        matches!(
            opened.last().map(|r| &r.body),
            Some(Event::AnalysisOpened { .. })
        ),
        "{opened:?}"
    );
    let query = ReferenceQuery {
        coded_offset,
        selection: studio_domain::layers::LayerDecodeSelection::Default,
        generation: 1,
    };
    inspect.send(2, Command::AnalysisExtraction { document: 1, query })?;
    let reply = inspect
        .read_until(|_| true)?
        .pop()
        .ok_or("missing preview")?;
    close(inspect)?;
    let Event::AnalysisExtractionReady { plan, .. } = reply.body else {
        return Err(format!("Preview failed. {:?}", reply.body).into());
    };
    let media = path.with_file_name(if plan.ivf_tick.is_some() {
        "out.ivf"
    } else {
        "out.obu"
    });
    Ok(ExportRequest::extract(
        source,
        plan,
        WirePath::from_path(&media),
        WirePath::from_path(&path.with_file_name("out.json")),
    )?)
}

#[test]
fn export_preserves_both_references_and_maps_the_native_target() -> TestResult {
    for (bytes, headers, target, ivf_hash, raw_hash, samples) in [
        (
            EIGHT,
            [32, 205, 341],
            356,
            "f47bf412e15a5aa7e003ddd45aee8746eb94f3e793c34443e4b5a7f0b6a5c416",
            "f256c50649a4c33dfa232f46cfda7ff47020192be1c5ad13cb28afcc9e18f44a",
            "c00f8963a73155a6c970e8a025332b0865a728c2b5915ab1ad75051f47a35d9e",
        ),
        (
            TEN,
            [32, 552, 722],
            737,
            "1bac45c699d0d6a3ba162277877f496a1ecc54ba6fc24ea237140e7674e81f17",
            "7b621a03272707340bf4fc3b36027fcb4c685d89f92de27a7d3014cf9dff86f2",
            "168b08202651f98ff9ef1095ad1dce5b160edf6ae271f46b8e619bdbb7c067d6",
        ),
    ] {
        let mut ivf = bytes.to_vec();
        let shift = bytes.len() - 32;
        ivf.extend_from_slice(&bytes[32..]);
        ivf[24] = 6;
        for (i, h) in headers.into_iter().enumerate() {
            ivf[shift + h + 4] = u8::try_from(i + 3)?;
        }
        let raw = [
            &bytes[44..headers[1]],
            &bytes[headers[1] + 12..headers[2]],
            &bytes[headers[2] + 12..],
        ]
        .concat();
        for (source, base, offset, name, hash) in [
            (ivf, shift, target, "out.ivf", ivf_hash),
            (raw.repeat(2), raw.len(), target - 68, "out.obu", raw_hash),
        ] {
            let dir = tempfile::tempdir()?;
            let path = input(dir.path(), "confidential-source", &source)?;
            let request = preview(&path, base as u64 + offset)?;
            done(&run(request)?, 3, 2);
            let clip = fs::read(dir.path().join(name))?;
            assert_eq!(sha(&clip), hash);
            let decoded = reference_raw(&clip)?;
            assert_eq!(decoded.len(), 18432);
            assert_eq!(sha(&decoded[12288..]), samples);
            let record = fs::read_to_string(dir.path().join("out.json"))?;
            assert!(!record.contains("confidential-source"));
            let report: serde_json::Value = serde_json::from_str(&record)?;
            assert_eq!(report["schema"], "splot-extract-v1");
            assert_eq!(report["source"]["sha256"], sha(&source));
            assert_eq!(report["extract"]["sha256"], hash);
            assert_eq!(report["codec_revision"], env!("SPLOT_CODEC_REVISION"));
            assert_eq!(report["display_timing"]["tick"], serde_json::json!([1, 30]));
            for i in 0..3 {
                let row = &report["mapping"][i];
                assert_eq!(row["source_index"], i + 3);
                assert_eq!(row["extract_index"], i);
                assert_eq!(row["requested"], i == 2);
            }
            let last = &report["mapping"][2];
            assert_eq!(last["extract"]["coded"], offset);
            assert_eq!(last["source"]["display"], base as u64 + offset);
            assert_eq!(
                last["extract"]["candidates"].as_array().map(Vec::len),
                Some(2)
            );
            assert_eq!(fs::read(path)?, source);
        }
    }
    Ok(())
}

#[test]
fn stale_preview_cancellation_and_collision_never_replace_files() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = input(dir.path(), "input.ivf", EIGHT)?;
    let request = preview(&source, 356)?;
    let mut stale = request.clone();
    if let ExportFormat::Extract { plan, .. } = &mut stale.format {
        plan.units[2].candidates.clear();
    }
    refused(&run(stale)?, FailureCode::InvalidSettings);
    let mut worker = Live::spawn()?;
    prepared(&mut worker, request.clone())?;
    worker.send(REQUEST, Command::ExportProceed)?;
    assert_eq!(
        verification_reply(&mut worker)?,
        Event::ExportPublishReady { frames: 3 }
    );
    worker.send(REQUEST, Command::Cancel)?;
    assert_eq!(terminal(&mut worker)?, ExportOutcome::Cancelled);
    close(worker)?;
    assert_eq!(leftovers(dir.path(), &[&source]), Vec::<PathBuf>::new());
    let mut wrong = request.clone();
    if let ExportFormat::Extract { plan, .. } = &mut wrong.format {
        wrong.source.digest.sha256 = "0".repeat(64);
        plan.source = wrong.source.digest.clone();
    }
    refused(&run(wrong)?, FailureCode::SourceChanged);
    let existing = input(dir.path(), "out.ivf", b"keep")?;
    let mut outdated = request.clone();
    if let ExportFormat::Extract { plan, .. } = &mut outdated.format {
        plan.codec_revision = "0".repeat(40);
    }
    refused(&run(outdated)?, FailureCode::UnsupportedSource);
    refused(&run(request)?, FailureCode::DestinationExists);
    assert_eq!(fs::read(&existing)?, b"keep");
    assert_eq!(fs::read(&source)?, EIGHT);
    assert_eq!(
        leftovers(dir.path(), &[&existing, &source]),
        Vec::<PathBuf>::new()
    );
    Ok(())
}

#[test]
fn a_late_collision_leaves_only_the_mapping_and_reports_partial_publication() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = input(dir.path(), "input.ivf", EIGHT)?;
    let mapping = dir.path().join("out.json");
    let mut worker = Live::spawn()?;
    prepared(&mut worker, preview(&source, 356)?)?;
    worker.send(REQUEST, Command::ExportProceed)?;
    assert_eq!(
        verification_reply(&mut worker)?,
        Event::ExportPublishReady { frames: 3 }
    );
    assert!(!mapping.exists());
    let existing = input(dir.path(), "out.ivf", b"keep")?;
    worker.send(REQUEST, Command::ExportPublish)?;
    let outcome = terminal(&mut worker)?;
    close(worker)?;
    let ExportOutcome::Partial { files, failure, .. } = outcome else {
        return Err(format!("Expected partial publication. {outcome:?}").into());
    };
    assert_eq!(failure.code, FailureCode::DestinationExists);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].kind, ExportArtifactKind::Mapping);
    assert_eq!(files[0].path.to_path_buf()?, mapping);
    assert_eq!(files[0].bytes, fs::metadata(&mapping)?.len());
    assert_eq!(fs::read(&existing)?, b"keep");
    assert_eq!(fs::read(&source)?, EIGHT);
    assert_eq!(
        leftovers(dir.path(), &[&source, &existing, &mapping]),
        Vec::<PathBuf>::new()
    );
    Ok(())
}

#[test]
fn a_valid_target_cannot_hide_a_truncated_trailing_packet() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut bytes = EIGHT.to_vec();
    bytes[24] = 4;
    bytes.extend_from_slice(&EIGHT[341..357]);
    let path = input(dir.path(), "input.ivf", &bytes)?;
    let request = preview(&path, 356)?;
    refused(&run(request)?, FailureCode::VerificationFailed);
    assert_eq!(fs::read(&path)?, bytes);
    assert_eq!(leftovers(dir.path(), &[&path]), Vec::<PathBuf>::new());
    Ok(())
}
