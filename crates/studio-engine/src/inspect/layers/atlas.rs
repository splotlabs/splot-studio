// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Atlas declarations from AV2 §§ 5.9 and 6.9. Only a decoder output
//! can establish which layout and LCR actually apply to a picture.

use splot_core::headers::atlas_segment::{AtlasModeInfo, AtlasSegment};
use studio_domain::blocks::BlockRect;
use studio_domain::layers::{AtlasGeometry, LayerFact};

pub(super) fn declarations(layout: &AtlasSegment) -> Vec<LayerFact> {
    let id = layout.atlas_segment_id;
    let geometry = match &layout.mode_info {
        AtlasModeInfo::Enhanced(info) => AtlasGeometry::Enhanced {
            columns: info.region.num_region_columns_minus_1 + 1,
            rows: info.region.num_region_rows_minus_1 + 1,
        },
        AtlasModeInfo::Single(info) => AtlasGeometry::Single {
            width: u64::from(info.nominal_width_minus_1) + 1,
            height: u64::from(info.nominal_height_minus_1) + 1,
        },
        AtlasModeInfo::Basic(info) => AtlasGeometry::Basic {
            width: info.width,
            height: info.height,
        },
        AtlasModeInfo::Multistream(info) | AtlasModeInfo::MultistreamAlpha(info) => {
            AtlasGeometry::Multistream {
                width: info.width,
                height: info.height,
                alpha: matches!(layout.mode_info, AtlasModeInfo::MultistreamAlpha(_)),
            }
        }
        _ => return vec![LayerFact::InvalidAtlas],
    };
    let mut rows = vec![LayerFact::Atlas {
        id,
        geometry,
        segments: layout.num_segments,
    }];
    for (index, &label) in (0_u32..).zip(&layout.label.segment_ids) {
        let (stream, x, y, width, height, alpha) = match &layout.mode_info {
            AtlasModeInfo::Basic(info) => {
                let Some(s) = info.segments.get(index as usize) else {
                    return vec![LayerFact::InvalidAtlas];
                };
                (
                    s.input_stream_id,
                    s.top_left_pos_x,
                    s.top_left_pos_y,
                    s.width,
                    s.height,
                    false,
                )
            }
            AtlasModeInfo::Multistream(info) | AtlasModeInfo::MultistreamAlpha(info) => {
                let Some(s) = info.segments.get(index as usize) else {
                    return vec![LayerFact::InvalidAtlas];
                };
                (
                    Some(s.input_stream_id),
                    s.top_left_pos_x,
                    s.top_left_pos_y,
                    s.width,
                    s.height,
                    s.alpha_segment_flag,
                )
            }
            _ => break,
        };
        rows.push(LayerFact::AtlasRegion {
            id,
            index,
            label,
            stream,
            area: BlockRect {
                x,
                y,
                width,
                height,
            },
            alpha,
        });
    }
    rows
}
