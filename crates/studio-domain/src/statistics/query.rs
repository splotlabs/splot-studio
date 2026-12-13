// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A conjunction of typed predicates on captured coding leaves.

use std::num::NonZeroU32;

use serde::{Deserialize, Serialize};

use super::{StatisticsCoverage, StatisticsKey};
use crate::blocks::{BlockFrame, BlockId, BlockPrediction, BlockTree, IntraPredictor};
use crate::preview::SamplePlane;

/// Maximum locators retained per document. Counting continues past this limit.
pub const MAX_STATISTICS_HITS: u32 = 512;

/// One observed prediction decision. The sequence flag alone cannot match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    /// Intra prediction.
    Intra,
    /// Inter prediction.
    Inter,
    /// Intra block copy.
    IntraCopy,
    /// Chroma from luma.
    Cfl,
    /// Block-adaptive weighted prediction.
    Bawp,
    /// Adaptive motion vector difference.
    AdaptiveMvd,
    /// Inter skip mode.
    SkipMode,
}

impl Tool {
    fn used(self, prediction: &BlockPrediction) -> Option<bool> {
        Some(match (self, prediction) {
            (Self::Intra, BlockPrediction::Intra { .. })
            | (Self::Inter, BlockPrediction::Inter { .. })
            | (Self::IntraCopy, BlockPrediction::IntraBlockCopy) => true,
            (Self::Cfl, BlockPrediction::Intra { chroma, .. }) => {
                matches!(chroma.as_ref()?, IntraPredictor::ChromaFromLuma { .. })
            }
            (Self::Bawp, BlockPrediction::Inter { bawp, .. }) => *bawp,
            (Self::AdaptiveMvd, BlockPrediction::Inter { adaptive_mvd, .. }) => *adaptive_mvd,
            (Self::SkipMode, BlockPrediction::Inter { skip_mode, .. }) => *skip_mode,
            _ => false,
        })
    }
}

/// All supplied predicates must match the same coding leaf. With no
/// predicates, select every captured leaf in coded and decoder record order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockFilter {
    /// Require actual use of this prediction or tool.
    pub tool: Option<Tool>,
    /// Require this partition tree.
    pub tree: Option<BlockTree>,
    /// Require samples in this plane. The cost still covers the full block.
    pub plane: Option<SamplePlane>,
    /// Inclusive lower bound on coded width in luma samples.
    pub min_width_luma: Option<NonZeroU32>,
    /// Inclusive lower bound on coded height in luma samples.
    pub min_height_luma: Option<NonZeroU32>,
    /// Exact effective quantizer index before plane adjustments.
    pub qindex: Option<u32>,
    /// Inclusive lower bound on the complete block estimate in millionths of a bit.
    pub min_block_microbits: Option<u64>,
}

impl BlockFilter {
    /// Returns None when no predicate rules out this block and a required
    /// observation is missing. Incomplete costs never count as zero.
    #[must_use]
    pub fn matches(self, hit: &BlockHit, prediction: Option<&BlockPrediction>) -> Option<bool> {
        if self.tree.is_some_and(|tree| tree != hit.id.tree)
            || self.plane.is_some_and(|plane| match plane {
                SamplePlane::Y => hit.id.tree == BlockTree::Chroma,
                SamplePlane::U | SamplePlane::V => !hit.has_chroma,
            })
            || self
                .min_width_luma
                .is_some_and(|v| hit.id.coded.width < v.get())
            || self
                .min_height_luma
                .is_some_and(|v| hit.id.coded.height < v.get())
            || self.qindex.is_some_and(|q| hit.qindex != q)
        {
            return Some(false);
        }
        let usage = match self.tool {
            None => Some(true),
            Some(Tool::Cfl) if !hit.has_chroma => Some(false),
            Some(tool) => prediction.and_then(|p| tool.used(p)),
        };
        let cost = self.min_block_microbits.map_or(Some(true), |min| {
            hit.block_microbits.map(|value| value >= min)
        });
        match (usage, cost) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        }
    }
}

/// Exact locator within the page's verified source, layer selection and scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockHit {
    /// Coded ordinal independent of output order.
    pub ordinal: u64,
    /// First indexed output for this coded frame, if displayed.
    pub output: Option<u64>,
    /// Sequence, coded offset and native layer IDs.
    pub frame: BlockFrame,
    /// Tile, tree and coded rectangle.
    pub id: BlockId,
    /// Whether this leaf contains chroma samples.
    pub has_chroma: bool,
    /// Effective quantizer index.
    pub qindex: u32,
    /// First observed transform owner on the requested plane, if captured.
    pub transform: Option<crate::blocks::BlockTransformId>,
    /// Estimated cost of all operations owned by this block, when fully priced.
    pub block_microbits: Option<u64>,
}

/// Counts refer to one range. Unavailable frames are outside the examined set.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HitCounts {
    /// Captured coding leaves evaluated.
    pub examined: u32,
    /// Leaves that meet all predicates, including matches beyond the retention limit.
    pub matched: u32,
    /// Examined leaves with an indeterminate result.
    pub unknown: u32,
    /// Whether this result replaced the page index, including an empty result.
    pub indexed: bool,
    /// Locators available to page. Cancelled jobs keep the previous index.
    pub retained: u32,
}

/// Read-only page from the last completed filtered request in this document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HitPage {
    /// Statistics request ID.
    pub job: u64,
    /// Source, scan, policy and predicates shared by these hits.
    pub key: StatisticsKey,
    /// Coverage of the filter over the requested range.
    pub coverage: StatisticsCoverage,
    /// Counts for the whole request.
    pub counts: HitCounts,
    /// First retained match index, starting at zero.
    pub first: u64,
    /// Stable coded and decoder order.
    pub hits: Vec<BlockHit>,
}

impl BlockHit {
    /// Query the coded origin. A point may also hit the other partition tree.
    /// Use the page's selection and verify the full identity with [`Self::resolve`].
    #[must_use]
    pub fn coding_query(
        &self,
        selection: crate::layers::LayerDecodeSelection,
    ) -> crate::blocks::BlockQuery {
        use crate::blocks::{
            BlockEvidenceKind, BlockQuery, BlockRect, MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS,
        };
        BlockQuery {
            coded_offset: self.frame.coded_offset,
            selection,
            kind: BlockEvidenceKind::Coding,
            region: Some(BlockRect {
                width: 1,
                height: 1,
                ..self.id.coded
            }),
            detail: None,
            max_events: MAX_BLOCK_RECORDS,
            max_bytes: MAX_BLOCK_BYTES,
        }
    }

    /// Request details for the exact observed transform. With no transform
    /// evidence, the block remains selectable on its own.
    #[must_use]
    pub fn transform_query(&self, key: &StatisticsKey) -> Option<crate::blocks::BlockQuery> {
        let id = self.transform?;
        if id.block != self.id || key.filter?.plane.is_some_and(|plane| plane != id.plane) {
            return None;
        }
        Some(crate::blocks::BlockQuery {
            kind: crate::blocks::BlockEvidenceKind::Transforms,
            region: None,
            detail: Some(id),
            max_events: 1,
            ..self.coding_query(key.selection)
        })
    }

    /// Check the exact frame, layer, owner, plane and native transform rectangle.
    #[must_use]
    pub fn resolve_transform<'a>(
        &self,
        key: &StatisticsKey,
        evidence: &'a crate::blocks::BlockEvidence,
    ) -> Option<&'a crate::blocks::BlockTransform> {
        if evidence.coverage != crate::blocks::BlockCoverage::Complete
            || evidence.frame != Some(self.frame)
            || !evidence.matches(self.transform_query(key)?)
        {
            return None;
        }
        let [record] = evidence.records.as_slice() else {
            return None;
        };
        let crate::blocks::BlockData::Transform { transform } = &record.data else {
            return None;
        };
        (Some(transform.id) == self.transform).then_some(transform)
    }

    /// Resolve exactly one matching leaf after the caller verifies the document and scan.
    #[must_use]
    pub fn resolve<'a>(
        &self,
        key: &StatisticsKey,
        evidence: &'a crate::blocks::BlockEvidence,
    ) -> Option<&'a crate::blocks::BlockRecord> {
        if evidence.coverage != crate::blocks::BlockCoverage::Complete
            || evidence.frame != Some(self.frame)
            || !evidence.matches(self.coding_query(key.selection))
        {
            return None;
        }
        let mut rows = evidence.records.iter().filter(|row| {
            row.id == self.id
                && matches!(
                    row.data, crate::blocks::BlockData::Coding { qindex, has_chroma, .. }
                    if qindex == self.qindex && has_chroma == self.has_chroma
                )
        });
        let row = rows.next()?;
        rows.next().is_none().then_some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::BlockRect;
    use crate::identity::DecodeLayers;

    #[test]
    fn known_exclusions_dominate_unknown_observations() {
        let block = BlockHit {
            ordinal: 3,
            output: None,
            frame: BlockFrame {
                coded_offset: 91,
                sequence_offset: 18,
                layers: DecodeLayers {
                    extended: 3,
                    embedded: 0,
                    temporal: 0,
                },
            },
            id: BlockId {
                tile: 1,
                tree: BlockTree::Chroma,
                coded: BlockRect {
                    x: 8,
                    y: 0,
                    width: 16,
                    height: 8,
                },
            },
            has_chroma: true,
            qindex: 80,
            transform: None,
            block_microbits: None,
        };
        let mut filter = BlockFilter {
            tool: Some(Tool::IntraCopy),
            min_width_luma: NonZeroU32::new(16),
            plane: Some(SamplePlane::U),
            qindex: Some(80),
            min_block_microbits: Some(100),
            ..BlockFilter::default()
        };
        let copy = Some(&BlockPrediction::IntraBlockCopy);
        assert_eq!(filter.matches(&block, copy), None);
        let hit = BlockHit {
            block_microbits: Some(100),
            ..block
        };
        assert_eq!(filter.matches(&hit, copy), Some(true));
        assert_eq!(filter.matches(&hit, None), None);
        filter.min_block_microbits = Some(101);
        assert_eq!(filter.matches(&hit, None), Some(false));
        filter.plane = Some(SamplePlane::Y);
        assert_eq!(filter.matches(&block, None), Some(false));
        filter.plane = Some(SamplePlane::V);
        filter.min_width_luma = NonZeroU32::new(17);
        assert_eq!(filter.matches(&block, None), Some(false));
    }

    #[test]
    fn invalid_units_and_unbounded_predicates_are_refused() {
        for input in [
            r#"{"width_pixels":1}"#,
            r#"{"min_width_luma":0}"#,
            r#"{"qindex":4294967296}"#,
            r#"{"min_block_microbits":18446744073709551616}"#,
            r#"{"tool":"script"}"#,
            r#"{"min_block_bytes":3}"#,
            r#"{"plane":"rgb"}"#,
        ] {
            assert!(serde_json::from_str::<BlockFilter>(input).is_err());
        }
        let huge = format!(r#"{{"tool":"{}"}}"#, "x".repeat(65536));
        assert!(serde_json::from_str::<BlockFilter>(&huge).is_err());
    }
}
