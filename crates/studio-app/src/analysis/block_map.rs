// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The decoder's block records of one whole coded frame.

use std::cmp::Reverse;
use std::sync::Arc;

use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockId, BlockQuery,
    BlockRecord, BlockRect, BlockTransformId, BlockTree,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::SamplePlane;

/// What one capture answers. The map stays while the scope stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    pub(crate) document: u64,
    pub(crate) coded_offset: u64,
    pub(crate) sequence_offset: u64,
    pub(crate) selection: LayerDecodeSelection,
    pub(crate) kind: BlockEvidenceKind,
}

/// The records of one frame in the order of the text list: by tile, then by
/// place. A partition comes before the block with the same rectangle.
///
/// A dense frame has more than a hundred thousand records. The thread that
/// reads the engine makes the map, so that the UI thread only takes it.
#[derive(Debug, PartialEq, Eq)]
pub struct FrameMap {
    evidence: Arc<BlockEvidence>,
    /// The evidence is an answer to its own query.
    valid: bool,
    /// Record indices in decoder order, with the partition nodes last.
    table: Vec<u32>,
    /// Record indices from the largest region to the smallest, so that a
    /// child is painted over its parent.
    paint: Vec<u32>,
}

impl FrameMap {
    pub(crate) fn new(mut evidence: Box<BlockEvidence>) -> Self {
        let valid = evidence.matches(evidence.query);
        let decoded = std::mem::take(&mut evidence.records);
        let mut decoded: Vec<_> = (0_u32..).zip(decoded).collect();
        decoded.sort_by_cached_key(|(_, record)| RecordKey::of(record));
        let mut table: Vec<u32> = (0..).take(decoded.len()).collect();
        table.sort_by_cached_key(|&index| {
            let (order, record) = &decoded[index as usize];
            (matches!(record.data, BlockData::Partition { .. }), *order)
        });
        evidence.records = decoded.into_iter().map(|(_, record)| record).collect();
        let mut paint: Vec<u32> = (0..).take(evidence.records.len()).collect();
        paint.sort_by_cached_key(|&index| {
            let rect = geometry(&evidence.records[index as usize]);
            Reverse(u64::from(rect.width) * u64::from(rect.height))
        });
        Self {
            evidence: Arc::from(evidence),
            valid,
            table,
            paint,
        }
    }

    /// Whether the map is a valid answer to `query`.
    pub(crate) fn matches(&self, query: BlockQuery) -> bool {
        self.valid && self.evidence.query == query
    }

    pub(crate) fn evidence(&self) -> &Arc<BlockEvidence> {
        &self.evidence
    }

    /// The records of the Blocks tab: the blocks, then the partition nodes.
    pub(crate) fn table(&self) -> &[u32] {
        &self.table
    }

    pub(crate) fn frame(&self) -> Option<BlockFrame> {
        self.evidence.frame
    }

    pub(crate) fn coverage(&self) -> BlockCoverage {
        self.evidence.coverage
    }

    pub(crate) fn records(&self) -> &[BlockRecord] {
        &self.evidence.records
    }

    pub(crate) fn paint_order(&self) -> &[u32] {
        &self.paint
    }

    pub(crate) fn partition(&self, id: BlockId) -> Option<usize> {
        self.find(&RecordKey::new(id, Slot::Partition, None))
    }

    pub(crate) fn coding(&self, id: BlockId) -> Option<usize> {
        self.find(&RecordKey::new(id, Slot::Coding, None))
    }

    pub(crate) fn motion(&self, id: BlockId) -> Option<usize> {
        self.find(&RecordKey::new(id, Slot::Motion, None))
    }

    pub(crate) fn transform(&self, id: BlockTransformId) -> Option<usize> {
        self.find(&RecordKey::new(id.block, Slot::Transform, Some(id)))
    }

    fn find(&self, key: &RecordKey) -> Option<usize> {
        self.evidence
            .records
            .binary_search_by_key(key, RecordKey::of)
            .ok()
    }
}

/// The rectangle of a record in coded luma.
pub(crate) const fn geometry(record: &BlockRecord) -> BlockRect {
    match &record.data {
        BlockData::Transform { transform } => transform.luma_coded,
        _ => record.id.coded,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Slot {
    Partition,
    Coding,
    Motion,
    Transform,
}

/// Row, column and size of a rectangle.
type Place = (u32, u32, u32, u32);

const fn place(rect: BlockRect) -> Place {
    (rect.y, rect.x, rect.width, rect.height)
}

/// The identity of a record. Records of different kinds can share a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RecordKey {
    tile: u32,
    place: Place,
    tree: u8,
    slot: Slot,
    transform: Option<(u8, Place)>,
}

impl RecordKey {
    fn new(id: BlockId, slot: Slot, transform: Option<BlockTransformId>) -> Self {
        Self {
            tile: id.tile,
            place: place(id.coded),
            tree: match id.tree {
                BlockTree::Shared => 0,
                BlockTree::Luma => 1,
                BlockTree::Chroma => 2,
            },
            slot,
            transform: transform.map(|id| {
                let plane = match id.plane {
                    SamplePlane::Y => 0,
                    SamplePlane::U => 1,
                    SamplePlane::V => 2,
                };
                (plane, place(id.coded))
            }),
        }
    }

    fn of(record: &BlockRecord) -> Self {
        let (slot, transform) = match &record.data {
            BlockData::Partition { .. } => (Slot::Partition, None),
            BlockData::Coding { .. } => (Slot::Coding, None),
            BlockData::Motion { .. } => (Slot::Motion, None),
            BlockData::Transform { transform } => (Slot::Transform, Some(transform.id)),
        };
        Self::new(record.id, slot, transform)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use studio_domain::blocks::{MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS};

    fn id(x: u32, y: u32, side: u32) -> BlockId {
        BlockId {
            tile: 0,
            tree: BlockTree::Shared,
            coded: BlockRect {
                x,
                y,
                width: side,
                height: side,
            },
        }
    }

    fn record(id: BlockId, data: BlockData) -> BlockRecord {
        BlockRecord {
            id,
            visible: Some(id.coded),
            parent: None,
            data,
        }
    }

    fn partition(id: BlockId) -> BlockRecord {
        let split = "PARTITION_NONE".to_owned();
        record(id, BlockData::Partition { split })
    }

    fn coding(id: BlockId) -> BlockRecord {
        record(
            id,
            BlockData::Coding {
                prediction: None,
                segment: 0,
                qindex: 7,
                has_chroma: true,
            },
        )
    }

    #[test]
    fn a_dense_frame_keeps_each_record_and_finds_it_by_its_identity() {
        let blocks: Vec<_> = (0..64 * 64)
            .map(|at| id(at % 64 * 8, at / 64 * 8, 8))
            .collect();
        // The decoder order is not the list order.
        let mut records: Vec<_> = blocks
            .iter()
            .rev()
            .flat_map(|&id| [coding(id), partition(id)])
            .collect();
        records.push(partition(id(0, 0, 512)));
        let total = records.len();
        let map = FrameMap::new(Box::new(BlockEvidence {
            query: BlockQuery {
                coded_offset: 9,
                selection: LayerDecodeSelection::Default,
                kind: BlockEvidenceKind::Structure,
                region: None,
                detail: None,
                max_events: MAX_BLOCK_RECORDS,
                max_bytes: MAX_BLOCK_BYTES,
            },
            frame: None,
            coverage: BlockCoverage::Complete,
            replayed_through: 0,
            records,
            stages: Vec::new(),
            coefficients: None,
            operation: None,
            entropy: None,
        }));
        assert_eq!(map.records().len(), total);
        for &id in &blocks {
            // One rectangle can be a partition node and a coding block.
            let found = |at: Option<usize>| at.map(|at| &map.records()[at]);
            assert_eq!(found(map.partition(id)), Some(&partition(id)));
            assert_eq!(found(map.coding(id)), Some(&coding(id)));
            assert_eq!(map.motion(id), None);
        }
        assert_eq!(map.coding(id(0, 0, 512)), None);
        // The Blocks tab keeps the decoder order and ends with the nodes.
        let table: Vec<_> = map
            .table()
            .iter()
            .map(|&at| &map.records()[at as usize])
            .collect();
        assert_eq!(table.len(), total);
        assert_eq!(table[0], &coding(id(504, 504, 8)));
        assert_eq!(table[64 * 64], &partition(id(504, 504, 8)));
        assert_eq!(table[total - 1], &partition(id(0, 0, 512)));
        // The superblock is under its children.
        assert_eq!(map.paint_order().len(), total);
        let first = map.paint_order()[0] as usize;
        assert_eq!(map.records()[first].id, id(0, 0, 512));
    }
}
