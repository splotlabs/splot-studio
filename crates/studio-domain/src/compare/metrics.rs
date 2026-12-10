// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Quality measurements of the matched pictures of a comparison.
//!
//! The engine sends the sum of squared differences (SSE) of each plane.
//! MSE and PSNR follow from these integers, the [`PictureFormat`] and
//! the policy below. The engine also sends structural scores when the
//! request selects a structural metric.
//!
//! - The peak is `2^bit_depth - 1`. Full range and limited range use the
//!   same peak: code values are compared as they are.
//! - Each plane has its own values. The value for all planes gives each
//!   sample of each plane the same weight.
//! - An aggregate is the SSE of all measured pairs divided by their sample
//!   count, then converted to PSNR. It is not a mean of per-picture PSNR
//!   values.
//! - The area is the visible picture. No crop, scale, depth change or
//!   colour conversion is applied.
//!
//! A [`MetricRequest`] is immutable. It holds the [`EvidenceIdentity`] of the
//! session that made it. A result is valid only while that identity equals
//! the identity of the session.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{
    AlignmentRefusal, COMPARE_SCHEMA, ComparisonSession, Compatibility, DescribeInput,
    EvidenceIdentity, MAX_ALIGNMENT_SEGMENTS, SampleDomain, Segment,
};
use crate::analysis::AnalysisFailure;
use crate::job::ChromaLayout;
use crate::preview::GrainPolicy;

mod structural;
mod vmaf;

pub use structural::{
    MS_SSIM_WEIGHTS, MultiscalePolicy, SSIM_K1, SSIM_K2, SSIM_SIGMA, SSIM_WINDOW_SIDE,
    StructuralMetric, StructuralPolicy, StructuralScore, StructuralScoreError, StructuralScores,
};
pub use vmaf::{
    MAX_VMAF_ROWS_PER_MESSAGE, VMAF_MAX_MODEL_BYTES, VMAF_MAX_PAIRS, VMAF_MAX_POOL_BYTES,
    VMAF_MAX_THREADS, VMAF_METRICS_SCHEMA, VMAF_MINIMUM_LUMA_SIDE, VMAF_SCALAR_CPUMASK,
    VmafBuildIdentity, VmafCapability, VmafModel, VmafPolicy, VmafPooledScores, VmafRequest,
    VmafRuntimeIdentity, VmafScore, VmafScoreError, check_vmaf_domain, is_supported_vmaf_transfer,
};

/// The request and result schema for sample error alone.
pub const METRICS_SCHEMA: u32 = 1;

/// The request and result schema for sample error with a structural metric.
pub const STRUCTURAL_METRICS_SCHEMA: u32 = 2;

/// The name of the metric implementation, for reports.
pub const METRICS_IMPLEMENTATION: &str = "splot-studio integer sample error";

/// The most pairs one measurement covers. A stream that Studio decodes has
/// at most this number of outputs.
pub const MAX_METRIC_PAIRS: u64 = 1 << 20;

/// The largest width and height of a measured picture, the limit of AV2.
pub const MAX_PICTURE_SIDE: u32 = 65_536;

/// The most sample-error rows one protocol message carries.
pub const MAX_METRIC_ROWS_PER_MESSAGE: usize = 256;

/// The most rows with structural scores one protocol message carries.
pub const MAX_STRUCTURAL_ROWS_PER_MESSAGE: usize = 192;

/// The file format of a metric report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricReportFormat {
    /// Versioned JSON.
    Json,
    /// Comma-separated values for a spreadsheet.
    Csv,
}

/// The rows of the alignment mapping that a measurement covers. A row is
/// one matched pair or one output without a match, in presentation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MetricRange {
    /// Every row.
    All,
    /// The rows from `first` to `last`. Both are included.
    Rows {
        /// The first row.
        first: u64,
        /// The last row.
        last: u64,
    },
}

/// Outputs `a + n` and `b + n` are one pair for each `n` below `count`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRun {
    /// The first output ordinal of side A.
    pub a: u64,
    /// The first output ordinal of side B.
    pub b: u64,
    /// The number of pairs.
    pub count: u64,
}

/// The sample format that each measured picture of both sides must have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureFormat {
    /// Visible luma width.
    pub width: u32,
    /// Visible luma height.
    pub height: u32,
    /// Bits per sample: 8 or 10.
    pub bit_depth: u8,
    /// The chroma layout.
    pub chroma: ChromaLayout,
}

impl PictureFormat {
    /// The format of a sample domain.
    #[must_use]
    pub const fn of(domain: &SampleDomain) -> Self {
        Self {
            width: domain.width,
            height: domain.height,
            bit_depth: domain.bit_depth,
            chroma: domain.chroma,
        }
    }

    pub(super) fn is_supported(self) -> bool {
        let side = 1..=MAX_PICTURE_SIDE;
        matches!(self.bit_depth, 8 | 10)
            && side.contains(&self.width)
            && side.contains(&self.height)
    }

    /// The largest code value: `2^bit_depth - 1`.
    #[must_use]
    pub const fn peak(&self) -> u32 {
        (1 << self.bit_depth) - 1
    }

    /// The number of planes: one for monochrome, otherwise three.
    #[must_use]
    pub const fn planes(&self) -> usize {
        match self.chroma {
            ChromaLayout::Monochrome => 1,
            _ => 3,
        }
    }

    /// The visible size of each plane in samples: Y, U and V. A plane that
    /// the layout does not have is `(0, 0)`.
    #[must_use]
    pub const fn plane_sizes(&self) -> [(u32, u32); 3] {
        let (w, h) = (self.width, self.height);
        let chroma = match self.chroma {
            ChromaLayout::Monochrome => (0, 0),
            ChromaLayout::Yuv420 => (w.div_ceil(2), h.div_ceil(2)),
            ChromaLayout::Yuv422 => (w.div_ceil(2), h),
            ChromaLayout::Yuv444 => (w, h),
        };
        [(w, h), chroma, chroma]
    }

    /// The number of samples of each plane of one picture.
    #[must_use]
    pub fn plane_samples(&self) -> [u64; 3] {
        self.plane_sizes().map(|(w, h)| u64::from(w) * u64::from(h))
    }
}

/// What a measurement covers, in rows of the alignment mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// The rows in the range.
    pub rows: u64,
    /// The matched pairs in the range. A complete measurement has this
    /// number of results.
    pub pairs: u64,
    /// The outputs of side A in the range that have no match. They are not measured.
    pub only_a: u64,
    /// The outputs of side B in the range that have no match. They are not measured.
    pub only_b: u64,
    /// The rows of the mapping that are not in the range.
    pub outside: u64,
}

/// Why a session has no measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum MetricRefusal {
    /// The session has no identity.
    #[error("The comparison is not complete.")]
    Unresolved,
    /// The encode source has no digest from a verified native reader.
    #[error(
        "A verified compare scan requires a native Y4M encode source. Import a YUV or Y4M reference to scan against the AV2 stream."
    )]
    UnverifiedSource,
    /// The sample domains of the two sides are not compatible.
    #[error("The sample values of the two sides cannot be compared. Studio applies no conversion.")]
    Incompatible,
    /// The basis gives no mapping.
    #[error("The pictures are not aligned. {0}")]
    Unaligned(AlignmentRefusal),
    /// The pictures are not 8-bit or 10-bit, or their size is not valid.
    #[error("Studio measures 8-bit and 10-bit pictures only.")]
    Unsupported,
    /// A visible plane is too small for the structural metric.
    #[error("Each plane must be at least {minimum} × {minimum} samples for this metric.")]
    StructuralSize {
        /// The minimum visible width and height in samples.
        minimum: u32,
    },
    /// The visible luma plane is too small for VMAF.
    #[error("Visible luma must be at least {minimum} × {minimum} samples for VMAF.")]
    VmafSize {
        /// The minimum visible width and height in samples.
        minimum: u32,
    },
    /// The declared transfer characteristic is HDR or otherwise outside SDR VMAF support.
    #[error(
        "VMAF SDR models do not support transfer characteristic {transfer}. Studio applies no tone mapping."
    )]
    VmafUnsupportedTransfer {
        /// The unsupported H.273 transfer code.
        transfer: u8,
    },
    /// The first row is after the last row.
    #[error("The first row is after the last row.")]
    InvalidRange,
    /// The range holds no matched pair.
    #[error("The range holds no matched pair of pictures.")]
    NoPairs,
    /// The range holds more pairs than one measurement covers.
    #[error("One measurement covers at most {MAX_METRIC_PAIRS} pairs. Use a smaller range.")]
    TooManyPairs,
    /// The range holds more pairs than one VMAF measurement covers.
    #[error("One VMAF measurement covers at most {VMAF_MAX_PAIRS} pairs. Use a smaller range.")]
    VmafTooManyPairs,
}

/// One immutable measurement request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricRequest {
    /// [`METRICS_SCHEMA`], [`STRUCTURAL_METRICS_SCHEMA`] or [`VMAF_METRICS_SCHEMA`].
    pub schema: u32,
    /// The inputs, the codec revision, the film grain policy and the
    /// alignment policy of the session.
    pub identity: EvidenceIdentity,
    /// The format of each measured picture.
    pub format: PictureFormat,
    /// An additional structural metric.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural: Option<StructuralMetric>,
    /// An additional VMAF measurement request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf: Option<VmafRequest>,
    /// The native domains of sides A and B for a structural or VMAF measurement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_domains: Option<[SampleDomain; 2]>,
    /// The rows of the mapping to measure.
    pub range: MetricRange,
    /// The matched pairs in the range. The ordinals of each side increase.
    pub runs: Vec<PairRun>,
    /// What the range holds.
    pub coverage: Coverage,
}

impl MetricRequest {
    /// The request for `range` of the mapping of `session`.
    ///
    /// # Errors
    /// When the sample domains are not compatible, the pictures are not
    /// aligned, or the range holds no pair.
    pub fn of(session: &ComparisonSession, range: MetricRange) -> Result<Self, MetricRefusal> {
        Self::of_with_metrics(session, range, None, None)
    }

    /// The request for sample error and an optional structural metric.
    ///
    /// # Errors
    /// When [`Self::of`] would refuse the request or a plane is too small
    /// for the selected structural metric.
    pub fn of_with_structural(
        session: &ComparisonSession,
        range: MetricRange,
        structural: Option<StructuralMetric>,
    ) -> Result<Self, MetricRefusal> {
        Self::of_with_metrics(session, range, structural, None)
    }

    /// The request for sample error and an optional VMAF model.
    ///
    /// # Errors
    /// When [`Self::of`] would refuse the request, visible luma is below the
    /// VMAF minimum size, or the declared transfer is HDR or non-SDR.
    pub fn of_with_vmaf(
        session: &ComparisonSession,
        range: MetricRange,
        vmaf: Option<VmafRequest>,
    ) -> Result<Self, MetricRefusal> {
        Self::of_with_metrics(session, range, None, vmaf)
    }

    /// The request for sample error with optional structural and VMAF metrics.
    ///
    /// # Errors
    /// When the session is incompatible, unaligned, out of bounds, or fails
    /// structural or VMAF domain checks.
    pub fn of_with_metrics(
        session: &ComparisonSession,
        range: MetricRange,
        structural: Option<StructuralMetric>,
        vmaf: Option<VmafRequest>,
    ) -> Result<Self, MetricRefusal> {
        let request = Self::of_mapping_with_vmaf(session, range, structural, vmaf)?;
        if request.coverage.pairs == 0 {
            return Err(MetricRefusal::NoPairs);
        }
        Ok(request)
    }

    pub(super) fn of_mapping(
        session: &ComparisonSession,
        range: MetricRange,
        structural: Option<StructuralMetric>,
    ) -> Result<Self, MetricRefusal> {
        Self::of_mapping_with_vmaf(session, range, structural, None)
    }

    fn of_mapping_with_vmaf(
        session: &ComparisonSession,
        range: MetricRange,
        structural: Option<StructuralMetric>,
        vmaf: Option<VmafRequest>,
    ) -> Result<Self, MetricRefusal> {
        let identity = session.identity().ok_or(MetricRefusal::Unresolved)?;
        let (Compatibility::Exact { .. }, Some(a), Some(b)) =
            (session.compatibility(), session.a.domain, session.b.domain)
        else {
            return Err(MetricRefusal::Incompatible);
        };
        let mapping = session.alignment().map_err(MetricRefusal::Unaligned)?;
        let (first, last) = match range {
            MetricRange::All => (0, u64::MAX),
            MetricRange::Rows { first, last } if first <= last => (first, last),
            MetricRange::Rows { .. } => return Err(MetricRefusal::InvalidRange),
        };
        let mut coverage = Coverage {
            rows: 0,
            pairs: 0,
            only_a: 0,
            only_b: 0,
            outside: 0,
        };
        let mut runs = Vec::new();
        // The row of the first output of the segment.
        let mut row = 0_u64;
        for segment in &mapping.segments {
            let (Segment::Matched { count, .. }
            | Segment::OnlyA { count, .. }
            | Segment::OnlyB { count, .. }) = *segment;
            // The part of the segment in the range: `skip` rows in, `taken` rows long.
            let start = row.max(first);
            let stop = (row + count).min(last.saturating_add(1));
            let taken = stop.saturating_sub(start);
            let skip = start - row;
            row += count;
            coverage.rows += taken;
            coverage.outside += count - taken;
            if taken == 0 {
                continue;
            }
            match *segment {
                Segment::Matched { a, b, .. } => {
                    coverage.pairs += taken;
                    runs.push(PairRun {
                        a: a + skip,
                        b: b + skip,
                        count: taken,
                    });
                }
                Segment::OnlyA { .. } => coverage.only_a += taken,
                Segment::OnlyB { .. } => coverage.only_b += taken,
            }
        }
        if vmaf.is_some() && coverage.pairs > VMAF_MAX_PAIRS {
            return Err(MetricRefusal::VmafTooManyPairs);
        }
        if coverage.pairs > MAX_METRIC_PAIRS {
            return Err(MetricRefusal::TooManyPairs);
        }
        let format = PictureFormat::of(&a);
        if let Some(metric) = structural.filter(|metric| !metric.supports(&format)) {
            return Err(MetricRefusal::StructuralSize {
                minimum: metric.minimum_plane_side(),
            });
        }
        if let Some(vmaf_req) = vmaf {
            vmaf_req
                .validate()
                .map_err(|_| MetricRefusal::Unsupported)?;
            check_vmaf_domain(vmaf_req.model, &a)?;
            check_vmaf_domain(vmaf_req.model, &b)?;
        }
        let schema = if vmaf.is_some() {
            VMAF_METRICS_SCHEMA
        } else if structural.is_some() {
            STRUCTURAL_METRICS_SCHEMA
        } else {
            METRICS_SCHEMA
        };
        let request = Self {
            schema,
            identity,
            format,
            structural,
            vmaf,
            native_domains: (structural.is_some() || vmaf.is_some()).then_some([a, b]),
            range,
            runs,
            coverage,
        };
        // The facts came from the engine: the format is checked like a request.
        request
            .validate_mapping()
            .map_err(|_| MetricRefusal::Unsupported)?;
        Ok(request)
    }

    /// Checks a request that came from another process.
    ///
    /// # Errors
    /// The reason, when a value is outside what a session can make.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.runs.is_empty() {
            return Err("The number of pair runs is not valid.");
        }
        self.validate_mapping()
    }

    pub(super) fn validate_mapping(&self) -> Result<(), &'static str> {
        let expected = if self.vmaf.is_some() {
            VMAF_METRICS_SCHEMA
        } else if self.structural.is_some() {
            STRUCTURAL_METRICS_SCHEMA
        } else {
            METRICS_SCHEMA
        };
        if self.schema != expected || self.identity.schema != COMPARE_SCHEMA {
            return Err("The request has another metric or comparison schema.");
        }
        if !matches!(self.identity.b.input, DescribeInput::Stream { .. }) {
            return Err("Side B must be an AV2 stream.");
        }
        validate_mapping_shape(&self.format, &self.runs, self.coverage.pairs)?;
        if self.vmaf.is_some() && self.coverage.pairs > VMAF_MAX_PAIRS {
            return Err("A VMAF measurement covers at most 65536 pairs.");
        }
        let reference_grain = match &self.identity.a.input {
            DescribeInput::Reference { .. } if self.identity.a.digest.is_none() => {
                return Err("The comparison has no reference digest.");
            }
            DescribeInput::Reference { reference } => Some(reference.grain),
            _ => None,
        };
        validate_extended_metrics(
            self.structural,
            self.vmaf,
            self.native_domains,
            &self.format,
            self.identity.grain,
            reference_grain,
        )
    }

    /// Checks the policy and plane layout of a result row.
    #[must_use]
    pub fn accepts_row(&self, row: &MetricRow) -> bool {
        let structural_ok = match (self.structural, row.structural) {
            (None, None) => true,
            (Some(metric), Some(scores)) => scores.valid_for(metric, &self.format),
            _ => false,
        };
        let vmaf_ok = self.vmaf.is_some() == row.vmaf.is_some();
        structural_ok && vmaf_ok
    }

    /// The largest row batch that fits one protocol message for this request.
    #[must_use]
    pub const fn rows_per_message(&self) -> usize {
        if self.vmaf.is_some() {
            MAX_VMAF_ROWS_PER_MESSAGE
        } else if self.structural.is_some() {
            MAX_STRUCTURAL_ROWS_PER_MESSAGE
        } else {
            MAX_METRIC_ROWS_PER_MESSAGE
        }
    }

    /// The pairs of the request in order: the output ordinals of side A and
    /// of side B.
    pub fn pairs(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.pairs_from(0)
    }

    /// The pairs of the request from the pair at index `first`.
    pub fn pairs_from(&self, first: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
        pairs_from(&self.runs, first)
    }
}

pub(super) fn pairs_from(runs: &[PairRun], first: u64) -> impl Iterator<Item = (u64, u64)> + '_ {
    let mut skip = first;
    runs.iter().flat_map(move |run| {
        let start = skip.min(run.count);
        skip -= start;
        (start..run.count).map(move |n| (run.a + n, run.b + n))
    })
}

pub(super) fn validate_shape(
    format: &PictureFormat,
    runs: &[PairRun],
    expected_pairs: u64,
) -> Result<(), &'static str> {
    if runs.is_empty() {
        return Err("The number of pair runs is not valid.");
    }
    validate_mapping_shape(format, runs, expected_pairs)
}

/// A scan can report an alignment in which every output is unmatched.
fn validate_mapping_shape(
    format: &PictureFormat,
    runs: &[PairRun],
    expected_pairs: u64,
) -> Result<(), &'static str> {
    if !format.is_supported() {
        return Err("The picture format is not valid.");
    }
    if runs.len() > MAX_ALIGNMENT_SEGMENTS {
        return Err("The number of pair runs is not valid.");
    }
    let (mut next_a, mut next_b, mut pairs) = (0_u64, 0_u64, 0_u64);
    for run in runs {
        let ends = (run.a.checked_add(run.count), run.b.checked_add(run.count));
        let (Some(end_a), Some(end_b)) = ends else {
            return Err("A pair run is too long.");
        };
        if run.count == 0 || run.a < next_a || run.b < next_b {
            return Err("The pair runs are empty or do not increase.");
        }
        (next_a, next_b) = (end_a, end_b);
        pairs = pairs.saturating_add(run.count);
    }
    if pairs != expected_pairs || pairs > MAX_METRIC_PAIRS {
        return Err("The number of pairs is not valid.");
    }
    Ok(())
}

pub(super) fn validate_structural(
    structural: Option<StructuralMetric>,
    native_domains: Option<[SampleDomain; 2]>,
    format: &PictureFormat,
    grain: GrainPolicy,
    reference_grain: Option<GrainPolicy>,
) -> Result<(), &'static str> {
    validate_extended_metrics(
        structural,
        None,
        native_domains,
        format,
        grain,
        reference_grain,
    )
}

fn validate_extended_metrics(
    structural: Option<StructuralMetric>,
    vmaf: Option<VmafRequest>,
    native_domains: Option<[SampleDomain; 2]>,
    format: &PictureFormat,
    grain: GrainPolicy,
    reference_grain: Option<GrainPolicy>,
) -> Result<(), &'static str> {
    let needs_domains = structural.is_some() || vmaf.is_some();
    match (needs_domains, native_domains) {
        (false, None) => {}
        (true, Some([a, b])) => {
            if let Some(metric) = structural
                && !metric.supports(format)
            {
                return Err("A plane is too small for the structural metric.");
            }
            if let Some(vmaf_req) = vmaf {
                vmaf_req.validate()?;
                check_vmaf_domain(vmaf_req.model, &a).map_err(|refusal| match refusal {
                    MetricRefusal::VmafSize { .. } => "Visible luma is too small for VMAF.",
                    MetricRefusal::VmafUnsupportedTransfer { .. } => {
                        "VMAF SDR models do not support this transfer characteristic."
                    }
                    _ => "The native sample domain is not supported by VMAF.",
                })?;
                check_vmaf_domain(vmaf_req.model, &b).map_err(|refusal| match refusal {
                    MetricRefusal::VmafSize { .. } => "Visible luma is too small for VMAF.",
                    MetricRefusal::VmafUnsupportedTransfer { .. } => {
                        "VMAF SDR models do not support this transfer characteristic."
                    }
                    _ => "The native sample domain is not supported by VMAF.",
                })?;
            }
            if PictureFormat::of(&a) != *format
                || !matches!(
                    a.compatibility(b, grain, reference_grain),
                    Compatibility::Exact { .. }
                )
            {
                return Err("The native sample domains do not match the request.");
            }
        }
        _ => return Err("The request has an invalid native sample domain."),
    }
    Ok(())
}

/// The quality measurements of one matched pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricRow {
    /// The output ordinal of side A.
    pub a: u64,
    /// The output ordinal of side B.
    pub b: u64,
    /// The sum of squared differences of each plane: Y, U and V. Zero for a
    /// plane that the format does not have.
    pub sse: [u64; 3],
    /// The scores for the requested structural metric, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural: Option<StructuralScores>,
    /// The VMAF score for the pair, when VMAF was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf: Option<VmafScore>,
}

/// How a measurement ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MetricEnd {
    /// Every pair of the request was measured and both inputs were verified.
    Complete,
    /// The user stopped the measurement. The rows before the stop are kept.
    Cancelled,
    /// The measurement stopped at a failure. The rows before it are kept,
    /// unless an input changed.
    Failed {
        /// The machine-readable reason.
        code: AnalysisFailure,
        /// A human-readable explanation.
        message: String,
    },
}

/// What the scores of a result describe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Every output of both sides.
    WholeStreams,
    /// Every matched pair of the range. Some outputs have no match or are
    /// outside the range.
    MatchedPairs,
    /// Only the pairs before a stop or a failure. Not a score of the streams.
    Partial,
}

/// The scope of `measured` rows of `request` after `end`. `None` for `end`
/// means that the measurement is not complete.
#[must_use]
pub fn scope(request: &MetricRequest, measured: u64, end: Option<&MetricEnd>) -> Scope {
    coverage_scope(
        request.coverage,
        measured,
        end == Some(&MetricEnd::Complete),
    )
}

pub(super) fn coverage_scope(coverage: Coverage, measured: u64, complete: bool) -> Scope {
    if !complete || measured != coverage.pairs {
        Scope::Partial
    } else if coverage.only_a == 0 && coverage.only_b == 0 && coverage.outside == 0 {
        Scope::WholeStreams
    } else {
        Scope::MatchedPairs
    }
}

/// A PSNR value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Psnr {
    /// No sample was measured.
    Unavailable,
    /// The error is zero: the samples are identical.
    Infinite,
    /// A finite value in decibels.
    Decibels(f64),
}

impl Psnr {
    /// The finite value in decibels.
    #[must_use]
    pub const fn decibels(self) -> Option<f64> {
        match self {
            Self::Decibels(value) => Some(value),
            _ => None,
        }
    }
}

/// A sum of squared differences and the number of samples it covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SampleError {
    /// The sum of squared differences of code values.
    pub sse: u128,
    /// The number of samples.
    pub samples: u128,
}

impl SampleError {
    /// The mean squared error. `None` when no sample was measured.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // A ratio of sums: 53 bits are sufficient.
    pub fn mse(&self) -> Option<f64> {
        (self.samples > 0).then(|| self.sse as f64 / self.samples as f64)
    }

    /// `10 log10(peak^2 / MSE)`.
    #[must_use]
    pub fn psnr(&self, peak: u32) -> Psnr {
        match self.mse() {
            None => Psnr::Unavailable,
            Some(0.0) => Psnr::Infinite,
            Some(mse) => {
                let peak = f64::from(peak);
                let value = 10.0 * (peak * peak / mse).log10();
                if value.is_finite() {
                    Psnr::Decibels(value)
                } else {
                    Psnr::Unavailable
                }
            }
        }
    }

    const fn add(&mut self, sse: u64, samples: u64) {
        // 2^20 pairs of 64-bit values cannot fill 128 bits.
        self.sse += sse as u128;
        self.samples += samples as u128;
    }
}

/// The sample error of each plane and of all planes together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Scores {
    /// The number of pairs.
    pub pairs: u64,
    /// Y, U and V. A plane that the format does not have has no samples.
    pub planes: [SampleError; 3],
    /// All samples of all planes, each with the same weight.
    pub all: SampleError,
}

impl Scores {
    /// The sample error of `rows`: the sums of all rows. One row gives the
    /// scores of one pair.
    #[must_use]
    pub fn of(rows: &[MetricRow], format: &PictureFormat) -> Self {
        let samples = format.plane_samples();
        let mut scores = Self {
            pairs: rows.len() as u64,
            ..Self::default()
        };
        for row in rows {
            for plane in 0..format.planes() {
                scores.planes[plane].add(row.sse[plane], samples[plane]);
                scores.all.add(row.sse[plane], samples[plane]);
            }
        }
        scores
    }
}

/// The names of the planes of `format`, then `all`, in the order reports use.
#[must_use]
pub fn plane_names(format: &PictureFormat) -> &'static [&'static str] {
    if format.planes() == 1 {
        &["y", "all"]
    } else {
        &["y", "u", "v", "all"]
    }
}

/// The policy of the measures, as reports and the workspace state it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MetricPolicy {
    /// The measures.
    pub measures: &'static str,
    /// The peak value of PSNR.
    pub peak: u32,
    /// How code values are read.
    pub sample_range: &'static str,
    /// How planes are weighted.
    pub plane_weighting: &'static str,
    /// The measured area and the transformations.
    pub area: &'static str,
    /// How values of more than one picture are combined.
    pub aggregation: &'static str,
    /// The units.
    pub units: &'static str,
}

/// The policy for pictures of `format`.
#[must_use]
pub const fn policy(format: &PictureFormat) -> MetricPolicy {
    MetricPolicy {
        measures: "SSE is the sum of squared differences of code values. MSE is SSE divided by the sample count. PSNR is 10 log10(peak^2 / MSE).",
        peak: format.peak(),
        sample_range: "Code values are compared as decoded. Full range and limited range use the same peak, 2^bit_depth - 1.",
        plane_weighting: "Each plane has its own values. The value for all planes gives each sample of each plane the same weight.",
        area: "The visible picture area. No crop, scale, depth change, colour conversion or tone mapping is applied.",
        aggregation: "An aggregate divides the SSE of all measured pairs by their sample count and then converts to PSNR. It is not a mean of per-picture PSNR values.",
        units: "SSE and MSE are in squared code values. PSNR is in dB. PSNR is infinite when the samples are identical.",
    }
}
