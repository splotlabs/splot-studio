// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Export the selected native decoder outputs through the Jobs publication service.

mod artifact;
pub(crate) mod benchmark;
mod extraction;
mod input;
pub(crate) mod reduction;
mod samples;
mod stage;
mod timing;
mod writers;

use studio_domain::export::{
    BenchmarkResult, ExportFormat, ExportProgress, ExportRange, ExportRequest, ExportStage,
};
use studio_domain::job::FailureCode;

use self::input::Source;
pub(crate) use self::samples::sample_format;
use self::samples::unsupported;
use self::timing::{Evidence, Timing};
use self::writers::Writers;
use crate::job::Stop;
use crate::output::ExportControl;
use crate::stream::{MAX_DOCUMENT_UNITS, PREVIEW_DECODE_THREADS, document_decoder};

/// Prepares, writes, and verifies a batch before claiming publication.
pub(crate) fn run(
    request: &ExportRequest,
    control: &dyn ExportControl,
    deadline: Option<std::time::Instant>,
) -> Result<(u64, Option<BenchmarkResult>), Stop> {
    check_cancelled(control)?;
    request
        .validate()
        .map_err(|e| Stop::failed(FailureCode::InvalidSettings, e.to_string()))?;
    control.stage(ExportStage::Checking);
    let mut source = match &request.format {
        ExportFormat::Extract { plan, .. } => {
            if plan.codec_revision != env!("SPLOT_CODEC_REVISION") {
                return Err(unsupported(
                    "The codec changed. Preview the extraction again.",
                ));
            }
            Source::open(&request.source, crate::source::open_verified)?
        }
        ExportFormat::Reproducer { request: case, .. } => {
            reduction::check_request(case)?;
            Source::open(&request.source, crate::source::open_verified)?
        }
        ExportFormat::Benchmark { settings, .. } => {
            if let Some(build) = &settings.profile
                && (build.codec_revision != env!("SPLOT_CODEC_REVISION")
                    || build.engine_version != env!("CARGO_PKG_VERSION"))
            {
                return Err(unsupported(
                    "The decoder build changed. Set up the benchmark again.",
                ));
            }
            Source::open(&request.source, crate::source::open_verified)?
        }
        _ => Source::open(&request.source, |path| {
            crate::source::read_options().open(path)
        })?,
    };
    let mut stats = None;
    let (verified, frames) = match &request.format {
        ExportFormat::Benchmark { path, settings } => {
            let deadline = deadline.ok_or_else(|| unsupported("Missing benchmark deadline."))?;
            let (file, count, summary) =
                benchmark::write(&mut source, request, path, settings, control, deadline)?;
            stats = Some(summary);
            (vec![file], count)
        }
        ExportFormat::Extract { media, mapping, .. }
        | ExportFormat::Reproducer { media, mapping, .. } => {
            extraction::write(&mut source, &request.format, media, mapping, control)?
        }
        ExportFormat::Stage { capture, path } => {
            (vec![stage::write(&mut source, capture, path, control)?], 1)
        }
        _ => decoded(&mut source, request, control)?,
    };
    source.check_at_end(control.cancelled())?;
    control.claim_publish(frames)?;
    // Publication permission can wait on the application journal.
    source.check()?;
    for artifact in &verified {
        artifact.check()?;
    }
    for artifact in verified {
        artifact.publish(control)?;
    }
    Ok((frames, stats))
}

fn decoded(
    source: &mut Source<'_>,
    request: &ExportRequest,
    control: &dyn ExportControl,
) -> Result<(Vec<artifact::Verified>, u64), Stop> {
    let (first, last) = match request.range {
        ExportRange::All => (0, None),
        ExportRange::Inclusive { first, last } => {
            if last >= MAX_DOCUMENT_UNITS as u64 {
                return Err(Stop::failed(
                    FailureCode::TooLarge,
                    format!("Export can decode at most {MAX_DOCUMENT_UNITS} output pictures."),
                ));
            }
            (first, Some(last))
        }
    };

    let decoder = document_decoder(PREVIEW_DECODE_THREADS, request.grain, request.selection)
        .map_err(|e| input::decode_failed(&e))?;
    let mut writers = Writers::prepare(request, source.id(), control)?;
    control.await_prepared()?;
    source.check()?;
    control.stage(ExportStage::Decoding);
    let mut progress = ExportProgress::default();
    let mut timing = Timing::default();
    let mut selected_count = 0;
    let output_count = source.decode(decoder, control, |output| {
        let ordinal = output.ordinal;
        let selected = ordinal >= first
            && request
                .layer
                .is_none_or(|layer| layer == samples::layer(&output.picture));
        let evidence = Evidence::of(&output);
        timing.observe(output.unit.offset, evidence, selected);
        if selected {
            samples::check_format(
                &output.picture,
                request
                    .expected
                    .ok_or_else(|| unsupported("Select the sample format."))?,
            )?;
            writers.push(
                output,
                evidence,
                request,
                timing.status(request.frame_rate),
                control,
            )?;
            selected_count += 1;
        }
        progress.decoded = ordinal + 1;
        progress.exported = writers.frames_written();
        progress.bytes_written = writers.bytes_written();
        control.progress(progress);
        Ok(last == Some(ordinal))
    })?;
    if last.is_some_and(|last| last >= output_count) {
        return Err(unsupported(
            "The source ends before the last requested output.",
        ));
    }
    if selected_count == 0 {
        return Err(unsupported("No decoded outputs match the selection."));
    }

    let verified = writers.finish(timing.status(request.frame_rate), control)?;
    progress.exported = selected_count;
    progress.bytes_written = verified.iter().map(|artifact| artifact.bytes).sum();
    control.progress(progress);
    Ok((verified, progress.exported))
}

fn check_cancelled(control: &dyn ExportControl) -> Result<(), Stop> {
    if control.cancelled() {
        Err(Stop::Cancelled)
    } else {
        Ok(())
    }
}
