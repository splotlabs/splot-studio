// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! AV2 §§ 6.8–6.10 and 7.3.8.4. The decoder owns the associations.
//! Annex D is informative. Check actual output with the codec compositor.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::mem::size_of_val;

use splot_core::annexb::AnnexBObuCursor;
use splot_core::headers::atlas_segment::{AtlasModeInfo, AtlasMultistreamInfo};
use splot_core::stream_reader::TemporalUnitReader;
use splot_core::types::ObuType;
use splot_decode::{
    AtlasCompositionError, AtlasCompositor, AtlasLayout, DataProps, DecodeLimitName,
    DecodeLimitThreshold, DecodeLimits, Picture, PictureSamples, PlaneId, SendStatus,
};
use studio_domain::identity::DecodeLayers;
use studio_domain::layers::{CanvasStatus, LayerEvidence, LayerFact, LayerRow, LayerScope};
use studio_domain::preview::{CanvasKey, GrainPolicy};

mod image;
pub(crate) use image::Image;

use super::{Checked, MAX_UNIT_BYTES, Query, scope};
use crate::stream::preview_decoder_for_selection;

const INPUT_BYTES: u64 = 128 << 20;
const UNITS: usize = 256;
const PICTURE_BYTES: u64 = 128 << 20;
const MAX_PICTURES: usize = 32;

fn limits() -> DecodeLimits {
    DecodeLimits::DEFAULT.with_limit(
        DecodeLimitName::MaxDecodedFrameBytes,
        DecodeLimitThreshold::max(PICTURE_BYTES),
    )
}

fn unavailable(reason: impl Into<String>) -> Vec<LayerRow> {
    vec![LayerRow {
        scope: LayerScope::Global,
        origin: None,
        fact: LayerFact::Canvas {
            id: None,
            status: CanvasStatus::Unavailable {
                reason: reason.into(),
            },
        },
    }]
}

pub(super) fn check(
    file: File,
    query: Query,
    evidence: &LayerEvidence,
    cancelled: &dyn Fn() -> bool,
) -> Vec<LayerRow> {
    if !evidence.metadata_complete {
        return unavailable("The selected temporal unit is incomplete.");
    }
    if let Some(reason) = &evidence.membership_reason {
        return unavailable(reason);
    }
    match replay(file, query, cancelled, None).and_then(|group| group.rows(cancelled)) {
        Ok(rows) if rows.is_empty() => {
            unavailable("No selected output has an atlas association at this time.")
        }
        Ok(rows) => rows,
        Err(reason) => unavailable(reason),
    }
}

// The decoder counts the submitted payload bytes. Its atlas and LCR
// locations exclude IVF headers. Picture locations carry the file base.
struct Unit {
    submitted: u64,
    file: u64,
    len: u64,
}

#[derive(Default)]
struct Group {
    units: Vec<Unit>,
    pictures: Vec<(u64, Picture)>,
    bytes: u64,
    settled: usize,
    interrupted: Option<String>,
}

fn replay(
    file: File,
    query: Query,
    cancelled: &dyn Fn() -> bool,
    requested: Option<u8>,
) -> Result<Group, String> {
    let mut group = Group::default();
    if let Err(reason) = read_group(file, query, cancelled, &mut group, requested) {
        if group.settled == 0 || cancelled() {
            return Err(reason);
        }
        // A later unit can fail while another layout still needs a delayed input.
        // Keep only pictures from units that finished decoding.
        group.pictures.truncate(group.settled);
        group.interrupted = Some(reason);
    }
    Ok(group)
}

fn read_group(
    mut file: File,
    query: Query,
    cancelled: &dyn Fn() -> bool,
    group: &mut Group,
    requested: Option<u8>,
) -> Result<(), String> {
    if query.offset >= INPUT_BYTES {
        return Err("The canvas check stops at 128 MiB.".into());
    }
    file.rewind().map_err(|e| e.to_string())?;
    let mut decoder =
        preview_decoder_for_selection(1, limits(), GrainPolicy::Skip, query.selection)
            .map_err(|e| e.to_string())?;
    let mut reader = TemporalUnitReader::with_max_unit_bytes(
        BufReader::new(Checked::new(file.take(INPUT_BYTES), cancelled)),
        MAX_UNIT_BYTES,
    );
    let mut submitted = 0;
    let mut output = 0;
    let mut selected = None;
    for _ in 0..UNITS {
        if cancelled() {
            return Err("Canvas check stopped.".into());
        }
        let unit = reader
            .next_temporal_unit()
            .map_err(|e| e.to_string())?
            .ok_or("The selected temporal unit is outside the canvas replay.")?;
        let base = unit.offset.get();
        let len = unit.bytes.len() as u64;
        if base + len >= INPUT_BYTES && query.source_len > INPUT_BYTES {
            return Err("The canvas check stops at 128 MiB.".into());
        }
        if (base..base + len).contains(&query.offset) {
            selected = Some(base);
        }
        if unit.pts.is_some() {
            let mut cursor = AnnexBObuCursor::new(unit.bytes, unit.offset);
            let mut seen = false;
            while let Some(obu) = cursor.next_obu().map_err(|e| e.to_string())? {
                if cancelled() {
                    return Err("Canvas check stopped.".into());
                }
                if obu.header.obu_type == ObuType::TemporalDelimiter && seen {
                    return Err("The IVF packet contains more than one temporal unit.".into());
                }
                seen = true;
            }
        }
        group.units.push(Unit {
            submitted,
            file: base,
            len,
        });
        submitted += len;
        let pts = i64::try_from(unit.pts.unwrap_or(unit.index as u64))
            .map_err(|_| "The timestamp exceeds the canvas limit.")?;
        let props = DataProps::default().with_user_data(base).with_pts(pts);
        if decoder
            .send_data(unit.bytes, props)
            .map_err(|e| e.to_string())?
            != SendStatus::Accepted
        {
            return Err("The decoder did not accept a unit for the canvas check.".into());
        }
        // Draining a prefix can change the ordinal of a delayed display.
        // Feed subsequent units until the selected inputs arrive or the file ends.
        let end = base + len == query.source_len;
        if end {
            decoder.drain();
        }
        loop {
            if cancelled() {
                return Err("Canvas check stopped.".into());
            }
            let Some(picture) = decoder.wait_picture().map_err(|e| e.to_string())? else {
                break;
            };
            if Some(picture.provenance().display.user_data) == selected {
                group.keep(output, picture)?;
            }
            output += 1;
        }
        if selected.is_some() && (end || group.complete(requested)) {
            return Ok(());
        }
        group.settled = group.pictures.len();
    }
    Err("The canvas check stops after 256 input units.".into())
}

impl Group {
    fn complete(&self, requested: Option<u8>) -> bool {
        let mut found = requested.is_none() && !self.pictures.is_empty();
        for (_, picture) in &self.pictures {
            for a in picture.atlas_associations() {
                if !a.scope.is_global() || requested.is_some_and(|id| id != a.atlas_id) {
                    continue;
                }
                found = true;
                let Some(info) = a
                    .layout
                    .as_deref()
                    .and_then(|layout| self.qualified(layout))
                else {
                    continue;
                };
                if !info.segments.iter().all(|s| {
                    self.pictures
                        .iter()
                        .any(|(_, p)| p.extended_layer_id().get() == s.input_stream_id)
                }) {
                    return false;
                }
            }
        }
        found
    }

    fn keep(&mut self, output: u64, picture: Picture) -> Result<(), String> {
        for plane in [PlaneId::Y, PlaneId::U, PlaneId::V]
            .into_iter()
            .filter_map(|id| picture.plane(id))
        {
            self.bytes += match plane {
                PictureSamples::Eight(p) => size_of_val(p.samples()) as u64,
                PictureSamples::Ten(p) => size_of_val(p.samples()) as u64,
            };
        }
        if self.bytes > PICTURE_BYTES || self.pictures.len() >= MAX_PICTURES {
            return Err("The selected group exceeds 32 pictures or 128 MiB.".into());
        }
        self.pictures.push((output, picture));
        Ok(())
    }

    fn file_offset(&self, offset: u64) -> Result<u64, String> {
        self.units
            .iter()
            .find_map(|unit| {
                let relative = offset.checked_sub(unit.submitted)?;
                (relative < unit.len).then_some(unit.file + relative)
            })
            .ok_or_else(|| "The layout location is outside the submitted data.".into())
    }

    fn rows(&self, cancelled: &dyn Fn() -> bool) -> Result<Vec<LayerRow>, String> {
        let mut rows = Vec::new();
        let mut checked = BTreeSet::new();
        for (output, picture) in &self.pictures {
            let p = picture.provenance();
            let layers = DecodeLayers {
                extended: picture.extended_layer_id().get(),
                embedded: picture.embedded_layer_id().get(),
                temporal: picture.temporal_layer_id().get(),
            };
            for a in picture.atlas_associations() {
                if cancelled() {
                    return Err("Canvas check stopped.".into());
                }
                let scope = scope(a.scope);
                let layout = a.layout.as_deref();
                let origin = layout
                    .map(|l| self.file_offset(l.offset.get()))
                    .transpose()?;
                if checked.insert((scope, a.atlas_id, origin)) {
                    let status = match layout {
                        None => CanvasStatus::MissingLayout,
                        Some(layout) if scope == LayerScope::Global => {
                            self.compose(layout, picture.props().pts)
                        }
                        Some(_) => CanvasStatus::Unsupported,
                    };
                    rows.push(LayerRow {
                        scope,
                        origin,
                        fact: LayerFact::Canvas {
                            id: Some(a.atlas_id),
                            status,
                        },
                    });
                }
                rows.push(LayerRow {
                    scope,
                    origin: Some(p.display.user_data + p.display.offset.get()),
                    fact: LayerFact::AtlasOutput {
                        id: a.atlas_id,
                        layout: origin,
                        configuration: a
                            .lcr_offset
                            .map(|o| self.file_offset(o.get()))
                            .transpose()?,
                        segment: a
                            .segment_index()
                            .map(u32::try_from)
                            .transpose()
                            .map_err(|_| "Invalid segment index.")?,
                        label: a.segment_id,
                        output: *output,
                        layers,
                        coded: p.coded.user_data + p.coded.offset.get(),
                        sequence: p.sequence_header.user_data + p.sequence_header.offset.get(),
                    },
                });
            }
        }
        Ok(rows)
    }

    fn qualified<'a>(&self, layout: &'a AtlasLayout) -> Option<&'a AtlasMultistreamInfo> {
        match &layout.atlas.mode_info {
            AtlasModeInfo::Multistream(info) => Some(info),
            AtlasModeInfo::MultistreamAlpha(info) => {
                let [mask, texture] = info.segments.as_slice() else {
                    return None;
                };
                if !mask.alpha_segment_flag || texture.alpha_segment_flag {
                    return None;
                }
                let mut depth = None;
                for (_, picture) in self.pictures.iter().filter(|(_, p)| belongs(info, p)) {
                    if picture.pixel_format() != splot_decode::PixelFormat::Yuv420
                        || depth
                            .replace(picture.bit_depth())
                            .is_some_and(|d| d != picture.bit_depth())
                    {
                        return None;
                    }
                }
                Some(info)
            }
            _ => None,
        }
    }

    fn compose(&self, layout: &AtlasLayout, pts: i64) -> CanvasStatus {
        let Some(info) = self.qualified(layout) else {
            return CanvasStatus::Unsupported;
        };
        let pictures: Vec<_> = self
            .pictures
            .iter()
            .filter(|(_, p)| belongs(info, p))
            .map(|(_, p)| p)
            .collect();
        let mut compositor = AtlasCompositor::new(limits());
        match compositor.compose_with_inputs(layout, pts, &pictures) {
            Ok((canvas, _)) => CanvasStatus::Verified {
                width: info.width,
                height: info.height,
                depth: canvas.bit_depth().bits(),
            },
            Err(AtlasCompositionError::MissingPicture(extended)) => match &self.interrupted {
                Some(reason) => CanvasStatus::Unavailable {
                    reason: format!("Missing layer {extended}. {reason}"),
                },
                None => CanvasStatus::MissingPicture { extended },
            },
            Err(e) => CanvasStatus::Unavailable {
                reason: e.to_string(),
            },
        }
    }
}

fn belongs(info: &AtlasMultistreamInfo, picture: &Picture) -> bool {
    info.segments
        .iter()
        .any(|s| s.input_stream_id == picture.extended_layer_id().get())
}

pub(crate) fn render(
    mut file: File,
    source_len: u64,
    selection: studio_domain::layers::LayerDecodeSelection,
    key: CanvasKey,
    cancelled: &dyn Fn() -> bool,
) -> Result<Image, String> {
    let query = Query {
        element: 0,
        offset: u64::from(key.offset),
        source_len,
        selection,
    };
    if query.offset >= INPUT_BYTES || u64::from(key.layout) >= source_len {
        return Err("The canvas is outside the replay limit.".into());
    }
    file.rewind().map_err(|e| e.to_string())?;
    let (evidence, _) = super::inspect_input(&mut file, query, cancelled).map_err(|e| e.message)?;
    if !evidence.metadata_complete {
        return Err("The selected temporal unit is incomplete.".into());
    }
    if let Some(reason) = evidence.membership_reason {
        return Err(reason);
    }
    let group = replay(file, query, cancelled, Some(key.id))?;
    for (_, picture) in &group.pictures {
        for association in picture.atlas_associations() {
            if cancelled() {
                return Err("Canvas rendering stopped.".into());
            }
            if association.atlas_id == key.id
                && scope(association.scope) == LayerScope::Global
                && let Some(layout) = &association.layout
                && group.file_offset(layout.offset.get())? == u64::from(key.layout)
            {
                let layout = layout.clone();
                let pts = picture.props().pts;
                return Image::compose(group, &layout, pts, cancelled);
            }
        }
    }
    Err("No selected output uses this canvas layout.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use studio_domain::layers::LayerDecodeSelection;
    use studio_domain::preview::{CanvasInputs, SamplePlane, SamplePoint};

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    const EIGHT: &[u8] = include_bytes!(
        "../../../tests/inspect/fixtures/syn-atlas-multistream-side-by-side-8bit.obu"
    );
    const TEN: &[u8] = include_bytes!(
        "../../../tests/inspect/fixtures/syn-atlas-multistream-side-by-side-10bit.obu"
    );

    #[test]
    fn all_native_canvas_planes_match_the_independent_nearest_oracle() -> TestResult {
        for (bytes, first, second, order, expected) in [
            (
                EIGHT,
                37,
                1876,
                &[1, 1294, 1840, 3296][..],
                "85b9b854163552e0c00ee6d0acc5b5ce36356da01f4e3b4d0357a303626cc249",
            ),
            (
                TEN,
                38,
                5262,
                &[1, 3637, 4221, 2491, 4620, 5225, 8862, 9446, 7716, 9845][..],
                "748bcce6e28d05c5bd9348e5dc37a159dd324eeeaca674c45f2d9d88a599c313",
            ),
            (
                include_bytes!("../../../tests/inspect/fixtures/syn-atlas-alpha-paired-8bit.obu"),
                37,
                1877,
                &[1, 1295, 1841, 3297][..],
                "20a8e51779232b000421884c4b7e4b8f8fa74780d7c1fa93f9f1259dfe159d2d",
            ),
            (
                include_bytes!("../../../tests/inspect/fixtures/syn-atlas-alpha-paired-10bit.obu"),
                38,
                5263,
                &[1, 3638, 4222, 2492, 4621, 5226, 8863, 9447, 7717, 9846][..],
                "2286b9dc5c613cf1da66d598a6a67bc2da6ad37095006fd3a19ce4124f49adb4",
            ),
        ] {
            let mut file = tempfile::tempfile()?;
            file.write_all(bytes)?;
            // Presentation order from the AVM fixture recipe. In each five-unit
            // group the second temporal unit displays after the fourth.
            let mut hash = Sha256::new();
            for (index, &offset) in order.iter().enumerate() {
                let layout = if index < order.len() / 2 {
                    first
                } else {
                    second
                };
                let key = CanvasKey {
                    id: 5,
                    offset,
                    layout,
                };
                let image = render(
                    file.try_clone()?,
                    bytes.len() as u64,
                    LayerDecodeSelection::Default,
                    key,
                    &|| false,
                )?;
                if offset == 2491 {
                    // The delayed group interleaves with both outputs of the preceding display.
                    for (x, expected) in [(0, 5), (64, 7)] {
                        let CanvasInputs::Single { source } = image.inputs(SamplePoint {
                            plane: SamplePlane::Y,
                            x,
                            y: 0,
                        })?
                        else {
                            return Err("Missing delayed input".into());
                        };
                        assert_eq!(source.output, expected);
                    }
                }
                if offset == 2492 {
                    let CanvasInputs::Blend { mask, texture, .. } = image.inputs(SamplePoint {
                        plane: SamplePlane::Y,
                        x: 20,
                        y: 8,
                    })?
                    else {
                        return Err("Missing delayed mask or texture".into());
                    };
                    assert_eq!((mask.output, texture.output), (5, 7));
                }
                let frame = image.frame().ok_or("Missing canvas")?;
                assert_eq!(frame.size(), (144, 64));
                for id in [SamplePlane::Y, SamplePlane::U, SamplePlane::V] {
                    let plane = frame.plane(id).ok_or("Missing plane")?;
                    for y in 0..plane.size().1 {
                        match plane.row(y).ok_or("Missing row")? {
                            crate::picture::Samples::Narrow(values) => hash.update(values),
                            crate::picture::Samples::Wide(values) => {
                                for value in values {
                                    hash.update(value.to_le_bytes());
                                }
                            }
                        }
                    }
                }
            }
            assert_eq!(crate::artifact::hex(&hash.finalize()), expected);
        }
        Ok(())
    }

    #[test]
    fn coordinates_follow_the_last_texture_and_keep_the_unclipped_scale() -> TestResult {
        for (bytes, layout, streams) in [(EIGHT, 1876, [3, 7]), (TEN, 5262, [2, 9])] {
            let mut file = tempfile::tempfile()?;
            file.write_all(bytes)?;
            let key = CanvasKey {
                id: 5,
                offset: layout,
                layout,
            };
            let load = |key| {
                render(
                    file.try_clone().map_err(|e| e.to_string())?,
                    bytes.len() as u64,
                    LayerDecodeSelection::Default,
                    key,
                    &|| false,
                )
            };
            assert!(load(CanvasKey { layout: 37, ..key }).is_err());
            let image = load(key)?;
            let source = |plane, x, y| image.inputs(SamplePoint { plane, x, y });
            assert_eq!(source(SamplePlane::Y, 3, 2)?, CanvasInputs::Background);
            assert!(source(SamplePlane::V, 0, 32).is_err());
            for (plane, x, y, segment, sx, sy) in [
                (SamplePlane::Y, 4, 2, 0, 0, 0),
                (SamplePlane::Y, 81, 63, 0, 56, 61),
                (SamplePlane::Y, 82, 8, 1, 0, 0),
                (SamplePlane::Y, 143, 63, 1, 71, 55),
                (SamplePlane::V, 71, 31, 1, 35, 27),
            ] {
                let CanvasInputs::Single { source: input } = source(plane, x, y)? else {
                    return Err("Missing source".into());
                };
                assert_eq!(
                    input.point,
                    SamplePoint {
                        plane,
                        x: sx,
                        y: sy
                    }
                );
                assert_eq!(input.layers.extended, streams[segment]);
                assert_eq!(input.segment as usize, segment);
            }
        }
        Ok(())
    }

    #[test]
    fn a_changed_operating_point_cannot_reuse_a_complete_canvas() -> TestResult {
        let ops = include_bytes!("../../../tests/preview/fixtures/syn-msdo-ops-random-access.obu");
        let bytes = [&ops[..12], &EIGHT[36..57], &ops[12..345]].concat();
        let mut file = tempfile::tempfile()?;
        file.write_all(&bytes)?;
        let key = CanvasKey {
            id: 5,
            offset: 13,
            layout: 13,
        };
        let load = |selection, stop| {
            render(
                file.try_clone().map_err(|e| e.to_string())?,
                bytes.len() as u64,
                selection,
                key,
                &|| stop,
            )
        };
        assert!(load(LayerDecodeSelection::Default, true).is_err());
        load(LayerDecodeSelection::Default, false)?;
        assert!(
            load(
                LayerDecodeSelection::OperatingPoint {
                    scope: LayerScope::Global,
                    set: 0,
                    point: 1
                },
                false
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn one_missing_stream_does_not_hide_another_complete_atlas() -> TestResult {
        let ops = include_bytes!("../../../tests/preview/fixtures/syn-msdo-ops-random-access.obu");
        let alpha = [
            18, 196, 31, 197, 1, 34, 4, 21, 15, 2, 8, 16, 105, 192, 162, 4, 25, 74, 106,
        ];
        let bytes = [
            &ops[..12],
            &EIGHT[36..57],
            &alpha,
            &ops[12..345],
            &[1, 8, 127, 0],
        ]
        .concat();
        let mut file = tempfile::tempfile()?;
        file.write_all(&bytes)?;
        let query = Query {
            element: 3,
            offset: 13,
            source_len: bytes.len() as u64,
            selection: LayerDecodeSelection::Default,
        };
        let group = replay(file.try_clone()?, query, &|| false, None)?;
        assert!(group.interrupted.is_some());
        let selected = replay(file.try_clone()?, query, &|| false, Some(5))?;
        assert!(selected.interrupted.is_none());
        let rows = group.rows(&|| false)?;
        assert!(
            rows.iter().any(|r| matches!(
                r.fact,
                LayerFact::Canvas {
                    id: Some(5),
                    status: CanvasStatus::Verified { .. }
                }
            )),
            "{rows:?}"
        );
        assert!(
            rows.iter().any(|r| matches!(
                r.fact,
                LayerFact::Canvas {
                    id: Some(6),
                    status: CanvasStatus::Unavailable { .. }
                }
            )),
            "{rows:?}"
        );
        let load = |id, layout| {
            render(
                file.try_clone().map_err(|e| e.to_string())?,
                query.source_len,
                query.selection,
                CanvasKey {
                    id,
                    offset: 13,
                    layout,
                },
                &|| false,
            )
        };
        load(5, 13)?;
        assert!(load(6, 34).is_err());
        Ok(())
    }

    #[test]
    fn replay_stops_on_cancellation_and_at_the_byte_limit() -> std::io::Result<()> {
        let bytes = include_bytes!(
            "../../../tests/inspect/fixtures/syn-atlas-multistream-side-by-side-8bit.obu"
        );
        let mut file = tempfile::tempfile()?;
        file.write_all(bytes)?;
        let mut query = Query {
            element: 3,
            offset: 37,
            source_len: bytes.len() as u64,
            selection: LayerDecodeSelection::Default,
        };
        assert!(
            matches!(replay(file.try_clone()?, query, &|| true, None), Err(reason) if reason.contains("stopped"))
        );
        let group =
            replay(file.try_clone()?, query, &|| false, None).map_err(std::io::Error::other)?;
        assert_eq!(group.pictures.len(), 2);
        assert!(matches!(group.rows(&|| true), Err(reason) if reason.contains("stopped")));
        query.offset = INPUT_BYTES;
        query.source_len = INPUT_BYTES + 1;
        assert!(
            matches!(replay(file, query, &|| false, None), Err(reason) if reason.contains("128 MiB"))
        );
        Ok(())
    }
}
