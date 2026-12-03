// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Versioned results for file-oriented engine commands.

use serde::{Deserialize, Serialize};

use crate::analysis::{AnalysisFailure, DocumentSummary, SourceDigest};
use crate::job::SourceFingerprint;
use crate::validation::{ContextIdentity, Finding, ValidationSummary};

/// Version of the task result envelope.
pub const TASK_REPORT_SCHEMA: u16 = 1;

/// Maximum encoded size, including the final newline, of a task report.
pub const MAX_TASK_REPORT_BYTES: usize = 16 * 1024 * 1024;

/// Metadata and command-specific evidence for one invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskReport<T> {
    /// Envelope schema version.
    pub schema: u16,
    /// Studio engine package version.
    pub engine_version: String,
    /// Exact Splot Git revision used by the engine.
    pub codec_revision: String,
    /// The CLI subcommand that produced the result.
    pub command: String,
    /// Completion and exit policy.
    pub status: TaskStatus,
    /// The evidence, in the schema for this command.
    pub result: T,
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
    /// The user interrupted the task.
    Cancelled,
    /// The environment, input reader or worker failed.
    InfrastructureFailure,
    /// The user supplied an invalid command or option value.
    UsageError,
}

impl TaskStatus {
    /// Exit code for an invocation that can report its status.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Complete => 0,
            Self::InfrastructureFailure => 1,
            Self::UsageError => 2,
            Self::PolicyFailed => 3,
            Self::Partial => 4,
            Self::Unsupported => 5,
            Self::Cancelled => 130,
        }
    }
}

/// A task refused before it could retain evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskFailure {
    /// Machine-readable reason.
    pub code: AnalysisFailure,
    /// Explanation with local paths removed.
    pub reason: String,
}

/// A framing analysis result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalyzeResult {
    /// The source name, for display only.
    pub source: String,
    /// The facts from the completed or interrupted scan.
    pub analysis: Option<DocumentSummary>,
    /// Why the worker could not return a scan summary.
    pub failure: Option<TaskFailure>,
}

/// A validation result and all retained findings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateResult {
    /// The source name, for display only.
    pub source: String,
    /// Execution evidence or the reason it is unavailable.
    pub outcome: ValidateOutcome,
    /// Retained findings in native emission order.
    pub findings: Vec<Finding>,
}

/// What a validation command returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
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
        /// Identity of the supplied context, if the engine accepted it.
        context: Option<ContextIdentity>,
    },
}
