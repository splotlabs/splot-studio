// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A region of a single native plane. One JSON line describes the samples that
//! follow.

use std::io::Write;

use studio_domain::export::{ExportArtifactKind, ExportProgress, ExportStage};
use studio_domain::job::{FailureCode, WirePath};
use studio_domain::stages::{StageRegion, StageRequest, StageSamples};

use super::artifact::{self, Artifact, Verified};
use super::{Source, unsupported};
use crate::job::Stop;
use crate::output::ExportControl;

fn layout(capture: &StageRegion, read: &StageSamples) -> Result<Vec<u8>, Stop> {
    let samples = read.samples.len();
    let mut line = serde_json::to_vec(&serde_json::json!({
        "schema": "splot-stage-v2",
        "source": capture.digest,
        "codec_revision": capture.codec_revision,
        "frame": capture.frame,
        "selection": capture.selection,
        "plane": capture.plane,
        "extent": capture.extent,
        "region": capture.region,
        "stage": capture.stage,
        "status": read.status,
        "include_grain": capture.include_grain,
        "bit_depth": capture.bit_depth,
        "domain": if capture.stage.is_residual() { "signed_residual" } else { "unsigned_sample" },
        "storage": "i32le",
        "native_units_per_step": 1,
        "sample_order": "row_major",
        "padding": 0,
        "samples": samples,
        "payload_bytes": samples * size_of::<i32>(),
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
    let mut file = Artifact::create(control, ExportArtifactKind::Stage, path, source.id())?;
    control.await_prepared()?;
    control.stage(ExportStage::Decoding);
    let request = StageRequest {
        explain: false,
        capture: capture.clone(),
    };
    let evidence = source.stage(&request, control)?;
    let read = request
        .samples(&evidence)
        .map_err(|error| unsupported(error.to_string()))?;
    let mut bytes = layout(capture, read)?;
    bytes.extend(read.native_bytes());
    file.write_all(&bytes)
        .map_err(|e| artifact::failed(control, e))?;
    control.stage(ExportStage::Verifying);
    let verified = file.verify()?;
    if verified.bytes != bytes.len() as u64 {
        return Err(Stop::failed(
            FailureCode::VerificationFailed,
            "The stage export is incomplete.",
        ));
    }
    control.progress(ExportProgress {
        decoded: 1,
        exported: 1,
        bytes_written: verified.bytes,
    });
    Ok(verified)
}
