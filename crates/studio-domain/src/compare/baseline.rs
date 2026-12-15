// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Native measurement records and regression policy for explicit baselines.
//!
//! The baseline compares the same ordered pair of stream contents and policies.
//! A copied stream keeps its identity. A changed stream requires a new baseline.

mod values;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::metrics::{
    Coverage, METRICS_IMPLEMENTATION, METRICS_SCHEMA, MetricEnd, MetricRange, MetricRequest,
    MetricRow, PairRun, PictureFormat, STRUCTURAL_METRICS_SCHEMA, Scope, StructuralMetric,
    StructuralScores, VMAF_MAX_PAIRS, VMAF_METRICS_SCHEMA, VmafPooledScores, VmafRequest,
    VmafRuntimeIdentity, coverage_scope, pairs_from, validate_extended_metrics, validate_shape,
};
use super::{
    AlignmentBasis, COMPARE_SCHEMA, DescribeInput, EvidenceIdentity, InputIdentity, SampleDomain,
};
use crate::analysis::{AnalysisFailure, SourceDigest};
use crate::layers::LayerDecodeSelection;
use crate::preview::GrainPolicy;
pub use values::{MeasurementScores, MetricValue, PsnrValue};

/// The version of the baseline file format.
pub const BASELINE_SCHEMA: u32 = 1;

/// The content and decoder selection of one comparison stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamIdentity {
    /// SHA-256 and length of the entire stream.
    pub digest: SourceDigest,
    /// The selection that gives output ordinals their meaning.
    pub selection: LayerDecodeSelection,
}

impl StreamIdentity {
    fn of(input: &InputIdentity) -> Result<Self, BaselineError> {
        let DescribeInput::Stream { selection, .. } = input.input else {
            return Err(BaselineError::Identity);
        };
        let digest = input
            .digest
            .as_ref()
            .filter(|digest| digest.bytes == input.fingerprint.len)
            .ok_or(BaselineError::Identity)?;
        Ok(Self {
            digest: digest.clone(),
            selection,
        })
    }

    fn valid(&self) -> bool {
        self.digest.bytes > 0 && lowercase_hex(&self.digest.sha256, 64)
    }
}

/// A comparison identity without paths, file times or encode settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonIdentity {
    /// The schema of the source comparison.
    pub schema: u32,
    /// The Splot revision of the engine that described both sides.
    pub codec_revision: String,
    /// The reference stream.
    pub a: StreamIdentity,
    /// The candidate stream.
    pub b: StreamIdentity,
    /// The film grain policy for both streams.
    pub grain: GrainPolicy,
    /// The output alignment policy.
    pub basis: AlignmentBasis,
}

impl ComparisonIdentity {
    /// Creates a record from a comparison of two streams.
    ///
    /// # Errors
    /// A stream lacks its complete digest, or the comparison schema is invalid.
    pub fn of(identity: &EvidenceIdentity) -> Result<Self, BaselineError> {
        let result = Self {
            schema: identity.schema,
            codec_revision: identity.codec_revision.clone(),
            a: StreamIdentity::of(&identity.a)?,
            b: StreamIdentity::of(&identity.b)?,
            grain: identity.grain,
            basis: identity.basis,
        };
        result.validate()?;
        Ok(result)
    }

    /// Checks the comparison schema and the content identities.
    ///
    /// # Errors
    /// The comparison schema, revision or one of the source digests is invalid.
    pub fn validate(&self) -> Result<(), BaselineError> {
        if self.schema != COMPARE_SCHEMA
            || !lowercase_hex(&self.codec_revision, 40)
            || !self.a.valid()
            || !self.b.valid()
        {
            return Err(BaselineError::Identity);
        }
        Ok(())
    }
}

pub(super) fn lowercase_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The exact policies and pair selection of a native measurement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementIdentity {
    /// Ordered input identities, alignment and film grain.
    pub comparison: ComparisonIdentity,
    /// The version of the native metric and its policy.
    pub metric_schema: u32,
    /// The implementation of the measure, including its native sample policy.
    pub metric_implementation: String,
    /// The exact structural metric variant, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural: Option<StructuralMetric>,
    /// The serialized policy of the structural metric at the native bit depth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural_policy: Option<serde_json::Value>,
    /// The exact VMAF model and execution parameters, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf: Option<VmafRequest>,
    /// The serialized VMAF policy at the native bit depth and execution parameters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf_policy: Option<serde_json::Value>,
    /// The verified VMAF runtime and model digest, when a VMAF run completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf_runtime: Option<VmafRuntimeIdentity>,
    /// Both native sample domains for a structural or VMAF measurement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_domains: Option<[SampleDomain; 2]>,
    /// The native picture format.
    pub format: PictureFormat,
    /// The selected range of alignment rows.
    pub range: MetricRange,
    /// The matched output pairs in the selected range.
    pub runs: Vec<PairRun>,
}

impl MeasurementIdentity {
    fn validate(&self, coverage: Coverage) -> Result<(), BaselineError> {
        self.comparison.validate()?;
        if self.metric_schema == 0
            || self.metric_implementation.is_empty()
            || self.metric_implementation.len() > 128
            || !self
                .metric_implementation
                .bytes()
                .all(|byte| byte.is_ascii_graphic() || byte == b' ')
        {
            return Err(BaselineError::Identity);
        }
        validate_shape(&self.format, &self.runs, coverage.pairs).map_err(BaselineError::Request)?;
        if self.vmaf.is_some() && coverage.pairs > VMAF_MAX_PAIRS {
            return Err(BaselineError::Coverage);
        }
        validate_extended_metrics(
            self.structural,
            self.vmaf,
            self.native_domains,
            &self.format,
            self.comparison.grain,
            None,
        )
        .map_err(BaselineError::Request)?;
        if self.structural_policy != encoded_structural_policy(self.structural, &self.format)? {
            return Err(BaselineError::Identity);
        }
        if self.vmaf_policy
            != encoded_vmaf_policy(self.vmaf, self.vmaf_runtime.as_ref(), &self.format)?
        {
            return Err(BaselineError::Identity);
        }
        if let Some(runtime) = &self.vmaf_runtime {
            let Some(vmaf_req) = self.vmaf else {
                return Err(BaselineError::Identity);
            };
            if runtime.model != vmaf_req.model
                || runtime.model_sha256 != vmaf_req.model.sha256()
                || runtime.cpumask != vmaf_req.cpumask
                || runtime.threads == 0
                || runtime.threads > vmaf_req.threads
            {
                return Err(BaselineError::Identity);
            }
        }
        let rows = coverage
            .pairs
            .checked_add(coverage.only_a)
            .and_then(|sum| sum.checked_add(coverage.only_b));
        let total = coverage
            .rows
            .checked_add(coverage.outside)
            .ok_or(BaselineError::Coverage)?;
        let selected = match self.range {
            MetricRange::All => total,
            MetricRange::Rows { first, last } if first <= last => {
                total.min(last.saturating_add(1)).saturating_sub(first)
            }
            MetricRange::Rows { .. } => return Err(BaselineError::Coverage),
        };
        if rows != Some(coverage.rows)
            || selected != coverage.rows
            || self
                .runs
                .iter()
                .any(|run| (run.a + run.count).max(run.b + run.count) > total)
        {
            return Err(BaselineError::Coverage);
        }
        Ok(())
    }
}

/// How a measurement ended. This value contains no local diagnostic paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MeasurementEnd {
    /// The job finished and verified both inputs.
    Complete,
    /// The user stopped the job.
    Cancelled,
    /// The job stopped at a failure.
    Failed {
        /// The machine-readable job failure.
        code: AnalysisFailure,
    },
}

impl From<MetricEnd> for MeasurementEnd {
    fn from(end: MetricEnd) -> Self {
        match end {
            MetricEnd::Complete => Self::Complete,
            MetricEnd::Cancelled => Self::Cancelled,
            MetricEnd::Failed { code, .. } => Self::Failed { code },
        }
    }
}

/// The aggregate result of a native-plane comparison job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measurement {
    /// What produced these values.
    pub identity: MeasurementIdentity,
    /// The requested coverage of the alignment.
    pub coverage: Coverage,
    /// The number of measured pairs.
    pub measured: u64,
    /// How the job ended.
    pub end: MeasurementEnd,
    /// The inputs covered by the aggregate.
    pub scope: Scope,
    /// Aggregate sample counts, errors and scores.
    pub scores: MeasurementScores,
    /// Aggregate structural scores from the measured prefix, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural: Option<StructuralScores>,
    /// Pooled VMAF scores from a completed VMAF run, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf: Option<VmafPooledScores>,
}

impl Measurement {
    /// Aggregates the terminal rows of a native metric job on two streams.
    ///
    /// # Errors
    /// The request, digest, measured rows or terminal state is inconsistent.
    pub fn from_rows(
        request: &MetricRequest,
        rows: &[MetricRow],
        end: MetricEnd,
    ) -> Result<Self, BaselineError> {
        Self::from_rows_with_vmaf(request, rows, end, None)
    }

    /// Aggregates the terminal rows of a native metric job on two streams,
    /// binding optional verified VMAF runtime identity.
    ///
    /// # Errors
    /// The request, digest, measured rows or terminal state is inconsistent.
    pub fn from_rows_with_vmaf(
        request: &MetricRequest,
        rows: &[MetricRow],
        end: MetricEnd,
        vmaf_runtime: Option<VmafRuntimeIdentity>,
    ) -> Result<Self, BaselineError> {
        request.validate().map_err(BaselineError::Request)?;
        let measured = rows.len() as u64;
        if measured > request.coverage.pairs {
            return Err(BaselineError::Scores);
        }
        let (scores, structural, vmaf) = row_scores(
            rows,
            &request.format,
            &request.runs,
            request.structural,
            request.vmaf,
        )?;
        let vmaf_policy =
            encoded_vmaf_policy(request.vmaf, vmaf_runtime.as_ref(), &request.format)?;
        let measurement = Self {
            identity: MeasurementIdentity {
                comparison: ComparisonIdentity::of(&request.identity)?,
                metric_schema: request.schema,
                metric_implementation: METRICS_IMPLEMENTATION.into(),
                structural: request.structural,
                structural_policy: encoded_structural_policy(request.structural, &request.format)?,
                vmaf: request.vmaf,
                vmaf_policy,
                vmaf_runtime,
                native_domains: request.native_domains,
                format: request.format,
                range: request.range,
                runs: request.runs.clone(),
            },
            coverage: request.coverage,
            measured,
            scope: coverage_scope(request.coverage, measured, end == MetricEnd::Complete),
            end: end.into(),
            scores,
            structural,
            vmaf,
        };
        measurement.validate()?;
        Ok(measurement)
    }

    /// Checks a measurement before use, including a measurement imported from JSON.
    ///
    /// # Errors
    /// The record has an unsupported identity or an inconsistent result.
    pub fn validate(&self) -> Result<(), BaselineError> {
        self.identity.validate(self.coverage)?;
        let schema = if self.identity.vmaf.is_some() {
            VMAF_METRICS_SCHEMA
        } else if self.identity.structural.is_some() {
            STRUCTURAL_METRICS_SCHEMA
        } else {
            METRICS_SCHEMA
        };
        if self.identity.metric_schema != schema
            || self.identity.metric_implementation != METRICS_IMPLEMENTATION
        {
            return Err(BaselineError::Identity);
        }
        let complete = self.end == MeasurementEnd::Complete;
        if self.measured > self.coverage.pairs
            || (complete && self.measured != self.coverage.pairs)
            || (matches!(
                self.end,
                MeasurementEnd::Failed {
                    code: AnalysisFailure::SourceChanged
                }
            ) && self.measured != 0)
            || self.scope != coverage_scope(self.coverage, self.measured, complete)
        {
            return Err(BaselineError::Coverage);
        }
        match (self.identity.structural, self.structural) {
            (Some(metric), Some(scores))
                if self.measured > 0 && scores.valid_for(metric, &self.identity.format) => {}
            (_, None) if self.measured == 0 => {}
            (None, None) => {}
            _ => return Err(BaselineError::Scores),
        }
        match (self.identity.vmaf, self.vmaf) {
            (Some(_), Some(scores))
                if complete
                    && self.measured > 0
                    && self.identity.vmaf_runtime.is_some()
                    && scores.is_consistent() => {}
            (_, None) if self.measured == 0 && self.identity.vmaf_runtime.is_none() => {}
            (None, None) => {}
            _ => return Err(BaselineError::Scores),
        }
        self.scores.validate(self.measured, &self.identity.format)
    }

    /// Checks that the rows are the measured prefix of the pair runs.
    ///
    /// # Errors
    /// The measurement is invalid, or the rows disagree with its identities or exact totals.
    pub fn validate_rows(&self, rows: &[MetricRow]) -> Result<(), BaselineError> {
        self.validate()?;
        if rows.len() as u64 != self.measured {
            return Err(BaselineError::Coverage);
        }
        let (scores, structural, vmaf) = row_scores(
            rows,
            &self.identity.format,
            &self.identity.runs,
            self.identity.structural,
            self.identity.vmaf,
        )?;
        if !self.scores.same_error(&scores) || self.structural != structural || self.vmaf != vmaf {
            return Err(BaselineError::Scores);
        }
        Ok(())
    }
}

fn encoded_structural_policy(
    metric: Option<StructuralMetric>,
    format: &PictureFormat,
) -> Result<Option<serde_json::Value>, BaselineError> {
    metric
        .map(|metric| serde_json::to_value(metric.policy(format)))
        .transpose()
        .map_err(|_| BaselineError::Identity)
}

fn encoded_vmaf_policy(
    vmaf: Option<VmafRequest>,
    runtime: Option<&VmafRuntimeIdentity>,
    format: &PictureFormat,
) -> Result<Option<serde_json::Value>, BaselineError> {
    vmaf.map(|req| {
        let threads = runtime.map_or(req.threads, |rt| rt.threads);
        serde_json::to_value(req.model.policy(format, req.cpumask, threads))
    })
    .transpose()
    .map_err(|_| BaselineError::Identity)
}

fn row_scores(
    rows: &[MetricRow],
    format: &PictureFormat,
    runs: &[PairRun],
    metric: Option<StructuralMetric>,
    vmaf: Option<VmafRequest>,
) -> Result<
    (
        MeasurementScores,
        Option<StructuralScores>,
        Option<VmafPooledScores>,
    ),
    BaselineError,
> {
    let maxima = format
        .plane_samples()
        .map(|samples| samples * u64::from(format.peak()).pow(2));
    if rows.iter().zip(pairs_from(runs, 0)).any(|(row, pair)| {
        (row.a, row.b) != pair || row.sse.iter().zip(maxima).any(|(&sse, max)| sse > max)
    }) {
        return Err(BaselineError::Scores);
    }
    let structural = match metric {
        Some(metric) if !rows.is_empty() => {
            Some(StructuralScores::of(metric, rows, format).ok_or(BaselineError::Scores)?)
        }
        _ if rows.iter().all(|row| row.structural.is_none()) => None,
        _ => return Err(BaselineError::Scores),
    };
    let vmaf_pooled = match vmaf {
        Some(_) if !rows.is_empty() => {
            Some(VmafPooledScores::of(rows).ok_or(BaselineError::Scores)?)
        }
        _ if rows.iter().all(|row| row.vmaf.is_none()) => None,
        _ => return Err(BaselineError::Scores),
    };
    Ok((MeasurementScores::of(rows, format), structural, vmaf_pooled))
}

/// The coverage required for a baseline to pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoveragePolicy {
    /// Require every output of both streams.
    #[default]
    WholeStreams,
    /// Allow a selected range or unmatched outputs. Require all selected pairs.
    MatchedPairs,
}

impl CoveragePolicy {
    fn accepts(self, scope: Scope) -> bool {
        scope == Scope::WholeStreams || (self == Self::MatchedPairs && scope == Scope::MatchedPairs)
    }
}

/// The largest permitted degradation from the baseline aggregate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Threshold {
    /// Permit this increase in mean squared error across all samples.
    MaxMseIncrease {
        /// The maximum increase in squared code values. The boundary passes.
        squared_code_values: f64,
    },
    /// Permit this loss of PSNR across all samples.
    MaxPsnrLoss {
        /// The maximum loss in dB. The boundary passes.
        decibels: f64,
    },
    /// Permit this loss of pooled mean VMAF score.
    MaxVmafLoss {
        /// The maximum drop in VMAF points. The boundary passes.
        points: f64,
    },
}

impl Threshold {
    fn validate(self) -> Result<(), BaselineError> {
        let value = match self {
            Self::MaxMseIncrease {
                squared_code_values,
            } => squared_code_values,
            Self::MaxPsnrLoss { decibels } => decibels,
            Self::MaxVmafLoss { points } => points,
        };
        if !value.is_finite() || value < 0.0 {
            return Err(BaselineError::Threshold);
        }
        Ok(())
    }

    fn accepts(self, expected: u128, observed: u128, samples: u128) -> bool {
        let Some(increase) = observed.checked_sub(expected).filter(|&value| value != 0) else {
            return true;
        };
        match self {
            Self::MaxMseIncrease {
                squared_code_values,
            } => ratio_at_most(increase, samples, squared_code_values),
            Self::MaxPsnrLoss { decibels } => psnr_loss_at_most(expected, observed, decibels),
            Self::MaxVmafLoss { .. } => false,
        }
    }
}

#[allow(clippy::cast_precision_loss)] // PSNR in decibels is a floating-point result.
fn psnr_loss_at_most(expected: u128, observed: u128, limit: f64) -> bool {
    if expected == 0 {
        return false;
    }
    if limit >= 400.0 {
        // The largest possible ratio of two positive u128 values is below 10^40.
        return true;
    }
    if limit % 10.0 == 0.0 {
        // Only a power of ten gives exact equality between an SSE ratio and a dB limit.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let power = (limit / 10.0) as u32;
        return 10_u128
            .checked_pow(power)
            .and_then(|factor| expected.checked_mul(factor))
            .is_none_or(|bound| observed <= bound);
    }
    let increase = observed - expected;
    let loss = (increase as f64 / expected as f64).ln_1p() * (10.0 / std::f64::consts::LN_10);
    // Increase the estimate to reject uncertain comparisons near the limit.
    (loss * (1.0 + 8.0 * f64::EPSILON)).next_up() <= limit
}

/// Compare the integer ratio with the exact nonnegative finite binary float.
fn ratio_at_most(numerator: u128, denominator: u128, limit: f64) -> bool {
    let bits = limit.to_bits();
    let fraction = bits & ((1 << 52) - 1);
    let exponent = ((bits >> 52) & 0x7ff) as u16;
    let (mantissa, shift) = if exponent == 0 {
        (fraction, -1074)
    } else {
        ((1 << 52) | fraction, i32::from(exponent) - 1075)
    };
    let scaled = u128::from(mantissa) * denominator;
    // The sample count is at most 3 * 2^32 * 2^20, so the product fits.
    if shift < 0 {
        numerator <= scaled.checked_shr(shift.unsigned_abs()).unwrap_or_default()
    } else {
        // Compare without left-shifting a value that could overflow.
        let integer = numerator >> shift.min(127);
        if shift >= 128 {
            scaled != 0
        } else {
            integer < scaled || (integer == scaled && (integer << shift) == numerator)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BaselineKind {
    SplotStudioMetricBaseline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReferenceKind {
    Measured,
    Expected,
}

/// A versioned, path-free metric baseline. Its sample count follows from the format and coverage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    kind: BaselineKind,
    schema: u32,
    identity: MeasurementIdentity,
    coverage: Coverage,
    reference_kind: ReferenceKind,
    #[serde(with = "values::sum")]
    reference_sse: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference_vmaf: Option<VmafPooledScores>,
    threshold: Threshold,
    coverage_policy: CoveragePolicy,
}

impl Baseline {
    /// Records a verified measurement as a reference for later comparisons.
    ///
    /// # Errors
    /// The measurement is invalid or does not meet the coverage policy, or the threshold is invalid.
    pub fn new(
        measurement: &Measurement,
        threshold: Threshold,
        coverage_policy: CoveragePolicy,
    ) -> Result<Self, BaselineError> {
        Self::record(
            measurement,
            ReferenceKind::Measured,
            measurement.scores.all.sse,
            threshold,
            coverage_policy,
        )
    }

    /// Records an independent expectation for the exact identity and coverage of a measurement.
    ///
    /// # Errors
    /// The measurement is invalid or does not meet the coverage policy, or the threshold or SSE is invalid.
    pub fn with_expected_sse(
        measurement: &Measurement,
        reference_sse: u128,
        threshold: Threshold,
        coverage_policy: CoveragePolicy,
    ) -> Result<Self, BaselineError> {
        Self::record(
            measurement,
            ReferenceKind::Expected,
            reference_sse,
            threshold,
            coverage_policy,
        )
    }

    fn record(
        measurement: &Measurement,
        reference_kind: ReferenceKind,
        reference_sse: u128,
        threshold: Threshold,
        coverage_policy: CoveragePolicy,
    ) -> Result<Self, BaselineError> {
        measurement.validate()?;
        if !coverage_policy.accepts(measurement.scope) {
            return Err(BaselineError::Coverage);
        }
        let baseline = Self {
            kind: BaselineKind::SplotStudioMetricBaseline,
            schema: BASELINE_SCHEMA,
            identity: measurement.identity.clone(),
            coverage: measurement.coverage,
            reference_kind,
            reference_sse,
            reference_vmaf: measurement.vmaf,
            threshold,
            coverage_policy,
        };
        baseline.validate()?;
        Ok(baseline)
    }

    /// The reference sum of squared differences across all samples.
    #[must_use]
    pub const fn reference_sse(&self) -> u128 {
        self.reference_sse
    }

    /// The maximum permitted metric loss, with its unit.
    #[must_use]
    pub const fn threshold(&self) -> Threshold {
        self.threshold
    }

    /// The structural metric variant that the measurement must use.
    #[must_use]
    pub const fn structural_metric(&self) -> Option<StructuralMetric> {
        self.identity.structural
    }

    /// The VMAF model and execution parameters that the measurement must use.
    #[must_use]
    pub const fn vmaf_request(&self) -> Option<VmafRequest> {
        self.identity.vmaf
    }

    /// The coverage that a result must have.
    #[must_use]
    pub const fn coverage_policy(&self) -> CoveragePolicy {
        self.coverage_policy
    }

    /// Checks a baseline imported from JSON before it can be used or saved.
    ///
    /// # Errors
    /// The baseline schema, policy, identity, coverage or reference SSE is invalid.
    pub fn validate(&self) -> Result<(), BaselineError> {
        if self.schema != BASELINE_SCHEMA {
            return Err(BaselineError::Schema);
        }
        self.identity.validate(self.coverage)?;
        self.threshold.validate()?;
        if !self
            .coverage_policy
            .accepts(coverage_scope(self.coverage, self.coverage.pairs, true))
        {
            return Err(BaselineError::Coverage);
        }
        let format = self.identity.format;
        let samples = format
            .plane_samples()
            .into_iter()
            .map(u128::from)
            .sum::<u128>();
        let maximum = samples * u128::from(self.coverage.pairs) * u128::from(format.peak()).pow(2);
        if self.reference_sse > maximum {
            return Err(BaselineError::ExpectedSse);
        }
        match (self.identity.vmaf, self.reference_vmaf, self.threshold) {
            (Some(_), Some(scores), _)
                if self.identity.vmaf_runtime.is_some() && scores.is_consistent() => {}
            (None, None, Threshold::MaxVmafLoss { .. }) => return Err(BaselineError::Threshold),
            (None, None, _) => {}
            _ => return Err(BaselineError::Identity),
        }
        Ok(())
    }

    /// Evaluates a job against this baseline.
    #[must_use]
    pub fn evaluate(&self, measurement: &Measurement) -> Regression {
        if self.validate().is_err() || measurement.validate().is_err() {
            return Regression::InfrastructureError;
        }
        match measurement.end {
            MeasurementEnd::Cancelled => return Regression::Cancelled,
            MeasurementEnd::Failed {
                code: AnalysisFailure::Unsupported | AnalysisFailure::SourceChanged,
            } => {
                return Regression::Incomparable;
            }
            MeasurementEnd::Failed { .. } => return Regression::InfrastructureError,
            MeasurementEnd::Complete => {}
        }
        if self.identity != measurement.identity
            || self.coverage != measurement.coverage
            || !self.coverage_policy.accepts(measurement.scope)
        {
            return Regression::Incomparable;
        }
        if let Threshold::MaxVmafLoss { points } = self.threshold {
            let (Some(expected), Some(observed)) = (self.reference_vmaf, measurement.vmaf) else {
                return Regression::InfrastructureError;
            };
            let loss = expected.mean.value() - observed.mean.value();
            return if loss <= points {
                Regression::Pass
            } else {
                Regression::MetricRegression
            };
        }
        let scores = &measurement.scores.all;
        if self
            .threshold
            .accepts(self.reference_sse, scores.sse, scores.samples)
        {
            Regression::Pass
        } else {
            Regression::MetricRegression
        }
    }
}

/// The outcome of a baseline check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Regression {
    /// The measurement met the policy and threshold.
    Pass,
    /// The metric deteriorated beyond the allowed threshold.
    MetricRegression,
    /// The inputs, policies or coverage do not permit comparison.
    Incomparable,
    /// The user stopped the measurement.
    Cancelled,
    /// The measurement or the policy check failed.
    InfrastructureError,
}

/// A metric record cannot be used as evidence for a baseline check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum BaselineError {
    /// A baseline uses a different file format version.
    #[error("The baseline schema is unsupported.")]
    Schema,
    /// The comparison or metric identity is invalid.
    #[error(
        "The measurement identity is invalid. Check both stream digests and the metric policy."
    )]
    Identity,
    /// A field of the metric request is invalid.
    #[error("{0}")]
    Request(&'static str),
    /// The measurement did not fulfill the requested coverage.
    #[error("The measurement does not meet the coverage policy.")]
    Coverage,
    /// An exact count, error or derived value is invalid.
    #[error("The metric values do not match the measurement.")]
    Scores,
    /// The reference SSE exceeds the maximum for the measurement.
    #[error("The baseline SSE exceeds the maximum for this measurement.")]
    ExpectedSse,
    /// The threshold is negative or nonfinite.
    #[error("Specify a finite threshold of zero or more.")]
    Threshold,
}

#[cfg(test)]
mod tests;
