// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c19-native-scopes. The fixed arrays below are the original input samples.
//! Neither a codec nor a display transform supplies the expected values.

use std::cell::Cell;

use super::*;
use crate::picture::Plane;

const fn rect(width: u32, height: u32) -> SampleRect {
    SampleRect {
        x: 0,
        y: 0,
        width,
        height,
    }
}

#[test]
fn ramps_keep_every_code_and_both_range_endpoints() -> Result<(), AnalysisFailure> {
    for (depth, last, nominal, outside) in [
        (8, 255_u16, 16..=235, [16, 20]),
        (10, 1023, 64..=940, [64, 83]),
    ] {
        let samples: Vec<_> = (0..=last).chain((0..=last).rev()).collect();
        let width = usize::from(last) + 1;
        let frame = Frame {
            luma: Plane::packed(&samples, width, 2).ok_or(AnalysisFailure::InvalidRequest)?,
            chroma: None,
            bit_depth: depth,
        };
        let scope = measure(
            &frame,
            SamplePlane::Y,
            rect(u32::from(last) + 1, 2),
            &|| false,
        )?;
        assert_eq!(scope.histogram, vec![2; width]);
        assert_eq!(scope.columns.len(), width);
        assert_eq!(scope.columns[0], [0, last]);
        assert_eq!(scope.columns[width / 2], [last / 2, last / 2 + 1]);
        assert_eq!(scope.columns[width - 1], [0, last]);
        assert_eq!(scope.outside(nominal), Some(outside.map(|n| n * 2)));
        assert_eq!(scope.outside(0..=last), Some([0, 0]));
        assert_eq!(scope.outside(0..=last + 1), None);
    }
    Ok(())
}

#[test]
fn odd_chroma_edges_exclude_stride_padding_and_keep_isolated_peaks() -> Result<(), AnalysisFailure>
{
    // Visible 5 by 3 luma and 3 by 2 chroma. The two 255 columns are padding.
    let cb = [255, 15, 16, 241, 255, 255, 16, 240, 16, 255];
    let chroma =
        Plane::new(Samples::Narrow(&cb), 1, 5, 3, 2).ok_or(AnalysisFailure::InvalidRequest)?;
    let frame = Frame {
        luma: Plane::packed(&[128; 15], 5, 3).ok_or(AnalysisFailure::InvalidRequest)?,
        chroma: Some([chroma; 2]),
        bit_depth: 8,
    };
    let flat = measure(&frame, SamplePlane::Y, rect(5, 3), &|| false)?;
    assert_eq!(flat.histogram[128], 15);
    assert_eq!(flat.columns, [[128, 128]; 5]);
    let scope = measure(&frame, SamplePlane::U, rect(3, 2), &|| false)?;
    let mut expected = vec![0; 256];
    expected[15] = 1;
    expected[16] = 3;
    expected[240] = 1;
    expected[241] = 1;
    assert_eq!(scope.histogram, expected);
    assert_eq!(scope.columns, [[15, 16], [16, 240], [16, 241]]);
    assert_eq!(scope.outside(16..=240), Some([1, 1]));
    let region = SampleRect {
        x: 1,
        y: 1,
        ..rect(2, 1)
    };
    let crop = measure(&frame, SamplePlane::V, region, &|| false)?;
    assert_eq!(crop.columns, [[240, 240], [16, 16]]);
    assert_eq!(crop.outside(16..=240), Some([0, 0]));
    Ok(())
}

#[test]
fn refusals_cannot_return_partial_counts() -> Result<(), AnalysisFailure> {
    use AnalysisFailure::{Cancelled, InvalidRequest, LimitReached, Unsupported};
    let frame = Frame {
        luma: Plane::packed(&[0, 1, 2, 1024], 2, 2).ok_or(InvalidRequest)?,
        chroma: None,
        bit_depth: 10,
    };
    let all = rect(2, 2);
    let stop = Cell::new(false);
    assert_eq!(
        measure(&frame, SamplePlane::Y, all, &|| stop.replace(true)),
        Err(Cancelled)
    );
    assert_eq!(
        measure(&frame, SamplePlane::Y, all, &|| false),
        Err(Unsupported)
    );
    assert_eq!(
        measure(&frame, SamplePlane::U, all, &|| false),
        Err(Unsupported)
    );
    for region in [
        rect(0, 2),
        rect(2, 0),
        rect(2, 3),
        SampleRect { x: u32::MAX, ..all },
    ] {
        assert_eq!(
            measure(&frame, SamplePlane::Y, region, &|| false),
            Err(InvalidRequest)
        );
    }
    let row = vec![0; 65_537];
    let wide = Frame {
        luma: Plane::packed(&row, row.len(), 1).ok_or(InvalidRequest)?,
        ..frame
    };
    assert_eq!(
        measure(&wide, SamplePlane::Y, rect(65_537, 1), &|| false),
        Err(LimitReached)
    );
    Ok(())
}
