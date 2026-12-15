// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Evidence required to use one immutable trial as a curve point.

use super::Refusal;
use crate::compare::baseline::lowercase_hex;
use crate::compare::metrics::{
    METRICS_SCHEMA, MetricEnd, MetricRange, MetricRequest, SampleError, Scope, scope,
};
use crate::compare::{AlignmentBasis, DescribeInput, EncodeProvenance};
use crate::job::Rational;
use crate::layers::LayerDecodeSelection;
use crate::options::OPTIONS_SCHEMA_VERSION;

/// One completed encode and its measurement. The request keeps both input
/// identities. The encode keeps the settings, build and published file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point<'a> {
    /// Immutable result of the selected job.
    pub encode: &'a EncodeProvenance,
    /// Exact source frames per second. Older experiments have no timing.
    pub frame_rate: Option<Rational>,
    /// Native quality measurement of this result against its source.
    pub request: &'a MetricRequest,
    /// How the measurement ended.
    pub end: &'a MetricEnd,
    /// Number of pairs that contributed to the aggregate.
    pub measured: u64,
    /// Pooled error of all native samples, before conversion to PSNR.
    pub error: SampleError,
}

impl Point<'_> {
    fn timing(self) -> Result<Rational, Refusal> {
        self.frame_rate
            .filter(|r| r.num != 0 && r.den != 0)
            .ok_or(Refusal::Timing)
    }

    /// Full published file size in bits divided by the exact source duration.
    ///
    /// # Errors
    /// Refuses missing timing, an empty file or an empty frame range.
    #[allow(clippy::cast_precision_loss)] // Round only the final ratio for the logarithm.
    pub fn bits_per_second(self) -> Result<f64, Refusal> {
        let rate = self.timing()?;
        if self.encode.bytes == 0 || self.encode.frames == 0 {
            return Err(Refusal::Rate);
        }
        let numerator = u128::from(self.encode.bytes) * 8 * u128::from(rate.num);
        let denominator = u128::from(self.encode.frames) * u128::from(rate.den);
        Ok(numerator as f64 / denominator as f64)
    }

    /// Returns PSNR in dB after checking the trial and its complete coverage.
    ///
    /// # Errors
    /// Returns the reason the point cannot enter a comparison.
    pub fn quality(self) -> Result<f64, Refusal> {
        let request = self.request;
        let identity = &request.identity;
        if request.schema != METRICS_SCHEMA
            || request.structural.is_some()
            || request.vmaf.is_some()
            || identity.basis != AlignmentBasis::Provenance
            || !lowercase_hex(&identity.codec_revision, 40)
            || request.validate().is_err()
        {
            return Err(Refusal::Metric);
        }
        let frames = self.encode.frames;
        if scope(request, self.measured, Some(self.end)) != Scope::WholeStreams
            || request.range != MetricRange::All
            || request.coverage.rows != frames
            || self.measured != frames
            || request
                .runs
                .last()
                .is_none_or(|run| run.a + run.count != frames || run.b + run.count != frames)
        {
            return Err(Refusal::Coverage);
        }
        self.check_identity()?;
        let peak = request.format.peak();
        let samples = request
            .format
            .plane_samples()
            .into_iter()
            .map(u128::from)
            .sum::<u128>()
            * u128::from(frames);
        if self.error.samples != samples || self.error.sse > samples * u128::from(peak).pow(2) {
            return Err(Refusal::Metric);
        }
        self.error.psnr(peak).decibels().ok_or(Refusal::Quality)
    }

    fn check_identity(self) -> Result<(), Refusal> {
        let input = &self.request.identity.a;
        let output = &self.request.identity.b;
        if !matches!(&input.input, DescribeInput::Source {source} if source == &self.encode.source)
            || input.fingerprint != self.encode.source.fingerprint
            || input.digest.as_ref().is_none_or(|d| {
                d.bytes == 0 || d.bytes != input.fingerprint.len || !lowercase_hex(&d.sha256, 64)
            })
        {
            return Err(Refusal::Source);
        }
        if self.encode.requested.values.contains_key("rate_control")
            || self.encode.requested.values.contains_key("preset")
            || self.encode.codec.as_ref().is_none_or(|codec| {
                codec.schema != OPTIONS_SCHEMA_VERSION || !lowercase_hex(&codec.codec_revision, 40)
            })
        {
            return Err(Refusal::Configuration);
        }
        let file = self.encode.file.as_ref().ok_or(Refusal::Output)?;
        if !matches!(
            output.input,
            DescribeInput::Stream {
                selection: LayerDecodeSelection::Default,
                ..
            }
        ) || output.fingerprint != file.fingerprint
            || output.digest.as_ref() != Some(&file.digest)
            || self.encode.bytes != file.fingerprint.len
            || self.encode.bytes != file.digest.bytes
            || !lowercase_hex(&file.digest.sha256, 64)
        {
            return Err(Refusal::Output);
        }
        Ok(())
    }

    pub(super) fn compatible(self, other: Self) -> Result<(), Refusal> {
        let a = &self.request.identity;
        let b = &other.request.identity;
        if a.a != b.a || self.encode.frames != other.encode.frames {
            return Err(Refusal::Source);
        }
        let left = self.timing()?;
        let right = other.timing()?;
        if u64::from(left.num) * u64::from(right.den) != u64::from(right.num) * u64::from(left.den)
        {
            return Err(Refusal::Duration);
        }
        if a.codec_revision != b.codec_revision
            || a.grain != b.grain
            || self.request.format != other.request.format
        {
            return Err(Refusal::Metric);
        }
        if self.encode.requested.base.output != other.encode.requested.base.output {
            return Err(Refusal::Format);
        }
        Ok(())
    }
}
