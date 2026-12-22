// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compact coordinates for a fresh read. Reports never supply graph data.

use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::scopes::{ScopeQuery, SignalScope};

use super::{FileError, Preview, sha256};
use crate::render::scopes::{declarations, identity, measurement};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScopeLocation {
    pub query: ScopeQuery,
    pub selection: LayerDecodeSelection,
    signal_sha256: String,
    metadata_sha256: String,
}

impl ScopeLocation {
    pub(crate) fn new(
        query: ScopeQuery,
        selection: LayerDecodeSelection,
        data: &SignalScope,
    ) -> Result<Self, FileError> {
        Ok(Self {
            query,
            selection,
            signal_sha256: signal_hash(data),
            metadata_sha256: sha256(&serde_json::to_vec(&data.hdr)?),
        })
    }

    pub(super) fn valid(&self, len: u64) -> bool {
        let output = self.query.output;
        crate::preview::valid_scope(&self.query)
            && output.ordinal < len
            && output.unit_len > 0
            && output
                .unit_offset
                .checked_add(output.unit_len)
                .is_some_and(|end| end <= len)
            && [
                output.showing_offset,
                output.coded_offset,
                output.sequence_offset,
            ]
            .into_iter()
            .flatten()
            .all(|off| off < len)
            && [&self.signal_sha256, &self.metadata_sha256]
                .iter()
                .all(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    }

    pub(crate) fn matches(&self, data: &SignalScope) -> bool {
        self.signal_sha256 == signal_hash(data)
            && serde_json::to_vec(&data.hdr)
                .is_ok_and(|bytes| sha256(&bytes) == self.metadata_sha256)
    }
}

// Fixed-width little-endian words. The plane depth fixes the histogram
// length and the region width fixes the number of column pairs.
fn signal_hash(data: &SignalScope) -> String {
    let mut bytes = Vec::with_capacity((data.histogram.len() + data.columns.len()) * 4);
    for n in &data.histogram {
        bytes.extend_from_slice(&n.to_le_bytes());
    }
    for value in data.columns.iter().flatten() {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    sha256(&bytes)
}

pub(super) fn capture(
    text: &mut String,
    doc: &crate::analysis::Document,
    preview: &Preview,
) -> Result<Option<Box<ScopeLocation>>, FileError> {
    let Some((query, data)) = preview.report_scope(doc) else {
        if preview.scope_partial() && preview.scope_result().is_some() {
            text.push_str("Partial source scan. Studio omitted the native measurement.\n");
        }
        return Ok(None);
    };
    let selection = doc.layer_decode_selection();
    let location = ScopeLocation::new(*query, selection, data)?;
    let (title, summary, range) = measurement(query, data);
    let output = query.output;
    let byte = |v: Option<u64>| v.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    let _ = writeln!(
        text,
        "\nNative signal diagnostics\n{}\n{}\nTemporal unit at byte {} · {} bytes · Coded byte {} · Sequence byte {}",
        identity(query),
        crate::analysis::layers::selection_name(selection),
        output.unit_offset,
        output.unit_len,
        byte(output.coded_offset),
        byte(output.sequence_offset)
    );
    if let Some(color) = query.info.color {
        let _ = writeln!(
            text,
            "H.273 primaries {} · Transfer {} · Matrix {} · {} range",
            color.primaries,
            color.transfer,
            color.matrix,
            if color.full_range { "Full" } else { "Limited" }
        );
    } else {
        text.push_str("Color description unavailable.\n");
    }
    let _ = writeln!(
        text,
        "HDR declarations\n{}\nMeasured native codes · Visible plane coordinates from zero\n{title}\n{summary}\n{range}\nHistogram and column extrema SHA-256 {}\nNo display calibration, tone mapping or luminance conversion.\n",
        declarations(data),
        location.signal_sha256
    );
    Ok(Some(Box::new(location)))
}
