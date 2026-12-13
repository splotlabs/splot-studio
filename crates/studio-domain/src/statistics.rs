// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Coded-frame tool observations and measured whole-file bytes.
//! The estimated coding costs are a separate measurement.

mod query;
pub use query::*;

use serde::{Deserialize, Serialize};

use crate::analysis::SourceDigest;
use crate::blocks::{BlockCoverage, BlockFrame};
use crate::job::WirePath;
use crate::layers::LayerDecodeSelection;
use crate::preview::GrainPolicy;
use crate::timeline::TimelineFileBytes;

/// Version of the accounting rules.
pub const STATISTICS_SCHEMA: u16 = 2;
/// Frame summaries per answer. Continue with the next coded ordinal.
pub const MAX_STATISTICS_FRAMES: u32 = 32;
/// Structural records per range, across all its tiles and frames.
pub const MAX_STATISTICS_RECORDS: u32 = 16_384;
/// Per-block entropy replays per range.
pub const MAX_COST_PAGES: u32 = 256;
/// Cumulative decoder input for entropy replays, including buffered reads.
pub const MAX_COST_INPUT_BYTES: u64 = 64 * 1024 * 1024;

/// Scope and independent capture budgets for one range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapturePolicy {
    /// Start in coded order.
    pub first: u64,
    /// Distance between selected coded ordinals. One includes every frame.
    pub stride: u32,
    /// Maximum selected frames in this answer.
    pub frames: u32,
    /// Total budget for native structural records.
    pub records: u32,
    /// Maximum number of entropy pages. Zero requests structure only.
    pub cost_pages: u32,
}

impl CapturePolicy {
    /// Checks limits before the engine builds a selection.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.stride > 0
            && (1..=MAX_STATISTICS_FRAMES).contains(&self.frames)
            && (1..=MAX_STATISTICS_RECORDS).contains(&self.records)
            && self.cost_pages <= MAX_COST_PAGES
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
    /// Requested coded range and limits.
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
    pub blocks: u32,
    /// Leaves with chroma samples.
    pub with_chroma: u32,
    /// Intra leaves.
    pub intra: u32,
    /// Inter leaves. Denominator for BAWP, skip mode and adaptive MVD.
    pub inter: u32,
    /// Intra block copy leaves.
    pub intra_copy: u32,
    /// Intra leaves with an observed chroma predictor.
    pub chroma_predictors: u32,
    /// Observed chroma from luma predictors.
    pub cfl: u32,
    /// Observed block-adaptive weighted prediction.
    pub bawp: u32,
    /// Observed adaptive motion vector difference coding.
    pub adaptive_mvd: u32,
    /// Observed inter skip mode.
    pub skip_mode: u32,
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
    pub observed: u32,
    /// Operations with estimates.
    pub priced: u32,
    /// Sum over priced operations in millionths of a bit.
    pub microbits: u64,
    /// Bypass and unary widths within the operations, in bits. Non-additive.
    pub bypass_bits: u64,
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
    pub blocks: u32,
    /// Leaves with complete entropy capture.
    pub complete_costs: u32,
    /// Observed operation costs for this frame.
    pub cost: Cost,
}

/// Why this range ended. Individual captures also report their own coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatisticsEnd {
    /// All selected ordinals up to end of stream were visited.
    EndOfStream,
    /// The frame limit left another range to read.
    FrameLimit,
    /// A native structure capture stopped early.
    CaptureStopped,
    /// The caller stopped the request.
    Cancelled,
}

/// Aggregate for one bounded range. A stride above one always means sampled.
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
    /// Per-frame scopes and denominators.
    pub frames: Vec<FrameStatistics>,
    /// Shared-tree coding decisions.
    pub shared: ToolCounts,
    /// Separate luma-tree coding decisions.
    pub luma: ToolCounts,
    /// Separate chroma-tree coding decisions.
    pub chroma: ToolCounts,
    /// Structural records consumed, including motion.
    pub records: u32,
    /// Entropy pages read.
    pub pages: u32,
    /// Cumulative entropy input consumed. This includes repeated reads.
    pub replay_bytes: u64,
    /// Disjoint estimated cost groups. Compare complete costs to captured leaves.
    pub costs: Costs,
    /// Why the range ended.
    pub end: StatisticsEnd,
    /// Search denominators, if a filter was requested.
    pub hits: Option<HitCounts>,
}

/// Coverage of the coded range from the first requested ordinal to the end.
/// A partial range may itself be sampled. The key always gives the stride.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatisticsCoverage {
    /// No entropy observations requested.
    NotRequested,
    /// One or more frames or operations are missing.
    Partial,
    /// All selected observations at a stride greater than one.
    Sampled,
    /// All observations from the requested start.
    Complete,
}

impl Statistics {
    /// Structural coverage, including unavailable bridge frames.
    #[must_use]
    pub fn coverage(&self) -> StatisticsCoverage {
        if self.end != StatisticsEnd::EndOfStream
            || self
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

    /// Coverage of the retained results for the current filter.
    #[must_use]
    pub fn hit_coverage(&self) -> StatisticsCoverage {
        match self.hits {
            None => StatisticsCoverage::NotRequested,
            Some(counts)
                if !counts.indexed || counts.unknown > 0 || counts.retained < counts.matched =>
            {
                StatisticsCoverage::Partial
            }
            Some(_) => self.coverage(),
        }
    }

    /// Coverage of estimates for block operations. The decoder does not
    /// attribute termination, padding or other non-block overhead to blocks.
    #[must_use]
    pub fn cost_coverage(&self) -> StatisticsCoverage {
        if self.key.policy.cost_pages == 0 {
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
            frames: MAX_STATISTICS_FRAMES,
            records: MAX_STATISTICS_RECORDS,
            cost_pages: 0,
        }
    }
}

impl StatisticsKey {
    /// Start with all coding leaves and no entropy replays.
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
            && self.counts.indexed
            && first < u64::from(self.counts.retained)
            && self.hits.len() as u64
                == (u64::from(self.counts.retained) - first).min(u64::from(count))
            && self.hits.iter().all(|hit| {
                report
                    .frames
                    .iter()
                    .any(|frame| frame.ordinal == hit.ordinal && frame.frame == hit.frame)
                    && hit.output.is_none_or(|output| output < report.outputs)
                    && hit
                        .transform
                        .is_none_or(|transform| transform.block == hit.id)
            })
    }
}

/// Path-free evidence for a bounded range. The page contains only the displayed
/// locators. The hit counts cover all examined leaves in the range.
#[derive(Debug, Serialize)]
pub struct StatisticsExport<'a> {
    /// Scope, actual bytes, observations and reproduction policy.
    pub statistics: &'a Statistics,
    /// Structural coverage from the requested start.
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
            accounting: "Whole file bytes = wrapper + prefixes + headers + payloads + unclassified. Assigned and unassigned OBU bytes split headers and payloads. Costs estimate observed block operations in millionths of a bit. Bypass widths overlap these costs. Shared syntax, padding and termination have no block allocation. Coverage starts at the requested coded ordinal. Only the displayed page of locators is included.",
        }
    }
}
