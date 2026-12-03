// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Structural quality measures on native sample planes.

mod multiscale;

pub(super) use multiscale::MsSsim;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MAX_PICTURE_SIDE, SSIM_K1, SSIM_K2, SSIM_SIGMA, SSIM_WINDOW_SIDE,
};

use super::{Refusal, cancelled_read};
use crate::picture::Plane;

const WINDOW: usize = SSIM_WINDOW_SIDE as usize;
const HALO: usize = WINDOW - 1;
const TILE_WIDTH: usize = 128;

/// The mean SSIM of the full Gaussian windows in two native planes.
pub(super) fn ssim(
    a: &Plane<'_>,
    b: &Plane<'_>,
    bit_depth: u8,
    cancelled: &dyn Fn() -> bool,
) -> Result<f64, Refusal> {
    if a.size() != b.size() {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "The SSIM planes must have the same size.",
        ));
    }
    local_means(
        a.size(),
        bit_depth,
        |x, y| Some((f64::from(a.sample(x, y)?), f64::from(b.sample(x, y)?))),
        cancelled,
    )
    .map(|(ssim, _)| ssim)
}

// Filter the five raw moments in two passes. Keep only the horizontal
// results needed for the next vertical window, for one tile at a time.
fn local_means(
    (width, height): (usize, usize),
    bit_depth: u8,
    sample: impl Fn(u32, u32) -> Option<(f64, f64)>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(f64, f64), Refusal> {
    let unsupported = |message| Refusal::new(AnalysisFailure::Unsupported, message);
    let allowed = WINDOW..=MAX_PICTURE_SIDE as usize;
    if !allowed.contains(&width) || !allowed.contains(&height) {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            format!("SSIM requires {WINDOW} to {MAX_PICTURE_SIDE} rows and columns per plane."),
        ));
    }
    let peak = match bit_depth {
        8 => 255.0,
        10 => 1023.0,
        _ => return Err(unsupported("SSIM requires 8-bit or 10-bit samples.")),
    };
    let range = 0.0..=peak;
    let c1 = (SSIM_K1 * peak).powi(2);
    let c2 = (SSIM_K2 * peak).powi(2);
    let kernel = gaussian();
    let valid_width = width - HALO;
    let tile_width = TILE_WIDTH.min(valid_width);
    let mut row = vec![Moments::default(); tile_width + HALO];
    let mut ring = vec![Moments::default(); WINDOW * tile_width];
    let (mut sum_ssim, mut sum_cs) = (0.0, 0.0);

    for start in (0..valid_width).step_by(tile_width) {
        let span = tile_width.min(valid_width - start);
        for y in 0..height {
            if cancelled() {
                return Err(cancelled_read());
            }
            for (x, cell) in row[..span + HALO].iter_mut().enumerate() {
                #[allow(clippy::cast_possible_truncation)] // Both coordinates fit MAX_PICTURE_SIDE.
                let Some((a, b)) = sample((start + x) as u32, y as u32) else {
                    return Err(unsupported("An SSIM plane has missing samples."));
                };
                if !range.contains(&a) || !range.contains(&b) {
                    return Err(unsupported(
                        "An SSIM sample is outside its bit-depth range.",
                    ));
                }
                *cell = Moments([a, b, a * a, b * b, a * b]);
            }
            let slot = (y % WINDOW) * tile_width;
            for (x, window) in row[..span + HALO].windows(WINDOW).enumerate() {
                ring[slot + x] = Moments::weighted(window.iter().copied(), &kernel);
            }
            if y >= HALO {
                let (mut row_ssim, mut row_cs) = (0.0, 0.0);
                for x in 0..span {
                    let column = (0..WINDOW).map(|k| ring[((y + 1 + k) % WINDOW) * tile_width + x]);
                    let (ssim, cs) = Moments::weighted(column, &kernel).ssim_terms(c1, c2);
                    row_ssim += ssim;
                    row_cs += cs;
                }
                sum_ssim += row_ssim;
                sum_cs += row_cs;
            }
        }
    }

    if cancelled() {
        return Err(cancelled_read());
    }
    // Both factors fit u32. Convert before the product to support 32-bit usize.
    #[allow(clippy::cast_possible_truncation)]
    let windows = f64::from(valid_width as u32) * f64::from((height - HALO) as u32);
    let (mean_ssim, mean_cs) = (sum_ssim / windows, sum_cs / windows);
    if !mean_ssim.is_finite() || !mean_cs.is_finite() {
        return Err(unsupported(
            "The SSIM calculation returned a nonfinite value.",
        ));
    }
    // Limit only the floating-point error at the ends of the signed range.
    Ok((mean_ssim.clamp(-1.0, 1.0), mean_cs.clamp(-1.0, 1.0)))
}

fn gaussian() -> [f64; WINDOW] {
    let mut kernel = [0.0; WINDOW];
    let center = f64::from(SSIM_WINDOW_SIDE / 2);
    for (x, weight) in (0..SSIM_WINDOW_SIDE).zip(&mut kernel) {
        *weight = (-(f64::from(x) - center).powi(2) / (2.0 * SSIM_SIGMA.powi(2))).exp();
    }
    let total: f64 = kernel.iter().sum();
    kernel.map(|weight| weight / total)
}

#[derive(Clone, Copy, Default)]
struct Moments([f64; 5]);

impl Moments {
    fn weighted(samples: impl Iterator<Item = Self>, weights: &[f64; WINDOW]) -> Self {
        let mut moments = Self::default();
        for (sample, weight) in samples.zip(weights) {
            for (sum, value) in moments.0.iter_mut().zip(sample.0) {
                *sum += weight * value;
            }
        }
        moments
    }

    fn ssim_terms(self, c1: f64, c2: f64) -> (f64, f64) {
        let [a, b, aa, bb, ab] = self.0;
        let (var_a, var_b, covariance) = (aa - a * a, bb - b * b, ab - a * b);
        let luminance = (2.0 * (a * b) + c1) / (a * a + b * b + c1);
        let contrast_structure = (2.0 * covariance + c2) / (var_a + var_b + c2);
        (luminance * contrast_structure, contrast_structure)
    }
}

#[cfg(test)]
mod tests;
