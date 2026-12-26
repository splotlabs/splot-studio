// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Display native layer facts without deriving codec semantics in Studio.

use std::fmt::Write as _;

use studio_domain::layers::{
    AtlasGeometry, CanvasStatus, ContentState, HdrField, HdrOrigin, LayerDecodeSelection,
    LayerFact, LayerRow, LayerScope, MasteringDisplay, MetadataDeclaration,
    OperatingPointLayerSource, OperatingPointLayers, ProfileTierLevel,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Detail {
    pub label: String,
    pub value: String,
    pub context: String,
    pub origin: Option<u64>,
    pub request: Option<LayerDecodeSelection>,
    pub canvas: Option<u8>,
}

#[expect(
    clippy::too_many_lines,
    reason = "Each wire fact has a distinct set of display fields."
)]
pub(crate) fn detail_rows(row: LayerRow) -> Vec<Detail> {
    let scope = scope_name(row.scope);
    let target_name = |embedded, temporal| match row.scope {
        LayerScope::Global => scope.clone(),
        LayerScope::Extended { .. } => format!("{scope}, embedded {embedded}, temporal {temporal}"),
    };
    let mut details = Vec::new();
    match row.fact {
        LayerFact::Presence {
            embedded,
            temporal,
            count,
            last,
            member,
        } => {
            let name = match row.scope {
                LayerScope::Global => scope,
                LayerScope::Extended { id } => {
                    format!("Extended {id}, embedded {embedded}, temporal {temporal}")
                }
            };
            let units = if count == 1 { "unit" } else { "units" };
            details.push(detail(
                name,
                format!("{} {units} so far, the last at byte {last}", crate::present::count(count)),
                match (row.scope, member) {
                    (LayerScope::Global, _) => "These units apply to all layers.",
                    (_, Some(true)) => "The requested operating point includes this layer.",
                    (_, Some(false)) => "The requested operating point excludes this layer.",
                    (_, None) => "Studio cannot tell if the operating point includes this layer.",
                },
                row.origin,
            ));
        }
        LayerFact::OperatingPoint {
            set,
            point,
            reset,
            xlayer_map,
            profiles,
            layers,
            layer_info_mode,
            priority,
            intent,
            reserved,
        } => {
            let mut details_row = detail(
                point.map_or_else(
                    || format!("Operating-point set {set}"),
                    |point| format!("Operating-point set {set}, point {point}"),
                ),
                with_codes(
                    if reset {
                        "Set reset signaled"
                    } else {
                        "Declared operating point"
                    },
                    &[
                        optional_hex("Extended-layer map", xlayer_map),
                        optional("Embedded-layer information mode", layer_info_mode),
                        optional("Priority code", priority),
                        optional("Intent code", intent),
                        optional_hex("Reserved bits", reserved.map(u32::from)),
                    ],
                ),
                &scope,
                row.origin,
            );
            details_row.request = point.map(|point| LayerDecodeSelection::OperatingPoint {
                scope: row.scope,
                set,
                point,
            });
            details.push(details_row);
            details.extend(layers.iter().map(|layer| point_layers(layer, &scope, row.origin)));

            details.extend(
                profiles
                    .iter()
                    .map(|profile| profile_row(profile, &scope, row.origin)),
            );
        }
        LayerFact::Configuration {
            global_id,
            local_id,
            xlayer_map,
            profiles,
            dependencies,
            atlas_id,
            reserved_nonzero,
        } => {
            details.push(detail(
                "Layer configuration record",
                with_codes(
                    "Declared configuration",
                    &[
                        Some(format!("Global ID {global_id}")),
                        optional("Local ID", local_id),
                        optional("Atlas ID", atlas_id),
                        optional_hex("Extended-layer map", xlayer_map),
                        reserved_nonzero.then(|| "Nonzero reserved bits".into()),
                    ],
                ),
                &scope,
                row.origin,
            ));
            details.extend(
                profiles
                    .iter()
                    .map(|profile| profile_row(profile, &scope, row.origin)),
            );
            details.extend(dependencies.into_iter().map(|entry| {
                let layer = entry.mlayer.map_or_else(
                    || format!("Extended layer {}", entry.xlayer),
                    |embedded| format!("Extended layer {}, embedded {embedded}", entry.xlayer),
                );
                detail(
                    "Layer dependencies",
                    format!("{layer} · {:#010x}", entry.mask),
                    &scope,
                    row.origin,
                )
            }));
        }
        LayerFact::Atlas { id, geometry, segments } => {
            let layout = atlas_geometry(geometry);
            details.push(detail(format!("Declared atlas {id}"), format!("{layout} · Segments {segments}"), &scope, row.origin));
        }
        LayerFact::AtlasRegion { id, index, label, stream, area, alpha } => {
            let source = stream.map_or_else(|| "No stream ID".into(), |x| format!("Stream {x}"));
            let role = if alpha { "Alpha" } else { "Texture" };
            details.push(detail(
                format!("Atlas {id} · Segment {index} · Label {label}"),
                format!("{source} · {role} · {} × {} at x {}, y {}", area.width, area.height, area.x, area.y),
                &format!("{scope} · Declared rectangle"), row.origin,
            ));
        }
        LayerFact::Canvas { id, status } => {
            let name = id.map_or_else(|| "Canvas check".into(), |id| format!("Atlas {id} · Canvas check"));
            let verified = matches!(status, CanvasStatus::Verified { .. }) && row.scope == LayerScope::Global && row.origin.is_some();
            let mut item = detail(name, canvas_status(status), &format!("{scope} · Selected temporal unit"), row.origin);
            if verified {
                item.canvas = id;
            }
            details.push(item);
        }
        LayerFact::AtlasOutput { id, layout, configuration, segment, label, output, layers, coded, sequence } => {
            let output = crate::present::number(output);
            let identity = format!("Extended layer {} · Embedded {} · Temporal {}", layers.extended, layers.embedded, layers.temporal);
            details.push(detail(format!("Output {output} · Atlas {id}"),
                with_codes(&identity, &[optional("Segment", segment), optional("Label", label)]), &scope, row.origin));
            for (name, offset) in [
                ("Active layout", layout),
                ("Layer configuration", configuration),
                ("Sequence header", Some(sequence)),
                ("Coded frame", Some(coded)),
            ] {
                if let Some(byte) = offset {
                    details.push(detail(name, format!("Output {output} · Extended layer {}", layers.extended), &scope, Some(byte)));
                }
            }
        }
        LayerFact::InvalidAtlas => details.push(detail(
            "Atlas unavailable", "Studio cannot read this layout. Check the OBU in Syntax.", &scope, row.origin,
        )),
        LayerFact::Composition {
            streams,
            profile,
            level,
            high_tier,
            substreams,
        } => {
            details.push(detail(
                "Multistream decoder operation",
                format!("Declared streams {streams} · Profile code {profile} · {} tier · Level index {level}", tier_name(high_tier)),
                &scope,
                row.origin,
            ));
            details.extend(
                substreams
                    .iter()
                    .map(|profile| profile_row(profile, &scope, row.origin)),
            );
        }
        LayerFact::SequenceHeader { id, max_width, max_height, profile, level, high_tier } => details.push(detail(
            format!("Sequence header {id}"),
            format!("Declared maximum coded size {max_width} × {max_height} · Profile code {profile} · {} tier · Level index {level}", tier_name(high_tier)),
            &scope,
            row.origin,
        )),
        LayerFact::ContentInterpretation { embedded, value } => {
            let scope = format!("{scope}, embedded {embedded}");
            content(&mut details, &scope, row.origin, value);
        }
        LayerFact::Hdr {
            embedded,
            temporal,
            content_light,
            mastering_display,
        } => {
            let target = target_name(embedded, temporal);
            details.push(hdr_field("Content light", &target, content_light, light_levels));
            details.push(hdr_field(
                "Mastering display",
                &target,
                mastering_display,
                display_volume,
            ));
        }
        LayerFact::Metadata { name, declaration } => {
            details.push(detail("Metadata OBU", name, &scope, row.origin));
            if let Some(declaration) = declaration.as_ref() {
                details.push(metadata_declaration(declaration, &scope, row.origin));
            }
        }
    }
    details
}

fn atlas_geometry(geometry: AtlasGeometry) -> String {
    match geometry {
        AtlasGeometry::Enhanced { columns, rows } => {
            format!("Enhanced grid · {columns} columns × {rows} rows")
        }
        AtlasGeometry::Basic { width, height } => format!("Basic · {width} × {height}"),
        AtlasGeometry::Single { width, height } => {
            format!("Single · Nominal size {width} × {height}")
        }
        AtlasGeometry::Multistream {
            width,
            height,
            alpha,
        } => {
            let mode = if alpha {
                "Multistream with alpha"
            } else {
                "Multistream"
            };
            format!("{mode} · {width} × {height}")
        }
    }
}

fn canvas_status(status: CanvasStatus) -> String {
    match status {
        CanvasStatus::Verified {
            width,
            height,
            depth,
        } => format!(
            "Verified · {width} × {height} · {depth}-bit · Nearest neighbor · Grain skipped"
        ),
        CanvasStatus::MissingPicture { extended } => format!(
            "Missing picture from extended layer {extended}. Check the operating point and input."
        ),
        CanvasStatus::MissingLayout => {
            "No layout in the stream. An external atlas may be required.".into()
        }
        CanvasStatus::Unsupported => "Studio does not render this atlas configuration.".into(),
        CanvasStatus::Unavailable { reason } => format!("Unavailable · {reason}"),
    }
}

fn point_layers(layer: &OperatingPointLayers, scope: &str, origin: Option<u64>) -> Detail {
    let label = format!("Operating-point layers · Extended layer {}", layer.xlayer);
    let value = match &layer.source {
        OperatingPointLayerSource::Absent => "Embedded and temporal maps are not signaled".into(),
        OperatingPointLayerSource::Unknown => "Layer map source unavailable".into(),
        OperatingPointLayerSource::Inherited { set, point } => {
            format!("References set {set}, point {point}")
        }
        OperatingPointLayerSource::Explicit {
            embedded_mask,
            temporal_masks,
        } => {
            let mut value = format!("Embedded-layer map {embedded_mask:#x}");
            for (embedded, temporal_mask) in temporal_masks {
                let _ = write!(
                    value,
                    " · Embedded {embedded} temporal map {temporal_mask:#x}"
                );
            }
            value
        }
    };
    detail(label, value, scope, origin)
}

fn metadata_declaration(
    metadata: &MetadataDeclaration,
    scope: &str,
    origin: Option<u64>,
) -> Detail {
    let embedded_maps = (!metadata.embedded_maps.is_empty()).then(|| {
        let maps = metadata
            .embedded_maps
            .iter()
            .map(|mask| format!("{mask:#x}"))
            .collect::<Vec<_>>();
        format!("Embedded-layer maps {}", maps.join(", "))
    });
    detail(
        "Metadata scope and lifetime",
        with_codes(
            &format!(
                "Type code {} · {}",
                metadata.type_id,
                if metadata.suffix { "Suffix" } else { "Prefix" }
            ),
            &[
                metadata.cancel.then(|| "Cancellation signaled".into()),
                optional("Scope code", metadata.layer_idc),
                optional("Persistence code", metadata.persistence_idc),
                optional_hex("Extended-layer map", metadata.xlayer_map),
                embedded_maps,
                optional_hex("Reserved bits", metadata.reserved.map(u32::from)),
            ],
        ),
        scope,
        origin,
    )
}

fn content(details: &mut Vec<Detail>, scope: &str, origin: Option<u64>, value: ContentState) {
    let label = "Effective content interpretation";
    match value {
        ContentState::Unavailable => {
            details.push(detail(label, "Unavailable at this position", scope, origin));
        }
        ContentState::Unspecified {
            reset,
            inherited_from,
        } => {
            let value = if inherited_from.is_empty() {
                "Unspecified after the random-access reset".into()
            } else {
                format!("Unspecified · {}", inheritance(&inherited_from))
            };
            details.push(detail(label, value, scope, Some(reset)));
        }
        ContentState::Signaled {
            reset,
            sequence_header,
            inherited_from,
            scan_type,
            color_description,
            color_codes,
            full_range,
            chroma_position,
            sample_aspect_ratio,
            timing,
            reserved,
        } => {
            let source = if inherited_from.is_empty() {
                "Signaled for this layer".to_owned()
            } else {
                inheritance(&inherited_from)
            };
            details.push(detail(label, source, scope, origin));
            let color = color_codes.map_or_else(
                || "Color primaries, transfer and matrix unspecified".into(),
                |[primaries, transfer, matrix]| {
                    let name = match transfer {
                        2 => " (unspecified)",
                        16 => " (PQ)",
                        18 => " (HLG)",
                        _ => "",
                    };
                    format!(
                        "Color primaries {primaries} · Transfer {transfer}{name} · Matrix {matrix}"
                    )
                },
            );
            details.push(detail(
                "Color and scan",
                with_codes(
                    &color,
                    &[
                        Some(format!("Scan type code {scan_type}")),
                        optional("Color description code", color_description),
                        full_range
                            .map(|range| if range { "Full range" } else { "Limited range" }.into()),
                        chroma_position.map(|[x, y]| format!("Chroma positions {x}, {y}")),
                        (reserved != 0).then(|| format!("Reserved bits {reserved:#x}")),
                    ],
                ),
                scope,
                origin,
            ));
            let aspect = match sample_aspect_ratio {
                Some([0, 0]) => "Sample aspect ratio unspecified".into(),
                Some([width, height]) => format!("Sample aspect ratio {width}:{height}"),
                None => "Sample aspect ratio unavailable".into(),
            };
            let timing = timing.map_or_else(
                || "Timing unspecified".into(),
                |[units, rate]| format!("Display tick {units}/{rate} s"),
            );
            details.push(detail(
                "Aspect ratio and timing",
                format!("{aspect} · {timing}"),
                scope,
                origin,
            ));
            details.push(detail(
                "Metadata lifetime",
                "Random-access frame reset",
                scope,
                Some(reset),
            ));
            details.push(detail(
                "Activated sequence header",
                if sequence_header.is_some() {
                    "In-stream header"
                } else {
                    "In-stream header unavailable"
                },
                scope,
                sequence_header,
            ));
        }
    }
}

fn inheritance(layers: &[u8]) -> String {
    if let [layer] = layers {
        return format!("Inherited from embedded layer {layer}");
    }
    let path = layers
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(" → ");
    format!("Inherited from embedded layers {path}")
}

fn tier_name(high_tier: bool) -> &'static str {
    if high_tier { "High" } else { "Main" }
}

fn profile_row(profile: &ProfileTierLevel, scope: &str, origin: Option<u64>) -> Detail {
    detail(
        format!(
            "Profile, tier and level · Extended layer {}",
            profile.xlayer
        ),
        with_codes(
            &format!(
                "Profile code {} · {} tier · Level index {}",
                profile.profile,
                tier_name(profile.high_tier),
                profile.level
            ),
            &[optional_hex(
                "Reserved bits",
                profile.reserved.map(u32::from),
            )],
        ),
        scope,
        origin,
    )
}

fn detail(
    label: impl Into<String>,
    value: impl Into<String>,
    context: &str,
    origin: Option<u64>,
) -> Detail {
    Detail {
        label: label.into(),
        value: value.into(),
        context: context.into(),
        origin,
        request: None,
        canvas: None,
    }
}

fn scope_name(scope: LayerScope) -> String {
    match scope {
        LayerScope::Global => "Global scope".into(),
        LayerScope::Extended { id } => format!("Extended layer {id}"),
    }
}

pub(crate) fn selection_name(selection: LayerDecodeSelection) -> String {
    match selection {
        LayerDecodeSelection::Default => "Stream default".into(),
        LayerDecodeSelection::OperatingPoint { scope, set, point } => {
            format!("{} · Set {set}, point {point}", scope_name(scope))
        }
        LayerDecodeSelection::EmbeddedLayer { id } => format!("Embedded layer {id} only"),
    }
}

fn optional(label: &str, value: Option<impl std::fmt::Display>) -> Option<String> {
    value.map(|value| format!("{label} {value}"))
}

fn optional_hex(label: &str, value: Option<u32>) -> Option<String> {
    value.map(|value| format!("{label} {value:#x}"))
}

fn with_codes(first: &str, codes: &[Option<String>]) -> String {
    let mut line = first.to_owned();
    for code in codes.iter().flatten() {
        line.push_str(" · ");
        line.push_str(code);
    }
    line
}

fn hdr_field<V>(
    label: &str,
    target: &str,
    field: HdrField<V>,
    show: impl FnOnce(V) -> String,
) -> Detail {
    match field {
        HdrField::Absent => detail(label, "No applicable declaration", target, None),
        HdrField::Unavailable { reason, offset } => {
            detail(label, format!("Unresolved · {reason}"), target, offset)
        }
        HdrField::Declared {
            value,
            origin,
            unresolved,
        } => {
            let title = if unresolved.is_some() {
                format!("{label} · Unresolved")
            } else {
                format!("{label} · Declared")
            };
            let mut text = show(value);
            if let Some(reason) = unresolved {
                text.push_str(" · ");
                text.push_str(&reason);
            }
            detail(
                title,
                text,
                &hdr_context(target, &origin),
                Some(origin.offset),
            )
        }
    }
}

fn hdr_context(target: &str, origin: &HdrOrigin) -> String {
    let mut context = target.to_owned();
    if let Some(layer) = origin.inherited_from {
        let _ = write!(context, " · Inherited from embedded layer {layer}");
    }
    let position = if origin.suffix { "Suffix" } else { "Prefix" };
    let lifetime = &origin.lifetime;
    let _ = write!(
        context,
        " · {lifetime} ({}) · {position} · {} B",
        origin.persistence_idc, origin.size
    );
    if let Some(i) = origin.group_index {
        let _ = write!(context, " · Group index {i}");
    }
    let source = format!(
        "{}, embedded {}, temporal {}",
        scope_name(origin.scope),
        origin.embedded,
        origin.temporal
    );
    if source != target {
        let _ = write!(context, " · Source {source}");
    }
    let _ = write!(context, " · Scope code {}", origin.layer_idc);
    with_codes(
        &context,
        &[
            optional_hex("Extended mask", origin.xlayer_map),
            optional_hex("Embedded mask", origin.embedded_map.map(u32::from)),
        ],
    )
}

fn light_levels(values: [Option<u16>; 2]) -> String {
    let [cll, fall] =
        values.map(|v| v.map_or_else(|| "unspecified".into(), |v| format!("{v} cd/m²")));
    format!("MaxCLL {cll} · MaxFALL {fall}")
}

fn display_volume(display: MasteringDisplay) -> String {
    let [min, max] = display.luminance.map(|v| {
        v.map_or_else(
            || "unspecified".into(),
            |v| format!("{}.{:04} cd/m²", v / 10000, v % 10000),
        )
    });
    let mut line = format!("Min {min} · Max {max}");
    for (name, pair) in ["P0", "P1", "P2", "White"]
        .into_iter()
        .zip(display.coordinates)
    {
        let [x, y] = pair.map(|v| {
            v.map_or_else(
                || "unspecified".into(),
                |v| format!("0.{:05}", u32::from(v) * 2),
            )
        });
        let _ = write!(line, "\n{name} (x {x}, y {y})");
    }
    line
}
