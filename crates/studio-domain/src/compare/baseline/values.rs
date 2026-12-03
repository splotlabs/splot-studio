// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use serde::{Deserialize, Serialize};

use super::BaselineError;
use crate::compare::metrics::{MetricRow, PictureFormat, Psnr, SampleError, Scores};

/// PSNR in a form that JSON can represent without a nonfinite number.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PsnrValue {
    /// The job did not measure any samples.
    Unavailable,
    /// The job measured samples and found zero error.
    Infinite,
    /// A finite value in decibels.
    Decibels {
        /// The PSNR in dB.
        decibels: f64,
    },
}

impl From<Psnr> for PsnrValue {
    fn from(psnr: Psnr) -> Self {
        match psnr {
            Psnr::Unavailable => Self::Unavailable,
            Psnr::Infinite => Self::Infinite,
            Psnr::Decibels(decibels) => Self::Decibels { decibels },
        }
    }
}

/// Aggregate native sample error and its derived metrics.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricValue {
    /// The exact count of native samples.
    #[serde(with = "sum")]
    pub samples: u128,
    /// The exact sum of squared differences.
    #[serde(with = "sum")]
    pub sse: u128,
    /// The mean squared error in squared code values.
    pub mse: Option<f64>,
    /// Peak signal-to-noise ratio from the same error.
    pub psnr: PsnrValue,
}

impl MetricValue {
    fn of(error: SampleError, peak: u32) -> Self {
        Self {
            samples: error.samples,
            sse: error.sse,
            mse: error.mse(),
            psnr: error.psnr(peak).into(),
        }
    }

    fn valid(self, expected_samples: u128, peak: u32) -> bool {
        if self.samples != expected_samples || self.sse > self.samples * u128::from(peak).pow(2) {
            return false;
        }
        let expected = Self::of(
            SampleError {
                samples: self.samples,
                sse: self.sse,
            },
            peak,
        );
        let mse_matches = match (self.mse, expected.mse) {
            (Some(actual), Some(expected)) => close(actual, expected),
            (None, None) => true,
            _ => false,
        };
        let psnr_matches = match (self.psnr, expected.psnr) {
            (
                PsnrValue::Decibels { decibels: actual },
                PsnrValue::Decibels { decibels: expected },
            ) => close(actual, expected),
            (actual, expected) => actual == expected,
        };
        mse_matches && psnr_matches
    }
}

// Decimal JSON parsing and the target math library may round values differently.
fn close(actual: f64, expected: f64) -> bool {
    actual.is_finite() && (actual - expected).abs() <= 4.0 * f64::EPSILON * expected.abs()
}

/// Scores for each available plane and for all native samples together.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementScores {
    /// Luma.
    pub y: MetricValue,
    /// First chroma plane, when present.
    pub u: Option<MetricValue>,
    /// Second chroma plane, when present.
    pub v: Option<MetricValue>,
    /// All samples with equal weight.
    pub all: MetricValue,
}

impl MeasurementScores {
    pub(super) fn of(rows: &[MetricRow], format: &PictureFormat) -> Self {
        let scores = Scores::of(rows, format);
        let peak = format.peak();
        let [y, u, v] = scores.planes.map(|error| MetricValue::of(error, peak));
        Self {
            y,
            u: (format.planes() == 3).then_some(u),
            v: (format.planes() == 3).then_some(v),
            all: MetricValue::of(scores.all, peak),
        }
    }

    pub(super) fn validate(
        &self,
        measured: u64,
        format: &PictureFormat,
    ) -> Result<(), BaselineError> {
        let plane_samples = format
            .plane_samples()
            .map(|samples| u128::from(samples) * u128::from(measured));
        let peak = format.peak();
        let mut sse = 0;
        for (value, samples) in [Some(self.y), self.u, self.v]
            .into_iter()
            .zip(plane_samples)
        {
            match value {
                Some(value) if value.valid(samples, peak) => sse += value.sse,
                None if samples == 0 => {}
                _ => return Err(BaselineError::Scores),
            }
        }
        if self.u.is_some() != (format.planes() == 3)
            || self.v.is_some() != (format.planes() == 3)
            || self.all.sse != sse
            || !self.all.valid(plane_samples.into_iter().sum(), peak)
        {
            return Err(BaselineError::Scores);
        }
        Ok(())
    }

    pub(super) fn same_error(&self, other: &Self) -> bool {
        self.y.sse == other.y.sse
            && self.u.map(|value| value.sse) == other.u.map(|value| value.sse)
            && self.v.map(|value| value.sse) == other.v.map(|value| value.sse)
    }
}

pub(super) mod sum {
    use serde::{Deserialize, Deserializer, Serializer, de};

    // JSON clients that use binary64 numbers cannot preserve larger integers.
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

    pub(in super::super) fn serialize<S: Serializer>(
        value: &u128,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match u64::try_from(*value) {
            Ok(value) if value <= MAX_SAFE_INTEGER => serializer.serialize_u64(value),
            _ => serializer.serialize_str(&value.to_string()),
        }
    }

    pub(in super::super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<u128, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Integer {
            Number(u64),
            Decimal(String),
        }
        match Integer::deserialize(deserializer)? {
            Integer::Number(value) if value <= MAX_SAFE_INTEGER => Ok(u128::from(value)),
            Integer::Decimal(value)
                if !value.starts_with('0') && value.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                value.parse().map_err(de::Error::custom)
            }
            _ => Err(de::Error::custom(
                "The value must be an exact unsigned integer.",
            )),
        }
    }
}
