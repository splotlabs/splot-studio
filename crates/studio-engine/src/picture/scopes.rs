// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Exact code values from a visible plane, before display conversion or scaling.

use studio_domain::preview::scopes::{MAX_COLUMNS, SignalScope};

use studio_domain::analysis::AnalysisFailure;
use studio_domain::preview::{SamplePlane, SampleRect};

use super::{Frame, Samples};
use crate::stream::MAX_DECODE_LUMA_SAMPLES;

#[cfg(test)]
mod tests;

fn add_row<T: Copy + Into<u16>>(scope: &mut SignalScope, row: &[T]) -> Result<(), AnalysisFailure> {
    for (&sample, [min, max]) in row.iter().zip(&mut scope.columns) {
        let code = sample.into();
        let count = scope
            .histogram
            .get_mut(usize::from(code))
            .ok_or(AnalysisFailure::Unsupported)?;
        *count += 1;
        *min = (*min).min(code);
        *max = (*max).max(code);
    }
    Ok(())
}
/// Measure every sample in a rectangle relative to the selected visible plane.
///
/// # Errors
/// Reject missing planes, invalid geometry, unsupported codes and excess work.
/// Cancellation discards the entire measurement.
pub fn measure(
    frame: &Frame<'_>,
    plane: SamplePlane,
    region: SampleRect,
    cancelled: &dyn Fn() -> bool,
) -> Result<SignalScope, AnalysisFailure> {
    use AnalysisFailure::{Cancelled, InvalidRequest, LimitReached, Unsupported};

    let plane = frame.plane(plane).ok_or(Unsupported)?;
    let (width, height) = plane.size();
    let right = region.x.checked_add(region.width).ok_or(InvalidRequest)? as usize;
    let bottom = region.y.checked_add(region.height).ok_or(InvalidRequest)? as usize;
    if region.width == 0 || region.height == 0 || right > width || bottom > height {
        return Err(InvalidRequest);
    }
    // At most 256 KiB of column extrema. The decoder's sample limit also
    // bounds the total in any bin, even for one flat field.
    if region.width > MAX_COLUMNS
        || u64::from(region.width) * u64::from(region.height) > MAX_DECODE_LUMA_SAMPLES
    {
        return Err(LimitReached);
    }
    if !matches!(frame.bit_depth, 8 | 10) {
        return Err(Unsupported);
    }
    let mut scope = SignalScope {
        hdr: None,
        histogram: vec![0; 1 << frame.bit_depth],
        columns: vec![[u16::MAX, 0]; region.width as usize],
    };
    for y in region.y as usize..bottom {
        if cancelled() {
            return Err(Cancelled);
        }
        let span = region.x as usize..right;
        match plane.row(y).ok_or(InvalidRequest)? {
            Samples::Narrow(row) => add_row(&mut scope, &row[span])?,
            Samples::Wide(row) => add_row(&mut scope, &row[span])?,
        }
    }
    Ok(scope)
}
