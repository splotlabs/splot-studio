// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One output and one header role per query. The decoder links presentation
//! to coding order. A byte location only identifies evidence within one file.

use serde::{Deserialize, Serialize};

use super::{AlignmentBasis, ComparisonSetup, Side};
use crate::analysis::{ObuFact, SourceDigest};
use crate::syntax::{SyntaxSpan, SyntaxSummary, SyntaxValue};
use crate::timeline::TimelineEntry;

/// Version of the correspondence and field comparison rules.
pub const HEADER_SCHEMA: u16 = 1;

/// A verified identity scan of an open document in the inspect process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderSource {
    /// Open document ID.
    pub document: u64,
    /// Identity scan request ID.
    pub scan: u64,
    /// Expected digest of the complete file.
    pub digest: SourceDigest,
}

/// Select the OBU by its relation to the output, including redisplays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderRole {
    /// Sequence active when the frame was coded.
    Sequence,
    /// First coded OBU of the displayed frame.
    Coded,
    /// OBU that requested display of this output.
    Showing,
}

impl HeaderRole {
    /// File byte of this OBU header in the decoder index.
    #[must_use]
    pub const fn offset(self, entry: &TimelineEntry) -> Option<u64> {
        match self {
            Self::Sequence => Some(entry.sequence_offset),
            Self::Coded => Some(entry.coded_offset),
            Self::Showing => entry.showing_offset,
        }
    }
}

/// A request for one page of canonical fields. The worker resolves the
/// partner from its own indexes and the requested comparison policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderQuery {
    /// Required comparison schema.
    pub schema: u16,
    /// Required syntax schema.
    pub syntax_schema: u16,
    /// Required identity schema.
    pub identity_schema: u32,
    /// Splot revision of the comparison.
    pub codec_revision: String,
    /// Stream paths, operating points, grain and alignment policy.
    pub setup: ComparisonSetup,
    /// Reference document.
    pub a: HeaderSource,
    /// Other document.
    pub b: HeaderSource,
    /// Side on which the user selected an output.
    pub anchor: Side,
    /// Zero-based display ordinal on the selected side.
    pub output: u64,
    /// Header to inspect for each output.
    pub role: HeaderRole,
    /// Start of the page in canonical field order.
    pub first: u32,
}

/// One output and the OBU selected through its native identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderEvidence {
    /// Operating point used to resolve the output.
    pub selection: crate::layers::LayerDecodeSelection,
    /// Includes coded, showing and active sequence header locations.
    pub entry: TimelineEntry,
    /// Element index in the open document.
    pub element: u64,
    /// OBU index, containing packet and exact byte spans.
    pub obu: ObuFact,
    /// What the parser could observe.
    pub syntax: SyntaxSummary,
}

/// A named part of the parser's scope stack.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldScope {
    /// Canonical AV2 structure name.
    Structure(String),
    /// Loop name and iteration.
    Item(String, u64),
    /// Branch expression and outcome.
    Branch(String, bool),
}

/// A field and its provenance. An absent field can have an inferred value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldFact {
    /// Descriptor, typed value and exact bit location when available.
    Signaled(String, SyntaxValue, Option<SyntaxSpan>),
    /// Controlling condition and inferred value, if specified.
    Absent(String, Option<SyntaxValue>),
    /// The parser reported this name more than once in the same scope.
    Ambiguous,
}

/// Relation between two observations. These outcomes apply only to one field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldRelation {
    /// Same value and provenance at the same location.
    Same,
    /// Same value and provenance at another location.
    Moved,
    /// Different value, coding descriptor or provenance.
    Changed,
    /// Only side A recorded this key.
    OnlyA,
    /// Only side B recorded this key.
    OnlyB,
    /// The same key has several candidates.
    Ambiguous,
    /// A value or its scope is unknown, or capture of the other side is incomplete.
    Unknown,
}

/// One canonical key and the evidence on both sides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderField {
    /// Outermost scope first.
    pub scope: Vec<FieldScope>,
    /// Canonical AV2 field name.
    pub name: String,
    /// Reference observation.
    pub a: Option<FieldFact>,
    /// Other observation.
    pub b: Option<FieldFact>,
    /// Relation of these observations.
    pub relation: FieldRelation,
}

/// Result for one output. An empty field page alone never proves equality.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeaderMatch {
    /// The selected output has no partner under the chosen policy.
    Unmatched,
    /// The policy cannot establish a unique output pair.
    Ambiguous(String),
    /// The decoder linked both outputs to headers.
    Matched {
        /// Both syntax traces are complete for the modeled syntax and all keys are comparable.
        complete: bool,
        /// Number of distinct keys across both traces, before paging.
        total: u32,
        /// A bounded page in canonical key order.
        fields: Vec<HeaderField>,
    },
}

/// Path-free evidence bound to two scan generations and the alignment basis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderReport {
    /// Header comparison schema.
    pub schema: u16,
    /// Splot revision used on both sides.
    pub codec_revision: String,
    /// Verified sources in A, B order.
    pub sources: [HeaderSource; 2],
    /// Grain policy of both verified scans.
    pub grain: crate::preview::GrainPolicy,
    /// Policy that located the partner.
    pub basis: AlignmentBasis,
    /// Selected OBU role.
    pub role: HeaderRole,
    /// Reference locator, when available.
    pub a: Option<HeaderEvidence>,
    /// Other locator, when available.
    pub b: Option<HeaderEvidence>,
    /// First field on this page.
    pub first: u32,
    /// Correspondence and observed differences.
    pub result: HeaderMatch,
}
