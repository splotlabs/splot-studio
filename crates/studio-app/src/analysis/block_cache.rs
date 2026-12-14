// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Bounded paused-frame spatial cache and exact 2D coverage tracking for block overlays.

use std::collections::{BTreeMap, VecDeque};

use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockId,
    BlockPrediction, BlockRecord, BlockRect, BlockTransformId, BlockTree, IntraPredictor,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::SamplePlane;

/// Maximum deduplicated block records kept per paused frame cache.
pub(crate) const MAX_CACHED_RECORDS: usize = 4096;

/// Maximum approximate heap/struct bytes kept per paused frame cache.
pub(crate) const MAX_CACHED_BYTES: usize = 512 * 1024;

/// Maximum cached region entries kept per paused frame cache.
pub(crate) const MAX_CACHED_REGIONS: usize = 256;

/// Maximum spatial refinement queries dispatched automatically for one viewport.
pub(crate) const MAX_REFINEMENT_QUERIES_PER_VIEW: usize = 32;

/// Scope that owns cached block records. Any change invalidates the cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CacheScope {
    pub(crate) document: u64,
    pub(crate) coded_offset: u64,
    pub(crate) sequence_offset: u64,
    pub(crate) selection: LayerDecodeSelection,
    pub(crate) kind: BlockEvidenceKind,
}

/// Exact deduplication key distinguishing partition, coding, motion, and transform records
/// even when they share a [`BlockId`] and coded rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RecordKey {
    tile: u32,
    y: u32,
    x: u32,
    width: u32,
    height: u32,
    tree: u8,
    slot: u8,
    tx: Option<(u8, u32, u32, u32, u32)>,
}

impl RecordKey {
    const fn of(record: &BlockRecord) -> Self {
        let tree = match record.id.tree {
            BlockTree::Shared => 0,
            BlockTree::Luma => 1,
            BlockTree::Chroma => 2,
        };
        let (slot, tx) = match &record.data {
            BlockData::Partition { .. } => (0, None),
            BlockData::Coding { .. } => (1, None),
            BlockData::Motion { .. } => (2, None),
            BlockData::Transform { transform } => (3, Some(tx_key(transform.id))),
        };
        Self {
            tile: record.id.tile,
            y: record.id.coded.y,
            x: record.id.coded.x,
            width: record.id.coded.width,
            height: record.id.coded.height,
            tree,
            slot,
            tx,
        }
    }
}

const fn tx_key(id: BlockTransformId) -> (u8, u32, u32, u32, u32) {
    let plane = match id.plane {
        SamplePlane::Y => 0,
        SamplePlane::U => 1,
        SamplePlane::V => 2,
    };
    (
        plane,
        id.coded.y,
        id.coded.x,
        id.coded.width,
        id.coded.height,
    )
}

#[derive(Debug, Clone)]
struct CachedEntry {
    record: BlockRecord,
    refs: usize,
    bytes: usize,
}

#[derive(Debug, Clone)]
struct CachedRegion {
    rect: BlockRect,
    complete: bool,
    keys: Vec<RecordKey>,
    bytes: usize,
}

/// Bounded spatial cache of decoder block evidence for one paused frame and evidence kind.
#[derive(Debug)]
pub(crate) struct FrameBlockCache {
    scope: Option<CacheScope>,
    frame: Option<BlockFrame>,
    records: BTreeMap<RecordKey, CachedEntry>,
    regions: VecDeque<CachedRegion>,
    total_bytes: usize,
    max_records: usize,
    max_bytes: usize,
    last_terminal_coverage: Option<BlockCoverage>,
}

impl Default for FrameBlockCache {
    fn default() -> Self {
        Self::with_limits(MAX_CACHED_RECORDS, MAX_CACHED_BYTES)
    }
}

impl FrameBlockCache {
    pub(crate) fn with_limits(max_records: usize, max_bytes: usize) -> Self {
        Self {
            scope: None,
            frame: None,
            records: BTreeMap::new(),
            regions: VecDeque::new(),
            total_bytes: 0,
            max_records: max_records.max(1),
            max_bytes: max_bytes.max(1024),
            last_terminal_coverage: None,
        }
    }

    pub(crate) const fn frame(&self) -> Option<BlockFrame> {
        self.frame
    }

    pub(crate) const fn last_terminal_coverage(&self) -> Option<BlockCoverage> {
        self.last_terminal_coverage
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.regions.is_empty() && self.records.is_empty()
    }

    pub(crate) fn record_count(&self) -> usize {
        self.records.len()
    }

    pub(crate) fn clear(&mut self) {
        self.scope = None;
        self.frame = None;
        self.records.clear();
        self.regions.clear();
        self.total_bytes = 0;
        self.last_terminal_coverage = None;
    }

    /// Resets the cache if `scope` differs from the active scope.
    pub(crate) fn ensure_scope(&mut self, scope: CacheScope) {
        if self.scope != Some(scope) {
            self.clear();
            self.scope = Some(scope);
        }
    }

    /// Inserts records from a bounded query covering `rect`, returning any
    /// previously complete regions evicted to stay within cache bounds.
    pub(crate) fn insert(&mut self, rect: BlockRect, evidence: &BlockEvidence) -> Vec<BlockRect> {
        if evidence.frame.is_some() {
            self.frame = evidence.frame;
        }
        let complete = evidence.coverage == BlockCoverage::Complete;
        if matches!(
            evidence.coverage,
            BlockCoverage::Cancelled
                | BlockCoverage::DecodeFailed
                | BlockCoverage::AllocationFailed
                | BlockCoverage::Unavailable
                | BlockCoverage::FrameNotFound
        ) {
            self.last_terminal_coverage = Some(evidence.coverage);
        } else {
            self.last_terminal_coverage = None;
        }

        if !complete && self.is_rect_covered(rect) && evidence.records.is_empty() {
            return Vec::new();
        }

        if complete {
            // Drop any older region (complete or incomplete) fully covered by this complete region.
            let mut idx = 0;
            while idx < self.regions.len() {
                if rect_contains_rect(rect, self.regions[idx].rect) {
                    if let Some(removed) = self.regions.remove(idx) {
                        self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
                        self.release_keys(&removed.keys);
                    }
                } else {
                    idx += 1;
                }
            }
        }

        let mut region_keys = Vec::with_capacity(evidence.records.len());
        for record in &evidence.records {
            let key = RecordKey::of(record);
            if region_keys.contains(&key) {
                continue;
            }
            region_keys.push(key);
            if let Some(entry) = self.records.get_mut(&key) {
                entry.refs += 1;
            } else {
                let bytes = approx_record_bytes(record);
                self.total_bytes = self.total_bytes.saturating_add(bytes);
                self.records.insert(
                    key,
                    CachedEntry {
                        record: record.clone(),
                        refs: 1,
                        bytes,
                    },
                );
            }
        }

        let region_bytes = approx_region_bytes(region_keys.capacity());
        self.total_bytes = self.total_bytes.saturating_add(region_bytes);
        self.regions.push_back(CachedRegion {
            rect,
            complete,
            keys: region_keys,
            bytes: region_bytes,
        });
        self.evict_to_budget()
    }

    fn release_keys(&mut self, keys: &[RecordKey]) {
        for key in keys {
            let remove = if let Some(entry) = self.records.get_mut(key) {
                entry.refs = entry.refs.saturating_sub(1);
                entry.refs == 0
            } else {
                false
            };
            if remove && let Some(old) = self.records.remove(key) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            }
        }
    }

    fn evict_to_budget(&mut self) -> Vec<BlockRect> {
        let mut evicted = Vec::new();
        while (self.regions.len() > MAX_CACHED_REGIONS
            || self.records.len() > self.max_records
            || self.total_bytes > self.max_bytes)
            && self.regions.len() > 1
        {
            if let Some(oldest) = self.regions.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(oldest.bytes);
                self.release_keys(&oldest.keys);
                if oldest.complete {
                    evicted.push(oldest.rect);
                }
            }
        }
        evicted
    }

    /// Iterates over all deduplicated cached records.
    pub(crate) fn records(&self) -> impl Iterator<Item = &BlockRecord> {
        self.records.values().map(|entry| &entry.record)
    }

    /// Finds the motion record for `block`, if cached.
    pub(crate) fn motion_for(&self, block: BlockId) -> Option<studio_domain::blocks::BlockMotion> {
        let tree = match block.tree {
            BlockTree::Shared => 0,
            BlockTree::Luma => 1,
            BlockTree::Chroma => 2,
        };
        let key = RecordKey {
            tile: block.tile,
            y: block.coded.y,
            x: block.coded.x,
            width: block.coded.width,
            height: block.coded.height,
            tree,
            slot: 2,
            tx: None,
        };
        match self.records.get(&key)?.record.data {
            BlockData::Motion { motion } => Some(motion),
            _ => None,
        }
    }

    /// Returns whether coded luma point `(x, y)` lies inside at least one `Complete` region.
    pub(crate) fn is_point_covered(&self, x: u32, y: u32) -> bool {
        self.regions
            .iter()
            .any(|region| region.complete && rect_contains_point(region.rect, x, y))
    }

    /// Returns the non-overlapping uncovered sub-rectangles of `target` not yet
    /// contained in the union of cached `Complete` regions.
    pub(crate) fn uncovered_rects(&self, target: BlockRect) -> Vec<BlockRect> {
        if !target.is_valid() {
            return Vec::new();
        }
        let mut remaining = vec![target];
        for region in self.regions.iter().filter(|r| r.complete) {
            if remaining.is_empty() {
                break;
            }
            let mut next = Vec::with_capacity(remaining.len());
            for piece in remaining {
                subtract_rect(piece, region.rect, &mut next);
            }
            remaining = next;
        }
        remaining
    }

    /// Returns whether `target` is completely covered by cached `Complete` regions.
    pub(crate) fn is_rect_covered(&self, target: BlockRect) -> bool {
        self.uncovered_rects(target).is_empty()
    }
}

const fn approx_region_bytes(keys_capacity: usize) -> usize {
    std::mem::size_of::<CachedRegion>()
        .saturating_add(keys_capacity.saturating_mul(std::mem::size_of::<RecordKey>()))
}

fn approx_intra_bytes(predictor: &IntraPredictor) -> usize {
    match predictor {
        IntraPredictor::Mode { name, dpcm, .. } => name
            .capacity()
            .saturating_add(dpcm.as_ref().map_or(0, String::capacity)),
        IntraPredictor::ChromaFromLuma { mode, .. } => mode.capacity(),
        IntraPredictor::Palette { .. } | IntraPredictor::Dip { .. } => 0,
    }
}

fn approx_prediction_bytes(prediction: &BlockPrediction) -> usize {
    match prediction {
        BlockPrediction::Intra { luma, chroma } => luma
            .as_ref()
            .map_or(0, approx_intra_bytes)
            .saturating_add(chroma.as_ref().map_or(0, approx_intra_bytes)),
        BlockPrediction::Inter {
            mode,
            interpolation,
            inter_intra,
            ..
        } => mode
            .capacity()
            .saturating_add(interpolation.capacity())
            .saturating_add(inter_intra.as_ref().map_or(0, String::capacity)),
        BlockPrediction::IntraBlockCopy => 0,
    }
}

fn approx_record_bytes(record: &BlockRecord) -> usize {
    let base = std::mem::size_of::<BlockRecord>();
    let extra = match &record.data {
        BlockData::Partition { split } => split.capacity(),
        BlockData::Transform { transform } => transform
            .details
            .as_ref()
            .and_then(|d| d.plane_tx_type.as_ref())
            .map_or(0, String::capacity),
        BlockData::Coding { prediction, .. } => {
            prediction.as_ref().map_or(0, approx_prediction_bytes)
        }
        BlockData::Motion { .. } => 0,
    };
    base.saturating_add(extra)
}

pub(crate) const fn rect_contains_point(rect: BlockRect, x: u32, y: u32) -> bool {
    x >= rect.x && y >= rect.y && x - rect.x < rect.width && y - rect.y < rect.height
}

pub(crate) fn rect_contains_rect(outer: BlockRect, inner: BlockRect) -> bool {
    if !outer.is_valid() || !inner.is_valid() {
        return false;
    }
    let Some(outer_r) = outer.x.checked_add(outer.width) else {
        return false;
    };
    let Some(outer_b) = outer.y.checked_add(outer.height) else {
        return false;
    };
    let Some(inner_r) = inner.x.checked_add(inner.width) else {
        return false;
    };
    let Some(inner_b) = inner.y.checked_add(inner.height) else {
        return false;
    };
    inner.x >= outer.x && inner.y >= outer.y && inner_r <= outer_r && inner_b <= outer_b
}

pub(crate) fn intersect_rect(a: BlockRect, b: BlockRect) -> Option<BlockRect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = a.x.checked_add(a.width)?.min(b.x.checked_add(b.width)?);
    let bottom = a.y.checked_add(a.height)?.min(b.y.checked_add(b.height)?);
    (right > x && bottom > y).then(|| BlockRect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

fn subtract_rect(a: BlockRect, b: BlockRect, out: &mut Vec<BlockRect>) {
    let Some(inter) = intersect_rect(a, b) else {
        out.push(a);
        return;
    };
    let a_right = a.x.saturating_add(a.width);
    let a_bottom = a.y.saturating_add(a.height);
    let i_right = inter.x.saturating_add(inter.width);
    let i_bottom = inter.y.saturating_add(inter.height);

    if inter.y > a.y {
        out.push(BlockRect {
            x: a.x,
            y: a.y,
            width: a.width,
            height: inter.y - a.y,
        });
    }
    if i_bottom < a_bottom {
        out.push(BlockRect {
            x: a.x,
            y: i_bottom,
            width: a.width,
            height: a_bottom - i_bottom,
        });
    }
    if inter.x > a.x {
        out.push(BlockRect {
            x: a.x,
            y: inter.y,
            width: inter.x - a.x,
            height: inter.height,
        });
    }
    if i_right < a_right {
        out.push(BlockRect {
            x: i_right,
            y: inter.y,
            width: a_right - i_right,
            height: inter.height,
        });
    }
}

/// Splits `rect` along its longer axis (aligned to 8-sample boundaries when possible)
/// unless both dimensions are already at or below `min_split`.
pub(crate) fn split_rect(rect: BlockRect, min_split: u32) -> Option<[BlockRect; 2]> {
    let min_split = min_split.max(2);
    if rect.width <= min_split && rect.height <= min_split {
        return None;
    }
    if rect.width >= rect.height && rect.width > min_split {
        let left_w = split_length(rect.x, rect.width);
        let right_w = rect.width.checked_sub(left_w)?;
        if left_w == 0 || right_w == 0 {
            return None;
        }
        Some([
            BlockRect {
                x: rect.x,
                y: rect.y,
                width: left_w,
                height: rect.height,
            },
            BlockRect {
                x: rect.x.checked_add(left_w)?,
                y: rect.y,
                width: right_w,
                height: rect.height,
            },
        ])
    } else if rect.height > min_split {
        let top_h = split_length(rect.y, rect.height);
        let bottom_h = rect.height.checked_sub(top_h)?;
        if top_h == 0 || bottom_h == 0 {
            return None;
        }
        Some([
            BlockRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: top_h,
            },
            BlockRect {
                x: rect.x,
                y: rect.y.checked_add(top_h)?,
                width: rect.width,
                height: bottom_h,
            },
        ])
    } else {
        None
    }
}

fn split_length(start: u32, length: u32) -> u32 {
    let half = length / 2;
    if length >= 16 {
        let aligned = ((start.saturating_add(half)) / 8) * 8;
        if aligned > start && aligned < start.saturating_add(length) {
            return aligned - start;
        }
    }
    half.max(1)
}

#[cfg(test)]
mod tests {
    use studio_domain::blocks::{BlockMotion, BlockQuery, MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS};

    use super::*;

    const fn rect(x: u32, y: u32, width: u32, height: u32) -> BlockRect {
        BlockRect {
            x,
            y,
            width,
            height,
        }
    }

    fn evidence(
        region: BlockRect,
        coverage: BlockCoverage,
        records: Vec<BlockRecord>,
    ) -> BlockEvidence {
        BlockEvidence {
            query: BlockQuery {
                coded_offset: 64,
                selection: LayerDecodeSelection::Default,
                kind: BlockEvidenceKind::Structure,
                region: Some(region),
                detail: None,
                max_events: MAX_BLOCK_RECORDS,
                max_bytes: MAX_BLOCK_BYTES,
            },
            frame: None,
            replayed_through: 0,
            coverage,
            records,
            coefficients: None,
            stages: Vec::new(),
            prediction: None,
            entropy: None,
        }
    }

    fn block_id(x: u32, y: u32, w: u32, h: u32) -> BlockId {
        BlockId {
            tile: 0,
            tree: BlockTree::Shared,
            coded: rect(x, y, w, h),
        }
    }

    #[test]
    fn deduplicates_without_collapsing_partition_coding_and_motion_for_same_block() {
        let mut cache = FrameBlockCache::default();
        let id = block_id(0, 0, 16, 16);
        let partition = BlockRecord {
            id,
            visible: Some(id.coded),
            parent: None,
            data: BlockData::Partition {
                split: "PARTITION_NONE".into(),
            },
        };
        let coding = BlockRecord {
            id,
            visible: Some(id.coded),
            parent: None,
            data: BlockData::Coding {
                prediction: None,
                segment: 0,
                qindex: 120,
                has_chroma: true,
            },
        };
        let motion = BlockRecord {
            id,
            visible: Some(id.coded),
            parent: None,
            data: BlockData::Motion {
                motion: BlockMotion::Inter {
                    vectors: [None, None],
                    warp: [None, None],
                    refinement: None,
                    blend: None,
                },
            },
        };

        cache.insert(
            rect(0, 0, 64, 64),
            &evidence(
                rect(0, 0, 64, 64),
                BlockCoverage::Complete,
                vec![partition.clone(), coding.clone(), motion.clone()],
            ),
        );
        assert_eq!(cache.record_count(), 3);
        assert!(cache.motion_for(id).is_some());

        // Re-inserting overlapping region keeps exact 3 deduplicated records.
        cache.insert(
            rect(0, 0, 32, 32),
            &evidence(
                rect(0, 0, 32, 32),
                BlockCoverage::Complete,
                vec![partition, coding, motion],
            ),
        );
        assert_eq!(cache.record_count(), 3);
    }

    #[test]
    fn exact_coverage_union_and_eviction_invalidate_evicted_region() {
        let mut cache = FrameBlockCache::with_limits(2, MAX_CACHED_BYTES);
        let r_left = rect(0, 0, 64, 64);
        let r_right = rect(64, 0, 64, 64);
        let b1 = BlockRecord {
            id: block_id(0, 0, 32, 32),
            visible: Some(rect(0, 0, 32, 32)),
            parent: None,
            data: BlockData::Coding {
                prediction: None,
                segment: 0,
                qindex: 100,
                has_chroma: true,
            },
        };
        let b2 = BlockRecord {
            id: block_id(64, 0, 32, 32),
            visible: Some(rect(64, 0, 32, 32)),
            parent: None,
            data: BlockData::Coding {
                prediction: None,
                segment: 0,
                qindex: 100,
                has_chroma: true,
            },
        };
        cache.insert(r_left, &evidence(r_left, BlockCoverage::Complete, vec![b1]));
        cache.insert(
            r_right,
            &evidence(r_right, BlockCoverage::Complete, vec![b2]),
        );
        assert!(cache.is_rect_covered(rect(0, 0, 128, 64)));
        assert!(cache.is_point_covered(10, 10));
        assert!(cache.is_point_covered(100, 10));

        // Third region exceeds max_records=2 -> evicts r_left so (10, 10) is no longer covered!
        let r_bottom = rect(0, 64, 64, 64);
        let b3 = BlockRecord {
            id: block_id(0, 64, 32, 32),
            visible: Some(rect(0, 64, 32, 32)),
            parent: None,
            data: BlockData::Coding {
                prediction: None,
                segment: 0,
                qindex: 100,
                has_chroma: true,
            },
        };
        cache.insert(
            r_bottom,
            &evidence(r_bottom, BlockCoverage::Complete, vec![b3]),
        );
        assert!(!cache.is_point_covered(10, 10));
        assert!(cache.is_point_covered(100, 10));
        assert!(cache.is_point_covered(10, 70));
        assert_eq!(cache.uncovered_rects(rect(0, 0, 128, 64)), vec![r_left]);
    }

    #[test]
    fn split_rect_aligns_on_eight_sample_grid_and_stops_at_min_split() {
        let [a, b] = split_rect(rect(0, 0, 512, 256), 16).unwrap_or_else(|| unreachable!());
        assert_eq!(a, rect(0, 0, 256, 256));
        assert_eq!(b, rect(256, 0, 256, 256));
        assert_eq!(split_rect(rect(0, 0, 16, 16), 16), None);
    }

    #[test]
    fn coding_prediction_strings_are_accounted_and_regions_are_bounded() {
        let mut cache = FrameBlockCache::default();
        let coding = BlockRecord {
            id: block_id(0, 0, 16, 16),
            visible: Some(rect(0, 0, 16, 16)),
            parent: None,
            data: BlockData::Coding {
                has_chroma: true,
                qindex: 90,
                segment: 0,
                prediction: Some(BlockPrediction::Inter {
                    mode: "NEW_NEWMV_LONG_LABEL".to_owned(),
                    references: [None, None],
                    precision_eighths: Some(4),
                    differences: [None, None],
                    interpolation: "EIGHTTAP_REGULAR".to_owned(),
                    inter_intra: Some("II_SMOOTH_PRED".to_owned()),
                    bawp: false,
                    skip_mode: false,
                    adaptive_mvd: false,
                }),
            },
        };
        let bytes = approx_record_bytes(&coding);
        assert!(bytes > std::mem::size_of::<BlockRecord>() + 40);

        // Repeated pans over distinct regions are capped at MAX_CACHED_REGIONS.
        for i in 0..(MAX_CACHED_REGIONS + 32) {
            let x = u32::try_from(i * 4).unwrap_or(0);
            let r = rect(x, 0, 4, 4);
            cache.insert(
                r,
                &evidence(r, BlockCoverage::Complete, vec![coding.clone()]),
            );
        }
        assert!(cache.regions.len() <= MAX_CACHED_REGIONS);

        // A superseding complete region prunes smaller complete regions inside it.
        let big = rect(0, 0, 4096, 64);
        cache.insert(big, &evidence(big, BlockCoverage::Complete, vec![coding]));
        assert_eq!(cache.regions.len(), 1);
    }
}
