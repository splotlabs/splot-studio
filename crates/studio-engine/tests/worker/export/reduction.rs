// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c16-minimize. Select the same native error in both file formats.

use super::*;
use studio_domain::reduction::{Predicate, ReductionRequest};
use studio_domain::validation::{Finding, Severity};

fn diagnostic(path: &Path, offset: u64) -> Answer<ReductionRequest> {
    Ok(ReductionRequest {
        source: inspected_source(path)?,
        codec_revision: env!("SPLOT_CODEC_REVISION").into(),
        predicate: Predicate::Diagnostic {
            strict: false,
            finding: Finding {
                rule_id: "trailing-bits/missing-one-bit".into(),
                severity: Severity::Error,
                message: "trailing_one_bit must be equal to 1".into(),
                spec_section: Some("6.2.3".into()),
                file_offset: Some(offset),
                stream_offset: None,
                bit_offset: Some(0),
                extended_layer_id: None,
            },
        },
    })
}

fn preview(request: &ReductionRequest) -> Answer<Event> {
    let mut inspect = Live::spawn_mode("inspect")?;
    inspect.send(
        1,
        Command::PreviewReduction {
            request: Box::new(request.clone()),
        },
    )?;
    let reply = inspect
        .read_until(|_| true)?
        .pop()
        .ok_or("missing search result")?;
    close(inspect)?;
    Ok(reply.body)
}

fn case(request: ReductionRequest, dir: &Path) -> Answer<ExportRequest> {
    let reply = preview(&request)?;
    let Event::ReductionReady { preview } = reply else {
        return Err(format!("{reply:?}").into());
    };
    assert_eq!(
        (
            preview.first,
            preview.last,
            preview.target,
            preview.attempted
        ),
        (0, 1, 1, 1)
    );
    Ok(ExportRequest {
        source: request.source.clone(),
        range: ExportRange::All,
        layer: None,
        selection: studio_domain::layers::LayerDecodeSelection::Default,
        grain: GrainPolicy::Skip,
        frame_rate: None,
        expected: None,
        format: ExportFormat::Reproducer {
            request: Box::new(request),
            preview: Box::new(preview),
            media: WirePath::from_path(&dir.join("malformed")),
            mapping: WirePath::from_path(&dir.join("case.json")),
        },
    })
}

#[test]
fn malformed_prefix_keeps_dependencies_and_the_exact_failure() -> TestResult {
    for (bytes, second, third, raw_hash, ivf_hash) in [
        (
            include_bytes!("../../inspect/fixtures/c16-closure-8.ivf").as_slice(),
            205,
            341,
            "5354a4f52d323dbef23bdb6a20ef473094b56bb1b3b2fc8d2a2a2948bad1f48e",
            "bb8f03078bb8a84267314b84c77bb167f63d1303297c5a07e59a4ad5a7d9f631",
        ),
        (
            include_bytes!("../../inspect/fixtures/c16-closure-10.ivf").as_slice(),
            552,
            722,
            "2316df7084b13abfd841beb15f06c765c8698daf27a72aff52a478515412df01",
            "308e641977053302349cd54e09ce90b9157ea4674eb30738172d5fa3c8fc9fc0",
        ),
    ] {
        let units = [
            &bytes[44..second],
            &[2, 8, 0],
            &bytes[second + 12..third],
            &bytes[third + 12..],
        ];
        for (ivf, hash) in [(true, ivf_hash), (false, raw_hash)] {
            let dir = tempfile::tempdir()?;
            let mut data = Vec::new();
            if ivf {
                data.extend_from_slice(&bytes[..32]);
                data[24] = 4;
            }
            let mut expected = Vec::new();
            for (i, u) in units.iter().enumerate() {
                if ivf {
                    data.extend_from_slice(&u32::try_from(u.len())?.to_le_bytes());
                    data.extend_from_slice(&(i as u64).to_le_bytes());
                }
                data.extend_from_slice(u);
                if i == 1 {
                    expected.clone_from(&data);
                    if ivf {
                        expected[24] = 2;
                    }
                }
            }
            let source = input(dir.path(), "secret", &data)?;
            let offset = expected.len() as u64 - 1;
            let export = case(diagnostic(&source, offset)?, dir.path())?;
            assert_eq!(leftovers(dir.path(), &[&source]), Vec::<PathBuf>::new());
            done(&run(export)?, 2, 2);
            let output = fs::read(dir.path().join("malformed"))?;
            assert_eq!(output, expected);
            assert_eq!(sha(&output), hash);
            let report = fs::read_to_string(dir.path().join("case.json"))?;
            assert!(!report.contains("secret"));
            let report: serde_json::Value = serde_json::from_str(&report)?;
            assert_eq!(report["predicate"]["kind"], "deliberately_malformed");
            assert_eq!(report["predicate"]["file_offset"], offset);
            assert_eq!(
                report["predicate"]["rule_id"],
                "trailing-bits/missing-one-bit"
            );
            assert_eq!(report["case_validation"]["errors"], 2);
            assert_eq!(report["mapping"]["digest"]["sha256"], hash);
            assert_eq!(report["source"]["sha256"], sha(&data));
            assert_eq!(fs::read(source)?, data);
        }
    }
    Ok(())
}

#[test]
fn stale_case_stop_and_collision_preserve_the_last_result() -> TestResult {
    let dir = tempfile::tempdir()?;
    let data = [1, 8, 2, 8, 0, 1, 8];
    let path = input(dir.path(), "source", &data)?;
    let request = case(diagnostic(&path, 4)?, dir.path())?;
    let mut stale = request.clone();
    if let ExportFormat::Reproducer { preview, .. } = &mut stale.format {
        preview.digest.sha256 = "0".repeat(64);
    }
    refused(&run(stale)?, FailureCode::VerificationFailed);
    let mut worker = Live::spawn()?;
    prepared(&mut worker, request.clone())?;
    worker.send(REQUEST, Command::ExportProceed)?;
    assert_eq!(
        verification_reply(&mut worker)?,
        Event::ExportPublishReady { frames: 2 }
    );
    worker.send(REQUEST, Command::Cancel)?;
    assert_eq!(terminal(&mut worker)?, ExportOutcome::Cancelled);
    close(worker)?;
    assert_eq!(leftovers(dir.path(), &[&path]), Vec::<PathBuf>::new());
    let saved = input(dir.path(), "malformed", b"keep")?;
    refused(&run(request)?, FailureCode::DestinationExists);
    assert_eq!(fs::read(saved)?, b"keep");
    assert_eq!(fs::read(path)?, data);
    Ok(())
}

#[test]
fn primary_source_stays_verified_through_the_publication_wait() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bytes = [1, 8, 2, 8, 0, 1, 8];
    let path = input(dir.path(), "source", &bytes)?;
    let request = case(diagnostic(&path, 4)?, dir.path())?;
    let mut worker = Live::spawn()?;
    prepared(&mut worker, request)?;
    worker.send(REQUEST, Command::ExportProceed)?;
    assert_eq!(
        verification_reply(&mut worker)?,
        Event::ExportPublishReady { frames: 2 }
    );
    #[cfg(unix)]
    {
        let stamp = fs::metadata(&path)?.modified()?;
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, [1, 8, 2, 8, 128, 1, 8])?;
        fs::File::options()
            .write(true)
            .open(&path)?
            .set_modified(stamp)?;
        worker.send(REQUEST, Command::ExportPublish)?;
        refused(&terminal(&mut worker)?, FailureCode::SourceChanged);
    }
    #[cfg(windows)]
    {
        assert!(fs::File::options().write(true).open(&path).is_err());
        worker.send(REQUEST, Command::Cancel)?;
        assert_eq!(terminal(&mut worker)?, ExportOutcome::Cancelled);
    }
    close(worker)?;
    assert_eq!(leftovers(dir.path(), &[&path]), Vec::<PathBuf>::new());
    Ok(())
}

#[test]
fn a_warning_at_end_of_stream_does_not_replace_the_error_at_a_delimiter() -> TestResult {
    let dir = tempfile::tempdir()?;
    let bytes = [1, 8, 2, 60, 128, 1, 8, 1, 8];
    let path = input(dir.path(), "missing-frame", &bytes)?;
    let mut request = diagnostic(&path, 3)?;
    if let Predicate::Diagnostic { finding, .. } = &mut request.predicate {
        finding.rule_id = "frame-unit/missing-coded-frame".into();
        finding.spec_section = Some("7.3.3".into());
        finding.bit_offset = None;
        finding.message = "a coded frame unit's head OBUs (content-interpretation / multi-frame-header / pre-frame) are not followed by a coded frame before the temporal unit ends; every coded frame unit must contain exactly one coded frame".into();
    }
    let reply = preview(&request)?;
    let Event::ReductionReady { preview } = reply else {
        return Err(format!("{reply:?}").into());
    };
    assert_eq!((preview.target, preview.last, preview.attempted), (0, 1, 2));
    assert_eq!(preview.digest.sha256, sha(&bytes[..7]));
    assert_eq!(fs::read(path)?, bytes);
    Ok(())
}

#[test]
fn unsupported_codec_is_rejected_before_opening_the_source() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = input(dir.path(), "source", &[1, 8, 2, 8, 0, 1, 8])?;
    let mut request = diagnostic(&path, 4)?;
    request.source.path = WirePath::from_path(&dir.path().join("missing"));
    request.codec_revision = "0".repeat(40);
    assert!(matches!(
        preview(&request)?,
        Event::Failed { failure, .. } if failure.message.contains("codec")
    ));
    Ok(())
}

#[test]
fn a_clean_prefix_or_different_error_cannot_replace_the_selection() -> TestResult {
    let dir = tempfile::tempdir()?;
    for last in [0x80, 0xc0] {
        let path = input(dir.path(), "changed", &[1, 8, 2, 8, last, 1, 8])?;
        assert!(matches!(
            preview(&diagnostic(&path, 4)?)?,
            Event::Failed { .. }
        ));
    }
    Ok(())
}
