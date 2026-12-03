// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A scan of matched outputs in mapping order, then Y, U and V in row order.

use serde::{Deserialize, Serialize};

use super::metrics::{
    Coverage, MAX_METRIC_PAIRS, MetricRange, MetricRefusal, MetricRequest, PictureFormat,
};
use super::{
    COMPARE_SCHEMA, ComparisonSession, ComparisonSetup, DescribeInput, EvidenceIdentity,
    InputIdentity, Side,
};
use crate::analysis::AnalysisFailure;
use crate::preview::{SamplePlane, SamplePoint};

/// The version of the scan result and of its sample order.
pub const SCAN_SCHEMA: u32 = 1;

/// A request to scan the entire alignment mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanRequest {
    /// The setup used to verify the mapping against the files.
    pub setup: ComparisonSetup,
    /// The expected identity, format and alignment coverage.
    pub metrics: MetricRequest,
}

impl ScanRequest {
    /// Makes a request from a resolved comparison.
    ///
    /// # Errors
    /// The sample domains must be compatible and the outputs must be aligned.
    pub fn of(session: &ComparisonSession) -> Result<Self, MetricRefusal> {
        if [Side::A, Side::B]
            .into_iter()
            .any(|side| session.outputs(side) > MAX_METRIC_PAIRS)
        {
            return Err(MetricRefusal::TooManyPairs);
        }
        let metrics = MetricRequest::of_mapping(session, MetricRange::All, None)?;
        if matches!(metrics.identity.a.input, DescribeInput::Source { .. })
            && !has_digest(&metrics.identity.a)
        {
            return Err(MetricRefusal::UnverifiedSource);
        }
        if !has_digest(&metrics.identity.a) || !has_digest(&metrics.identity.b) {
            return Err(MetricRefusal::Unresolved);
        }
        Ok(Self {
            setup: session.setup.clone(),
            metrics,
        })
    }

    /// Checks the request before the worker opens files.
    ///
    /// # Errors
    /// The identity, policy, format or coverage does not describe this setup.
    pub fn validate(&self) -> Result<(), &'static str> {
        let metrics = &self.metrics;
        metrics.validate_mapping()?;
        let identity = &metrics.identity;
        let coverage = metrics.coverage;
        if metrics.range != MetricRange::All
            || metrics.structural.is_some()
            || metrics.structural.is_some()
            || !valid_coverage(coverage)
            || !has_digest(&identity.a)
            || !has_digest(&identity.b)
            || self.setup.grain != identity.grain
            || self.setup.basis != identity.basis
            || self.setup.describe(Side::A).as_ref() != Ok(&identity.a.input)
            || self.setup.describe(Side::B).as_ref() != Ok(&identity.b.input)
        {
            return Err("The comparison scan request does not match the setup.");
        }
        if let Some(last) = metrics.runs.last()
            && (last.a + last.count > coverage.pairs + coverage.only_a
                || last.b + last.count > coverage.pairs + coverage.only_b)
        {
            return Err("A pair run exceeds the scan coverage.");
        }
        Ok(())
    }
}

/// The first differing output sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mismatch {
    /// The output ordinal of side A.
    pub output_a: u64,
    /// The output ordinal of side B.
    pub output_b: u64,
    /// The coordinate in the native sample plane.
    pub point: SamplePoint,
    /// The sample of side A.
    pub a: u16,
    /// The sample of side B.
    pub b: u16,
    /// The value of side B minus the value of side A.
    pub delta: i32,
}

/// What the verified sample scan found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScanOutcome {
    /// The scan stopped at the first differing output sample.
    FirstMismatch {
        /// The coordinates and native values of the sample.
        sample: Mismatch,
    },
    /// All samples in the mapping match, and every output has a match.
    NoMismatch,
    /// All matched samples agree, but some outputs have no match.
    Unmatched,
}

/// A result whose input identities passed the worker checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanResult {
    /// The scan policy version.
    pub schema: u32,
    /// The inputs, codec revision, alignment and grain policy.
    pub identity: EvidenceIdentity,
    /// The native picture format.
    pub format: PictureFormat,
    /// The expected coverage. Unmatched outputs have no scanned samples.
    pub coverage: Coverage,
    /// The number of pairs whose final sample was compared.
    pub scanned_pairs: u64,
    /// The number of sample pairs compared, including the first mismatch.
    pub scanned_samples: u64,
    /// Where the scan stopped.
    pub outcome: ScanOutcome,
}

impl ScanResult {
    /// The causal limitation to show with a first mismatch.
    #[must_use]
    pub const fn causal_note(&self) -> Option<&'static str> {
        match self.outcome {
            ScanOutcome::FirstMismatch { .. } => Some(
                "The first differing output sample is not necessarily the first causal decoder error.",
            ),
            ScanOutcome::NoMismatch | ScanOutcome::Unmatched => None,
        }
    }

    /// Checks the schema, native samples and coverage of a received result.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        if self.schema != SCAN_SCHEMA
            || self.identity.schema != COMPARE_SCHEMA
            || !has_digest(&self.identity.a)
            || !has_digest(&self.identity.b)
            || !matches!(self.identity.b.input, DescribeInput::Stream { .. })
            || !self.format.is_supported()
            || !valid_coverage(self.coverage)
        {
            return false;
        }
        let sizes = self.format.plane_samples();
        let per_pair = sizes.iter().sum::<u64>();
        let complete = self.scanned_samples == self.coverage.pairs * per_pair;
        let unmatched = self.coverage.only_a != 0 || self.coverage.only_b != 0;
        if self.scanned_pairs != self.scanned_samples / per_pair
            || self.scanned_samples > self.coverage.pairs * per_pair
        {
            return false;
        }
        match self.outcome {
            ScanOutcome::FirstMismatch { sample } => {
                let plane = match sample.point.plane {
                    SamplePlane::Y => 0,
                    SamplePlane::U => 1,
                    SamplePlane::V => 2,
                };
                let (w, h) = self.format.plane_sizes()[plane];
                let peak = self.format.peak();
                sample.output_a < self.coverage.pairs + self.coverage.only_a
                    && sample.output_b < self.coverage.pairs + self.coverage.only_b
                    && sample.point.x < w
                    && sample.point.y < h
                    && u32::from(sample.a) <= peak
                    && u32::from(sample.b) <= peak
                    && sample.delta != 0
                    && sample.delta == i32::from(sample.b) - i32::from(sample.a)
                    && self.scanned_samples.checked_sub(1).is_some_and(|last| {
                        last % per_pair
                            == sizes[..plane].iter().sum::<u64>()
                                + u64::from(sample.point.y) * u64::from(w)
                                + u64::from(sample.point.x)
                    })
            }
            ScanOutcome::NoMismatch => complete && !unmatched,
            ScanOutcome::Unmatched => complete && unmatched,
        }
    }

    /// Checks that this result belongs to a verified current request.
    #[must_use]
    pub fn applies(&self, request: &ScanRequest) -> bool {
        let metrics = &request.metrics;
        if !self.is_valid()
            || request.validate().is_err()
            || self.identity != metrics.identity
            || self.format != metrics.format
            || self.coverage != metrics.coverage
        {
            return false;
        }
        if let ScanOutcome::FirstMismatch { sample } = self.outcome {
            let per_pair = self.format.plane_samples().iter().sum::<u64>();
            let index = (self.scanned_samples - 1) / per_pair;
            return metrics.pairs_from(index).next() == Some((sample.output_a, sample.output_b));
        }
        true
    }
}

fn has_digest(input: &InputIdentity) -> bool {
    input.digest.as_ref().is_some_and(|digest| {
        digest.bytes == input.fingerprint.len
            && digest.sha256.len() == 64
            && digest
                .sha256
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn valid_coverage(coverage: Coverage) -> bool {
    coverage.outside == 0
        && coverage.pairs.saturating_add(coverage.only_a) <= MAX_METRIC_PAIRS
        && coverage.pairs.saturating_add(coverage.only_b) <= MAX_METRIC_PAIRS
        && coverage.rows != 0
        && coverage
            .pairs
            .checked_add(coverage.only_a)
            .and_then(|rows| rows.checked_add(coverage.only_b))
            == Some(coverage.rows)
}

/// The terminal answer to a scan. A lost worker sends no terminal answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScanEnd {
    /// The inputs passed the worker checks.
    Verified {
        /// The verified result.
        result: Box<ScanResult>,
    },
    /// The scan stopped on request.
    Cancelled,
    /// The scan failed. No verified result is available.
    Failed {
        /// The machine-readable reason.
        code: AnalysisFailure,
        /// The reason for the user.
        message: String,
    },
}
