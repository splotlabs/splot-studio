// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Scoped declarations and native metadata resolved at the selected temporal unit.
//! Splot reads AV2 v1.0.0 multistream operations (§ 5.6), layer configuration
//! records (§ 5.8), operating points (§ 5.10–5.11), content interpretation
//! (§ 5.15), and metadata scope (§ 5.17). The Splot parser reads each payload once
//! and tracks the content interpretation lifetime and inheritance at the boundary
//! in § 7.3.8.11.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};

use splot_core::annexb::ObuEnvelope;
use splot_core::headers::layer_config_record::{
    LayerConfigurationRecord, LcrSeqProfileTierLevelInfo, LcrXlayerInfo,
};
use splot_core::headers::metadata::{MetadataGroupObu, MetadataShortObu, MetadataType};
use splot_core::headers::operating_point_set::{
    OperatingPointPayload, OperatingPointSet, OpsMlayerSource,
};
use splot_core::headers::sequence::Tier;
use splot_core::hls::MultistreamDecoderOperation;
use splot_core::obu::{ObuPayload, ParsedObu, PayloadStatus};
use splot_core::span::ByteOffset;
use splot_core::stream_reader::{StreamUnit, TemporalUnitReader};
use splot_core::types::{EmbeddedLayerId, ExtendedLayerId, ObuType, TemporalLayerId};
use splot_decode::OperatingPointTracker;
use splot_parser::{EffectiveContentInterpretation, Obus, Parser};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::layers::{
    ContentState, LayerDecodeSelection, LayerDependency, LayerEvidence, LayerFact, LayerRow,
    LayerScope, MetadataDeclaration, OperatingPointLayerSource, OperatingPointLayers,
    ProfileTierLevel,
};

use super::document::{Checked, MAX_UNIT_BYTES, Refusal};

mod atlas;
pub(crate) mod canvas;
mod hdr;

const REPLAY_BYTES: u64 = 512 << 20;
const REPLAY_OBUS: u64 = 1 << 20;
/// A damaged file can declare a new metadata type every few bytes, so this
/// limits the memory of the catalog.
const MAX_DECLARATION_ROWS: usize = 1 << 16;

#[derive(Debug, Clone, Copy)]
pub(super) struct Query {
    pub element: u64,
    pub offset: u64,
    pub source_len: u64,
    pub selection: LayerDecodeSelection,
}

pub(super) type Report = (LayerEvidence, Vec<LayerRow>);

pub(super) fn inspect(
    mut file: File,
    query: Query,
    cancelled: &dyn Fn() -> bool,
) -> Result<Report, Refusal> {
    let (evidence, mut rows) = inspect_input(&mut file, query, cancelled)?;
    if rows.iter().any(|row| {
        matches!(
            row.fact,
            LayerFact::Atlas { .. }
                | LayerFact::InvalidAtlas
                | LayerFact::Configuration {
                    atlas_id: Some(_),
                    ..
                }
        )
    }) {
        let mut results = canvas::check(file, query, &evidence, cancelled);
        check_cancel(cancelled)?;
        results.append(&mut rows);
        rows = results;
    }
    Ok((evidence, rows))
}

fn inspect_input(
    input: impl Read,
    query: Query,
    cancelled: &dyn Fn() -> bool,
) -> Result<Report, Refusal> {
    replay(input, query, cancelled).map(Replay::finish)
}

/// Resolve the displayed layer at the end of the showing temporal unit. The
/// coded picture can belong to a different unit when a reference is shown.
pub(crate) fn output_hdr(
    mut file: File,
    source_len: u64,
    selection: LayerDecodeSelection,
    output: studio_domain::preview::OutputEvent,
    cancelled: &dyn Fn() -> bool,
) -> Option<Box<LayerRow>> {
    use std::io::Seek as _;
    let offset = output.showing_offset?;
    if output.extended_layer >= 31 || output.embedded_layer >= 8 || output.temporal_layer >= 8 {
        return None;
    }
    file.rewind().ok()?;
    let query = Query {
        element: 0,
        offset,
        source_len,
        selection,
    };
    let state = replay(file, query, cancelled).ok()?;
    // A show-existing output can retain the reference picture's temporal
    // layer. In that case the display OBU's layer cannot establish its HDR status.
    if !state.unit_complete || state.anchor_temporal.get() != output.temporal_layer {
        return None;
    }
    let layer = ExtendedLayerId::from_bits(output.extended_layer);
    let metadata = state.parser.hdr_metadata(
        layer,
        EmbeddedLayerId::from_bits(output.embedded_layer),
        state.anchor_temporal,
    );
    Some(Box::new(LayerRow {
        scope: scope(layer),
        origin: Some(offset),
        fact: hdr::declarations(metadata, output.embedded_layer, output.temporal_layer),
    }))
}

fn replay(input: impl Read, query: Query, cancelled: &dyn Fn() -> bool) -> Result<Replay, Refusal> {
    if query.offset >= REPLAY_BYTES {
        return Err(Refusal::new(
            AnalysisFailure::LimitReached,
            "The selected OBU is beyond the 512 MiB layer replay limit.",
        ));
    }
    let selection = crate::stream::operating_point_selection(query.selection)
        .and_then(OperatingPointTracker::new)
        .map_err(|error| Refusal::new(AnalysisFailure::InvalidRequest, error.to_string()))?;
    let mut evidence = Replay {
        query,
        selection,
        parser: Parser::with_hdr_metadata(),
        anchor_temporal: TemporalLayerId::BASE,
        later_targets: BTreeSet::new(),
        hdr_scopes: BTreeSet::new(),
        presence: BTreeMap::new(),
        declarations: BTreeMap::new(),
        declaration_rows: 0,
        catalog_limited: false,
        anchor_unit: None,
        unit_complete: false,
        observed: 0,
    };
    let read = Checked::new(input, cancelled).take(REPLAY_BYTES);
    let mut units = TemporalUnitReader::with_max_unit_bytes(BufReader::new(read), MAX_UNIT_BYTES);
    let mut clean_end = false;
    let mut framing_error = None;
    'replay: loop {
        check_cancel(cancelled)?;
        let (bytes, offset, ivf) = match units.next_unit() {
            Ok(Some(StreamUnit::AnnexBObu { offset, bytes })) => (bytes, offset, false),
            Ok(Some(StreamUnit::IvfFrame {
                payload_offset,
                payload,
                ..
            })) => (payload, payload_offset, true),
            Ok(Some(StreamUnit::IvfWarning(_))) => break,
            Ok(None) => {
                clean_end = true;
                break;
            }
            Err(error) => {
                check_cancel(cancelled)?;
                framing_error = Some(error.to_string());
                break;
            }
        };
        for obu in Obus::new(bytes, offset) {
            check_cancel(cancelled)?;
            let obu = match obu {
                Ok(obu) => obu,
                Err(error) => {
                    framing_error = Some(error.to_string());
                    break 'replay;
                }
            };
            if evidence.observe(&obu) {
                break 'replay;
            }
        }
        // A complete IVF packet ends its last unit even without a delimiter.
        // The parser already handled any delimiters inside the packet.
        if ivf {
            evidence.parser.end_temporal_unit();
            if evidence.anchor_unit.is_some() {
                evidence.unit_complete = true;
                break;
            }
        }
    }
    let capped = query.source_len > REPLAY_BYTES && units.get_ref().get_ref().limit() == 0;
    if clean_end && !capped && evidence.anchor_unit.is_some() {
        evidence.parser.end_temporal_unit();
        evidence.unit_complete = true;
    }
    if evidence.anchor_unit.is_none() {
        return Err(if capped || evidence.observed == REPLAY_OBUS {
            Refusal::new(
                AnalysisFailure::LimitReached,
                "Layer replay reached its read limit before the selected OBU.",
            )
        } else {
            let message = framing_error.map_or_else(
                || "Layer replay stopped before the selected OBU.".to_owned(),
                |error| format!("Cannot read framing before the selected OBU. {error}"),
            );
            Refusal::new(AnalysisFailure::Unsupported, message)
        });
    }
    Ok(evidence)
}

type Triple = (LayerScope, u8, u8);
type DeclarationKey = (LayerScope, u8, u32, u8);

struct Replay {
    query: Query,
    selection: OperatingPointTracker,
    parser: Parser,
    anchor_temporal: TemporalLayerId,
    later_targets: BTreeSet<(u8, u8)>,
    hdr_scopes: BTreeSet<LayerScope>,
    presence: BTreeMap<Triple, (u64, u64, u64)>,
    declarations: BTreeMap<DeclarationKey, Vec<LayerRow>>,
    declaration_rows: usize,
    catalog_limited: bool,
    /// Number of the temporal unit that has the selected OBU, from one.
    anchor_unit: Option<u64>,
    unit_complete: bool,
    observed: u64,
}

impl Replay {
    fn observe(&mut self, obu: &ObuEnvelope<'_>) -> bool {
        if self.observed == REPLAY_OBUS {
            return true;
        }
        self.observed += 1;
        let offset = obu.offset.get();
        let facts = self.parser.observe(obu);
        if offset > self.query.offset {
            self.unit_complete = self.anchor_unit.is_some() && facts.previous_unit.is_some();
            if self.unit_complete || self.anchor_unit.is_none() {
                return true;
            }
            // Presence stops at the selection. Effective metadata covers the
            // rest of its temporal unit, including layers first seen there.
            let x = obu.header.extended_layer_id;
            if !x.is_global() {
                self.later_targets
                    .insert((x.get(), obu.header.embedded_layer_id.get()));
            }
            return false;
        }
        if offset == self.query.offset {
            self.anchor_unit = Some(facts.temporal_unit + 1);
            self.anchor_temporal = obu.header.temporal_layer_id;
        }
        let _ = self.selection.observe(obu);
        let scope = scope(obu.header.extended_layer_id);
        let key = (
            scope,
            obu.header.embedded_layer_id.get(),
            obu.header.temporal_layer_id.get(),
        );
        let (_, last, count) = self.presence.entry(key).or_insert((offset, offset, 0));
        *last = offset;
        *count += 1;
        self.declare(scope, obu, facts.payload.ok());
        false
    }

    fn declare(
        &mut self,
        scope: LayerScope,
        obu: &ObuEnvelope<'_>,
        payload: Option<ObuPayload<'_>>,
    ) {
        let kind = obu.header.obu_type;
        if !matches!(
            kind,
            ObuType::OperatingPointSet
                | ObuType::LayerConfigurationRecord
                | ObuType::Msdo
                | ObuType::AtlasSegment
                | ObuType::SequenceHeader
                | ObuType::MetadataShort
                | ObuType::MetadataGroup
        ) {
            return;
        }
        let origin = Some(obu.offset.get());
        let row = |fact| LayerRow {
            scope,
            origin,
            fact,
        };
        let parsed = payload.and_then(|payload| match payload {
            ObuPayload {
                syntax: PayloadStatus::Parsed(parsed),
                tail: None | Some(Ok(())),
            } => Some(parsed),
            _ => None,
        });
        let is_hdr = |kind| matches!(kind, MetadataType::HdrCll | MetadataType::HdrMdcv);
        let (id, sub_id, rows) = match parsed {
            Some(ParsedObu::OperatingPointSet(ops)) => {
                let rows = if ops.payloads.is_empty() {
                    vec![row(operating_point(&ops, None))]
                } else {
                    ops.payloads
                        .iter()
                        .map(|point| row(operating_point(&ops, Some(point))))
                        .collect()
                };
                (u32::from(ops.ops_id), 0, rows)
            }
            Some(ParsedObu::LayerConfigurationRecord(lcr)) => configuration(&lcr).map_or_else(
                || (0, 0, vec![row(metadata_fact(kind, None))]),
                |(global_id, local_id, fact)| {
                    (
                        u32::from(global_id),
                        local_id.unwrap_or_default(),
                        vec![row(fact)],
                    )
                },
            ),
            Some(ParsedObu::AtlasSegment(layout)) => (
                u32::from(layout.atlas_segment_id),
                0,
                atlas::declarations(&layout).into_iter().map(row).collect(),
            ),
            _ if kind == ObuType::AtlasSegment => (u32::MAX, 0, vec![row(LayerFact::InvalidAtlas)]),
            Some(ParsedObu::Msdo(msdo)) => (0, 0, vec![row(composition(msdo))]),
            Some(ParsedObu::SequenceHeader(sh)) => {
                let general = &sh.general;
                let id = general.seq_header_id.get();
                (
                    u32::from(id),
                    0,
                    vec![row(LayerFact::SequenceHeader {
                        id,
                        max_width: general.max_frame_width.get(),
                        max_height: general.max_frame_height.get(),
                        profile: general.seq_profile_idc.get(),
                        level: general.seq_level_idx.get(),
                        high_tier: general.seq_tier == Tier::High,
                    })],
                )
            }
            Some(ParsedObu::MetadataShort(metadata)) => {
                if is_hdr(metadata.metadata_type) {
                    self.hdr_scopes.insert(scope);
                }
                let metadata = short_metadata(&metadata);
                let type_id = metadata.type_id;
                let suffix = u8::from(metadata.suffix);
                (
                    type_id,
                    suffix,
                    vec![row(metadata_fact(kind, Some(metadata)))],
                )
            }
            Some(ParsedObu::MetadataGroup(group)) => {
                if group.units.iter().any(|entry| is_hdr(entry.metadata_type)) {
                    self.hdr_scopes.insert(scope);
                }
                let rows = group_metadata(&group)
                    .map(|metadata| row(metadata_fact(kind, Some(metadata))))
                    .collect();
                (0, u8::from(group.metadata_is_suffix), rows)
            }
            _ => (0, 0, vec![row(metadata_fact(kind, None))]),
        };
        self.retain((scope, kind.raw(), id, sub_id), rows);
    }

    fn retain(&mut self, key: DeclarationKey, rows: Vec<LayerRow>) {
        let before = self.declarations.get(&key).map_or(0, Vec::len);
        let count = self.declaration_rows - before + rows.len();
        if count <= MAX_DECLARATION_ROWS {
            self.declarations.insert(key, rows);
            self.declaration_rows = count;
        } else {
            self.catalog_limited = true;
        }
    }

    fn finish(self) -> Report {
        let mut rows = Vec::new();
        let mut pairs = self.later_targets;
        if !self.unit_complete {
            pairs.clear();
        }
        for ((scope, embedded, temporal), (first, last, count)) in self.presence {
            let member = match scope {
                LayerScope::Global => None,
                LayerScope::Extended { id } => {
                    pairs.insert((id, embedded));
                    self.selection.contains(
                        ExtendedLayerId::from_bits(id),
                        EmbeddedLayerId::from_bits(embedded),
                        TemporalLayerId::from_bits(temporal),
                    )
                }
            };
            rows.push(LayerRow {
                scope,
                origin: Some(first),
                fact: LayerFact::Presence {
                    embedded,
                    temporal,
                    count,
                    last,
                    member,
                },
            });
        }
        rows.extend(self.declarations.into_values().flatten());
        let mut hdr_rows = Vec::new();
        if pairs.is_empty() && self.unit_complete {
            hdr_rows.extend(hdr::global_failure(&self.parser, self.anchor_temporal));
        }
        // Include inherited state for layers that have not yet emitted an OBU.
        for xlayer in 0..31 {
            for embedded in 0..8 {
                let x = ExtendedLayerId::from_bits(xlayer);
                let m = EmbeddedLayerId::from_bits(embedded);
                let native = if self.unit_complete {
                    self.parser.content_interpretation(x, m)
                } else {
                    EffectiveContentInterpretation::Unavailable
                };
                if matches!(&native, EffectiveContentInterpretation::Unavailable)
                    && !pairs.contains(&(xlayer, embedded))
                {
                    continue;
                }
                let (origin, value) = content(&native);
                let scope = LayerScope::Extended { id: xlayer };
                let metadata = self
                    .unit_complete
                    .then(|| self.parser.hdr_metadata(x, m, self.anchor_temporal));
                let seen = self.hdr_scopes.contains(&scope)
                    || self.hdr_scopes.contains(&LayerScope::Global);
                let hdr = hdr::fact(metadata, embedded, self.anchor_temporal.get(), seen, &value);
                let target = if let Some(fact) = hdr {
                    hdr_rows.push(LayerRow {
                        scope,
                        origin: None,
                        fact,
                    });
                    &mut hdr_rows
                } else {
                    &mut rows
                };
                target.push(LayerRow {
                    scope,
                    origin,
                    fact: LayerFact::ContentInterpretation { embedded, value },
                });
            }
        }
        if !hdr_rows.is_empty() {
            hdr_rows.append(&mut rows);
            rows = hdr_rows;
        }
        (
            LayerEvidence {
                element: self.query.element,
                offset: self.query.offset,
                temporal_unit: self.anchor_unit.filter(|_| self.unit_complete),
                selection: self.query.selection,
                membership_reason: self.selection.unavailable_reason().map(str::to_owned),
                metadata_complete: self.unit_complete,
                catalog_limited: self.catalog_limited,
            },
            rows,
        )
    }
}

/// The decoder selections that an operating-point set OBU declares, one
/// for each of its points, as Analyze offers them. Any other OBU, a set
/// reset and an OBU that does not parse declare none.
pub(super) fn declared_points(obu: &ObuEnvelope<'_>) -> Vec<LayerDecodeSelection> {
    if obu.header.obu_type != ObuType::OperatingPointSet {
        return Vec::new();
    }
    let Ok(PayloadStatus::Parsed(ParsedObu::OperatingPointSet(ops))) = obu.payload_status() else {
        return Vec::new();
    };
    let scope = scope(obu.header.extended_layer_id);
    ops.payloads
        .iter()
        .map(|point| LayerDecodeSelection::OperatingPoint {
            scope,
            set: ops.ops_id,
            point: point.index,
        })
        .collect()
}

fn scope(xlayer: ExtendedLayerId) -> LayerScope {
    if xlayer.is_global() {
        LayerScope::Global
    } else {
        LayerScope::Extended { id: xlayer.get() }
    }
}

fn operating_point(set: &OperatingPointSet, point: Option<&OperatingPointPayload>) -> LayerFact {
    let entries = point.map_or(&[][..], |point| point.xlayer_entries.as_slice());
    let profiles = entries
        .iter()
        .filter_map(|entry| entry.ptl_info.as_ref())
        .map(|ptl| ProfileTierLevel {
            xlayer: ptl.target_xlayer_id.get(),
            profile: ptl.seq_profile_idc.get(),
            level: ptl.level_idx,
            high_tier: ptl.tier_flag,
            reserved: Some(ptl.reserved_2bits),
        })
        .collect();
    let layers = entries
        .iter()
        .map(|entry| OperatingPointLayers {
            xlayer: entry.xlayer_id.get(),
            source: match &entry.mlayer {
                OpsMlayerSource::Absent => OperatingPointLayerSource::Absent,
                OpsMlayerSource::Explicit(info) => OperatingPointLayerSource::Explicit {
                    embedded_mask: info.mlayer_map,
                    temporal_masks: info.tlayer_maps.clone(),
                },
                OpsMlayerSource::Inherited {
                    embedded_ops_id,
                    embedded_op_index,
                } => OperatingPointLayerSource::Inherited {
                    set: *embedded_ops_id,
                    point: *embedded_op_index,
                },
                _ => OperatingPointLayerSource::Unknown,
            },
        })
        .collect();
    LayerFact::OperatingPoint {
        set: set.ops_id,
        point: point.map(|point| point.index),
        reset: set.reset_flag,
        xlayer_map: point.and_then(|point| point.xlayer_map),
        profiles,
        layers,
        layer_info_mode: set.mlayer_info_idc,
        priority: set.priority,
        intent: point.and_then(|point| point.op_intent).or(set.intent),
        reserved: set.local_reserved_2bits,
    }
}

fn composition(msdo: MultistreamDecoderOperation) -> LayerFact {
    LayerFact::Composition {
        streams: msdo.num_streams(),
        profile: msdo.multistream_profile_idc.get(),
        level: msdo.multistream_level_idx,
        high_tier: msdo.multistream_tier != 0,
        substreams: msdo
            .sub_streams()
            .iter()
            .map(|entry| ProfileTierLevel {
                xlayer: entry.sub_xlayer_id,
                profile: entry.sub_stream_max_profile,
                level: entry.sub_stream_max_level,
                high_tier: entry.sub_stream_max_tier != 0,
                reserved: None,
            })
            .collect(),
    }
}

fn short_metadata(metadata: &MetadataShortObu) -> MetadataDeclaration {
    MetadataDeclaration {
        type_id: metadata.metadata_type.value(),
        suffix: metadata.metadata_is_suffix,
        cancel: metadata.muh_cancel_flag,
        layer_idc: Some(metadata.muh_layer_idc),
        persistence_idc: Some(metadata.muh_persistence_idc),
        xlayer_map: None,
        embedded_maps: Vec::new(),
        reserved: None,
    }
}

fn group_metadata(group: &MetadataGroupObu) -> impl Iterator<Item = MetadataDeclaration> + '_ {
    group.units.iter().map(|entry| MetadataDeclaration {
        type_id: entry.metadata_type.value(),
        suffix: group.metadata_is_suffix,
        cancel: entry.muh_cancel_flag,
        layer_idc: entry.muh_layer_idc,
        persistence_idc: entry.muh_persistence_idc,
        xlayer_map: entry.muh_xlayer_map,
        embedded_maps: entry.muh_mlayer_maps.clone(),
        reserved: entry.muh_reserved_zero_2bits,
    })
}

fn metadata_fact(kind: ObuType, declaration: Option<MetadataDeclaration>) -> LayerFact {
    LayerFact::Metadata {
        name: kind.spec_name().to_owned(),
        declaration,
    }
}

fn configuration(lcr: &LayerConfigurationRecord) -> Option<(u8, Option<u8>, LayerFact)> {
    let mut dependencies = Vec::new();
    let (global_id, local_id, atlas_id, xlayer_map, profiles) = match lcr {
        LayerConfigurationRecord::Global(info) => {
            for layer in &info.payloads {
                if let Some(mask) = layer.num_dependent_xlayer_map {
                    dependencies.push(LayerDependency {
                        xlayer: layer.xlayer_id,
                        mlayer: None,
                        mask,
                    });
                }
                embedded_dependencies(layer.xlayer_id, &layer.xlayer_info, &mut dependencies);
            }
            (
                info.global_config_record_id,
                None,
                info.global_atlas_id,
                Some(info.xlayer_map),
                info.seq_ptl_infos
                    .iter()
                    .copied()
                    .map(lcr_profile)
                    .collect(),
            )
        }
        LayerConfigurationRecord::Local(info) => {
            embedded_dependencies(info.xlayer_id, &info.xlayer_info, &mut dependencies);
            (
                info.global_id,
                Some(info.local_id),
                info.local_atlas_id,
                None,
                info.seq_ptl_info.iter().copied().map(lcr_profile).collect(),
            )
        }
        _ => return None,
    };
    Some((
        global_id,
        local_id,
        LayerFact::Configuration {
            global_id,
            local_id,
            xlayer_map,
            profiles,
            dependencies,
            atlas_id,
            reserved_nonzero: lcr.has_nonzero_reserved_bits(),
        },
    ))
}

fn lcr_profile(info: LcrSeqProfileTierLevelInfo) -> ProfileTierLevel {
    ProfileTierLevel {
        xlayer: info.xlayer_id,
        profile: info.seq_profile_idc.get(),
        level: info.max_level_idx,
        high_tier: info.tier_flag,
        reserved: Some(info.reserved_2bits),
    }
}

fn embedded_dependencies(
    xlayer: u8,
    info: &LcrXlayerInfo,
    dependencies: &mut Vec<LayerDependency>,
) {
    if let Some(embedded) = &info.embedded_layer_info {
        dependencies.extend(embedded.layers.iter().filter_map(|layer| {
            layer.dependent_layer_map.map(|mask| LayerDependency {
                xlayer,
                mlayer: Some(layer.mlayer_index),
                mask,
            })
        }));
    }
}

fn content(native: &EffectiveContentInterpretation<'_>) -> (Option<u64>, ContentState) {
    match native {
        EffectiveContentInterpretation::Unspecified {
            reset,
            inherited_from,
        } => (
            None,
            ContentState::Unspecified {
                reset: reset.get(),
                inherited_from: inherited_from.iter().map(|id| id.get()).collect(),
            },
        ),
        EffectiveContentInterpretation::Signaled {
            reset,
            origin,
            inherited_from,
            sequence_header,
            content,
        } => {
            let color = content.color_description.as_ref();
            let color_codes = color.map(|description| {
                let codes = description.derived().code_points;
                [
                    codes.color_primaries,
                    codes.transfer_characteristics,
                    codes.matrix_coefficients,
                ]
            });
            (
                Some(origin.get()),
                ContentState::Signaled {
                    reset: reset.get(),
                    sequence_header: sequence_header.map(ByteOffset::get),
                    inherited_from: inherited_from.iter().map(|id| id.get()).collect(),
                    scan_type: content.scan_type_idc.get(),
                    color_description: color.map(|description| description.color_description_idc),
                    color_codes,
                    full_range: color.map(|description| description.full_range_flag),
                    chroma_position: content
                        .chroma_sample_position
                        .as_ref()
                        .map(|position| [position.top, position.bottom]),
                    sample_aspect_ratio: content
                        .derived_sample_aspect_ratio()
                        .map(|(width, height)| [width, height]),
                    timing: content
                        .timing_info
                        .as_ref()
                        .map(|timing| [timing.num_units_in_display_tick, timing.time_scale]),
                    reserved: content.reserved_2bit,
                },
            )
        }
        _ => (None, ContentState::Unavailable),
    }
}

fn check_cancel(cancelled: &dyn Fn() -> bool) -> Result<(), Refusal> {
    if cancelled() {
        Err(Refusal::new(
            AnalysisFailure::Cancelled,
            "Layer inspection stopped.",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_delimiter_keeps_later_hdr_declarations_in_their_layer() -> Result<(), Refusal> {
        let bytes = include_bytes!("../../tests/inspect/fixtures/c19-hdr-metadata.obu");
        let query = Query {
            element: 0,
            offset: 1,
            source_len: bytes.len() as u64,
            selection: LayerDecodeSelection::Default,
        };
        let (_, rows) = inspect_input(bytes.as_slice(), query, &|| false)?;
        let presence: Vec<_> = rows
            .iter()
            .filter(|row| matches!(row.fact, LayerFact::Presence { .. }))
            .map(|row| row.scope)
            .collect();
        assert_eq!(presence, [LayerScope::Global]);
        let mut targets = rows
            .iter()
            .filter(|row| matches!(row.fact, LayerFact::Hdr { .. }));
        assert_eq!(
            targets.next().map(|row| row.scope),
            Some(LayerScope::Extended { id: 0 })
        );
        assert!(targets.all(|row| row.scope == LayerScope::Extended { id: 0 }));
        Ok(())
    }

    #[test]
    fn malformed_global_group_without_layer_context_reports_one_failure() -> Result<(), Refusal> {
        // A global metadata group with a truncated content light payload.
        let bytes = [
            17, 0xa4, 31, 0, 0, 1, 16, 4, 0x64, 0, 0, 0, 0, 1, 1, 3, 232, 0x80,
        ];
        let query = Query {
            element: 0,
            offset: 1,
            source_len: bytes.len() as u64,
            selection: LayerDecodeSelection::Default,
        };
        let (evidence, rows) = inspect_input(bytes.as_slice(), query, &|| false)?;
        assert!(evidence.metadata_complete);
        assert!(
            matches!(
                rows.first(),
                Some(LayerRow {
                    scope: LayerScope::Global,
                    fact: LayerFact::Hdr {
                        content_light: studio_domain::layers::HdrField::Unavailable {
                            reason, offset: Some(1)
                        },
                        ..
                    },
                    ..
                }) if reason == "Malformed metadata"
            ),
            "{rows:?}"
        );
        assert_eq!(rows.len(), 3);
        Ok(())
    }

    /// A temporal delimiter, then one metadata OBU for each type.
    fn declared(types: u32) -> Result<(LayerEvidence, usize), Refusal> {
        let mut bytes = vec![1, 0x08];
        for kind in 0..types {
            // Types from 1 << 14 have three bytes and no defined payload.
            let value = (1 << 14) + kind;
            let [low, mid, high] = [value & 0x7f | 0x80, value >> 7 & 0x7f | 0x80, value >> 14]
                .map(|byte| byte.to_le_bytes()[0]);
            bytes.extend([6, 0x20, 0x08, low, mid, high, 0x80]);
        }
        let query = Query {
            element: 0,
            offset: bytes.len() as u64 - 6,
            source_len: bytes.len() as u64,
            selection: LayerDecodeSelection::Default,
        };
        let (evidence, rows) = inspect_input(bytes.as_slice(), query, &|| false)?;
        let metadata = rows
            .iter()
            .filter(|row| matches!(row.fact, LayerFact::Metadata { .. }))
            .count();
        Ok((evidence, metadata))
    }

    #[test]
    fn each_declaration_is_kept_up_to_the_memory_budget() -> Result<(), Refusal> {
        for (types, kept, limited) in [(3000, 3000, false), (70_000, MAX_DECLARATION_ROWS, true)] {
            let (evidence, metadata) = declared(types)?;
            assert_eq!((metadata, evidence.catalog_limited), (kept, limited));
        }
        Ok(())
    }

    #[test]
    fn output_hdr_requires_the_display_temporal_layer() -> std::io::Result<()> {
        let file = File::open("tests/inspect/fixtures/c19-hdr-metadata.obu")?;
        let len = file.metadata()?.len();
        let mut output = studio_domain::preview::OutputEvent {
            ordinal: 3,
            unit_offset: 814,
            unit_len: 621,
            extended_layer: 0,
            embedded_layer: 1,
            temporal_layer: 0,
            coded_offset: Some(1421),
            showing_offset: Some(1421),
            sequence_offset: Some(9),
            interval: None,
        };
        let selection = LayerDecodeSelection::Default;
        assert!(output_hdr(file.try_clone()?, len, selection, output, &|| false).is_some());
        // Keep the display location but simulate a different output layer.
        output.temporal_layer = 1;
        assert!(output_hdr(file, len, selection, output, &|| false).is_none());
        Ok(())
    }

    #[test]
    fn hdr_requires_a_complete_unit_and_honors_cancellation() -> Result<(), Refusal> {
        let bytes = include_bytes!("../../tests/inspect/fixtures/c19-hdr-metadata.obu");
        let truncated = &bytes[..805];
        let query = Query {
            element: 0,
            offset: 38,
            source_len: truncated.len() as u64,
            selection: LayerDecodeSelection::Default,
        };
        let (evidence, rows) = inspect_input(truncated, query, &|| false)?;
        assert!(!evidence.metadata_complete);
        assert!(evidence.temporal_unit.is_none());
        assert!(
            !rows
                .iter()
                .any(|row| matches!(row.fact, LayerFact::Hdr { .. }))
        );
        assert!(matches!(
            inspect_input(bytes.as_slice(), query, &|| true),
            Err(Refusal {
                code: AnalysisFailure::Cancelled,
                ..
            })
        ));
        assert!(matches!(
            inspect_input(
                bytes.as_slice(),
                Query {
                    offset: REPLAY_BYTES,
                    ..query
                },
                &|| false
            ),
            Err(Refusal {
                code: AnalysisFailure::LimitReached,
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn malformed_prefix_of_a_large_source_is_not_a_replay_limit() {
        let bytes = [1, 8, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80];
        let result = inspect_input(
            bytes.as_slice(),
            Query {
                element: 20,
                offset: 40,
                source_len: REPLAY_BYTES + 1,
                selection: LayerDecodeSelection::Default,
            },
            &|| false,
        );
        assert!(matches!(
            result,
            Err(Refusal {
                code: AnalysisFailure::Unsupported,
                ..
            })
        ));
    }
}
