// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{MS_SSIM_WEIGHTS, StructuralMetric};

use super::local_means;
use crate::inspect::document::Refusal;
use crate::picture::Plane;

const SCALES: usize = MS_SSIM_WEIGHTS.len();
const BOX_BUDGET_BYTES: usize = 128 << 20;
type SamplePair = [u32; 2];

/// Scratch for one plane pair at a time across a measurement.
///
/// The first downsampled level needs the largest buffer. Coarser levels
/// compact it in place. The sums preserve fractional code values exactly:
/// at the last scale each sum is at most 256 × 1023.
#[derive(Default)]
pub(in super::super) struct MsSsim {
    box_sums: Vec<SamplePair>,
}

impl MsSsim {
    /// Measure five scales in native code-value units.
    pub(in super::super) fn compute(
        &mut self,
        a: &Plane<'_>,
        b: &Plane<'_>,
        bit_depth: u8,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<f64, Refusal> {
        pool(self.terms(a, b, bit_depth, cancelled)?)
    }

    fn terms(
        &mut self,
        a: &Plane<'_>,
        b: &Plane<'_>,
        bit_depth: u8,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<[f64; SCALES], Refusal> {
        let size = a.size();
        if size != b.size() {
            return Err(Refusal::new(
                AnalysisFailure::InvalidRequest,
                "MS-SSIM requires matching plane sizes.",
            ));
        }
        let minimum = StructuralMetric::MsSsimWang2003Gaussian11V1.minimum_plane_side();
        let (width, height) = size;
        if width < minimum as usize || height < minimum as usize {
            return Err(Refusal::new(
                AnalysisFailure::Unsupported,
                format!("MS-SSIM requires each plane to be at least {minimum} × {minimum}."),
            ));
        }
        let buffer_length = box_buffer_length(width, height)?;
        let mut terms = [0.0; SCALES];
        let (_, cs) = local_means(
            size,
            bit_depth,
            |x, y| Some((f64::from(a.sample(x, y)?), f64::from(b.sample(x, y)?))),
            cancelled,
        )?;
        terms[0] = cs;
        self.load_box_sums(a, b, buffer_length, cancelled)?;

        let (mut width, mut height) = (width / 2, height / 2);
        let mut area = 4;
        for (index, term) in terms.iter_mut().enumerate().skip(1) {
            let code_per_sum = 1.0 / f64::from(area);
            let (ssim, cs) = local_means(
                (width, height),
                bit_depth,
                |x, y| {
                    let [a, b] = *self.box_sums.get(y as usize * width + x as usize)?;
                    Some((f64::from(a) * code_per_sum, f64::from(b) * code_per_sum))
                },
                cancelled,
            )?;
            if index == SCALES - 1 {
                *term = ssim;
            } else {
                *term = cs;
                self.compact_box_sums(width, height, cancelled)?;
                width /= 2;
                height /= 2;
                area *= 4;
            }
        }
        Ok(terms)
    }

    fn load_box_sums(
        &mut self,
        a: &Plane<'_>,
        b: &Plane<'_>,
        buffer_length: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Refusal> {
        self.box_sums.clear();
        self.box_sums
            .try_reserve_exact(buffer_length)
            .map_err(|_| box_limit())?;
        let (width, height) = a.size();
        let width = u32::try_from(width).map_err(|_| box_limit())?;
        let height = u32::try_from(height).map_err(|_| box_limit())?;
        let read = |x, y| {
            a.sample(x, y)
                .zip(b.sample(x, y))
                .map(|(a, b)| [u32::from(a), u32::from(b)])
                .ok_or_else(|| {
                    Refusal::new(
                        AnalysisFailure::InvalidRequest,
                        "Cannot read an MS-SSIM sample.",
                    )
                })
        };
        // Use complete 2 × 2 cells. The trailing sample of an odd side stays
        // in the first scale only.
        for y in (0..height - 1).step_by(2) {
            check_cancelled(cancelled)?;
            for x in (0..width - 1).step_by(2) {
                self.box_sums.push(box_sum([
                    read(x, y)?,
                    read(x + 1, y)?,
                    read(x, y + 1)?,
                    read(x + 1, y + 1)?,
                ]));
            }
        }
        Ok(())
    }

    fn compact_box_sums(
        &mut self,
        width: usize,
        height: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Refusal> {
        let mut write = 0;
        // Each destination index precedes the source indices of later cells.
        for y in (0..height - 1).step_by(2) {
            check_cancelled(cancelled)?;
            for x in (0..width - 1).step_by(2) {
                let top = y * width + x;
                let bottom = top + width;
                self.box_sums[write] = box_sum([
                    self.box_sums[top],
                    self.box_sums[top + 1],
                    self.box_sums[bottom],
                    self.box_sums[bottom + 1],
                ]);
                write += 1;
            }
        }
        self.box_sums.truncate(write);
        Ok(())
    }
}

fn box_sum(samples: [SamplePair; 4]) -> SamplePair {
    let [a, b, c, d] = samples;
    [a[0] + b[0] + c[0] + d[0], a[1] + b[1] + c[1] + d[1]]
}

fn box_buffer_length(width: usize, height: usize) -> Result<usize, Refusal> {
    (width / 2)
        .checked_mul(height / 2)
        .filter(|&len| len <= BOX_BUDGET_BYTES / size_of::<SamplePair>())
        .ok_or_else(box_limit)
}

fn box_limit() -> Refusal {
    Refusal::new(
        AnalysisFailure::LimitReached,
        "Cannot allocate the MS-SSIM pyramid within its 128 MiB buffer limit.",
    )
}

fn check_cancelled(cancelled: &dyn Fn() -> bool) -> Result<(), Refusal> {
    if cancelled() {
        return Err(super::super::cancelled_read());
    }
    Ok(())
}

fn pool(terms: [f64; SCALES]) -> Result<f64, Refusal> {
    if terms.iter().any(|term| !term.is_finite()) {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "An MS-SSIM scale produced a nonfinite value.",
        ));
    }
    // Fractional powers require nonnegative inputs. Apply the floor after
    // spatial pooling so negative local components can affect each mean.
    Ok(terms
        .into_iter()
        .zip(MS_SSIM_WEIGHTS)
        .map(|(term, weight)| term.max(0.0).powf(weight))
        .product())
}

#[cfg(test)]
mod tests;
