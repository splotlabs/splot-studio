// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Map the integrated Hermite curves to the plot's log-rate and PSNR axes.

use std::fmt::Write as _;

use studio_domain::compare::rd::{Comparison, Knot};

use studio_ui::{CurvePlot, CurveRow};

struct Axes {
    left: f64,
    right: f64,
    bottom: f64,
    top: f64,
}

impl Axes {
    fn x(&self, log_rate: f64) -> f64 {
        (log_rate - self.left) / (self.right - self.left)
    }

    fn y(&self, db: f64) -> f64 {
        (self.top - db) / (self.top - self.bottom)
    }

    fn path(&self, curve: &[Knot]) -> String {
        let mut path = String::new();
        for (i, pair) in curve.windows(2).enumerate() {
            let (a, b) = (pair[0], pair[1]);
            let third = (b.db - a.db) / 3.0;
            let x = |v| self.x(v) * 1000.0;
            let y = |v| self.y(v) * 1000.0;
            if i == 0 {
                let _ = write!(path, "M {:.4} {:.4}", x(a.log_rate), y(a.db));
            }
            // Cubic Bézier controls follow the endpoint derivatives of
            // the same segment that the numerical comparison integrated.
            let _ = write!(
                path,
                " C {:.4} {:.4} {:.4} {:.4} {:.4} {:.4}",
                x(a.log_rate + third * a.slope),
                y(a.db + third),
                x(b.log_rate - third * b.slope),
                y(b.db - third),
                x(b.log_rate),
                y(b.db)
            );
        }
        path
    }
}

#[allow(clippy::cast_possible_truncation)] // Slint positions are bounded fractions.
pub(super) fn draw(comparison: &Comparison<'_>, rows: &mut [CurveRow]) -> CurvePlot {
    let a = &comparison.anchor_curve;
    let b = &comparison.test_curve;
    let axes = Axes {
        left: a[0].log_rate.min(b[0].log_rate),
        right: a[3].log_rate.max(b[3].log_rate),
        bottom: a[0].db.min(b[0].db),
        top: a[3].db.max(b[3].db),
    };
    for (row, point) in rows
        .iter_mut()
        .zip(comparison.anchor.iter().chain(&comparison.test))
    {
        if let (Ok(db), Ok(rate)) = (point.quality(), point.bits_per_second()) {
            row.x_share = axes.x(rate.ln()) as f32;
            row.y_share = axes.y(db) as f32;
        }
    }
    CurvePlot {
        anchor: axes.path(a).into(),
        test: axes.path(b).into(),
        left: format!("{:.1}", axes.left.exp()).into(),
        right: format!("{:.1}", axes.right.exp()).into(),
        top: format!("{:.2}", axes.top).into(),
        bottom: format!("{:.2}", axes.bottom).into(),
        band_start: axes.y(comparison.interval.high) as f32,
        band_end: axes.y(comparison.interval.low) as f32,
    }
}
