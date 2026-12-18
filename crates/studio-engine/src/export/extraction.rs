// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Write a local mapping first. A published stream must have its verification record.

use std::io::Write;

use serde::Serialize;
use splot_decode::extraction::ExtractionError;
use splot_encode::extraction::{VerifiedExtract, extract_output};
use studio_domain::analysis::SourceDigest;
use studio_domain::export::{ExportArtifactKind, ExportFormat, ExportProgress, ExportStage};
use studio_domain::extraction::{ExtractionPlan, RetainedUnit};
use studio_domain::job::{FailureCode, WirePath};
use studio_domain::validation::{ValidationSettings, ValidationSummary};

use super::artifact::{self, Artifact, Verified};
use super::{Source, check_cancelled, unsupported};
use crate::inspect::{extraction, validation};
use crate::job::Stop;
use crate::output::ExportControl;

#[derive(Serialize)]
struct Mapping<'a> {
    source_index: u64,
    extract_index: u64,
    requested: bool,
    source: &'a RetainedUnit,
    extract: RetainedUnit,
}

fn verify(
    mut bytes: &[u8],
    control: &dyn ExportControl,
) -> Result<(ValidationSummary, SourceDigest), Stop> {
    let (result, digest) =
        validation::validate(&mut bytes, &ValidationSettings::default(), &|| {
            control.cancelled()
        })
        .map_err(|error| unsupported(error.message))?;
    check_cancelled(control)?;
    if !result.summary.complete() || result.summary.policy_failed() || !bytes.is_empty() {
        return Err(Stop::failed(
            FailureCode::VerificationFailed,
            "Validation found errors or stopped early. Check the source in Analyze.",
        ));
    }
    Ok((result.summary, digest))
}

fn record(
    plan: &ExtractionPlan,
    result: &VerifiedExtract,
    input: &ValidationSummary,
    control: &dyn ExportControl,
) -> Result<Vec<u8>, Stop> {
    let (output, digest) = verify(&result.bytes, control)?;
    let units: Vec<_> = plan
        .units
        .iter()
        .zip(&result.output.units)
        .enumerate()
        .map(|(i, (old, new))| Mapping {
            source_index: plan.first + i as u64,
            extract_index: new.index as u64,
            requested: i + 1 == plan.units.len(),
            source: old,
            extract: extraction::retained_unit(new),
        })
        .collect();
    let first = result
        .output
        .units
        .first()
        .ok_or_else(|| unsupported("The extract has no output."))?;
    serde_json::to_vec_pretty(&serde_json::json!({
        "schema": "splot-extract-v1",
        "source": plan.source,
        "extract": digest,
        "codec_revision": plan.codec_revision,
        "framing": if plan.ivf_tick.is_some() { "ivf" } else { "annex_b" },
        "selection": plan.query.selection,
        "layer": 0,
        "film_grain": false,
        "samples": plan.samples,
        "ivf_tick": plan.ivf_tick,
        "display_timing": plan.timing,
        "source_sequence": plan.sequence,
        "extract_sequence": first.sequence,
        "source_interpretation": plan.interpretation,
        "extract_interpretation": first.content_interpretation,
        "source_validation": input,
        "extract_validation": output,
        "target_native_samples_equal": true,
        "mapping": units,
    }))
    .map_err(|e| unsupported(e.to_string()))
}

pub(super) struct Clip {
    pub bytes: Vec<u8>,
    pub json: Vec<u8>,
    pub count: u64,
    pub decoded: u64,
}

fn extract(
    source: &mut Source<'_>,
    plan: &ExtractionPlan,
    control: &dyn ExportControl,
) -> Result<Clip, Stop> {
    if plan.codec_revision != env!("SPLOT_CODEC_REVISION") {
        return Err(unsupported(
            "The codec changed. Preview the extraction again.",
        ));
    }
    let input = source.extraction_bytes(&|| control.cancelled())?;
    let (validation, digest) = verify(&input, control)?;
    if digest != plan.source {
        return Err(Stop::failed(
            FailureCode::SourceChanged,
            "The source changed. Open it again.",
        ));
    }
    control.stage(ExportStage::Decoding);
    let result = extract_output(
        &input,
        plan.query.coded_offset,
        extraction::limits(),
        &|| control.cancelled(),
    )
    .map_err(|error| match error {
        ExtractionError::Cancelled => Stop::Cancelled,
        ExtractionError::Limit => Stop::failed(FailureCode::TooLarge, error.to_string()),
        _ => Stop::failed(FailureCode::VerificationFailed, error.to_string()),
    })?;
    let checked = extraction::plan(&result.source, plan.query, digest)
        .map_err(|error| unsupported(error.message))?;
    if *checked != *plan {
        return Err(Stop::failed(
            FailureCode::InvalidSettings,
            "The verified range changed. Preview the extraction again.",
        ));
    }
    let count = plan.units.len() as u64;
    let decoded = result.source.units.len() as u64;
    control.stage(ExportStage::Verifying);
    let json = record(plan, &result, &validation, control)?;
    Ok(Clip {
        bytes: result.bytes,
        json,
        count,
        decoded,
    })
}

pub(super) fn write(
    source: &mut Source<'_>,
    format: &ExportFormat,
    media: &WirePath,
    mapping: &WirePath,
    control: &dyn ExportControl,
) -> Result<(Vec<Verified>, u64), Stop> {
    let mut report = Artifact::create(control, ExportArtifactKind::Mapping, mapping, &source.id)?;
    let mut clip = Artifact::create(control, ExportArtifactKind::Extract, media, &source.id)?;
    control.await_prepared()?;
    let Clip {
        bytes,
        json,
        count,
        decoded,
    } = match format {
        ExportFormat::Extract { plan, .. } => extract(source, plan, control)?,
        ExportFormat::Reproducer {
            request, preview, ..
        } => super::reduction::recheck(source, request, preview, control)?,
        _ => return Err(unsupported("Select an AV2 clip.")),
    };
    report
        .write_all(&json)
        .map_err(|e| artifact::failed(control, e))?;
    for chunk in bytes.chunks(1 << 20) {
        clip.write_all(chunk)
            .map_err(|e| artifact::failed(control, e))?;
    }
    let files = vec![report.verify()?, clip.verify()?];
    control.progress(ExportProgress {
        decoded,
        exported: count,
        bytes_written: files.iter().map(|f| f.bytes).sum(),
    });
    Ok((files, count))
}
