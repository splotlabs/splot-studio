// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A bookmark stores a recipe. Only the worker can produce the sample values.

use serde::{Deserialize, Serialize};
use studio_domain::analysis::SourceDigest;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{CanvasKey, SamplePoint};

/// The file and the exact composition to reproduce. The file hash covers all
/// streams and metadata. No external files or film grain are accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanvasLocation {
    /// Digest of the whole document.
    pub digest: SourceDigest,
    /// Decoder selection, independent of the visible row filter.
    pub selection: LayerDecodeSelection,
    /// Global layout and selected temporal unit.
    pub key: CanvasKey,
}

/// Native coordinate and both outputs. Format 17 fixes nearest sampling without grain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanvasPair {
    /// Codec commit that interpreted both layouts.
    pub codec: String,
    /// Reference and candidate.
    pub sides: [CanvasLocation; 2],
    /// The same native plane and coordinate in both canvases.
    pub point: SamplePoint,
}

impl CanvasPair {
    pub(crate) fn valid(&self) -> bool {
        super::task_result::valid_revision(&self.codec)
            && self.sides.iter().all(|side| {
                super::file::valid_digest(&side.digest)
                    && side.key.id < 8
                    && [side.key.offset, side.key.layout]
                        .into_iter()
                        .all(|byte| u64::from(byte) < side.digest.bytes && byte < 128 * 1024 * 1024)
            })
    }

    pub(crate) fn label(&self) -> String {
        let p = self.point;
        format!("Canvas A/B · {:?} ({}, {})", p.plane, p.x, p.y)
    }
}

use crate::analysis::layers::selection_name;
use std::fmt::Write as _;
use studio_domain::compare::{Compatibility, canvas::CanvasReading, compare_sample_domains};
use studio_domain::preview::{CanvasInputs, GrainPolicy};

pub(crate) fn summary(point: SamplePoint, [a, b]: &[CanvasReading; 2]) -> String {
    format!(
        "{:?} ({}, {}) · A {} · B {} · B − A {:+}",
        point.plane,
        point.x,
        point.y,
        a.value,
        b.value,
        i32::from(b.value) - i32::from(a.value)
    )
}

pub(crate) fn side_text(location: &CanvasLocation, reading: &CanvasReading) -> String {
    let key = reading.key;
    let mode = if reading.layers.iter().any(|l| l.mask) {
        4
    } else {
        3
    };
    let inputs = match reading.inputs {
        CanvasInputs::Background => "Background only".to_owned(),
        CanvasInputs::Single { source } => format!(
            "Stream {} · {:?} ({}, {})",
            source.layers.extended, source.point.plane, source.point.x, source.point.y
        ),
        CanvasInputs::Blend {
            texture,
            mask,
            mask_value,
            texture_value,
            background,
        } => format!(
            "Texture {} · {:?} ({}, {}) = {}\nMask {} · Y ({}, {}) = {} · Background {}",
            texture.layers.extended,
            texture.point.plane,
            texture.point.x,
            texture.point.y,
            texture_value,
            mask.layers.extended,
            mask.point.x,
            mask.point.y,
            mask_value,
            background
        ),
    };
    format!(
        "Atlas {} · Mode {mode} · Byte {} · Layout {}\n{} · SHA-256 {}…\n{inputs}",
        key.id,
        key.offset,
        key.layout,
        selection_name(location.selection),
        location.digest.sha256.get(..12).unwrap_or_default()
    )
}

impl CanvasPair {
    pub(super) fn report(&self, text: &mut String, readings: &[CanvasReading; 2]) {
        let _ = writeln!(
            text,
            "\nCanvas comparison\n    {}",
            summary(self.point, readings)
        );
        let _ = writeln!(
            text,
            "    Splot {}. Nearest sampling. Film grain off. The user selected both units.",
            self.codec
        );
        let _ = writeln!(
            text,
            "    Evidence for global modes 3 and 4 is limited to c15-canvas and c15-alpha-lifetime. No external layers."
        );
        let [a, b] = readings;
        if let Compatibility::Exact { undeclared } =
            compare_sample_domains(Some(a.domain), Some(b.domain), GrainPolicy::Skip)
            && !undeclared.is_empty()
        {
            let _ = writeln!(
                text,
                "    Native codes only. Undeclared properties {undeclared:?}."
            );
        }
        for ((label, side), reading) in ["A", "B"].into_iter().zip(&self.sides).zip(readings) {
            let d = reading.domain;
            let _ = writeln!(
                text,
                "    {label} · SHA-256 {} · {} bytes · {} × {} · {} bit · {:?}",
                side.digest.sha256, side.digest.bytes, d.width, d.height, d.bit_depth, d.chroma
            );
            for line in side_text(side, reading).lines() {
                let _ = writeln!(text, "        {line}");
            }
            for layer in &reading.layers {
                let l = layer.layers;
                let config = layer
                    .configuration
                    .map_or_else(|| "none".into(), |byte| byte.to_string());
                let _ = writeln!(
                    text,
                    "        {} · Stream {} · Embedded {} · Temporal {} · Output index {} (from zero) · Coded {} · Display {} · Sequence {} · Configuration {config}",
                    if layer.mask { "Mask" } else { "Texture" },
                    l.extended,
                    l.embedded,
                    l.temporal,
                    layer.output,
                    layer.coded,
                    layer.display,
                    layer.sequence
                );
            }
        }
    }
}
