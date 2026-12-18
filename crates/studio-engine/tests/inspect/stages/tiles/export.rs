// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Reopen the actual published file without the production grid or writer.

use std::{error::Error, fs, path::Path};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use studio_domain::analysis::Framing;
use studio_domain::export::{ExportOutcome, ExportRequest, ExportSource};
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::protocol::{Command, Envelope, Event, write_message};
use studio_domain::stages::StageRegion;

use super::{DecodeStage, Inspect, MULTI_TILE, SamplePlane, TestResult, probe};

type Answer<T> = Result<T, Box<dyn Error>>;

fn request(input: &Path, capture: &StageRegion, path: &Path) -> Answer<ExportRequest> {
    let source = ExportSource {
        path: WirePath::from_path(input),
        fingerprint: SourceFingerprint::of(&fs::metadata(input)?),
        digest: capture.digest.clone(),
        framing: Framing::Ivf,
    };
    Ok(ExportRequest::stage(
        source,
        capture.clone(),
        WirePath::from_path(path),
    ))
}

fn run(
    export: ExportRequest,
    mut before_publish: impl FnMut() -> Answer<Command>,
) -> Answer<ExportOutcome> {
    let mut worker = Inspect::spawn_mode("worker")?;
    let ids = worker.send(vec![Command::ExportPrepare {
        export: Box::new(export),
    }])?;
    loop {
        let reply = worker.next()?;
        assert_eq!(reply.request_id, ids[0]);
        let command = match reply.body {
            Event::ExportPrepared { files } => {
                assert_eq!(files.len(), 1);
                assert_eq!(
                    files[0].kind,
                    studio_domain::export::ExportArtifactKind::Stage
                );
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let partial = files[0].partial.to_path_buf()?;
                    assert_eq!(partial.metadata()?.permissions().mode() & 0o077, 0);
                }
                Command::ExportProceed
            }
            Event::ExportPublishReady { frames: 1 } => before_publish()?,
            Event::ExportFinished { outcome } => return Ok(outcome),
            Event::ExportTempCreated { .. }
            | Event::ExportStage { .. }
            | Event::ExportProgress { .. }
            | Event::ExportPublished { .. }
            | Event::CancelRequested => continue,
            other => return Err(format!("Unexpected export event {other:?}").into()),
        };
        write_message(
            worker.stdin.as_mut().ok_or("Worker closed")?,
            &Envelope::new(ids[0], command),
        )?;
    }
}

pub(super) fn reopen(input: &Path, capture: &StageRegion) -> Answer<(Vec<i32>, Vec<u8>)> {
    let path = input.with_extension(format!("{:?}.stage", capture.stage));
    let outcome = run(request(input, capture, &path)?, || {
        assert!(!path.exists());
        Ok(Command::ExportPublish)
    })?;
    let ExportOutcome::Completed {
        frames: 1,
        files,
        benchmark: None,
    } = outcome
    else {
        return Err(format!("{outcome:?}").into());
    };
    let bytes = fs::read(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
    }
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].bytes, bytes.len() as u64);
    let offset = bytes
        .iter()
        .position(|&b| b == b'\n')
        .ok_or("Missing layout")?
        + 1;
    let (header, mut records) = bytes.split_at(offset);
    assert!(offset <= 4096);
    let meta: Value = serde_json::from_slice(header)?;
    assert_eq!(meta["schema"], "splot-stage-v1");
    assert_eq!(meta["source"], json!(capture.digest));
    assert_eq!(meta["codec_revision"], env!("SPLOT_CODEC_REVISION"));
    assert_eq!(meta["selection"], json!(capture.selection));
    assert_eq!(meta["frame"], json!(capture.frame));
    assert_eq!(meta["stage"], json!(capture.stage));
    assert_eq!(meta["plane"], json!(capture.plane));
    assert_eq!(meta["include_grain"], capture.include_grain);
    assert_eq!(meta["bit_depth"], capture.bit_depth);
    assert_eq!(meta["extent"], json!(capture.extent));
    assert_eq!(meta["region"], json!(capture.region));
    assert_eq!(
        meta["domain"],
        if capture.stage == DecodeStage::Residual {
            "signed_residual"
        } else {
            "unsigned_sample"
        }
    );
    assert_eq!(meta["storage"], "i32le");
    assert_eq!(meta["native_units_per_step"], 1);
    assert_eq!(meta["tile_order"], "row_major");
    assert_eq!(meta["sample_order"], "row_major");
    assert_eq!(meta["padding"], 0);
    assert_eq!(meta["tile_prefix_u8"], json!({"0":"skipped","1":"applied"}));
    assert_eq!(meta["payload_bytes"], records.len() as u64);
    let side = usize::try_from(meta["tile_side"].as_u64().ok_or("Missing tile size")?)?;
    assert_eq!(side, 32);
    let width = capture.region.width as usize;
    let height = capture.region.height as usize;
    let mut plane = vec![None; width * height];
    let mut status = vec![];
    for top in (0..height).step_by(side) {
        for left in (0..width).step_by(side) {
            assert!(records[0] <= 1);
            status.push(records[0]);
            records = &records[1..];
            for y in top..height.min(top + side) {
                for x in left..width.min(left + side) {
                    let sample = i32::from_le_bytes(records[..4].try_into()?);
                    assert_eq!(plane[y * width + x].replace(sample), None);
                    records = &records[4..];
                }
            }
        }
    }
    assert_eq!(records, &[] as &[u8]);
    assert_eq!(meta["tiles"], status.len() as u64);
    assert_eq!(meta["samples"], plane.len() as u64);
    let samples = plane
        .into_iter()
        .collect::<Option<_>>()
        .ok_or("Coverage gap")?;
    Ok((samples, status))
}

pub(super) fn incomplete(input: &Path, capture: &StageRegion) -> TestResult {
    let path = input.with_extension("incomplete.stage");
    let outcome = run(request(input, capture, &path)?, || {
        Err("Published incomplete samples".into())
    })?;
    let ExportOutcome::Failed { failure } = outcome else {
        return Err(format!("{outcome:?}").into());
    };
    assert!(failure.message.contains("of 128 tiles"), "{failure:?}");
    assert_eq!(
        failure.message.starts_with("Captured 0 "),
        capture.stage == DecodeStage::Prediction
    );
    assert!(!path.exists());
    Ok(())
}

#[test]
fn short_offset_cannot_hide_a_unit_larger_than_the_replay_budget() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.ivf");
    let out = dir.path().join("out.stage");
    fs::write(&path, MULTI_TILE)?;
    let mut capture = probe(&mut Inspect::spawn()?, &path, 60, SamplePlane::Y)?;
    // A hostile request declares the maximum tile grid and a small offset.
    // The enclosing IVF record exceeds the 128 KiB allowance for one replay.
    let mut bytes = MULTI_TILE.to_vec();
    bytes.resize(44 + 131_072, 0);
    bytes[32..36].copy_from_slice(&131_072_u32.to_le_bytes());
    fs::write(&path, &bytes)?;
    capture.region = super::rect(0, 0, 8192, 8192);
    capture.extent = capture.region;
    capture.digest.sha256 = super::hex(Sha256::digest(&bytes))?;
    capture.digest.bytes = bytes.len() as u64;
    let export = request(&path, &capture, &out)?;
    export.validate()?;
    let outcome = run(export, || Err("Published an oversized replay".into()))?;
    assert!(
        matches!(&outcome, ExportOutcome::Failed { failure } if failure.code == studio_domain::job::FailureCode::TooLarge),
        "{outcome:?}"
    );
    assert_eq!(dir.path().read_dir()?.count(), 1);
    assert_eq!(fs::read(path)?, bytes);
    Ok(())
}

#[test]
fn invalid_region_identity_and_budget_cannot_start_publication() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.ivf");
    let out = dir.path().join("out.stage");
    fs::write(&path, MULTI_TILE)?;
    let capture = probe(&mut Inspect::spawn()?, &path, 60, SamplePlane::Y)?;
    let mut wrong = vec![capture.clone(); 3];
    wrong[0].codec_revision = "f0481eb702e8ad7ceb354927b671687b8f5d3c46".into();
    wrong[1].frame.sequence_offset += 1;
    wrong[2].extent.width += 1;
    for selection in wrong {
        let outcome = run(request(&path, &selection, &out)?, || {
            Err("Published a mismatched stage".into())
        })?;
        let ExportOutcome::Failed { failure } = outcome else {
            return Err("The invalid capture did not fail.".into());
        };
        if selection.codec_revision != capture.codec_revision {
            assert!(failure.message.contains("start a new export"));
        }
    }
    let mut too_large = capture.clone();
    too_large.region = super::rect(0, 0, 8192, 8193);
    too_large.extent = too_large.region;
    assert!(request(&path, &too_large, &out)?.validate().is_err());
    // At 65,536 tiles each pass can read at most 128 KiB.
    let mut late = too_large;
    late.region.height = 8192;
    late.extent = late.region;
    late.digest.bytes = u64::MAX;
    late.frame.coded_offset = 131_071;
    assert_eq!(late.export_replay_limit()?, 131_072);
    late.frame.coded_offset += 1;
    assert_eq!(
        late.export_replay_limit(),
        Err(studio_domain::export::ExportRequestError::Replay)
    );
    late.frame.coded_offset = u64::MAX - 1;
    assert!(late.export_replay_limit().is_err());
    let mut bad_digest = request(&path, &capture, &out)?;
    bad_digest.source.digest.sha256 = "0".repeat(64);
    assert!(bad_digest.validate().is_err());
    let mut changed = capture;
    changed.digest.sha256 = "0".repeat(64);
    let outcome = run(request(&path, &changed, &out)?, || {
        Err("Published the wrong source".into())
    })?;
    assert!(
        matches!(outcome, ExportOutcome::Failed { failure } if failure.code == studio_domain::job::FailureCode::SourceChanged)
    );
    assert_eq!(fs::read(path)?, MULTI_TILE);
    assert_eq!(dir.path().read_dir()?.count(), 1);
    Ok(())
}

#[test]
fn direct_grain_and_reference_match_all_samples_of_output_two() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("grain.ivf");
    let bytes = super::super::GRAIN;
    fs::write(&path, bytes)?;
    let mut capture = probe(&mut Inspect::spawn()?, &path, 2412, SamplePlane::Y)?;
    capture.include_grain = true;
    for (stage, golden) in [
        (
            DecodeStage::Grain,
            "e03fa2fe0bd341f21282ede12d527aea2066d00ab9603728a3acb31836f54b5b",
        ),
        (
            DecodeStage::Reference,
            "5e4da3a2658836d7f15696188ecf895b16992d6fd033d30e4c62f579b81cdf89",
        ),
    ] {
        let raw = crate::common::decode_bytes(
            bytes.to_vec(),
            &splot_decode::DecodeOptions::default()
                .with_skip_film_grain(stage == DecodeStage::Reference),
            splot_decode::ThreadCount::from(1),
        )?;
        assert_eq!(super::hex(Sha256::digest(&raw))?, golden);
        capture.stage = stage;
        let (samples, states) = reopen(&path, &capture)?;
        assert_eq!(states, [1; 4]);
        let y = &raw[2 * 12288..2 * 12288 + 8192];
        assert_eq!(samples.len(), 4096);
        for (sample, pair) in samples.iter().zip(y.as_chunks::<2>().0) {
            assert_eq!(*sample, i32::from(u16::from_le_bytes(*pair)));
        }
    }
    assert_eq!(fs::read(path)?, bytes);
    Ok(())
}

#[test]
fn no_stage_publication_on_refusal_cancellation_collision_or_source_change() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("input.ivf");
    let out = dir.path().join("out.stage");
    fs::write(&path, MULTI_TILE)?;
    let mut capture = probe(&mut Inspect::spawn()?, &path, 60, SamplePlane::Y)?;
    let export = request(&path, &capture, &out)?;
    let outcome = run(export.clone(), || Ok(Command::Cancel))?;
    assert_eq!(outcome, ExportOutcome::Cancelled);
    assert!(!out.exists());
    let outcome = run(export.clone(), || {
        fs::write(&out, b"preserve")?;
        Ok(Command::ExportPublish)
    })?;
    assert!(matches!(outcome, ExportOutcome::Failed { .. }));
    assert_eq!(fs::read(&out)?, b"preserve");
    fs::remove_file(&out)?;
    capture.include_grain = true;
    capture.stage = DecodeStage::Grain;
    let outcome = run(request(&path, &capture, &out)?, || {
        Err("Published absent grain".into())
    })?;
    assert!(
        matches!(outcome, ExportOutcome::Failed { failure } if failure.message.contains("Skipped"))
    );
    assert!(!out.exists());
    assert_eq!(fs::read(&path)?, MULTI_TILE);
    let outcome = run(export, || {
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt as _;
            const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
            fs::File::options()
                .access_mode(FILE_WRITE_ATTRIBUTES)
                .open(&path)?
        };
        #[cfg(not(windows))]
        let file = fs::File::open(&path)?;
        file.set_modified(std::time::UNIX_EPOCH)?;
        Ok(Command::ExportPublish)
    })?;
    assert!(
        matches!(outcome, ExportOutcome::Failed { failure } if failure.code == studio_domain::job::FailureCode::SourceChanged)
    );
    assert_eq!(fs::read(path)?, MULTI_TILE);
    assert_eq!(dir.path().read_dir()?.count(), 1);
    Ok(())
}
