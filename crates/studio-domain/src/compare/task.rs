// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Path-free evidence from the comparison, measurement and regression commands.

use serde::{Deserialize, Serialize};

use super::baseline::{Baseline, ComparisonIdentity, Measurement, MeasurementEnd, Regression};
use super::metrics::{Coverage, MetricRow, Scope, StructuralMetric, VmafModel};
use super::{Compatibility, SampleDomain, Side};
use crate::analysis::AnalysisFailure;
use crate::task::TaskStatus;

/// The comparison facts and the coverage of the full alignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonSummary {
    /// Both stream digests and the comparison policy.
    pub identity: ComparisonIdentity,
    /// The sample domain of side A, when the stream has one domain.
    pub a_domain: Option<SampleDomain>,
    /// The sample domain of side B, when the stream has one domain.
    pub b_domain: Option<SampleDomain>,
    /// Whether the native samples can be compared.
    pub compatibility: Compatibility,
    /// The full alignment coverage, when the basis gives an alignment.
    pub coverage: Option<Coverage>,
}

/// Why the operation did not produce evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MetricDiagnostic {
    /// The inspect process refused one input.
    Input {
        /// The side that could not be described.
        side: Side,
        /// The reason the describe request failed.
        code: AnalysisFailure,
    },
    /// The inputs could not form a comparison session.
    Pairing,
    /// The requested scope has no comparable pairs.
    MeasurementRefused,
    /// The request exceeds the supported metric limits.
    MeasurementLimit,
    /// The measurement cannot use the sample format.
    UnsupportedMeasurement,
    /// One native plane is too small for the selected structural metric.
    StructuralSize {
        /// The smallest width and height in samples.
        minimum: u32,
    },
    /// The visible luma plane is too small for VMAF.
    VmafSize {
        /// The smallest visible luma width and height in samples.
        minimum: u32,
    },
    /// The declared transfer characteristic is HDR or outside SDR VMAF support.
    VmafUnsupportedTransfer {
        /// The unsupported H.273 transfer code.
        transfer: u8,
    },
    /// The requested range extends past the alignment or contains no matched pair.
    RangeIncomplete,
    /// The file does not exist.
    MissingBaseline,
    /// The file cannot be read or does not conform to the baseline schema.
    InvalidBaseline,
    /// The requested metric differs from the baseline.
    BaselineMetric {
        /// The structural metric in the baseline, if any.
        expected: Option<StructuralMetric>,
        /// The structural metric in the request, if any.
        requested: Option<StructuralMetric>,
        /// The VMAF model in the baseline, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_vmaf: Option<VmafModel>,
        /// The VMAF model in the request, if any.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_vmaf: Option<VmafModel>,
    },
    /// The measurement cannot create a baseline under the chosen policy.
    BaselineCoverage,
    /// The expected SSE exceeds the maximum for the measurement.
    BaselineExpectation,
    /// The baseline file cannot be published.
    BaselineWrite,
    /// The result was over the size limit of an earlier engine. No engine writes this now.
    ResultEncoding,
    /// The worker stopped or sent invalid evidence.
    Worker,
    /// The operation was cancelled.
    Cancelled,
}

/// Evidence in a versioned task report for Compare, Measure or Regress.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MetricResult {
    /// Comparison facts.
    Comparison {
        /// The sample domains and alignment.
        comparison: Box<ComparisonSummary>,
    },
    /// The native samples were measured.
    Measurement {
        /// Measurement identity, aggregate and coverage.
        measurement: Box<Measurement>,
        /// Per-pair output ordinals and native-plane scores.
        rows: Vec<MetricRow>,
    },
    /// The measurement was checked against a baseline.
    Regression {
        /// Measurement identity, aggregate and coverage.
        measurement: Box<Measurement>,
        /// Per-pair output ordinals and native-plane scores.
        rows: Vec<MetricRow>,
        /// The validated baseline, including the reference SSE and threshold.
        baseline: Box<Baseline>,
        /// The decision for the imported baseline.
        regression: Regression,
    },
    /// The operation did not produce evidence.
    Failure {
        /// The reason the operation stopped or was refused.
        diagnostic: MetricDiagnostic,
    },
}

impl MetricResult {
    /// The task status described by the evidence.
    #[must_use]
    pub fn status(&self) -> TaskStatus {
        match self {
            Self::Comparison { comparison } => {
                match (&comparison.compatibility, comparison.coverage) {
                    (
                        Compatibility::Exact { .. },
                        Some(Coverage {
                            pairs: 1..,
                            only_a: 0,
                            only_b: 0,
                            ..
                        }),
                    ) => TaskStatus::Complete,
                    (Compatibility::Exact { .. }, Some(Coverage { pairs: 1.., .. })) => {
                        TaskStatus::Partial
                    }
                    _ => TaskStatus::Incomparable,
                }
            }
            Self::Measurement { measurement, .. } => match measurement.end {
                MeasurementEnd::Cancelled => TaskStatus::Cancelled,
                MeasurementEnd::Failed { code } => analysis_status(code),
                MeasurementEnd::Complete if measurement.scope == Scope::WholeStreams => {
                    TaskStatus::Complete
                }
                MeasurementEnd::Complete => TaskStatus::Partial,
            },
            Self::Regression { regression, .. } => match regression {
                Regression::Pass => TaskStatus::Complete,
                Regression::MetricRegression => TaskStatus::PolicyFailed,
                Regression::Incomparable => TaskStatus::Incomparable,
                Regression::Cancelled => TaskStatus::Cancelled,
                Regression::InfrastructureError => TaskStatus::InfrastructureFailure,
            },
            Self::Failure { diagnostic } => match diagnostic {
                MetricDiagnostic::Input { code, .. } => analysis_status(*code),
                MetricDiagnostic::Pairing
                | MetricDiagnostic::MeasurementRefused
                | MetricDiagnostic::BaselineMetric { .. } => TaskStatus::Incomparable,
                MetricDiagnostic::MeasurementLimit
                | MetricDiagnostic::RangeIncomplete
                | MetricDiagnostic::BaselineCoverage => TaskStatus::Partial,
                MetricDiagnostic::BaselineExpectation => TaskStatus::UsageError,
                MetricDiagnostic::UnsupportedMeasurement
                | MetricDiagnostic::StructuralSize { .. }
                | MetricDiagnostic::VmafSize { .. }
                | MetricDiagnostic::VmafUnsupportedTransfer { .. } => TaskStatus::Unsupported,
                MetricDiagnostic::MissingBaseline => TaskStatus::MissingBaseline,
                MetricDiagnostic::Cancelled => TaskStatus::Cancelled,
                MetricDiagnostic::InvalidBaseline
                | MetricDiagnostic::BaselineWrite
                | MetricDiagnostic::ResultEncoding
                | MetricDiagnostic::Worker => TaskStatus::InfrastructureFailure,
            },
        }
    }
}

fn analysis_status(code: AnalysisFailure) -> TaskStatus {
    match code {
        AnalysisFailure::Unsupported => TaskStatus::Unsupported,
        AnalysisFailure::Cancelled => TaskStatus::Cancelled,
        AnalysisFailure::LimitReached => TaskStatus::Partial,
        AnalysisFailure::SourceChanged => TaskStatus::Incomparable,
        _ => TaskStatus::InfrastructureFailure,
    }
}

impl From<MetricDiagnostic> for MetricResult {
    fn from(diagnostic: MetricDiagnostic) -> Self {
        Self::Failure { diagnostic }
    }
}
