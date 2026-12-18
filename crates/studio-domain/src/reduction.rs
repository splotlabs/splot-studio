// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! An exact failure and a verified smaller derivative. Only Jobs can save it.

use crate::analysis::SourceDigest;
use crate::compare::{
    DescribeInput, Side,
    scan::{Mismatch, ScanRequest},
};
use crate::export::ExportSource;
use crate::layers::LayerDecodeSelection;
use crate::preview::GrainPolicy;
use crate::validation::{Finding, Severity};
use serde::{Deserialize, Serialize};

/// Maximum number of distinct shorter candidates per search.
pub const MAX_ATTEMPTS: u32 = 16;

/// A diagnostic at its original file location or a native comparison sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Predicate {
    /// An error from complete validation without external context.
    Diagnostic {
        /// Original validator fields before Analyze adds stream and layer indices.
        finding: Finding,
        /// Run the same validation policy.
        strict: bool,
    },
    /// Compare the mapped sample against the unchanged other input.
    Difference {
        /// Local replay settings. Never include paths in the report.
        scan: Box<ScanRequest>,
        /// The stream to reduce.
        side: Side,
        /// First difference in the original comparison.
        sample: Mismatch,
        /// Coded OBU offset of the selected output.
        coded_offset: u64,
    },
}

/// In-memory search request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReductionRequest {
    /// Complete source identity.
    pub source: ExportSource,
    /// Splot commit that produced the evidence.
    pub codec_revision: String,
    /// The failure to preserve.
    pub predicate: Predicate,
}

impl ReductionRequest {
    /// Check the policy and evidence before opening either file.
    #[must_use]
    pub fn supported(&self) -> bool {
        let source = &self.source;
        if source.digest.bytes != source.fingerprint.len || self.codec_revision.len() != 40 {
            return false;
        }
        match &self.predicate {
            Predicate::Diagnostic { finding, .. } => {
                finding.severity == Severity::Error
                    && finding.stream_offset.is_none()
                    && finding.extended_layer_id.is_none()
                    && !finding.rule_id.is_empty()
                    && finding
                        .file_offset
                        .is_some_and(|at| at < source.digest.bytes)
            }
            Predicate::Difference {
                scan,
                side,
                sample,
                coded_offset,
            } => {
                let identity = &scan.metrics.identity;
                let input = match side {
                    Side::A => &identity.a,
                    Side::B => &identity.b,
                };
                *coded_offset < source.digest.bytes
                    && sample.a != sample.b
                    && scan.validate().is_ok()
                    && identity.grain == GrainPolicy::Skip
                    && identity.codec_revision == self.codec_revision
                    && input.input.path() == &source.path
                    && input.fingerprint == source.fingerprint
                    && input.digest.as_ref() == Some(&source.digest)
                    && matches!(
                        input.input,
                        DescribeInput::Stream {
                            selection: LayerDecodeSelection::Default,
                            ..
                        }
                    )
            }
        }
    }
}

/// A successful search always accepts one candidate and stops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReductionPreview {
    /// Exact bytes that passed both checks.
    pub digest: SourceDigest,
    /// First retained source unit, zero-based.
    pub first: u64,
    /// Last retained source unit, inclusive.
    pub last: u64,
    /// Original unit with the error or differing sample.
    pub target: u64,
    /// Number of candidates checked, including the accepted one.
    pub attempted: u32,
}

impl ReductionPreview {
    /// Check the extent of the answer before display and publication.
    #[must_use]
    pub fn matches(&self, request: &ReductionRequest) -> bool {
        let bytes = request.source.digest.bytes;
        self.digest.bytes > 0
            && self.digest.bytes < bytes
            && self.digest.sha256.len() == 64
            && (self.first..=self.last).contains(&self.target)
            && self.last < bytes
            && (1..=MAX_ATTEMPTS).contains(&self.attempted)
            && match &request.predicate {
                Predicate::Diagnostic { finding, .. } => {
                    self.first == 0 && finding.file_offset.is_some_and(|at| at < self.digest.bytes)
                }
                Predicate::Difference { sample, side, .. } => {
                    self.attempted == 1
                        && self.last == self.target
                        && self.target
                            == match side {
                                Side::A => sample.output_a,
                                Side::B => sample.output_b,
                            }
                }
            }
    }
}
