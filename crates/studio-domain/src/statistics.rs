// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Coded-frame tool observations and measured whole-file bytes.
//! The estimated coding costs are a separate measurement.

mod query;
pub use query::*;

use std::num::NonZeroU64;
use std::ops::AddAssign;

use serde::{Deserialize, Serialize};

use crate::analysis::SourceDigest;
use crate::blocks::{BlockCoverage, BlockFrame};
use crate::job::WirePath;
use crate::layers::LayerDecodeSelection;
use crate::preview::GrainPolicy;
use crate::timeline::TimelineFileBytes;

/// Version of the accounting rules.
pub const STATISTICS_SCHEMA: u16 = 4;

/// The part of the stream to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturePolicy {
    /// Start in coded order.
    pub first: u64,
    /// Distance between selected coded ordinals. One includes every frame.
    pub stride: u32,
    /// Selected frames. `None` reads to the end of the stream.
    pub frames: Option<NonZeroU64>,
    /// Estimate the coding costs of every block.
    pub costs: bool,
}

impl CapturePolicy {
    /// The number of selected frames in a stream of `coded` frames. `None`
    /// refuses an empty selection.
    #[must_use]
    pub fn selected(self, coded: u64) -> Option<u64> {
        let rest = coded.checked_sub(self.first).filter(|rest| *rest > 0)?;
        (self.stride > 0).then(|| {
            rest.div_ceil(u64::from(self.stride))
                .min(self.frames.map_or(u64::MAX, NonZeroU64::get))
        })
    }
}

/// Selects a verified scan and the path that must still name its source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatisticsQuery {
    /// Source as requested, including any alias. Never part of an export.
    pub path: WirePath,
    /// Source, document and policy.
    pub key: StatisticsKey,
}

/// Reproduction data without a path. Document and scan IDs are local to the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatisticsKey {
    /// Accounting rules.
    pub schema: u16,
    /// Document generation.
    pub document: u64,
    /// Identity scan generation.
    pub scan: u64,
    /// Whole source identity.
    pub digest: SourceDigest,
    /// Exact codec revision.
    pub codec_revision: String,
    /// Operating point of the identity scan.
    pub selection: LayerDecodeSelection,
    /// Film grain policy of the identity scan. Coding evidence precedes grain.
    pub grain: GrainPolicy,
    /// Requested coded range.
    pub policy: CapturePolicy,
    /// Optional locator search. Aggregate counts always cover the entire range.
    pub filter: Option<BlockFilter>,
}

/// Disjoint byte categories for the whole source. Only the four counts and
/// the unclassified tail add to the file length. Timeline ownership is another
/// breakdown of the same bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAccounting {
    /// Full file, including shared or unassigned OBUs and any unclassified tail.
    pub timeline: TimelineFileBytes,
    /// IVF file and packet headers.
    pub wrapper: u64,
    /// OBU length prefixes.
    pub prefixes: u64,
    /// OBU envelope headers.
    pub headers: u64,
    /// OBU payloads, including shared syntax, padding and termination.
    pub payloads: u64,
}

impl FileAccounting {
    /// Both classifications cover the same bytes exactly once.
    #[must_use]
    pub fn reconciles(self) -> bool {
        let t = self.timeline;
        self.wrapper.checked_add(self.prefixes) == Some(t.framing)
            && self.headers.checked_add(self.payloads) == Some(t.obu)
            && t.assigned_obu.checked_add(t.unassigned_obu) == Some(t.obu)
            && t.framing
                .checked_add(t.obu)
                .and_then(|n| n.checked_add(t.unclassified))
                == Some(t.file)
    }
}

/// Actual coding decisions for one partition tree. Missing predictions
/// contribute to blocks, but never to the denominator for a prediction tool.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCounts {
    /// Captured coding leaves.
    pub blocks: u64,
    /// Leaves with chroma samples.
    pub with_chroma: u64,
    /// Intra leaves.
    pub intra: u64,
    /// Inter leaves. Denominator for BAWP, skip mode and adaptive MVD.
    pub inter: u64,
    /// Intra block copy leaves.
    pub intra_copy: u64,
    /// Intra leaves with an observed chroma predictor.
    pub chroma_predictors: u64,
    /// Observed chroma from luma predictors.
    pub cfl: u64,
    /// Observed block-adaptive weighted prediction.
    pub bawp: u64,
    /// Observed adaptive motion vector difference coding.
    pub adaptive_mvd: u64,
    /// Observed inter skip mode.
    pub skip_mode: u64,
}

/// A signaled sequence flag. Unknown includes absent and ambiguous observations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequenceFlags {
    /// Signaled `enable_cfl_intra`.
    pub cfl: Option<bool>,
    /// Signaled `enable_bawp`.
    pub bawp: Option<bool>,
    /// Signaled `enable_adaptive_mvd`.
    pub adaptive_mvd: Option<bool>,
}

/// One group of observed entropy operations. No conversion to file bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cost {
    /// Captured operations including those without an estimate.
    pub observed: u64,
    /// Operations with estimates.
    pub priced: u64,
    /// Sum over priced operations in millionths of a bit.
    pub microbits: u64,
    /// Bypass and unary widths within the operations, in bits. Non-additive.
    pub bypass_bits: u64,
}

impl AddAssign for Cost {
    fn add_assign(&mut self, other: Self) {
        self.observed += other.observed;
        self.priced += other.priced;
        self.microbits += other.microbits;
        self.bypass_bits += other.bypass_bits;
    }
}

/// Disjoint operation groups. No estimate for termination or unobserved syntax.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Costs {
    /// Y transform operations.
    pub y: Cost,
    /// U transform operations.
    pub u: Cost,
    /// V transform operations.
    pub v: Cost,
    /// Joint U/V operations.
    pub shared_uv: Cost,
    /// All other operations without a transform owner.
    pub block: Cost,
}

impl Costs {
    /// All groups together.
    #[must_use]
    pub fn total(self) -> Cost {
        let mut total = self.y;
        for group in [self.u, self.v, self.shared_uv, self.block] {
            total += group;
        }
        total
    }
}

impl AddAssign for Costs {
    fn add_assign(&mut self, other: Self) {
        self.y += other.y;
        self.u += other.u;
        self.v += other.v;
        self.shared_uv += other.shared_uv;
        self.block += other.block;
    }
}

/// Compact facts for one coded frame. Each frame appears at most once.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameStatistics {
    /// Coded ordinal, independent of display order.
    pub ordinal: u64,
    /// Exact sequence, coded offset and layer identities.
    pub frame: BlockFrame,
    /// Sequence flags applicable to this frame, separate from actual use.
    pub enabled: SequenceFlags,
    /// Native structural coverage.
    pub coverage: BlockCoverage,
    /// Shared-tree coding decisions in this frame.
    pub shared: ToolCounts,
    /// Separate luma-tree coding decisions in this frame.
    pub luma: ToolCounts,
    /// Separate chroma-tree coding decisions in this frame.
    pub chroma: ToolCounts,
    /// Entropy observations by plane and shared scope in this frame.
    pub costs: Costs,
    /// Coding leaves captured in this frame.
    pub blocks: u64,
    /// Leaves with complete entropy capture.
    pub complete_costs: u64,
    /// Observed operation costs for this frame.
    pub cost: Cost,
}

impl FrameStatistics {
    /// The read stopped inside this frame. A resumed read counts it again.
    #[must_use]
    pub fn is_interrupted(&self) -> bool {
        !matches!(
            self.coverage,
            BlockCoverage::Complete | BlockCoverage::Unavailable
        )
    }
}

/// Why this range ended. Individual captures also report their own coverage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatisticsEnd {
    /// All selected ordinals up to end of stream were visited.
    EndOfStream,
    /// The selected frames end before the stream.
    EndOfRange,
    /// A native structure capture stopped early.
    CaptureStopped,
    /// The caller stopped the request. A resumed request reads the rest.
    Cancelled,
    /// The read failed after the counted frames. A resumed request tries the
    /// rest again.
    Failed {
        /// What failed and why.
        message: String,
    },
}

/// Aggregate for one range. A stride above one always means sampled.
/// No per-block or per-symbol history is retained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statistics {
    /// Exact query identity.
    pub key: StatisticsKey,
    /// Whole-file accounting from the verified index.
    pub bytes: FileAccounting,
    /// Coded frames in the verified identity index.
    pub coded: u64,
    /// Display events in that index.
    pub outputs: u64,
    /// Per-frame scopes and denominators in coded order. They follow the
    /// envelope of an answer as binary records.
    pub frames: Vec<FrameStatistics>,
    /// Shared-tree coding decisions.
    pub shared: ToolCounts,
    /// Separate luma-tree coding decisions.
    pub luma: ToolCounts,
    /// Separate chroma-tree coding decisions.
    pub chroma: ToolCounts,
    /// Structural records consumed, including motion.
    pub records: u64,
    /// Disjoint estimated cost groups. Compare complete costs to captured leaves.
    pub costs: Costs,
    /// Why the range ended.
    pub end: StatisticsEnd,
    /// Search denominators, if a filter was requested.
    pub hits: Option<HitCounts>,
}

/// Coverage of the coded range that the request selects. A partial range may
/// itself be sampled. The key always gives the range and the stride.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatisticsCoverage {
    /// No entropy observations requested.
    NotRequested,
    /// One or more frames or operations are missing.
    Partial,
    /// All selected observations at a stride greater than one.
    Sampled,
    /// All observations of the selected frames.
    Complete,
}

impl Statistics {
    /// The report without its frames, as the envelope of an answer has it.
    #[must_use]
    pub fn without_frames(&self) -> Self {
        Self {
            key: self.key.clone(),
            frames: Vec::new(),
            end: self.end.clone(),
            ..*self
        }
    }

    /// The frames are the first selected ones, in coded order and without gaps.
    #[must_use]
    pub fn frames_match(&self) -> bool {
        let policy = self.key.policy;
        policy
            .selected(self.coded)
            .is_some_and(|selected| self.frames.len() as u64 <= selected)
            && self
                .frames
                .iter()
                .zip((policy.first..).step_by(policy.stride as usize))
                .all(|(frame, ordinal)| frame.ordinal == ordinal)
    }

    /// Coverage of the selected range. A frame without coded blocks is
    /// complete.
    #[must_use]
    pub fn coverage(&self) -> StatisticsCoverage {
        if !matches!(
            self.end,
            StatisticsEnd::EndOfStream | StatisticsEnd::EndOfRange
        ) || self
            .frames
            .iter()
            .any(|f| f.coverage != BlockCoverage::Complete)
        {
            StatisticsCoverage::Partial
        } else if self.key.policy.stride > 1 {
            StatisticsCoverage::Sampled
        } else {
            StatisticsCoverage::Complete
        }
    }

    /// The next selected ordinal that a stopped or failed read has not
    /// counted. `None` when a resumed request has nothing to add.
    #[must_use]
    pub fn resumes_at(&self) -> Option<u64> {
        if matches!(
            self.end,
            StatisticsEnd::EndOfStream | StatisticsEnd::EndOfRange
        ) {
            return None;
        }
        Some(self.frames.last().map_or(self.key.policy.first, |frame| {
            if frame.is_interrupted() {
                frame.ordinal
            } else {
                frame
                    .ordinal
                    .saturating_add(u64::from(self.key.policy.stride))
            }
        }))
    }

    /// Coverage of the retained results for the current filter.
    #[must_use]
    pub fn hit_coverage(&self) -> StatisticsCoverage {
        match self.hits {
            None => StatisticsCoverage::NotRequested,
            Some(counts) if counts.unknown > 0 || counts.retained < counts.matched => {
                StatisticsCoverage::Partial
            }
            Some(_) => self.coverage(),
        }
    }

    /// Coverage of estimates for block operations. The decoder does not
    /// attribute termination, padding or other non-block overhead to blocks.
    #[must_use]
    pub fn cost_coverage(&self) -> StatisticsCoverage {
        if !self.key.policy.costs {
            StatisticsCoverage::NotRequested
        } else if self
            .frames
            .iter()
            .any(|f| f.blocks != f.complete_costs || f.cost.priced != f.cost.observed)
        {
            StatisticsCoverage::Partial
        } else {
            self.coverage()
        }
    }
}

impl Default for CapturePolicy {
    fn default() -> Self {
        Self {
            first: 0,
            stride: 1,
            frames: None,
            costs: false,
        }
    }
}

impl StatisticsKey {
    /// Start with all coding leaves and no costs.
    #[must_use]
    pub fn from_scan(
        document: u64,
        scan: u64,
        summary: &crate::identity::IdentitySummary,
    ) -> Option<Self> {
        if summary.schema != crate::identity::IDENTITY_SCHEMA
            || summary.completion != crate::identity::IdentityCompletion::Complete
            || !summary.matches_structure
            || summary.coded == 0
        {
            return None;
        }
        Some(Self {
            schema: STATISTICS_SCHEMA,
            document,
            scan,
            digest: summary.digest.clone()?,
            codec_revision: summary.codec_revision.clone(),
            selection: summary.selection,
            grain: summary.grain,
            policy: CapturePolicy::default(),
            filter: Some(BlockFilter::default()),
        })
    }
}

/// Number of locators in a display or export page.
pub const HIT_PAGE_SIZE: u32 = 16;

impl HitPage {
    /// Check the exact request, scope and owners before offering navigation.
    #[must_use]
    pub fn matches(&self, report: &Statistics, job: u64, first: u64, count: u32) -> bool {
        (1..=crate::analysis::MAX_PAGE_ELEMENTS).contains(&count)
            && self.job == job
            && self.key == report.key
            && self.first == first
            && self.coverage == report.hit_coverage()
            && Some(self.counts) == report.hits
            && first < self.counts.retained
            && self.hits.len() as u64 == (self.counts.retained - first).min(u64::from(count))
            && self.hits.iter().all(|hit| {
                report
                    .frames
                    .binary_search_by_key(&hit.ordinal, |frame| frame.ordinal)
                    .is_ok_and(|at| report.frames[at].frame == hit.frame)
                    && hit.output.is_none_or(|output| output < report.outputs)
            })
    }
}

/// Path-free evidence for a range. The page contains only the displayed
/// locators. The hit counts cover all examined leaves in the range.
#[derive(Debug, Serialize)]
pub struct StatisticsExport<'a> {
    /// Scope, actual bytes, observations and reproduction policy.
    pub statistics: &'a Statistics,
    /// Structural coverage of the selected range.
    pub coverage: StatisticsCoverage,
    /// Coverage of estimates for observed block operations.
    pub cost_coverage: StatisticsCoverage,
    /// Coverage of indexed matches.
    pub hit_coverage: StatisticsCoverage,
    /// One page of retained matches, if present.
    pub page: Option<&'a HitPage>,
    /// Zero-based selection in the index.
    pub selected: Option<u64>,
    /// Units and attribution limits.
    pub accounting: &'static str,
}

impl Statistics {
    /// Attach explicit coverage to an immutable result for JSON publication.
    #[must_use]
    pub fn export<'a>(&'a self, page: Option<&'a HitPage>, selected: u64) -> StatisticsExport<'a> {
        StatisticsExport {
            statistics: self,
            coverage: self.coverage(),
            cost_coverage: self.cost_coverage(),
            hit_coverage: self.hit_coverage(),
            page,
            selected: page.map(|_| selected),
            accounting: "Whole file bytes = wrapper + prefixes + headers + payloads + unclassified. Assigned and unassigned OBU bytes split headers and payloads. Costs estimate observed block operations in millionths of a bit. Bypass widths overlap these costs. Shared syntax, padding and termination have no block allocation. Coverage is that of the selected coded frames. Only the displayed page of locators is included.",
        }
    }
}
