// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Per-source Bjøntegaard rate comparisons of immutable experiment results.
//!
//! The method uses four points from each series. It interpolates log rate
//! over native all-sample PSNR. Negative percentages mean that the test
//! uses fewer bits on average over the shared quality interval.

mod curve;
mod point;
pub mod report;

use curve::Curve;
pub use curve::Knot;
pub use point::Point;
use thiserror::Error;

/// The number of rate factors per preset in this method.
pub const POINTS: usize = 4;

/// Maximum number of requested or effective options in an experiment trial.
pub const MAX_OPTIONS: usize = 4096;

/// Method version, metric aggregation, interpolation and overlap policy.
pub const METHOD: &str = "studio-bd-rate-psnr-all-pchip-4-v1";

/// Common integration interval in dB. Neither curve is extrapolated.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    /// Lowest quality on both curves.
    pub low: f64,
    /// Highest quality on both curves.
    pub high: f64,
}

/// Why the selected trials do not give a meaningful percentage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The method needs the complete four-point series.
    #[error("Select four measured rate factors for each preset.")]
    Count,
    /// One trial has incomplete coverage or a different range.
    #[error("Each measurement must cover all frames of both inputs.")]
    Coverage,
    /// The source, track or frame count differs.
    #[error("Select trials of the same source, track and frame range.")]
    Source,
    /// The format or policy does not describe the same native PSNR.
    #[error(
        "Use the same native all-sample PSNR policy and measuring decoder revision for every trial."
    )]
    Metric,
    /// One curve contains more than one encoder configuration.
    #[error("Only the rate factor can change within a series.")]
    Configuration,
    /// The trials do not count the same kinds of bytes.
    #[error("Use the same output format for both series.")]
    Format,
    /// The experiment predates recorded timing or has an invalid time base.
    #[error("BD-rate needs a verified frame rate. Run a new experiment to record it.")]
    Timing,
    /// The two rates imply different durations for the same frame range.
    #[error("Select experiments with the same source frame rate.")]
    Duration,
    /// A completed trial cannot be bound to the measured file.
    #[error("The trial and the measurement must identify the same output.")]
    Output,
    /// A missing, infinite or negative score cannot be interpolated.
    #[error("Each trial needs a finite, nonnegative PSNR.")]
    Quality,
    /// The measured rate cannot be used in the log domain.
    #[error("Each trial needs a finite, positive rate.")]
    Rate,
    /// Repeated coordinates or rate factor.
    #[error("Use distinct rate factors, rates and quality values in each series.")]
    Duplicate,
    /// A rate decrease at higher quality cannot be silently removed.
    #[error("Rate must increase with quality in each series.")]
    Nonmonotone,
    /// The two spans have no shared interval of positive length.
    #[error("The quality ranges do not overlap over a positive interval.")]
    NoOverlap,
    /// Studio policy requires overlap over at least half of each range.
    #[error("The overlap must cover at least half of each quality range.")]
    NarrowOverlap,
    /// One of the numerical operations exceeded floating-point precision.
    #[error("The comparison exceeds the available numerical precision.")]
    Precision,
}

/// The selected points in caller order and the direction of the comparison.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Comparison<'a> {
    /// Method and policy identifier.
    pub method: &'static str,
    /// Reference series.
    pub anchor: [Point<'a>; POINTS],
    /// Series evaluated against the reference.
    pub test: [Point<'a>; POINTS],
    /// Anchor interpolation in increasing quality order.
    pub anchor_curve: [Knot; POINTS],
    /// Test interpolation in increasing quality order.
    pub test_curve: [Knot; POINTS],
    /// Part of both curves used for the calculation.
    pub interval: Interval,
    /// Mean log-rate difference converted to a relative percentage.
    pub percent: f64,
    /// Mean of log(test rate) minus log(anchor rate) before percentage conversion.
    pub mean_log_ratio: f64,
}

/// Compares two complete series without changing trial order or dropping points.
///
/// # Errors
/// Returns a reason for incompatible inputs, insufficient overlap or a numerical failure.
pub fn compare<'a>(anchor: &[Point<'a>], test: &[Point<'a>]) -> Result<Comparison<'a>, Refusal> {
    let anchor = anchor.try_into().map_err(|_| Refusal::Count)?;
    let test = test.try_into().map_err(|_| Refusal::Count)?;
    let a = series(&anchor)?;
    let b = series(&test)?;
    anchor[0].compatible(test[0])?;
    let (interval, mean_log_ratio, percent) = calculate(&a, &b)?;
    Ok(Comparison {
        method: METHOD,
        anchor,
        test,
        anchor_curve: a.0,
        test_curve: b.0,
        interval,
        mean_log_ratio,
        percent,
    })
}

fn series(points: &[Point<'_>; POINTS]) -> Result<Curve, Refusal> {
    let first = points[0].encode;
    let mut samples = [(0.0, 0.0); POINTS];
    for (i, &point) in points.iter().enumerate() {
        let quality = point.quality()?;
        points[0].compatible(point)?;
        let job = point.encode;
        if job.codec != first.codec
            || job.requested.base.preset != first.requested.base.preset
            || job.requested.values != first.requested.values
        {
            return Err(Refusal::Configuration);
        }
        if points[..i]
            .iter()
            .any(|p| p.encode.requested.base.crf == job.requested.base.crf)
        {
            return Err(Refusal::Duplicate);
        }
        samples[i] = (quality, point.bits_per_second()?);
    }
    Curve::fit(samples)
}

fn calculate(anchor: &Curve, test: &Curve) -> Result<(Interval, f64, f64), Refusal> {
    let interval = anchor.overlap(test)?;
    let mean_log_ratio = test.mean(interval) - anchor.mean(interval);
    let percent = 100.0 * mean_log_ratio.exp_m1();
    if !percent.is_finite() || percent <= -100.0 {
        return Err(Refusal::Precision);
    }
    Ok((interval, mean_log_ratio, percent))
}

#[cfg(test)]
mod tests;
