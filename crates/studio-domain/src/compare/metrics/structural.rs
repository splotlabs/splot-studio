// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Structural quality measures and their versioned policies.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{MetricRow, PictureFormat};

/// The Gaussian window width and height in samples.
pub const SSIM_WINDOW_SIDE: u32 = 11;
/// The Gaussian standard deviation in samples.
pub const SSIM_SIGMA: f64 = 1.5;
/// The constant for luminance stability, before multiplication by the peak.
pub const SSIM_K1: f64 = 0.01;
/// The constant for contrast stability, before multiplication by the peak.
pub const SSIM_K2: f64 = 0.03;

/// A structural metric with a fixed, versioned policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StructuralMetric {
    /// Wang et al. (2004), with a valid 11 by 11 Gaussian window.
    #[serde(rename = "ssim_wang2004_gaussian11_v1")]
    SsimWang2004Gaussian11V1,
}

impl StructuralMetric {
    /// The stable policy identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::SsimWang2004Gaussian11V1 => "ssim_wang2004_gaussian11_v1",
        }
    }

    /// The name for display.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SsimWang2004Gaussian11V1 => "SSIM (Wang 2004, Gaussian 11 × 11)",
        }
    }

    /// The minimum visible width and height of every present plane.
    #[must_use]
    pub const fn minimum_plane_side(self) -> u32 {
        match self {
            Self::SsimWang2004Gaussian11V1 => SSIM_WINDOW_SIDE,
        }
    }

    /// Checks the visible sizes of all present planes.
    #[must_use]
    pub fn supports(self, format: &PictureFormat) -> bool {
        let minimum = self.minimum_plane_side();
        format.plane_sizes()[..format.planes()]
            .iter()
            .all(|&(width, height)| width >= minimum && height >= minimum)
    }

    /// The policy for a particular native picture format.
    #[must_use]
    pub const fn policy(self, format: &PictureFormat) -> StructuralPolicy {
        match self {
            Self::SsimWang2004Gaussian11V1 => StructuralPolicy {
                id: self.id(),
                name: self.name(),
                implementation: "Splot Studio Gaussian SSIM v1",
                method: "https://doi.org/10.1109/TIP.2003.819861",
                reference: "https://github.com/utlive/ssim/blob/83e0b38babb10d444416f2596d65a29d12317453/ssim_index.m",
                window_side: SSIM_WINDOW_SIDE,
                sigma: SSIM_SIGMA,
                k1: SSIM_K1,
                k2: SSIM_K2,
                peak: format.peak(),
                sample_range: "Use visible native code values at 8 or 10 bits. Use the same peak, 2^bit_depth - 1, for full and limited range.",
                edges: "Use only windows entirely inside the visible plane. Apply no padding or rescaling.",
                covariance: "Use Gaussian-weighted population variance and covariance.",
                plane_aggregation: "Average the local SSIM scores over all valid windows with equal weight. Keep negative scores.",
                plane_weighting: "Weight the mean of the planes by the visible native sample count of each plane.",
                stream_aggregation: "Average the scores of the measured pairs with equal weight.",
            },
        }
    }
}

/// The parameters and aggregation rules of a structural metric.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StructuralPolicy {
    /// The stable policy identifier.
    pub id: &'static str,
    /// The display name.
    pub name: &'static str,
    /// The implementation and its version.
    pub implementation: &'static str,
    /// The primary method.
    pub method: &'static str,
    /// The reference implementation at a fixed revision.
    pub reference: &'static str,
    /// The window width and height in samples.
    pub window_side: u32,
    /// The Gaussian standard deviation in samples.
    pub sigma: f64,
    /// The luminance stability constant. The formula uses (k1 × peak)².
    pub k1: f64,
    /// The contrast stability constant. The formula uses (k2 × peak)².
    pub k2: f64,
    /// The maximum code value at the native bit depth.
    pub peak: u32,
    /// The code values and dynamic range.
    pub sample_range: &'static str,
    /// The border policy.
    pub edges: &'static str,
    /// The convention for window statistics.
    pub covariance: &'static str,
    /// How local scores form a plane score.
    pub plane_aggregation: &'static str,
    /// How plane scores form a picture score.
    pub plane_weighting: &'static str,
    /// How picture scores form an aggregate.
    pub stream_aggregation: &'static str,
}

/// A finite, unitless structural score in the interval [-1, 1].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct StructuralScore(f64);

// Construction rejects NaN, so equality is reflexive.
impl Eq for StructuralScore {}

impl StructuralScore {
    /// The unitless score.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

/// The value is not a finite structural score in the interval [-1, 1].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("A structural score must be finite and between -1 and 1.")]
pub struct StructuralScoreError;

impl TryFrom<f64> for StructuralScore {
    type Error = StructuralScoreError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if (-1.0..=1.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(StructuralScoreError)
        }
    }
}

impl From<StructuralScore> for f64 {
    fn from(score: StructuralScore) -> Self {
        score.value()
    }
}

/// The structural scores of one picture pair or a set of picture pairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuralScores {
    /// The policy that produced the scores.
    pub metric: StructuralMetric,
    /// Y, U and V. An absent plane has no score.
    pub planes: [Option<StructuralScore>; 3],
    /// The weighted mean for all present planes.
    pub all: StructuralScore,
}

impl StructuralScores {
    /// Combines the scores of the present planes.
    ///
    /// Returns `None` if a plane score is missing or unexpected.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // Each sample count is at most 2^32.
    pub fn from_planes(
        metric: StructuralMetric,
        planes: [Option<StructuralScore>; 3],
        format: &PictureFormat,
    ) -> Option<Self> {
        let mut weighted = 0.0;
        let mut samples = 0.0;
        for (score, count) in planes.into_iter().zip(format.plane_samples()) {
            match (score, count) {
                (Some(score), count) if count > 0 => {
                    weighted += score.value() * count as f64;
                    samples += count as f64;
                }
                (None, 0) => {}
                _ => return None,
            }
        }
        Some(Self {
            metric,
            planes,
            all: StructuralScore::try_from(weighted / samples).ok()?,
        })
    }

    /// Averages the scores of all the supplied rows.
    ///
    /// Returns `None` for an empty set or a row with an incompatible policy
    /// or set of planes. The caller supplies and labels the result scope.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // A measurement is limited to 2^20 pairs.
    pub fn of(
        metric: StructuralMetric,
        rows: &[MetricRow],
        format: &PictureFormat,
    ) -> Option<Self> {
        if rows.is_empty() {
            return None;
        }
        let mut sums = [0.0; 3];
        for row in rows {
            let scores = row.structural?;
            if !scores.valid_for(metric, format) {
                return None;
            }
            for (sum, score) in sums.iter_mut().zip(scores.planes) {
                if let Some(score) = score {
                    *sum += score.value();
                }
            }
        }
        let mut planes = [None; 3];
        for (plane, score) in planes[..format.planes()].iter_mut().zip(sums) {
            *plane = Some(StructuralScore::try_from(score / rows.len() as f64).ok()?);
        }
        Self::from_planes(metric, planes, format)
    }

    /// Checks the policy, plane layout and weighted score.
    #[must_use]
    pub fn valid_for(&self, metric: StructuralMetric, format: &PictureFormat) -> bool {
        self.metric == metric
            && Self::from_planes(metric, self.planes, format).is_some_and(|expected| {
                // JSON conversion may round the values by one unit in the last place.
                (self.all.value() - expected.all.value()).abs() <= 8.0 * f64::EPSILON
            })
    }
}
