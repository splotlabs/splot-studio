// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Monotone cubic Hermite interpolation in quality and log rate.

use super::{Interval, POINTS, Refusal};

/// A measured point and the derivative of the fitted PCHIP curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Knot {
    /// Native PSNR in decibels.
    pub db: f64,
    /// Natural logarithm of bits per second.
    pub log_rate: f64,
    /// Change in log rate per dB at this point.
    pub slope: f64,
}

pub(super) struct Curve(pub(super) [Knot; POINTS]);

impl Curve {
    pub(super) fn fit(samples: [(f64, f64); POINTS]) -> Result<Self, Refusal> {
        for (db, rate) in samples {
            if !db.is_finite() || db < 0.0 {
                return Err(Refusal::Quality);
            }
            if !rate.is_finite() || rate <= 0.0 {
                return Err(Refusal::Rate);
            }
        }
        let mut knots = samples.map(|(db, rate)| Knot {
            db,
            log_rate: rate.ln(),
            slope: 0.0,
        });
        knots.sort_by(|a, b| a.db.total_cmp(&b.db));
        let mut widths = [0.0; POINTS - 1];
        let mut slopes = [0.0; POINTS - 1];
        for (i, pair) in knots.windows(2).enumerate() {
            let width = pair[1].db - pair[0].db;
            let rise = pair[1].log_rate - pair[0].log_rate;
            if width == 0.0 || rise == 0.0 {
                return Err(Refusal::Duplicate);
            }
            if rise < 0.0 {
                return Err(Refusal::Nonmonotone);
            }
            widths[i] = width;
            slopes[i] = rise / width;
        }

        // All secants are positive. The interior derivative is the
        // Fritsch–Butland weighted harmonic mean of the adjacent secants.
        for i in 1..POINTS - 1 {
            let left = 2.0 * widths[i] + widths[i - 1];
            let right = widths[i] + 2.0 * widths[i - 1];
            knots[i].slope = (left + right) / (left / slopes[i - 1] + right / slopes[i]);
        }
        knots[0].slope = endpoint(widths[0], widths[1], slopes[0], slopes[1]);
        knots[POINTS - 1].slope = endpoint(widths[2], widths[1], slopes[2], slopes[1]);
        if !slopes.into_iter().all(f64::is_finite) || knots.iter().any(|k| !k.slope.is_finite()) {
            return Err(Refusal::Precision);
        }
        Ok(Self(knots))
    }

    pub(super) fn overlap(&self, other: &Self) -> Result<Interval, Refusal> {
        let span = |curve: &Self| curve.0[POINTS - 1].db - curve.0[0].db;
        let low = self.0[0].db.max(other.0[0].db);
        let high = self.0[POINTS - 1].db.min(other.0[POINTS - 1].db);
        if high <= low {
            return Err(Refusal::NoOverlap);
        }
        if high - low < 0.5 * span(self).max(span(other)) {
            return Err(Refusal::NarrowOverlap);
        }
        Ok(Interval { low, high })
    }

    pub(super) fn mean(&self, interval: Interval) -> f64 {
        let mut area = 0.0;
        for pair in self.0.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let low = interval.low.max(a.db);
            let high = interval.high.min(b.db);
            if high > low {
                // Simpson's rule is exact on each clipped cubic segment.
                let middle = low + (high - low) * 0.5;
                area += (high - low)
                    * (value(a, b, low) + 4.0 * value(a, b, middle) + value(a, b, high))
                    / 6.0;
            }
        }
        area / (interval.high - interval.low)
    }
}

// One-sided derivative of the quadratic through the nearest three knots.
// Positive adjacent secants make the upper three-secant limit redundant.
fn endpoint(a: f64, b: f64, p: f64, q: f64) -> f64 {
    (((2.0 * a + b) * p - a * q) / (a + b)).max(0.0)
}

fn value(a: Knot, b: Knot, db: f64) -> f64 {
    let width = b.db - a.db;
    let t = (db - a.db) / width;
    let u = 1.0 - t;
    a.log_rate * (1.0 + 2.0 * t) * u * u
        + b.log_rate * (1.0 + 2.0 * u) * t * t
        + width * t * u * (u * a.slope - t * b.slope)
}
