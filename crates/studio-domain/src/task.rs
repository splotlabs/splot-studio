// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Versioned results for file-oriented engine commands.

use serde::{Deserialize, Serialize};

use crate::analysis::{AnalysisFailure, DocumentSummary, ProblemKind, ScanOutcome, SourceDigest};
use crate::job::SourceFingerprint;
use crate::validation::{ContextIdentity, Finding, ValidationCompletion, ValidationSummary};

/// Version of the task result envelope.
pub const TASK_REPORT_SCHEMA: u16 = 1;

/// The largest task report, including the final newline, that Studio or the engine reads.
/// A report is untrusted input, and it is read whole. No limit applies to a report that
/// the engine writes: the engine warns when a result is too large to open again.
pub const MAX_TASK_REPORT_BYTES: usize = 16 * 1024 * 1024;

/// Metadata and command-specific evidence for one invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskReport<T> {
    /// Envelope schema version.
    pub schema: u16,
    /// Studio engine package version.
    pub engine_version: String,
    /// The Studio commit of a packaged engine. Dirty builds append `-dirty`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_build_commit: Option<String>,
    /// Exact Splot Git revision used by the engine.
    pub codec_revision: String,
    /// The CLI subcommand that produced the result.
    pub command: String,
    /// Completion, delivery and exit policy.
    pub status: TaskStatus,
    /// What the engine confirmed about the requested output when publication failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication_failure: Option<PublicationFailure>,
    /// The evidence, in the schema for this command.
    pub result: T,
}

/// What the engine confirmed about an output after publication failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationFailure {
    /// The engine did not confirm installation. The destination can exist.
    InstallationUnconfirmed,
    /// The engine installed the file and could not sync its parent directory.
    DirectorySyncFailed,
}

/// Completion and policy status for a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// The requested work completed and passed its policy.
    Complete,
    /// The requested work completed and findings failed its policy.
    PolicyFailed,
    /// Some requested work could not complete.
    Partial,
    /// The engine cannot process this input or use the requested context.
    Unsupported,
    /// The inputs or the baseline cannot be compared.
    Incomparable,
    /// The requested baseline file does not exist.
    MissingBaseline,
    /// The user interrupted the task or its delivery.
    Cancelled,
    /// The environment, input reader or worker failed.
    InfrastructureFailure,
    /// The user supplied an invalid command or option value.
    UsageError,
}

impl TaskStatus {
    /// Maps a service refusal to its task status.
    #[must_use]
    pub const fn from_failure(code: AnalysisFailure) -> Self {
        match code {
            AnalysisFailure::Cancelled => Self::Cancelled,
            AnalysisFailure::Unsupported => Self::Unsupported,
            AnalysisFailure::LimitReached => Self::Partial,
            AnalysisFailure::InvalidRequest => Self::UsageError,
            _ => Self::InfrastructureFailure,
        }
    }

    /// Exit code for an invocation that can report its status.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Complete => 0,
            Self::InfrastructureFailure => 1,
            Self::UsageError => 2,
            Self::PolicyFailed => 3,
            Self::Partial => 4,
            Self::Unsupported | Self::Incomparable => 5,
            Self::MissingBaseline => 6,
            Self::Cancelled => 130,
        }
    }
}

/// A task refused before it could retain evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskFailure {
    /// Machine-readable reason.
    pub code: AnalysisFailure,
    /// Explanation with local paths removed.
    pub reason: String,
}

/// A framing analysis result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalyzeResult {
    /// The source name, for display only.
    pub source: String,
    /// The facts from the completed or interrupted scan.
    pub analysis: Option<DocumentSummary>,
    /// Why the worker could not return a scan summary.
    pub failure: Option<TaskFailure>,
}

impl AnalyzeResult {
    /// Classifies the completed or interrupted framing scan.
    #[must_use]
    pub fn status(&self) -> TaskStatus {
        if let Some(failure) = &self.failure {
            return TaskStatus::from_failure(failure.code);
        }
        let Some(summary) = &self.analysis else {
            return TaskStatus::InfrastructureFailure;
        };
        match &summary.outcome {
            ScanOutcome::Complete
                if summary
                    .digest
                    .as_deref()
                    .is_some_and(|digest| digest.bytes == summary.fingerprint.len) =>
            {
                TaskStatus::Complete
            }
            ScanOutcome::Stopped { problem } => match problem.kind {
                ProblemKind::Unsupported => TaskStatus::Unsupported,
                ProblemKind::Io => TaskStatus::InfrastructureFailure,
                ProblemKind::Cancelled => TaskStatus::Cancelled,
                _ => TaskStatus::Partial,
            },
            _ => TaskStatus::Partial,
        }
    }
}

/// A validation result and all retained findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateResult {
    /// The source name, for display only.
    pub source: String,
    /// Execution evidence or the reason it is unavailable.
    pub outcome: ValidateOutcome,
    /// Retained findings in native emission order.
    pub findings: Vec<Finding>,
    /// Complete pages of the optional buffer check, in epoch and event order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buffer_pages: Vec<crate::buffer::BufferPage>,
}

/// What a validation command returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ValidateOutcome {
    /// Validation produced evidence, possibly with partial coverage.
    Validated {
        /// Size and modification time of the source.
        fingerprint: SourceFingerprint,
        /// SHA-256 and length of the bytes read, including read-ahead.
        digest: SourceDigest,
        /// Native coverage and counts.
        validation: Box<ValidationSummary>,
        /// Whether observed findings failed the requested policy.
        policy_failed: bool,
        /// Number of findings retained.
        retained: u64,
    },
    /// Validation could not produce evidence.
    Failed {
        /// Machine-readable reason.
        code: AnalysisFailure,
        /// Explanation with local paths removed.
        reason: String,
        /// Whether warnings fail the requested policy.
        strict: bool,
        /// Whether the failed invocation requested an in-band buffer check.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        buffer_requested: bool,
        /// Identity of the supplied context, if the engine accepted it.
        context: Option<ContextIdentity>,
    },
}

impl ValidateResult {
    /// Classifies coverage first, then applies the severity policy to a complete run.
    #[must_use]
    pub fn status(&self) -> TaskStatus {
        let (fingerprint, digest, validation) = match &self.outcome {
            ValidateOutcome::Validated {
                fingerprint,
                digest,
                validation,
                ..
            } => (fingerprint, digest, validation),
            ValidateOutcome::Failed { code, .. } => return TaskStatus::from_failure(*code),
        };
        match validation.completion {
            ValidationCompletion::EndOfInput
                if validation.complete() && digest.bytes == fingerprint.len =>
            {
                if validation.policy_failed() {
                    TaskStatus::PolicyFailed
                } else {
                    TaskStatus::Complete
                }
            }
            ValidationCompletion::Cancelled => TaskStatus::Cancelled,
            ValidationCompletion::Unsupported => TaskStatus::Unsupported,
            ValidationCompletion::Io { .. } => TaskStatus::InfrastructureFailure,
            _ => TaskStatus::Partial,
        }
    }
}
