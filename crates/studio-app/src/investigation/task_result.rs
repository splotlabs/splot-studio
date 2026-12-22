// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Read-only CLI evidence in the investigation panel. Artifact source names
//! are labels. Only the file the user chooses for relink can be read.

use std::io::{self, Read as _};
use std::path::Path;

use ring::digest;
use serde::Deserialize;
use studio_domain::analysis::{ScanOutcome, SourceDigest};
use studio_domain::compare::metrics::{MetricRow, PictureFormat};
use studio_domain::task::{
    AnalyzeResult, PublicationFailure, TASK_REPORT_SCHEMA, TaskReport, TaskStatus, ValidateOutcome,
    ValidateResult,
};
use studio_domain::validation::{
    ContextIdentity, Finding, MAX_EXTERNAL_HLS_BYTES, MAX_VALIDATION_FINDINGS, Severity,
    VALIDATION_SCHEMA, ValidationCompletion, ValidationSummary,
};

use super::file::{
    READ_CHUNK_BYTES, check_cancelled, open_regular, plain_local, read_open_bytes, valid_digest,
};
use super::{FileError, Loaded, MAX_LABEL, MAX_NOTES, clean};
use crate::present::analysis::{offset, problem_kind};

mod comparison;
#[cfg(test)]
mod tests;

/// What the investigation file picker opened.
#[derive(Debug)]
pub enum OpenFile {
    /// A read-only offline report.
    Offline(Box<super::offline::Opened>),
    /// An investigation document.
    Investigation(Box<Loaded>),
    /// Read-only CLI evidence.
    Result(Box<Imported>),
}

#[derive(Deserialize)]
struct Header {
    schema: Option<u32>,
    command: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskFile<T> {
    schema: u16,
    engine_version: String,
    studio_build_commit: Option<String>,
    codec_revision: String,
    command: String,
    status: TaskStatus,
    publication_failure: Option<PublicationFailure>,
    result: T,
    notes: Option<String>,
}

/// Open an investigation, an offline HTML report or a CLI result.
/// Reading a report opens only the selected artifact. It never follows links.
///
/// # Errors
/// Returns an error if the file is unreadable, malformed or unsupported.
pub fn read_open(path: &Path) -> Result<OpenFile, FileError> {
    read_open_with_cancel(path, &|| false)
}

pub(crate) fn read_open_with_cancel(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<OpenFile, FileError> {
    let bytes = read_open_bytes(path, cancelled)?;
    if super::offline::is_report(&bytes) {
        let opened = super::offline::parse(&bytes)?;
        check_cancelled(cancelled)?;
        return Ok(OpenFile::Offline(Box::new(opened)));
    }
    let header = read_header(&bytes, cancelled)?;
    let Some(schema) = header.schema else {
        let path = std::path::absolute(path)?;
        let root = path.parent().unwrap_or(Path::new(""));
        return super::file::parse(&bytes, root)
            .map(Box::new)
            .map(OpenFile::Investigation);
    };
    if schema != u32::from(TASK_REPORT_SCHEMA) {
        return Err(FileError::ResultSchema(schema));
    }
    let imported = match header.command.as_deref() {
        Some(studio_domain::compare::rd::report::COMMAND) => {
            let file = studio_domain::compare::rd::report::Report::read(&bytes)
                .map_err(|_| FileError::Result("invalid BD-rate evidence or method"))?;
            check_cancelled(cancelled)?;
            Imported::new(file, |report| {
                let sources = report
                    .identities()
                    .into_iter()
                    .map(|(label, d)| Source::new(&label, Some(d.bytes), Some(d)))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((
                    report.summary(),
                    sources,
                    Evidence::Curves {
                        rows: report.details().collect(),
                        policy_details: report.policy(),
                    },
                ))
            })?
        }
        Some("statistics") => {
            return Err(FileError::Result("coding statistics for external use only"));
        }
        Some("analyze") => decode(&bytes, analyze)?,
        Some("validate") => decode(&bytes, validate)?,
        Some("compare" | "measure" | "regress") => decode(&bytes, comparison::import)?,
        _ => return Err(FileError::Result("an unknown command")),
    };
    Ok(OpenFile::Result(Box::new(imported)))
}

fn read_header(bytes: &[u8], cancelled: &dyn Fn() -> bool) -> Result<Header, FileError> {
    struct HeaderBytes<'a> {
        bytes: &'a [u8],
        cancelled: &'a dyn Fn() -> bool,
    }

    impl io::Read for HeaderBytes<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if (self.cancelled)() {
                // Serde's byte iterator retries Interrupted. Return EOF to stop it.
                return Ok(0);
            }
            self.bytes.read(output)
        }
    }

    // Schema and command can follow a large result. Poll while Serde skips its fields.
    let reader = io::BufReader::with_capacity(READ_CHUNK_BYTES, HeaderBytes { bytes, cancelled });
    let parsed = serde_json::from_reader(reader);
    check_cancelled(cancelled)?;
    Ok(parsed?)
}

fn decode<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    import: impl FnOnce(TaskReport<T>) -> Result<Imported, FileError>,
) -> Result<Imported, FileError> {
    let TaskFile {
        schema,
        engine_version,
        studio_build_commit,
        codec_revision,
        command,
        status,
        publication_failure,
        result,
        notes,
    } = serde_json::from_slice(bytes)?;
    if !valid_revision(&codec_revision)
        || studio_build_commit
            .as_deref()
            .is_some_and(|commit| !valid_revision(commit.strip_suffix("-dirty").unwrap_or(commit)))
        || engine_version.is_empty()
        || engine_version.len() > 64
        || !engine_version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
    {
        return Err(FileError::Result("an invalid build identity"));
    }
    if notes
        .as_ref()
        .is_some_and(|notes| notes.chars().count() > MAX_NOTES)
    {
        return Err(FileError::Result("too many note characters"));
    }
    let report = TaskReport {
        schema,
        engine_version,
        studio_build_commit,
        codec_revision,
        command,
        status,
        publication_failure,
        result,
    };
    let mut imported = import(report)?;
    imported.notes = notes.map(|notes| clean(&notes, MAX_NOTES, true));
    Ok(imported)
}

pub(super) fn valid_revision(text: &str) -> bool {
    text.len() == 40
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Debug)]
enum Evidence {
    None,
    Findings(Vec<Finding>),
    Curves {
        rows: Vec<(String, String)>,
        policy_details: String,
    },
    Metrics {
        format: PictureFormat,
        rows: Vec<MetricRow>,
        policy_details: String,
    },
}

/// A CLI result the panel can display. Source verification applies to one
/// reading of a local file the user chose. It cannot authorize later I/O.
#[derive(Debug)]
pub struct Imported {
    notes: Option<String>,
    engine_version: String,
    studio_build_commit: Option<String>,
    codec_revision: String,
    command: String,
    status: TaskStatus,
    summary: String,
    sources: Vec<Source>,
    evidence: Evidence,
    selected: usize,
}

pub(crate) struct SelectedRecord {
    pub(crate) heading: String,
    pub(crate) description: String,
    pub(crate) position: String,
}

impl Imported {
    fn new<T>(
        report: TaskReport<T>,
        result: impl FnOnce(T) -> Result<(String, Vec<Source>, Evidence), FileError>,
    ) -> Result<Self, FileError> {
        let (mut summary, sources, evidence) = result(report.result)?;
        if let Some(failure) = report.publication_failure {
            let text = match failure {
                PublicationFailure::InstallationUnconfirmed => {
                    "The CLI could not confirm that it installed the file.\n"
                }
                PublicationFailure::DirectorySyncFailed => {
                    "The CLI installed the file. The directory sync failed.\n"
                }
            };
            summary.insert_str(0, text);
        }
        let selected = match &evidence {
            Evidence::Metrics { rows, .. } if report.command == "regress" => {
                rows.iter().position(|row| row.sse != [0; 3]).unwrap_or(0)
            }
            _ => 0,
        };
        Ok(Self {
            notes: None,
            engine_version: report.engine_version,
            studio_build_commit: report.studio_build_commit,
            codec_revision: report.codec_revision,
            command: report.command,
            status: report.status,
            summary,
            sources,
            evidence,
            selected,
        })
    }

    pub(crate) fn report_notes(&self) -> &str {
        self.notes.as_deref().unwrap_or_default()
    }

    pub(crate) fn matches_build(
        &self,
        engine_version: Option<&str>,
        codec_revision: Option<&str>,
        studio_commit: Option<&str>,
    ) -> bool {
        studio_commit.is_some_and(|commit| {
            valid_revision(commit) && self.studio_build_commit.as_deref() == Some(commit)
        }) && engine_version == Some(self.engine_version.as_str())
            && codec_revision == Some(self.codec_revision.as_str())
    }

    pub(crate) fn verdict(&self) -> String {
        let command = match self.command.as_str() {
            "analyze" => "Analyze",
            "validate" => "Validate",
            "compare" => "Compare",
            "bd-rate" => "BD-rate",
            "measure" => "Measure",
            _ => "Regress",
        };
        let status = match self.status {
            TaskStatus::Complete => "Complete",
            TaskStatus::PolicyFailed => "Policy failed",
            TaskStatus::Partial => "Partial",
            TaskStatus::Unsupported => "Unsupported",
            TaskStatus::Cancelled => "Cancelled",
            TaskStatus::InfrastructureFailure => "Infrastructure failure",
            TaskStatus::UsageError => "Usage error",
            TaskStatus::Incomparable => "Incomparable",
            TaskStatus::MissingBaseline => "Missing baseline",
        };
        format!("{command} · {status}")
    }

    /// The rendered summary text of the imported CLI evidence.
    #[must_use]
    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub(crate) fn build_identity(&self) -> String {
        format!(
            "Engine {} · Studio build {} · Codec {}",
            self.engine_version,
            self.studio_build_commit.as_deref().unwrap_or("unknown"),
            self.codec_revision
        )
    }

    pub(crate) fn detail(&self) -> Option<SelectedRecord> {
        let (heading, description) = match &self.evidence {
            Evidence::None => return None,
            Evidence::Curves { rows, .. } => rows.get(self.selected)?.clone(),
            Evidence::Findings(findings) => show_finding(findings.get(self.selected)?),
            Evidence::Metrics { format, rows, .. } => {
                comparison::show_row(format, rows.get(self.selected)?)
            }
        };
        Some(SelectedRecord {
            heading,
            description,
            position: format!("{} of {}", self.selected + 1, self.len()),
        })
    }

    pub(crate) fn policy_details(&self) -> &str {
        match &self.evidence {
            Evidence::Metrics { policy_details, .. } | Evidence::Curves { policy_details, .. } => {
                policy_details
            }
            Evidence::None | Evidence::Findings(_) => "",
        }
    }

    fn len(&self) -> usize {
        match &self.evidence {
            Evidence::None => 0,
            Evidence::Findings(findings) => findings.len(),
            Evidence::Curves { rows, .. } => rows.len(),
            Evidence::Metrics { rows, .. } => rows.len(),
        }
    }

    pub(crate) fn can_step(&self, forward: bool) -> bool {
        if forward {
            self.selected.saturating_add(1) < self.len()
        } else {
            self.selected > 0
        }
    }

    pub(crate) fn step(&mut self, forward: bool) {
        if self.can_step(forward) {
            self.selected = if forward {
                self.selected + 1
            } else {
                self.selected - 1
            };
        }
    }

    pub(crate) fn sources(&self) -> &[Source] {
        &self.sources
    }

    pub(crate) fn sources_match(&self) -> bool {
        !self.sources.is_empty()
            && self
                .sources
                .iter()
                .all(|source| source.check == Some(Ok(())))
    }

    pub(crate) fn reference(&self, index: usize) -> Option<&SourceDigest> {
        self.sources.get(index)?.whole_digest()
    }

    pub(crate) fn relinked(&mut self, index: usize, verification: Result<(), RelinkError>) {
        if let Some(source) = self.sources.get_mut(index)
            && source.whole_digest().is_some()
            && verification != Err(RelinkError::Cancelled)
        {
            source.check = Some(verification);
        }
    }
}

#[derive(Debug)]
pub(crate) struct Source {
    pub(crate) label: String,
    bytes: Option<u64>,
    digest: Option<SourceDigest>,
    check: Option<Result<(), RelinkError>>,
}

impl Source {
    fn new(
        label: &str,
        bytes: Option<u64>,
        digest: Option<SourceDigest>,
    ) -> Result<Self, FileError> {
        // A Unix basename can contain a backslash. Keep it as display text
        // on all platforms.
        if label.chars().count() > MAX_LABEL || matches!(label, "." | "..") || label.contains('/') {
            return Err(FileError::Result("an invalid source name"));
        }
        if digest.as_ref().is_some_and(|digest| {
            !valid_digest(digest) || bytes.is_none_or(|bytes| digest.bytes > bytes)
        }) {
            return Err(FileError::Result("an invalid source identity"));
        }
        Ok(Self {
            label: clean(label, MAX_LABEL, false),
            bytes,
            digest,
            check: None,
        })
    }

    pub(crate) fn identity(&self) -> String {
        self.digest.as_ref().map_or_else(
            || "SHA-256 unavailable.".into(),
            |digest| {
                let scope = if self.whole_digest().is_some() {
                    ""
                } else {
                    " prefix"
                };
                format!("{} bytes{scope} · SHA-256 {}", digest.bytes, digest.sha256)
            },
        )
    }

    pub(crate) fn whole_digest(&self) -> Option<&SourceDigest> {
        self.digest
            .as_ref()
            .filter(|digest| self.bytes == Some(digest.bytes))
    }

    pub(crate) fn state(&self) -> String {
        match self.check {
            Some(Ok(())) => "Verified at relink. The SHA-256 matches.".into(),
            Some(Err(error)) => error.to_string(),
            None if self.whole_digest().is_none() => {
                "The result has no complete source identity.".into()
            }
            None => "Choose a file to check its SHA-256.".into(),
        }
    }
}

/// Why an explicitly selected source could not be verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RelinkError {
    /// The selection is missing.
    #[error("The file is missing. Choose another file.")]
    Missing,
    /// The selection is not a readable, regular local file.
    #[error("Choose a readable, regular local file.")]
    Unreadable,
    /// The candidate differs from the original content.
    #[error("The file does not match the saved length and SHA-256.")]
    Changed,
    /// The user stopped checking the file.
    #[error("Studio stopped the check.")]
    Cancelled,
}

/// Check a user-selected file with a complete saved source identity.
/// This reads at most the recorded length plus one byte. It does not decode.
///
/// # Errors
/// Returns an error for a different, missing, unreadable or cancelled source.
pub fn verify_source(
    path: &Path,
    expected: &SourceDigest,
    cancel: &dyn Fn() -> bool,
) -> Result<(), RelinkError> {
    if cancel() {
        return Err(RelinkError::Cancelled);
    }
    if !plain_local(path) || !valid_digest(expected) {
        return Err(RelinkError::Unreadable);
    }
    let mut file = open_regular(path).map_err(|error| match error {
        FileError::File(error) if error.kind() == io::ErrorKind::NotFound => RelinkError::Missing,
        _ => RelinkError::Unreadable,
    })?;
    let before = file.metadata().map_err(|_| RelinkError::Unreadable)?;
    if before.len() != expected.bytes {
        return Err(RelinkError::Changed);
    }
    let mut reader = (&mut file).take(expected.bytes.saturating_add(1));
    let mut context = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0; 64 * 1024];
    let mut bytes = 0;
    loop {
        if cancel() {
            return Err(RelinkError::Cancelled);
        }
        let count = reader
            .read(&mut buffer)
            .map_err(|_| RelinkError::Unreadable)?;
        if count == 0 {
            break;
        }
        context.update(&buffer[..count]);
        bytes += count as u64;
    }
    let after = file.metadata().map_err(|_| RelinkError::Unreadable)?;
    let found = context.finish();
    let matches_digest = found
        .as_ref()
        .iter()
        .zip(expected.sha256.as_bytes().as_chunks::<2>().0)
        .all(|(&byte, hex)| {
            *hex == [
                b"0123456789abcdef"[usize::from(byte >> 4)],
                b"0123456789abcdef"[usize::from(byte & 15)],
            ]
        });
    if bytes == expected.bytes
        && after.len() == before.len()
        && after.modified().ok() == before.modified().ok()
        && matches_digest
    {
        Ok(())
    } else {
        Err(RelinkError::Changed)
    }
}

fn check_status<T>(
    report: &TaskReport<T>,
    expected: TaskStatus,
    result_encoding_failed: bool,
) -> Result<(), FileError> {
    let found = report.status;
    if let Some(marker) = report.publication_failure {
        let publishable = !matches!(
            expected,
            TaskStatus::Cancelled | TaskStatus::InfrastructureFailure | TaskStatus::UsageError
        );
        // The metric CLI can replace an oversized result with a small encoding
        // failure report if an output file had been requested.
        let encoding_fallback =
            result_encoding_failed && marker == PublicationFailure::InstallationUnconfirmed;
        if found != TaskStatus::InfrastructureFailure || (!publishable && !encoding_fallback) {
            return Err(FileError::Result("an inconsistent publication failure"));
        }
    }
    // Delivery can fail or stop after the worker returns its evidence.
    if found != expected
        && !matches!(
            found,
            TaskStatus::Cancelled | TaskStatus::InfrastructureFailure
        )
    {
        return Err(FileError::Result("an inconsistent task status"));
    }
    Ok(())
}

fn analyze(report: TaskReport<AnalyzeResult>) -> Result<Imported, FileError> {
    use std::fmt::Write as _;

    check_status(&report, report.result.status(), false)?;
    Imported::new(report, |result| match (result.analysis, result.failure) {
        (Some(summary), None) => {
            let (coverage, diagnostic) = match &summary.outcome {
                ScanOutcome::Scanning => {
                    return Err(FileError::Result("a scan without a terminal state"));
                }
                ScanOutcome::Complete => ("Complete scan.", None),
                ScanOutcome::Damaged { first } => {
                    ("Damaged input.", Some(("First problem", first)))
                }
                ScanOutcome::Stopped { problem } => ("Scan stopped.", Some(("Problem", problem))),
            };
            if summary.obu_types.len() > 32 || summary.layers.len() > 32 {
                return Err(FileError::Result("too many analysis records"));
            }
            let source = Source::new(
                &result.source,
                Some(summary.fingerprint.len),
                summary.digest.map(|d| *d),
            )?;
            let mut description = format!(
                "{coverage} {} elements, {} packets, {} OBUs, {} unparsed regions.",
                summary.elements, summary.packets, summary.obus, summary.unparsed,
            );
            if let Some((label, problem)) = diagnostic {
                let _ = write!(
                    description,
                    "\n{label} · {} · file byte {}.\n{}",
                    problem_kind(problem.kind),
                    offset(problem.offset),
                    clean(&problem.message, MAX_NOTES, true),
                );
            }
            Ok((description, vec![source], Evidence::None))
        }
        (None, Some(failure)) => {
            let source = Source::new(&result.source, None, None)?;
            Ok((
                clean(&failure.reason, MAX_NOTES, true),
                vec![source],
                Evidence::None,
            ))
        }
        _ => Err(FileError::Result("inconsistent analysis evidence")),
    })
}

fn validate(report: TaskReport<ValidateResult>) -> Result<Imported, FileError> {
    check_status(&report, report.result.status(), false)?;
    let engine = report.engine_version.clone();
    let codec = report.codec_revision.clone();
    Imported::new(report, |result| {
        let findings = result.findings;
        match result.outcome {
            ValidateOutcome::Validated {
                fingerprint,
                digest,
                validation,
                policy_failed,
                retained,
            } => {
                if validation.engine_version != engine
                    || validation.codec_revision != codec
                    || validation.schema != VALIDATION_SCHEMA
                    || !validation.matches_buffer(&result.buffer_pages, digest.bytes)
                    || (!result.buffer_pages.is_empty() && digest.bytes != fingerprint.len)
                    || retained != findings.len() as u64
                    || policy_failed != validation.policy_failed()
                    || !valid_findings(&findings, &validation, fingerprint.len, digest.bytes)
                {
                    return Err(FileError::Result("inconsistent validation evidence"));
                }
                let source = Source::new(&result.source, Some(fingerprint.len), Some(digest))?;
                let coverage = match &validation.completion {
                    ValidationCompletion::EndOfInput => "Reached end of input.".into(),
                    ValidationCompletion::MalformedInput => "Malformed input.".into(),
                    ValidationCompletion::Cancelled => "Cancelled.".into(),
                    ValidationCompletion::Io { .. } => "Read error.".into(),
                    ValidationCompletion::UnitTooLarge {
                        offset,
                        declared,
                        cap,
                    } => format!(
                        "Unit at file byte {offset} exceeds the size limit. \
                         Declared size {declared} bytes. Limit {cap} bytes."
                    ),
                    ValidationCompletion::ObuLimit { max_obus } => {
                        format!("Reached the limit of {max_obus} OBUs.")
                    }
                    ValidationCompletion::Unsupported => "Unsupported completion.".into(),
                };
                let model = validation
                    .buffer
                    .as_ref()
                    .map_or_else(String::new, |c| format!("{}\n", c.description()));
                let policy = validation_policy(validation.strict, validation.context)?;
                let checked_end = validation
                    .last_checked_obu_end
                    .map_or_else(|| "Unavailable".into(), |byte| byte.to_string());
                let summary = format!(
                    "{policy}\n{model}{coverage} Checked {} OBUs. Last checked OBU end {checked_end}. \
                     Malformed units {}. Finalized {}.\n{} errors, {} warnings, {} info. \
                     {retained} retained, {} omitted.\n{}",
                    validation.checked_obus,
                    validation.malformed_units,
                    if validation.finalized { "yes" } else { "no" },
                    validation.errors,
                    validation.warnings,
                    validation.info,
                    validation.omitted,
                    clean(&validation.scope, MAX_NOTES, true),
                );
                Ok((summary, vec![source], Evidence::Findings(findings)))
            }
            ValidateOutcome::Failed {
                reason,
                strict,
                context,
                buffer_requested,
                ..
            } if findings.is_empty() && result.buffer_pages.is_empty() => {
                let mut policy = validation_policy(strict, context)?;
                if buffer_requested {
                    policy.push_str(" Buffer check unavailable.");
                }
                let source = Source::new(&result.source, None, None)?;
                Ok((
                    format!("{policy}\n{}", clean(&reason, MAX_NOTES, true)),
                    vec![source],
                    Evidence::None,
                ))
            }
            ValidateOutcome::Failed { .. } => {
                Err(FileError::Result("inconsistent validation evidence"))
            }
        }
    })
}

fn validation_policy(strict: bool, context: Option<ContextIdentity>) -> Result<String, FileError> {
    let policy = if strict {
        "Strict. Warnings fail validation."
    } else {
        "Standard. Errors fail validation."
    };
    if let Some(context) = context {
        let digest = SourceDigest {
            sha256: context.sha256,
            bytes: 0,
        };
        if !valid_digest(&digest)
            || context.sequence_headers.len() > MAX_EXTERNAL_HLS_BYTES
            || context.operating_point_sets.len() > MAX_EXTERNAL_HLS_BYTES
        {
            return Err(FileError::Result("an invalid context identity"));
        }
        Ok(format!(
            "{policy} External context SHA-256 {}.",
            digest.sha256
        ))
    } else {
        Ok(format!("{policy} No external context."))
    }
}

fn valid_findings(
    findings: &[Finding],
    summary: &ValidationSummary,
    source_bytes: u64,
    read_bytes: u64,
) -> bool {
    let retained = findings.len() as u64;
    let counts = [summary.errors, summary.warnings, summary.info];
    let total = counts.into_iter().try_fold(0_u64, u64::checked_add);
    if summary.finding_limit > MAX_VALIDATION_FINDINGS
        || retained > u64::from(summary.finding_limit)
        || total.is_none_or(|total| total.checked_sub(retained) != Some(summary.omitted))
        || summary.last_checked_obu_end.is_some() != (summary.checked_obus > 0)
        || summary
            .last_checked_obu_end
            .is_some_and(|end| end == 0 || end > read_bytes)
        || matches!(
            summary.completion,
            ValidationCompletion::UnitTooLarge { declared, cap, .. } if declared <= cap
        )
    {
        return false;
    }
    let mut got = [0; 3];
    for finding in findings {
        got[match finding.severity {
            Severity::Error => 0,
            Severity::Warning => 1,
            Severity::Info => 2,
        }] += 1;
        if finding.rule_id.is_empty()
            || finding.rule_id.chars().count() > MAX_LABEL
            || finding.message.chars().count() > MAX_NOTES
            || finding
                .spec_section
                .as_ref()
                .is_some_and(|section| section.chars().count() > MAX_LABEL)
            || finding.bit_offset.is_some_and(|bit| bit >= 8)
            || finding
                .file_offset
                .is_some_and(|offset| offset > source_bytes)
            || finding
                .stream_offset
                .is_some_and(|offset| offset > source_bytes)
        {
            return false;
        }
    }
    got.into_iter().zip(counts).all(|(got, count)| got <= count)
}

pub(super) fn show_finding(finding: &Finding) -> (String, String) {
    use std::fmt::Write as _;
    let heading = format!(
        "{:?} · {}",
        finding.severity,
        clean(&finding.rule_id, MAX_LABEL, false)
    );
    let mut text = clean(&finding.message, MAX_NOTES, true);
    if let Some(byte) = finding.file_offset {
        let _ = write!(text, "\nFile byte {byte}");
        if let Some(bit) = finding.bit_offset {
            let _ = write!(text, ", bit {bit}");
        }
        text.push('.');
    }
    if let Some(byte) = finding.stream_offset {
        let _ = write!(text, " Stream byte {byte}.");
    }
    if let Some(layer) = finding.extended_layer_id {
        let _ = write!(text, "\nExtended layer ID {layer}.");
    }
    if let Some(section) = &finding.spec_section {
        let _ = write!(text, "\n{}", clean(section, MAX_LABEL, false));
    }
    (heading, text)
}
