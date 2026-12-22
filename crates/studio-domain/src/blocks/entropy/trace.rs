// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Comparison of two captures of the same logical decoder operations.

use serde::{Deserialize, Serialize};

use super::{EntropyEvidence, EntropySymbol, MAX_ENTROPY_EVENTS};
use crate::analysis::SourceDigest;
use crate::blocks::{BlockCoverage, BlockFrame};
use crate::layers::LayerDecodeSelection;

/// Maximum size of a trace file. It holds the largest page.
pub const MAX_ENTROPY_TRACE_BYTES: u64 = MAX_ENTROPY_EVENTS as u64 * 1024;

/// One path-free entropy page and its source binding. The file version and
/// the codec's operation schema evolve independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntropyTrace {
    /// File format version.
    pub version: u16,
    /// Digest of the whole source file.
    pub source: SourceDigest,
    /// Coded frame, sequence and layer identity.
    pub frame: BlockFrame,
    /// Decoder operating point.
    pub selection: LayerDecodeSelection,
    /// Reason capture ended.
    pub coverage: BlockCoverage,
    /// Semantic operations in scope order.
    pub page: EntropyEvidence,
}

/// The first field that differs at an aligned operation.
#[derive(Debug, PartialEq, Eq)]
pub struct TraceDifference {
    /// Logical field and boundary.
    pub field: &'static str,
    /// Value in the active decoder.
    pub current: String,
    /// Value in the imported trace.
    pub imported: String,
}

/// Comparison stops at the first difference or unproven correspondence.
#[derive(Debug, PartialEq, Eq)]
pub enum EntropyComparison {
    /// The common prefix matches. Only two complete pages from zero can
    /// establish equality of the whole scope.
    Equal {
        /// Number of matching operations, counting a bypass run once.
        matched: usize,
        /// Both captures cover the whole scope.
        complete: bool,
    },
    /// The paths can no longer be paired.
    Unaligned {
        /// Number of preceding matched operations.
        matched: usize,
    },
    /// An aligned operation differs.
    Different {
        /// Number of preceding matched operations.
        matched: usize,
        /// First differing field in boundary order.
        difference: TraceDifference,
    },
}

impl EntropyTrace {
    /// Checks the imported page under the same invariants as a worker reply.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.version == 1
            && self.source.sha256.len() == 64
            && self
                .source
                .sha256
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            && self.frame.coded_offset < self.source.bytes
            && self.frame.sequence_offset < self.source.bytes
            && self.page.tile_payload_bytes <= self.source.bytes
            && self.page.scope.is_valid()
            && !self.page.symbols.is_empty()
            && !matches!(
                self.coverage,
                BlockCoverage::FrameNotFound | BlockCoverage::Unavailable
            )
            && self.page.matches(
                self.page.scope,
                self.page.start,
                MAX_ENTROPY_EVENTS,
                self.coverage == BlockCoverage::Complete,
            )
    }

    /// Compares the logical state and decoded values. Cost estimates and
    /// implementation registers are outside this comparison.
    ///
    /// # Errors
    /// Refuses invalid evidence or a different source, schema or capture scope.
    pub fn compare(&self, other: &Self) -> Result<EntropyComparison, &'static str> {
        let (a, b) = (&self.page, &other.page);
        if self.version != other.version
            || a.schema != b.schema
            || a.spec != b.spec
            || a.codec_revision != b.codec_revision
        {
            return Err("The trace format, AV2 specification or codec revision differs.");
        }
        if self.source != other.source {
            return Err("The trace belongs to another source.");
        }
        if self.frame != other.frame
            || self.selection != other.selection
            || a.scope != b.scope
            || a.tile_payload_bytes != b.tile_payload_bytes
        {
            return Err("The frame, layers, operating point, owner or tile payload differs.");
        }
        if !self.is_valid() || !other.is_valid() {
            return Err(
                "Invalid or discontinuous entropy evidence. Studio cannot align the operations.",
            );
        }
        let (Some(first), Some(imported)) = (a.symbols.first(), b.symbols.first()) else {
            return Err("Select two nonempty traces.");
        };
        if a.start != b.start
            || first.ordinal != a.start
            || imported.ordinal != b.start
            || (a.start != 0 && first.before != imported.before)
        {
            return Err("The starting boundaries differ. Compare the same page.");
        }
        if a.end_ordinal != b.end_ordinal {
            return Err("The observed scope lengths differ. Studio cannot align the operations.");
        }
        for (matched, (left, right)) in a.symbols.iter().zip(&b.symbols).enumerate() {
            // An ordinal is meaningful only along the same syntax path. Do
            // not search ahead for a repeated name after a path change.
            if left.ordinal != right.ordinal
                || left.coding != right.coding
                || left.transform != right.transform
                || left.syntax != right.syntax
                || left.context != right.context
                || left.bypass_bits != right.bypass_bits
                || left.cdf.as_ref().map(|cdf| cdf.cutoffs_q15.len())
                    != right.cdf.as_ref().map(|cdf| cdf.cutoffs_q15.len())
            {
                return Ok(EntropyComparison::Unaligned { matched });
            }
            if let Some(difference) = first_difference(left, right) {
                return Ok(EntropyComparison::Different {
                    matched,
                    difference,
                });
            }
        }
        let matched = a.symbols.len().min(b.symbols.len());
        let complete =
            self.coverage == BlockCoverage::Complete && other.coverage == BlockCoverage::Complete;
        if complete && a.symbols.len() != b.symbols.len() {
            return Ok(EntropyComparison::Unaligned { matched });
        }
        Ok(EntropyComparison::Equal {
            matched,
            complete: complete && a.start == 0,
        })
    }
}

fn first_difference(a: &EntropySymbol, b: &EntropySymbol) -> Option<TraceDifference> {
    macro_rules! compare {
        ($name:literal, $left:expr, $right:expr) => {
            if $left != $right {
                return Some(TraceDifference {
                    field: $name,
                    current: format!("{:?}", $left),
                    imported: format!("{:?}", $right),
                });
            }
        };
    }
    compare!("Range before", a.before.range, b.before.range);
    compare!("Window value before", a.before.value, b.before.value);
    compare!("Bits left before", a.before.max_bits, b.before.max_bits);
    compare!(
        "Tile cursor before (bits)",
        a.before.consumed_bits,
        b.before.consumed_bits
    );
    if let Some((x, y)) = a.cdf.as_ref().zip(b.cdf.as_ref()) {
        compare!("CDF Q15 before", x.cutoffs_q15, y.cutoffs_q15);
        compare!(
            "Adaptation count before",
            x.adaptation_count,
            y.adaptation_count
        );
        compare!("Rate index", x.rate_index, y.rate_index);
        compare!("CDF update", x.updates, y.updates);
    }
    compare!("Decoded value", a.value, b.value);
    compare!("Chosen interval", a.interval, b.interval);
    compare!(
        "Normalization (bits)",
        a.normalization_bits,
        b.normalization_bits
    );
    compare!("Range after", a.after.range, b.after.range);
    compare!("Window value after", a.after.value, b.after.value);
    compare!("Bits left after", a.after.max_bits, b.after.max_bits);
    compare!(
        "Tile cursor after (bits)",
        a.after.consumed_bits,
        b.after.consumed_bits
    );
    if let Some((x, y)) = a.cdf_after.as_ref().zip(b.cdf_after.as_ref()) {
        compare!("CDF Q15 after", x.cutoffs_q15, y.cutoffs_q15);
        compare!(
            "Adaptation count after",
            x.adaptation_count,
            y.adaptation_count
        );
    }
    None
}
