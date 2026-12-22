// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Project the parser's completed temporal unit into Layers. A readable
//! declaration need not establish an effective value.

use splot_core::hls_state::ancillary::MetadataPersistence;
use splot_core::types::{EmbeddedLayerId, ExtendedLayerId, TemporalLayerId};
use splot_parser::{HdrDeclaration, HdrMetadata, HdrStatus, HdrUncertainty, Parser};
use studio_domain::layers::{
    ContentState, HdrField, HdrOrigin, LayerFact, LayerRow, LayerScope, MasteringDisplay,
};

// With only global OBUs, a parser failure applies to every layer.
// Read it once and omit the target layer from the report.
pub(super) fn global_failure(parser: &Parser, temporal: TemporalLayerId) -> Option<LayerRow> {
    let metadata = parser.hdr_metadata(ExtendedLayerId::BASE, EmbeddedLayerId::BASE, temporal);
    Some(LayerRow {
        scope: LayerScope::Global,
        origin: None,
        fact: fact(
            Some(metadata),
            0,
            temporal.get(),
            false,
            &ContentState::Unavailable,
        )?,
    })
}

pub(super) fn fact(
    metadata: Option<HdrMetadata>,
    embedded: u8,
    temporal: u8,
    seen: bool,
    content: &ContentState,
) -> Option<LayerFact> {
    let metadata = metadata?;
    let hdr_transfer = matches!(
        content,
        ContentState::Signaled {
            color_codes: Some([_, 16 | 18, _]),
            ..
        }
    );
    if !seen
        && !hdr_transfer
        && !relevant(&metadata.content_light)
        && !relevant(&metadata.mastering_display)
    {
        return None;
    }
    Some(declarations(metadata, embedded, temporal))
}

pub(super) fn declarations(metadata: HdrMetadata, embedded: u8, temporal: u8) -> LayerFact {
    LayerFact::Hdr {
        embedded,
        temporal,
        content_light: field(metadata.content_light, HdrDeclaration::light_bounds),
        mastering_display: field(metadata.mastering_display, |display| MasteringDisplay {
            coordinates: display.chromaticities(),
            luminance: display.luminance_codes(),
        }),
    }
}

fn relevant<V>(state: &HdrStatus<V>) -> bool {
    !matches!(
        state,
        HdrStatus::Absent
            | HdrStatus::Unresolved {
                reason: HdrUncertainty::Context,
                declaration: None
            }
    )
}

fn field<V, W>(state: HdrStatus<V>, read: impl FnOnce(&HdrDeclaration<V>) -> W) -> HdrField<W> {
    let (source, unresolved) = match state {
        HdrStatus::Absent => return HdrField::Absent,
        HdrStatus::Effective(source) => (source, None),
        HdrStatus::Unresolved {
            reason,
            declaration,
        } => {
            let (message, offset) = match reason {
                HdrUncertainty::Context => ("Missing layer or color context", None),
                HdrUncertainty::ExternalScope => ("Scope requires external information", None),
                HdrUncertainty::Reserved => ("Reserved scope or lifetime", None),
                HdrUncertainty::Enhanced => ("Enhanced update with unknown field coverage", None),
                HdrUncertainty::Malformed(at) => ("Malformed metadata", Some(at.get())),
                HdrUncertainty::Limit(at) => ("HDR operation limit reached", Some(at.get())),
                HdrUncertainty::Frame => ("Unclear frame boundary", None),
                _ => ("Unknown metadata state", None),
            };
            let Some(source) = declaration else {
                return HdrField::Unavailable {
                    reason: message.into(),
                    offset,
                };
            };
            (source, Some(message.into()))
        }
    };
    let origin = source.origin;
    HdrField::Declared {
        origin: HdrOrigin {
            offset: origin.offset.get(),
            size: origin.size,
            group_index: origin.group_index,
            scope: super::scope(origin.header.extended_layer_id),
            embedded: origin.header.embedded_layer_id.get(),
            temporal: origin.header.temporal_layer_id.get(),
            inherited_from: source.inherited_from.map(super::EmbeddedLayerId::get),
            suffix: origin.suffix,
            layer_idc: origin.layer_idc,
            persistence_idc: origin.persistence_idc,
            lifetime: match MetadataPersistence::from_idc(origin.persistence_idc) {
                MetadataPersistence::Global => "Sequence",
                MetadataPersistence::Basic => "Until replacement or cancellation",
                MetadataPersistence::No => "Current frame",
                MetadataPersistence::Enhanced => "Enhanced persistence",
                MetadataPersistence::Reserved => "Reserved persistence",
            }
            .into(),
            xlayer_map: origin.xlayer_map,
            embedded_map: origin.mlayer_map,
        },
        value: read(&source),
        unresolved,
    }
}
