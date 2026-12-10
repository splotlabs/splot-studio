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

/// The published scale weights, from the finest scale to the coarsest.
pub const MS_SSIM_WEIGHTS: [f64; 5] = [0.0448, 0.2856, 0.3001, 0.2363, 0.1333];

/// A structural metric with a fixed, versioned policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StructuralMetric {
    /// Wang et al. (2004), with a valid 11 by 11 Gaussian window.
    #[serde(rename = "ssim_wang2004_gaussian11_v1")]
    SsimWang2004Gaussian11V1,
    /// Five scales with the Wang et al. (2003) weights and valid Gaussian windows.
    #[serde(rename = "ms_ssim_wang2003_gaussian11_v1")]
    MsSsimWang2003Gaussian11V1,
}

impl StructuralMetric {
    /// The stable policy identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::SsimWang2004Gaussian11V1 => "ssim_wang2004_gaussian11_v1",
            Self::MsSsimWang2003Gaussian11V1 => "ms_ssim_wang2003_gaussian11_v1",
        }
    }

    /// The name for display.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::SsimWang2004Gaussian11V1 => "SSIM (Wang 2004, Gaussian 11 × 11)",
            Self::MsSsimWang2003Gaussian11V1 => "MS-SSIM (Wang 2003, Gaussian 11 × 11)",
        }
    }

    /// The minimum visible width and height of every present plane.
    #[must_use]
    pub const fn minimum_plane_side(self) -> u32 {
        match self {
            Self::SsimWang2004Gaussian11V1 => SSIM_WINDOW_SIDE,
            Self::MsSsimWang2003Gaussian11V1 => SSIM_WINDOW_SIDE << (MS_SSIM_WEIGHTS.len() - 1),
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

    const fn accepts_score(self, score: StructuralScore) -> bool {
        match self {
            Self::SsimWang2004Gaussian11V1 => true,
            Self::MsSsimWang2003Gaussian11V1 => score.value() >= 0.0,
        }
    }

    /// The policy for a particular native picture format.
    #[must_use]
    pub const fn policy(self, format: &PictureFormat) -> StructuralPolicy {
        let ssim = StructuralPolicy {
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
            multiscale: None,
        };
        match self {
            Self::SsimWang2004Gaussian11V1 => ssim,
            Self::MsSsimWang2003Gaussian11V1 => StructuralPolicy {
                implementation: "Splot Studio five-scale Gaussian MS-SSIM v1",
                method: "https://doi.org/10.1109/ACSSC.2003.1292216",
                reference: "c03-ms-ssim-v1, reference.py SHA-256 03425f9b7036aa1323bda68b6f86f1dc271af68fabf72f069f0c86a7c838de03",
                edges: "Use only windows entirely inside the visible plane at each scale. Apply no padding.",
                covariance: "Normalize the Gaussian window weights to sum to one. Use the weighted population variance and covariance.",
                plane_aggregation: "Reject any nonfinite pooled term. Raise each pooled term to its scale weight. Multiply the five results.",
                multiscale: Some(MultiscalePolicy {
                    scale_count: MS_SSIM_WEIGHTS.len(),
                    weights: MS_SSIM_WEIGHTS,
                    minimum_plane_side: self.minimum_plane_side(),
                    downsampling: "Average each nonoverlapping 2 by 2 block with equal weights. Keep fractional averages. Discard the last row or column when its dimension is odd.",
                    scale_components: "Average the local contrast-structure terms with equal weights at scales 1 to 4. Average the local SSIM scores with equal weights at scale 5.",
                    negative_terms: "Limit each pooled term to [-1, 1] to correct floating-point roundoff. Replace each negative term with zero before applying its exponent.",
                }),
                ..ssim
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
    /// The pyramid policy, when the metric uses more than one scale.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multiscale: Option<MultiscalePolicy>,
}

/// The scale parameters and rules for a fixed multiscale metric.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MultiscalePolicy {
    /// The number of scales.
    pub scale_count: usize,
    /// The weights of each scale, from the finest scale to the coarsest.
    pub weights: [f64; 5],
    /// The minimum visible width and height in samples for each present plane.
    pub minimum_plane_side: u32,
    /// How one scale is made from the preceding scale.
    pub downsampling: &'static str,
    /// The local terms and their pooling rule at each scale.
    pub scale_components: &'static str,
    /// How the product handles negative pooled terms.
    pub negative_terms: &'static str,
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
    /// Returns `None` if a plane score is missing, unexpected or out of range.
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
                (Some(score), count) if count > 0 && metric.accepts_score(score) => {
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
            && metric.accepts_score(self.all)
            && Self::from_planes(metric, self.planes, format).is_some_and(|expected| {
                // JSON conversion may round the values by one unit in the last place.
                (self.all.value() - expected.all.value()).abs() <= 8.0 * f64::EPSILON
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::ChromaLayout;

    #[test]
    fn ms_ssim_requires_five_scales_in_each_plane() {
        let metric = StructuralMetric::MsSsimWang2003Gaussian11V1;
        let format = PictureFormat {
            width: 351,
            height: 351,
            bit_depth: 10,
            chroma: ChromaLayout::Yuv420,
        };
        assert!(metric.supports(&format));
        assert!(!metric.supports(&PictureFormat {
            width: 350,
            ..format
        }));
        assert!(!metric.supports(&PictureFormat {
            height: 350,
            ..format
        }));
    }

    #[test]
    fn ms_ssim_rejects_negative_results_and_ssim_rows() -> Result<(), Box<dyn std::error::Error>> {
        let ms_ssim = StructuralMetric::MsSsimWang2003Gaussian11V1;
        let ssim = StructuralMetric::SsimWang2004Gaussian11V1;
        let format = PictureFormat {
            width: 176,
            height: 176,
            bit_depth: 8,
            chroma: ChromaLayout::Monochrome,
        };
        let negative = StructuralScore::try_from(-0.2)?;
        let plane_scores = [Some(negative), None, None];
        let ssim_scores = StructuralScores::from_planes(ssim, plane_scores, &format)
            .ok_or("SSIM refused a negative score.")?;
        assert!(StructuralScores::from_planes(ms_ssim, plane_scores, &format).is_none());
        let mut row = MetricRow {
            a: 0,
            b: 0,
            sse: [0; 3],
            structural: Some(ssim_scores),
            vmaf: None,
        };
        assert!(StructuralScores::of(ms_ssim, &[row], &format).is_none());
        row.structural = Some(StructuralScores {
            metric: ms_ssim,
            ..ssim_scores
        });
        assert!(StructuralScores::of(ms_ssim, &[row], &format).is_none());
        Ok(())
    }
}
