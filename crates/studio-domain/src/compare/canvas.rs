// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Two explicit atlas selections. A decoder output ordinal cannot name a canvas.

use super::SampleDomain;
use crate::identity::DecodeLayers;
use crate::job::WirePath;
use crate::preview::{CanvasInputs, CanvasKey, PictureTarget};
use serde::{Deserialize, Serialize};

/// A whole document and the layout to compose without film grain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasRequest {
    /// Must be a document with a whole-file digest.
    pub target: PictureTarget,
    /// Canonical path at inspection.
    pub file: WirePath,
    /// Effective layout and selected unit.
    pub key: CanvasKey,
}

/// One decoded input to the entire composition, including inputs outside the sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanvasLayer {
    /// Selection-relative display ordinal, from zero.
    pub output: u64,
    /// Coded frame header byte.
    pub coded: u64,
    /// Display header byte.
    pub display: u64,
    /// Effective sequence header byte.
    pub sequence: u64,
    /// Effective layer configuration byte, if present.
    pub configuration: Option<u64>,
    /// Decoder layer identity.
    pub layers: DecodeLayers,
    /// Whether this picture supplies the mask.
    pub mask: bool,
}

/// A native observation from one global, nearest-neighbor canvas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanvasReading {
    /// The effective layout and unit.
    pub key: CanvasKey,
    /// Canvas geometry and common texture interpretation.
    pub domain: SampleDomain,
    /// All input pictures in display order.
    pub layers: Vec<CanvasLayer>,
    /// Native code value before conversion for display.
    pub value: u16,
    /// Exact inputs to this coordinate.
    pub inputs: CanvasInputs,
}
