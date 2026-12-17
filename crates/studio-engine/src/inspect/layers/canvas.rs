// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! AV2 §§ 6.8–6.10 and 7.3.8.4. The decoder owns the associations.
//! Annex D is informative. Check actual output with the codec compositor.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::mem::size_of_val;

use splot_core::annexb::AnnexBObuCursor;
use splot_core::headers::atlas_segment::AtlasModeInfo;
use splot_core::stream_reader::TemporalUnitReader;
use splot_core::types::ObuType;
use splot_decode::{
    AtlasCompositionError, AtlasCompositor, AtlasLayout, DataProps, DecodeLimitName,
    DecodeLimitThreshold, DecodeLimits, Picture, PictureSamples, PlaneId, SendStatus,
};
use studio_domain::identity::DecodeLayers;
use studio_domain::layers::{CanvasStatus, LayerEvidence, LayerFact, LayerRow, LayerScope};
use studio_domain::preview::GrainPolicy;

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
    match replay(file, query, cancelled).and_then(|group| group.rows(cancelled)) {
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
}

fn replay(mut file: File, query: Query, cancelled: &dyn Fn() -> bool) -> Result<Group, String> {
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
    let mut group = Group::default();
    let mut submitted = 0;
    let mut output = 0;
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
        let selected = (base..base + len).contains(&query.offset);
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
        if selected {
            decoder.drain();
        }
        loop {
            if cancelled() {
                return Err("Canvas check stopped.".into());
            }
            let Some(picture) = decoder.wait_picture().map_err(|e| e.to_string())? else {
                break;
            };
            if selected && picture.provenance().display.user_data == base {
                group.keep(output, picture)?;
            }
            output += 1;
        }
        if selected {
            return Ok(group);
        }
    }
    Err("The canvas check stops after 256 input units.".into())
}

impl Group {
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

    fn compose(&self, layout: &AtlasLayout, pts: i64) -> CanvasStatus {
        let AtlasModeInfo::Multistream(info) = &layout.atlas.mode_info else {
            return CanvasStatus::Unsupported;
        };
        let pictures: Vec<_> = self
            .pictures
            .iter()
            .map(|(_, p)| p)
            .filter(|p| {
                info.segments
                    .iter()
                    .any(|segment| segment.input_stream_id == p.extended_layer_id().get())
            })
            .collect();
        let mut compositor = AtlasCompositor::new(limits());
        match compositor.compose(layout, pts, &pictures) {
            Ok(canvas) => CanvasStatus::Verified {
                width: info.width,
                height: info.height,
                depth: canvas.bit_depth().bits(),
            },
            Err(AtlasCompositionError::MissingPicture(extended)) => {
                CanvasStatus::MissingPicture { extended }
            }
            Err(e) => CanvasStatus::Unavailable {
                reason: e.to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use studio_domain::layers::LayerDecodeSelection;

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
            matches!(replay(file.try_clone()?, query, &|| true), Err(reason) if reason.contains("stopped"))
        );
        let group = replay(file.try_clone()?, query, &|| false).map_err(std::io::Error::other)?;
        assert_eq!(group.pictures.len(), 2);
        assert!(matches!(group.rows(&|| true), Err(reason) if reason.contains("stopped")));
        query.offset = INPUT_BYTES;
        query.source_len = INPUT_BYTES + 1;
        assert!(
            matches!(replay(file, query, &|| false), Err(reason) if reason.contains("128 MiB"))
        );
        Ok(())
    }
}
