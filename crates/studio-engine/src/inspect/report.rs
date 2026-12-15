// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Streams a validation report and publishes it through the shared output transaction.

use std::io::{self, BufWriter, Write};
use std::path::Path;

use serde::Serialize;
use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::buffer::{BufferCheck, BufferPage, exact};
use studio_domain::job::{FailureCode, SourceFingerprint};
use studio_domain::validation::{
    BatchOutcome, ContextIdentity, Finding, ReportFormat, Severity, VALIDATION_SCHEMA,
    ValidationCompletion, ValidationSummary,
};

use crate::job::Stop;
use crate::output::{self, FileId};

const REPORT_SCHEMA: u16 = 1;
const FINDING_SELECTION: &str = "all_retained";
const NO_VALIDATION_SCOPE: &str = "Validation scope and findings are unavailable.";

/// Report data from the original validation run.
pub(super) struct Report<'a> {
    pub source: &'a Path,
    pub source_id: Option<&'a FileId>,
    pub outcome: &'a BatchOutcome,
    pub strict: bool,
    pub buffer_requested: bool,
    pub context: Option<&'a ContextIdentity>,
    pub findings: &'a [Finding],
    pub pages: &'a [BufferPage],
}

#[derive(Serialize)]
struct Metadata<'a> {
    schema: u16,
    source: String,
    finding_selection: &'static str,
    outcome: Outcome<'a>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Outcome<'a> {
    Validated {
        fingerprint: SourceFingerprint,
        digest: &'a SourceDigest,
        validation: &'a ValidationSummary,
        policy_failed: bool,
        retained: u64,
    },
    Failed {
        code: AnalysisFailure,
        reason: &'static str,
        engine_version: &'static str,
        codec_revision: &'static str,
        validation_schema: u16,
        spec_revision: &'static str,
        scope: &'static str,
        strict: bool,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        buffer_requested: bool,
        context: Option<&'a ContextIdentity>,
    },
}

impl<'a> Metadata<'a> {
    fn new(report: &Report<'a>) -> Result<Self, Stop> {
        let outcome = match report.outcome {
            BatchOutcome::Validated {
                fingerprint,
                digest,
                summary,
                total,
            } if *total == report.findings.len() as u64
                && summary.buffer.is_some() == report.buffer_requested
                && summary.matches_buffer(report.pages, digest.bytes)
                && (report.pages.is_empty() || digest.bytes == fingerprint.len) =>
            {
                Outcome::Validated {
                    fingerprint: *fingerprint,
                    digest,
                    validation: summary,
                    policy_failed: summary.policy_failed(),
                    retained: *total,
                }
            }
            BatchOutcome::Failed { code, .. }
                if report.findings.is_empty() && report.pages.is_empty() =>
            {
                Outcome::Failed {
                    code: *code,
                    // Names and paths from native I/O errors stay in the app.
                    reason: failure_reason(*code),
                    engine_version: env!("CARGO_PKG_VERSION"),
                    codec_revision: env!("SPLOT_CODEC_REVISION"),
                    validation_schema: VALIDATION_SCHEMA,
                    spec_revision: "AV2 v1.0.0",
                    scope: NO_VALIDATION_SCOPE,
                    strict: report.strict,
                    buffer_requested: report.buffer_requested,
                    context: report.context,
                }
            }
            _ => {
                return Err(output::output(
                    "The validation report has inconsistent evidence.",
                ));
            }
        };
        Ok(Self {
            schema: REPORT_SCHEMA,
            source: report.source.file_name().map_or_else(
                || "Unnamed source".into(),
                |name| name.to_string_lossy().into(),
            ),
            finding_selection: FINDING_SELECTION,
            outcome,
        })
    }
}

pub(crate) fn failure_reason(code: AnalysisFailure) -> &'static str {
    match code {
        AnalysisFailure::InvalidRequest => "The worker refused the request.",
        AnalysisFailure::UnknownDocument => "The source document is unavailable.",
        AnalysisFailure::Unsupported => "The worker cannot process this source.",
        AnalysisFailure::SourceChanged => "The source changed during processing.",
        AnalysisFailure::Io => "The worker could not read the source.",
        AnalysisFailure::Missing => "The source is missing.",
        AnalysisFailure::Cancelled => "The task stopped before the worker could return a result.",
        AnalysisFailure::LimitReached => "The worker reached a resource limit.",
    }
}

pub(super) fn export(
    destination: &Path,
    report: &Report<'_>,
    format: ReportFormat,
    prepared: &dyn Fn(&Path) -> Result<(), Stop>,
    cancelled: &dyn Fn() -> bool,
) -> Result<u64, Stop> {
    check_cancelled(cancelled)?;
    check_name(destination)?;
    check_source_slot(report.source, destination)?;
    let metadata = Metadata::new(report)?;
    let mut temp = match report.source_id {
        Some(id) => output::prepare(destination, id)?,
        None => output::prepare_new(destination)?,
    };
    prepared(temp.path())?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        match format {
            ReportFormat::Json => json(&mut writer, &metadata, report, cancelled)?,
            ReportFormat::Text => readable(&mut writer, &metadata, report, cancelled)?,
        }
        writer.flush().map_err(write_failed)?;
    }
    temp.as_file().sync_all().map_err(write_failed)?;
    check_cancelled(cancelled)?;
    check_source_slot(report.source, destination)?;
    output::publish(temp, destination)
}

/// Windows changes or reinterprets these names.
#[allow(clippy::unnecessary_wraps)] // Only Windows refuses a name.
pub(crate) fn check_name(destination: &Path) -> Result<(), Stop> {
    #[cfg(windows)]
    if destination.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.ends_with([' ', '.']) || name.contains(':')
    }) {
        return Err(output::output(
            "Choose a report name without trailing spaces, periods, or a colon.",
        ));
    }
    #[cfg(not(windows))]
    let _ = destination;
    Ok(())
}

// The source can disappear after validation. Its directory entry still
// identifies a location that a report must not occupy.
pub(crate) fn check_source_slot(source: &Path, destination: &Path) -> Result<(), Stop> {
    if output::same_destination_slot(source, destination) {
        return Err(Stop::failed(
            FailureCode::SourceIsDestination,
            "Select a destination different from the source file.",
        ));
    }
    Ok(())
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), Stop> {
    if cancelled() {
        return Err(Stop::Cancelled);
    }
    Ok(())
}

#[allow(clippy::needless_pass_by_value)] // Result::map_err takes the error.
fn write_failed(error: io::Error) -> Stop {
    output::output(format!("Cannot write the validation report. {error}"))
}

fn json(
    writer: &mut impl Write,
    metadata: &Metadata<'_>,
    report: &Report<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Stop> {
    writer.write_all(b"{\"metadata\":").map_err(write_failed)?;
    serialize(writer, metadata)?;
    writer.write_all(b",\"findings\":[").map_err(write_failed)?;
    for (index, finding) in report.findings.iter().enumerate() {
        check_cancelled(cancelled)?;
        if index > 0 {
            writer.write_all(b",").map_err(write_failed)?;
        }
        serialize(writer, finding)?;
    }
    if !report.pages.is_empty() {
        writer
            .write_all(b"],\"buffer_pages\":[")
            .map_err(write_failed)?;
        for (index, page) in report.pages.iter().enumerate() {
            check_cancelled(cancelled)?;
            if index != 0 {
                writer.write_all(b",").map_err(write_failed)?;
            }
            serialize(writer, page)?;
        }
    }
    writer.write_all(b"]}\n").map_err(write_failed)
}

fn serialize(writer: &mut impl Write, value: &impl Serialize) -> Result<(), Stop> {
    serde_json::to_writer(writer, value)
        .map_err(|error| output::output(format!("Cannot write the validation report. {error}")))
}

fn readable(
    writer: &mut impl Write,
    metadata: &Metadata<'_>,
    report: &Report<'_>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), Stop> {
    write_metadata(writer, metadata).map_err(write_failed)?;
    if let BatchOutcome::Validated { summary, .. } = report.outcome
        && let Some(check) = &summary.buffer
    {
        write_buffer_header(writer, check).map_err(write_failed)?;
        let mut position = 0;
        for page in report.pages {
            check_cancelled(cancelled)?;
            position = write_buffer_page(writer, page, position).map_err(write_failed)?;
        }
    }
    for finding in report.findings {
        check_cancelled(cancelled)?;
        write_finding(writer, finding).map_err(write_failed)?;
    }
    Ok(())
}

pub(crate) fn write_buffer_header(writer: &mut dyn Write, check: &BufferCheck) -> io::Result<()> {
    writeln!(
        writer,
        "{}. Buffer schema {}. {:?}, {:?}. {}",
        check.spec_revision, check.schema, check.selection, check.timing, check.scope
    )?;
    writeln!(writer, "{}", check.description())
}

pub(crate) fn write_buffer_page(
    writer: &mut dyn Write,
    page: &BufferPage,
    mut position: u32,
) -> io::Result<u32> {
    let c = page.clock;
    if position == page.start {
        writeln!(
            writer,
            "Epoch {}. {} events. Stopped {}. Peak {} bits at event {}.",
            page.epoch,
            page.count,
            yes_no(page.stopped),
            exact(page.peak.fullness, c.units_per_bit),
            page.peak.position
        )?;
        writeln!(
            writer,
            "Layer {}. Rate {} bit/s. Capacity {} bits. Decode rate {} samples/s. Clock {} Hz. Decode tick {}. Picture interval {}. Decoder and encoder delays {} and {} at 90000 Hz. Low delay {}. Initial display delay minus one {}. {} ticks/s. {} units/bit.",
            c.layer,
            c.bit_rate,
            c.bit_rate,
            c.decode_rate,
            c.time_scale,
            c.decode_tick,
            c.display_interval,
            c.decoder_delay,
            c.encoder_delay,
            yes_no(c.low_delay),
            c.initial_display_delay_minus_1,
            c.ticks_per_second,
            c.units_per_bit
        )?;
    }
    for event in &page.events {
        let g = event.source;
        writeln!(
            writer,
            "Event {position}. {:?}. Group {}. {} s. {} to {} bits. Overflow {}. OBU bytes for frame {}, timing {}, sequence {}, content {}. Temporal {}, embedded {}. {} coded bits including {} prefix bits. Removal {} ticks. Random access {}. {} luma samples.",
            event.kind,
            event.group,
            exact(event.time, c.ticks_per_second),
            exact(event.before, c.units_per_bit),
            exact(event.after, c.units_per_bit),
            yes_no(event.overflow),
            g.frame,
            g.timing,
            g.sequence,
            g.content,
            g.temporal,
            g.embedded,
            g.coded_bits,
            g.prefix_bits,
            g.removal_time,
            yes_no(g.random_access),
            g.luma_samples
        )?;
        position += 1;
    }
    Ok(position)
}

fn write_metadata(writer: &mut impl Write, metadata: &Metadata<'_>) -> io::Result<()> {
    writeln!(writer, "AV2 validation report")?;
    writeln!(writer, "Report schema              {}", metadata.schema)?;
    writeln!(writer, "Source name                {:?}", metadata.source)?;
    writeln!(writer, "Finding selection          All retained findings")?;
    match &metadata.outcome {
        Outcome::Validated {
            fingerprint,
            digest,
            validation,
            policy_failed,
            retained,
        } => {
            writeln!(writer, "Source SHA-256             {}", digest.sha256)?;
            writeln!(writer, "Hashed source bytes        {}", digest.bytes)?;
            write_validation(writer, *fingerprint, validation, *policy_failed, *retained)
        }
        Outcome::Failed {
            code,
            reason,
            engine_version,
            codec_revision,
            validation_schema,
            spec_revision,
            scope,
            strict,
            buffer_requested,
            context,
        } => {
            if *buffer_requested {
                writeln!(writer, "Buffer check unavailable.")?;
            }
            writeln!(writer, "Studio engine version      {engine_version}")?;
            writeln!(writer, "Splot revision             {codec_revision}")?;
            writeln!(writer, "Validation schema          {validation_schema}")?;
            writeln!(writer, "Specification              {spec_revision}")?;
            write_options(writer, *strict, *context)?;
            writeln!(writer, "\nFailed                     {code:?}")?;
            writeln!(writer, "{reason}")?;
            writeln!(writer, "{scope}")
        }
    }
}

fn write_validation(
    writer: &mut impl Write,
    fingerprint: SourceFingerprint,
    validation: &ValidationSummary,
    policy_failed: bool,
    retained: u64,
) -> io::Result<()> {
    writeln!(writer, "Source bytes               {}", fingerprint.len)?;
    if let Some((seconds, nanoseconds)) = fingerprint.modified {
        writeln!(
            writer,
            "Source modification time   {seconds}s + {nanoseconds}ns from Unix epoch"
        )?;
    } else {
        writeln!(writer, "Source modification time   Unavailable")?;
    }
    writeln!(writer, "Validation schema          {}", validation.schema)?;
    writeln!(
        writer,
        "Studio engine version      {:?}",
        validation.engine_version
    )?;
    writeln!(
        writer,
        "Splot revision             {:?}",
        validation.codec_revision
    )?;
    writeln!(
        writer,
        "Specification              {:?}",
        validation.spec_revision
    )?;
    writeln!(
        writer,
        "Observed policy failure    {}",
        yes_no(policy_failed)
    )?;
    write_options(writer, validation.strict, validation.context.as_ref())?;
    writeln!(writer, "\nScope")?;
    writeln!(writer, "{:?}", validation.scope)?;
    write_completion(writer, &validation.completion)?;
    writeln!(
        writer,
        "Checked OBUs               {}",
        validation.checked_obus
    )?;
    if let Some(offset) = validation.last_checked_obu_end {
        writeln!(
            writer,
            "Last checked OBU ends at   byte {offset} (exclusive)"
        )?;
    } else {
        writeln!(writer, "Last checked OBU ends at   Unavailable")?;
    }
    writeln!(
        writer,
        "Malformed units            {}",
        validation.malformed_units
    )?;
    writeln!(
        writer,
        "Stream finalization checks {}",
        yes_no(validation.finalized)
    )?;
    writeln!(writer, "\nFindings")?;
    writeln!(writer, "Errors                     {}", validation.errors)?;
    writeln!(writer, "Warnings                   {}", validation.warnings)?;
    writeln!(writer, "Informational findings     {}", validation.info)?;
    writeln!(writer, "Retained findings          {retained}")?;
    writeln!(
        writer,
        "Finding retention limit    {}",
        validation.finding_limit
    )?;
    writeln!(
        writer,
        "Omitted findings           {}\n",
        validation.omitted
    )
}

fn write_options(
    writer: &mut impl Write,
    strict: bool,
    context: Option<&ContextIdentity>,
) -> io::Result<()> {
    writeln!(writer, "Strict warnings policy     {}", yes_no(strict))?;
    if let Some(context) = context {
        writeln!(writer, "External HLS SHA-256       {:?}", context.sha256)?;
        writeln!(
            writer,
            "Sequence header IDs        {:?}",
            context.sequence_headers
        )?;
        writeln!(
            writer,
            "Operating point sets       {:?}",
            context.operating_point_sets
        )
    } else {
        writeln!(writer, "External HLS               None")
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "Yes" } else { "No" }
}

fn write_completion(writer: &mut impl Write, completion: &ValidationCompletion) -> io::Result<()> {
    let reason = match completion {
        ValidationCompletion::EndOfInput => "End of input",
        ValidationCompletion::MalformedInput => "Malformed input",
        ValidationCompletion::Cancelled => "Cancelled",
        ValidationCompletion::Io { message } => {
            return writeln!(writer, "Stopped                    Input error {message:?}");
        }
        ValidationCompletion::UnitTooLarge {
            offset,
            declared,
            cap,
        } => {
            return writeln!(
                writer,
                "Stopped                    Unit at byte {offset} declares {declared} bytes. Limit {cap}."
            );
        }
        ValidationCompletion::ObuLimit { max_obus } => {
            return writeln!(writer, "Stopped                    OBU limit {max_obus}");
        }
        ValidationCompletion::Unsupported => "Unsupported completion reason",
    };
    writeln!(writer, "Stopped                    {reason}")
}

fn write_finding(writer: &mut impl Write, finding: &Finding) -> io::Result<()> {
    let severity = match finding.severity {
        Severity::Error => "Error",
        Severity::Warning => "Warning",
        Severity::Info => "Info",
    };
    write!(writer, "{severity} {:?}", finding.rule_id)?;
    if let Some(section) = &finding.spec_section {
        write!(writer, " | section {section:?}")?;
    }
    if let Some(layer) = finding.extended_layer_id {
        write!(writer, " | layer {layer}")?;
    }
    if let Some(offset) = finding.file_offset {
        write!(writer, " | file byte {offset}")?;
        if let Some(bit) = finding.bit_offset {
            write!(writer, " bit {bit}")?;
        }
    }
    if let Some(offset) = finding.stream_offset {
        write!(writer, " | stream byte {offset}")?;
    }
    writeln!(writer, " | {:?}", finding.message)
}

#[cfg(test)]
mod tests;
