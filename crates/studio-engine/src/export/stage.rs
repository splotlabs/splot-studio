// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A single native plane. One JSON line describes all following binary tiles.

use std::io::Write;

use studio_domain::export::{ExportArtifactKind, ExportProgress, ExportStage};
use studio_domain::job::{FailureCode, WirePath};
use studio_domain::stages::{STAGE_SIDE, StageRegion, StageStatus, StageTile};

use super::artifact::{self, Artifact, Verified};
use super::{Source, check_cancelled, unsupported};
use crate::inspect::Cancellation;
use crate::job::Stop;
use crate::output::ExportControl;

fn layout(capture: &StageRegion, tiles: u64) -> Result<Vec<u8>, Stop> {
    let area = capture.region;
    let samples = u64::from(area.width) * u64::from(area.height);
    let mut line = serde_json::to_vec(&serde_json::json!({
        "schema": "splot-stage-v1",
        "source": capture.digest,
        "codec_revision": capture.codec_revision,
        "frame": capture.frame,
        "selection": capture.selection,
        "plane": capture.plane,
        "extent": capture.extent,
        "region": area,
        "stage": capture.stage,
        "include_grain": capture.include_grain,
        "bit_depth": capture.bit_depth,
        "domain": if capture.stage.is_residual() { "signed_residual" } else { "unsigned_sample" },
        "storage": "i32le",
        "native_units_per_step": 1,
        "tile_side": STAGE_SIDE,
        "tile_order": "row_major",
        "tile_prefix_u8": {"0": "skipped", "1": "applied"},
        "sample_order": "row_major",
        "padding": 0,
        "tiles": tiles,
        "samples": samples,
        "payload_bytes": samples * 4 + tiles,
    }))
    .map_err(|e| unsupported(e.to_string()))?;
    line.push(b'\n');
    Ok(line)
}

pub(super) fn write(
    source: &mut Source<'_>,
    capture: &StageRegion,
    path: &WirePath,
    control: &dyn ExportControl,
) -> Result<Verified, Stop> {
    if capture.codec_revision != env!("SPLOT_CODEC_REVISION") {
        return Err(unsupported(
            "This job requires a different codec revision. In Analyze, capture the stage again and start a new export.",
        ));
    }
    let total = capture
        .tile_count()
        .ok_or_else(|| unsupported("Select a valid stage region."))?;
    let header = layout(capture, total)?;
    let mut file = Artifact::create(control, ExportArtifactKind::Stage, path, source.id())?;
    control.await_prepared()?;
    control.stage(ExportStage::Decoding);
    file.write_all(&header)
        .map_err(|e| artifact::failed(control, e))?;
    let cancellation = Cancellation::for_export(control.cancel_flag());
    let mut tile = StageTile {
        explain: false,
        capture: capture.clone(),
        index: 0,
    };
    let mut record = Vec::with_capacity(1 + 4 * (STAGE_SIDE as usize).pow(2));
    let mut progress = ExportProgress::default();
    for index in 0..total {
        check_cancelled(control)?;
        tile.index = index;
        let evidence = source.replay(&tile, cancellation.clone(), control, index + 1 == total)?;
        let samples = tile
            .samples(&evidence)
            .map_err(|error| unsupported(format!("Captured {index} of {total} tiles. {error}")))?;
        record.clear();
        record.push(match samples.status {
            StageStatus::Applied => 1,
            StageStatus::Skipped => 0,
            StageStatus::Uncaptured | StageStatus::Unsupported => {
                return Err(unsupported("The decoder did not supply this stage."));
            }
        });
        record.extend(samples.native_bytes());
        file.write_all(&record)
            .map_err(|e| artifact::failed(control, e))?;
        progress.decoded = index + 1;
        progress.bytes_written = file.bytes_written();
        control.progress(progress);
    }
    control.stage(ExportStage::Verifying);
    let verified = file.verify()?;
    let area = capture.region;
    let expected = u64::from(area.width) * u64::from(area.height) * 4 + total;
    if progress.decoded != total || verified.bytes != header.len() as u64 + expected {
        return Err(Stop::failed(
            FailureCode::VerificationFailed,
            "The stage export is incomplete.",
        ));
    }
    progress.exported = 1;
    progress.bytes_written = verified.bytes;
    control.progress(progress);
    Ok(verified)
}
