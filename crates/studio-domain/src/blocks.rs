// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Bounded decoder evidence for a coded frame in one document generation.
//!
//! A frame is scoped by the document ID in the command and event. Within
//! that frame, tile, tree and coded geometry identify a node of each record kind.
//! A partition and its block may have the same rectangle.
//! All record values come from the decoder. An absent value is unavailable.

use serde::{Deserialize, Serialize};

pub use self::{
    coefficients::*, entropy::*, filtering::*, operands::*, prediction::*, residual::*,
};
use crate::identity::DecodeLayers;
use crate::layers::LayerDecodeSelection;
use crate::preview::SamplePlane;

mod coefficients;
mod entropy;
mod filtering;
mod operands;
mod prediction;
mod residual;
pub(crate) mod wire;

/// Luma samples of the largest frame that Studio decodes.
pub const MAX_FRAME_LUMA_SAMPLES: u32 = 19_173_961;
/// The most 4 × 4 luma units in that frame. The coded size rounds each side
/// up to 8 samples, which adds the most for the longest side of 65536.
const MAX_FRAME_UNITS: u32 =
    (MAX_FRAME_LUMA_SAMPLES + 7 * (65536 + MAX_FRAME_LUMA_SAMPLES / 65536 + 8)) / 16;
/// Most records in one result: those of the largest frame when each block
/// covers one unit in separate luma and chroma trees. A block adds a coding
/// record, a motion record and a partition record. Each splitting node adds
/// one more, and a tree has fewer such nodes than blocks.
pub const MAX_BLOCK_RECORDS: u32 = 2 * 4 * MAX_FRAME_UNITS;
/// Largest native size of one record.
pub const MAX_BLOCK_RECORD_BYTES: u32 = 400;
/// Largest byte budget for native records. It holds more than a million of
/// them, more than a 4K frame of 8 × 8 blocks has. A frame above it gives a
/// truncated result, which the panels report.
pub const MAX_BLOCK_BYTES: u32 = 512 << 20;

/// Evidence requested from the decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockEvidenceKind {
    /// Geometry, partition, prediction and quantizer facts.
    Structure,
    /// Partition decisions, including leaf markers.
    Partitions,
    /// Coding block and motion records.
    Coding,
    /// Transform geometry, or details for one selected transform.
    Transforms,
    /// Coefficient arrays for exactly one requested transform.
    Coefficients,
    /// Exact samples for one requested plane and region.
    Stages(crate::stages::StageScope),
    /// Observed operation and actual operands for one native sample.
    /// Only a stage tile can request these reads from the worker.
    Explain(crate::stages::StageScope, crate::stages::DecodeStage),
    /// Entropy operations in one exact block or transform.
    Entropy {
        /// Exact owner of the operations.
        scope: EntropyScope,
        /// First scope ordinal to record. Earlier reads use no budget.
        start: u64,
    },
}

impl BlockEvidenceKind {
    /// Whether the records map a region or the whole frame. They follow the
    /// envelope in binary, because they do not fit one control message.
    #[must_use]
    pub const fn is_map(self) -> bool {
        matches!(
            self,
            Self::Structure | Self::Partitions | Self::Coding | Self::Transforms
        )
    }

    /// Whether a list of records or entropy symbols follows the envelope.
    #[must_use]
    pub const fn has_list(self) -> bool {
        self.is_map() || matches!(self, Self::Entropy { .. })
    }
}

/// A rectangle in the coded frame's luma coordinate system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockRect {
    /// Horizontal coordinate.
    pub x: u32,
    /// Vertical coordinate.
    pub y: u32,
    /// Width in luma samples.
    pub width: u32,
    /// Height in luma samples.
    pub height: u32,
}

impl BlockRect {
    /// Checks that the rectangle has an area and representable edges.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && self.x.checked_add(self.width).is_some()
            && self.y.checked_add(self.height).is_some()
    }

    /// The common luma samples of two valid rectangles.
    #[must_use]
    pub fn intersection(self, other: Self) -> Option<Self> {
        if !self.is_valid() || !other.is_valid() {
            return None;
        }
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let width = (self.x + self.width)
            .min(other.x + other.width)
            .checked_sub(x)?;
        let height = (self.y + self.height)
            .min(other.y + other.height)
            .checked_sub(y)?;
        (width != 0 && height != 0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }

    fn contains(self, other: Self) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.x + self.width >= other.x + other.width
            && self.y + self.height >= other.y + other.height
    }

    fn intersects(self, other: Self) -> bool {
        self.x < other.x + other.width
            && other.x < self.x + self.width
            && self.y < other.y + other.height
            && other.y < self.y + self.height
    }
}

/// One decoder evidence query in the current inspection context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockQuery {
    /// File offset of the first coded OBU.
    pub coded_offset: u64,
    /// Requested decoder operating point.
    pub selection: LayerDecodeSelection,
    /// Evidence to capture.
    pub kind: BlockEvidenceKind,
    /// Optional intersection filter in coded-luma coordinates.
    pub region: Option<BlockRect>,
    /// Return details for exactly this transform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<BlockTransformId>,
    /// Maximum number of records to capture.
    pub max_events: u32,
    /// Maximum native record bytes to capture.
    pub max_bytes: u32,
}

impl BlockQuery {
    /// Checks both independent budgets and the optional rectangle.
    #[must_use]
    pub fn is_valid(self) -> bool {
        if let BlockEvidenceKind::Entropy { scope, .. } = self.kind {
            return scope.is_valid()
                && (1..=MAX_ENTROPY_EVENTS).contains(&self.max_events)
                && (1..=MAX_ENTROPY_BYTES).contains(&self.max_bytes)
                && self.region.is_none()
                && self.detail.is_none();
        }
        (1..=MAX_BLOCK_RECORDS).contains(&self.max_events)
            && match self.kind {
                BlockEvidenceKind::Explain(scope, stage) => {
                    scope.is_valid()
                        && !scope.include_grain
                        && scope.region.width == 1
                        && scope.region.height == 1
                        && self.region.is_none()
                        && self.max_events == 1
                        && (1..=operation_budget(stage, scope.plane)).contains(&self.max_bytes)
                }
                BlockEvidenceKind::Stages(scope) => {
                    scope.is_valid()
                        && self.region.is_none()
                        && (1..=crate::stages::MAX_STAGE_BYTES).contains(&self.max_bytes)
                }
                _ => (1..=MAX_BLOCK_BYTES).contains(&self.max_bytes),
            }
            && self.region.is_none_or(BlockRect::is_valid)
            && (self.kind != BlockEvidenceKind::Coefficients
                || (self.detail.is_some() && self.region.is_none() && self.max_events == 1))
            && self.detail.is_none_or(|id| {
                matches!(
                    self.kind,
                    BlockEvidenceKind::Transforms | BlockEvidenceKind::Coefficients
                ) && id.block.coded.is_valid()
                    && id.coded.is_valid()
            })
    }
}

/// Scope of a decoded frame in one document generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockFrame {
    /// File offset of the first coded OBU.
    pub coded_offset: u64,
    /// File offset of the sequence header used for this frame.
    pub sequence_offset: u64,
    /// Native layer IDs.
    pub layers: DecodeLayers,
}

/// The decoder's partition tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockTree {
    /// One tree for luma and chroma.
    Shared,
    /// Separate luma tree.
    Luma,
    /// Separate chroma tree.
    Chroma,
}

/// Identity of one partition or coding block in the selected frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockId {
    /// Tile index in the coded frame.
    pub tile: u32,
    /// Partition tree that owns the block.
    pub tree: BlockTree,
    /// Coded rectangle before clipping.
    pub coded: BlockRect,
}

/// A transform's stable identity in native plane coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockTransformId {
    /// Coding block that owns the transform.
    pub block: BlockId,
    /// Plane that contains the transform.
    pub plane: SamplePlane,
    /// Coded rectangle in samples of the plane.
    pub coded: BlockRect,
}

/// Facts available for an exact transform selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockTransformDetails {
    /// The plane codes one or more nonzero coefficients.
    pub has_coefficients: bool,
    /// The canonical AV2 `PlaneTxType`, if the plane codes coefficients.
    pub plane_tx_type: Option<String>,
    /// Whether the segment is lossless.
    pub lossless: bool,
}

/// Evidence for one decoded transform region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockTransform {
    /// Stable identity including the native plane and coded size.
    pub id: BlockTransformId,
    /// Coded rectangle projected into the luma grid.
    pub luma_coded: BlockRect,
    /// Details present only for a query for this exact transform.
    pub details: Option<BlockTransformDetails>,
}

/// Facts associated with a partition node or a coding block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BlockData {
    /// The split the decoder used at this partition node.
    Partition {
        /// Native partition name.
        split: String,
    },
    /// Prediction and quantizer of a leaf.
    Coding {
        /// This coding block covers chroma samples.
        has_chroma: bool,
        /// Prediction used by the block, when available.
        prediction: Option<BlockPrediction>,
        /// Effective qindex before plane-specific adjustments.
        qindex: u32,
        /// Segment ID.
        segment: u8,
    },
    /// Resolved motion for the coding block with the same identity.
    Motion {
        /// The motion facts available from the decoder.
        motion: BlockMotion,
    },
    /// A decoded transform region owned by this coding block.
    Transform {
        /// Geometry and optional details.
        transform: BlockTransform,
    },
}

/// One structural decoder record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockRecord {
    /// Tile, tree and coded rectangle. The data kind distinguishes record types.
    pub id: BlockId,
    /// Immediate partition parent, when available. This always identifies a partition.
    pub parent: Option<BlockId>,
    /// Geometry clipped to the visible picture, if it intersects.
    pub visible: Option<BlockRect>,
    /// Observed partition or coding facts.
    pub data: BlockData,
}

/// Coverage of the requested block structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockCoverage {
    /// All matching blocks were captured.
    Complete,
    /// A budget stopped capture. Some records can be available.
    Truncated,
    /// The operation stopped after a cancellation request.
    Cancelled,
    /// No admitted coded frame matched the requested source offset.
    FrameNotFound,
    /// The frame's block structure is unavailable.
    Unavailable,
    /// The decoder failed after it started the capture.
    DecodeFailed,
    /// The decoder could not allocate space for more records.
    AllocationFailed,
}

/// The inspection process's bounded result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockEvidence {
    /// Exact scope and capture limits for these records.
    pub query: BlockQuery,
    /// Native coded-frame scope, if admitted.
    pub frame: Option<BlockFrame>,
    /// Coverage of the query.
    pub coverage: BlockCoverage,
    /// End of the last source unit submitted to the decoder, in file bytes.
    pub replayed_through: u64,
    /// Decoder records, including any requested transform geometry.
    pub records: Vec<BlockRecord>,
    /// Exact coefficient evidence, only for a coefficient query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coefficients: Option<Box<BlockCoefficients>>,
    /// Stage metadata and binary samples.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stages: Vec<crate::stages::StageSamples>,
    /// Operands for the single returned stage sample, only on complete capture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<Box<SampleOperation>>,
    /// Entropy observations present only for a scoped entropy query.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entropy: Option<EntropyEvidence>,
}

impl BlockEvidence {
    /// Validates stage metadata and returns the exact binary length of each stage in samples.
    pub(crate) fn stage_lengths(&self) -> Option<Vec<usize>> {
        use crate::stages::DecodeStage;
        if !self.query.is_valid() || self.stages.len() > DecodeStage::ALL.len() {
            return None;
        }
        let scope = match self.query.kind {
            BlockEvidenceKind::Explain(scope, stage) => {
                if !self.valid_operation(scope, stage) {
                    return None;
                }
                scope
            }
            _ if self.operation.is_some() => return None,
            BlockEvidenceKind::Stages(scope) => scope,
            _ => return self.stages.is_empty().then(Vec::new),
        };
        if !self.records.is_empty() || (self.frame.is_none() && !self.stages.is_empty()) {
            return None;
        }
        let lengths: Vec<_> = self
            .stages
            .iter()
            .enumerate()
            .map(|(index, stage)| {
                if self.stages[..index]
                    .iter()
                    .any(|other| other.stage == stage.stage)
                    || self
                        .stages
                        .first()
                        .is_some_and(|other| other.bit_depth != stage.bit_depth)
                {
                    return None;
                }
                stage.length(scope)
            })
            .collect::<Option<_>>()?;
        // StageScope and DecodeStage bound each length and their count.
        let bytes = lengths.iter().sum::<usize>() * size_of::<i32>();
        (bytes <= self.query.max_bytes as usize).then_some(lengths)
    }

    /// Checks that a reply agrees with its request and contains valid records.
    #[must_use]
    pub fn matches(&self, query: BlockQuery) -> bool {
        query.is_valid()
            && self.query == query
            && self.records.len() <= query.max_events as usize
            && self.frame.is_none_or(|frame| {
                frame.coded_offset == query.coded_offset
                    && frame.coded_offset < self.replayed_through
            })
            && match (self.coverage, self.frame) {
                (
                    BlockCoverage::Complete | BlockCoverage::Truncated | BlockCoverage::Unavailable,
                    None,
                )
                | (BlockCoverage::FrameNotFound, Some(_)) => false,
                (BlockCoverage::FrameNotFound | BlockCoverage::Unavailable, _) | (_, None) => {
                    self.records.is_empty()
                }
                _ => true,
            }
            && self.coefficients.as_ref().is_none_or(|coefficients| {
                query.kind == BlockEvidenceKind::Coefficients
                    && self.coverage == BlockCoverage::Complete
                    && query.detail == Some(coefficients.id)
                    && self.frame.is_some()
                    && matches!(self.records.as_slice(), [BlockRecord {
                        data: BlockData::Transform { transform }, ..
                    }] if transform.details.as_ref().is_some_and(|details| {
                        details.has_coefficients == (coefficients.eob != 0)
                    }))
                    && coefficients.is_valid()
            })
            && self.stage_lengths().is_some_and(|lengths| {
                self.stages.iter().zip(lengths).all(|(stage, length)| {
                    stage.samples.len() == length && stage.values_are_valid()
                })
            })
            && self.valid_result()
            && match query.kind {
                BlockEvidenceKind::Entropy { scope, start } => {
                    self.records.is_empty()
                        && self.entropy.as_ref().is_none_or(|evidence| {
                            evidence.matches(
                                scope,
                                start,
                                query.max_events,
                                self.coverage == BlockCoverage::Complete,
                            ) && (evidence.symbols.is_empty()
                                || (self.frame.is_some()
                                    && !matches!(
                                        self.coverage,
                                        BlockCoverage::FrameNotFound | BlockCoverage::Unavailable
                                    )))
                        })
                        && (self.coverage != BlockCoverage::Complete || self.entropy.is_some())
                }
                _ => self.entropy.is_none(),
            }
            && self.records.iter().all(|record| record.matches(query))
    }
}

impl BlockRecord {
    fn matches(&self, query: BlockQuery) -> bool {
        let coded = match &self.data {
            BlockData::Transform { transform } => transform.luma_coded,
            _ => self.id.coded,
        };
        self.id.coded.is_valid()
            && coded.is_valid()
            && query.region.is_none_or(|region| region.intersects(coded))
            && self
                .visible
                .is_none_or(|visible| visible.is_valid() && coded.contains(visible))
            && self.parent.is_none_or(|parent| {
                parent.tile == self.id.tile
                    && parent.coded.is_valid()
                    && parent.coded.contains(coded)
            })
            && match &self.data {
                BlockData::Partition { split } => {
                    matches!(
                        query.kind,
                        BlockEvidenceKind::Structure | BlockEvidenceKind::Partitions
                    ) && valid_label(split)
                }
                BlockData::Coding { prediction, .. } => {
                    matches!(
                        query.kind,
                        BlockEvidenceKind::Structure | BlockEvidenceKind::Coding
                    ) && prediction.as_ref().is_none_or(BlockPrediction::is_valid)
                }
                BlockData::Motion { motion } => {
                    matches!(
                        query.kind,
                        BlockEvidenceKind::Structure | BlockEvidenceKind::Coding
                    ) && motion.is_valid()
                }
                BlockData::Transform { transform } => {
                    matches!(
                        query.kind,
                        BlockEvidenceKind::Transforms | BlockEvidenceKind::Coefficients
                    ) && self.id == transform.id.block
                        && transform.id.coded.is_valid()
                        && match (query.detail, &transform.details) {
                            (None, None) => true,
                            (Some(id), Some(details)) if id == transform.id => details
                                .plane_tx_type
                                .as_deref()
                                .is_none_or(|name| details.has_coefficients && valid_label(name)),
                            _ => false,
                        }
                }
            }
    }
}

/// Longest native name in a record.
const MAX_LABEL_BYTES: usize = 48;

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_LABEL_BYTES
        && label.bytes().all(|byte| byte.is_ascii_graphic())
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;
    use crate::protocol::{
        Command, Envelope, Event, MAX_MESSAGE_BYTES, ProtocolError, read_event, read_message,
        write_inspect_event, write_message,
    };

    fn query() -> BlockQuery {
        BlockQuery {
            coded_offset: u64::MAX - 1,
            selection: LayerDecodeSelection::Default,
            kind: BlockEvidenceKind::Structure,
            region: None,
            detail: None,
            max_events: MAX_BLOCK_RECORDS,
            max_bytes: MAX_BLOCK_BYTES,
        }
    }

    const RECT: BlockRect = BlockRect {
        x: u32::MAX - 1,
        y: u32::MAX - 1,
        width: 1,
        height: 1,
    };

    fn coding(prediction: Option<BlockPrediction>) -> BlockData {
        BlockData::Coding {
            has_chroma: true,
            prediction,
            qindex: u32::MAX,
            segment: u8::MAX,
        }
    }

    fn label(letter: &str) -> String {
        letter.repeat(MAX_LABEL_BYTES)
    }

    const VECTOR: BlockVector = BlockVector {
        col: i32::MIN,
        row: i32::MAX,
    };

    /// One block of each intra predictor, with the largest values.
    fn every_intra() -> [BlockData; 4] {
        let mode = |angle_delta| IntraPredictor::Mode {
            name: label("A"),
            angle_delta,
            angle_degrees: Some(u16::MAX),
            reference_line: Some(u8::MAX),
            above_reference_line: None,
            secondary_reference_line: Some(false),
            dpcm: Some(label("D")),
        };
        let intra = |luma, chroma| {
            coding(Some(BlockPrediction::Intra {
                luma: Some(luma),
                chroma,
            }))
        };
        [
            intra(mode(None), Some(mode(Some(IntraAngleDelta::DpcmZero)))),
            intra(
                mode(Some(IntraAngleDelta::DecodedLuma(i8::MIN))),
                Some(mode(Some(IntraAngleDelta::ChromaFromLuma(i8::MAX)))),
            ),
            intra(
                IntraPredictor::Dip {
                    mode: 3,
                    transpose: true,
                },
                Some(mode(Some(IntraAngleDelta::ChromaDerived(-3)))),
            ),
            intra(
                IntraPredictor::Palette { colors: 8 },
                Some(IntraPredictor::ChromaFromLuma {
                    mode: label("C"),
                    alpha: Some([i8::MIN, i8::MAX]),
                }),
            ),
        ]
    }

    /// The motion of each shape, with the largest values.
    fn every_motion() -> [BlockData; 5] {
        let inter = |refinement, blend| BlockData::Motion {
            motion: BlockMotion::Inter {
                vectors: [Some(VECTOR), None],
                warp: [None, Some([i32::MIN, -1, 0, 1, 2, i32::MAX])],
                refinement,
                blend,
            },
        };
        [
            inter(None, None),
            inter(
                Some(BlockRefinement::None),
                Some(BlockBlend::Average {
                    implicit_mask: true,
                    weight: i16::MIN,
                }),
            ),
            inter(
                Some(BlockRefinement::Tip),
                Some(BlockBlend::DifferenceWeighted { inverse: true }),
            ),
            inter(
                Some(BlockRefinement::Compound {
                    refine_mv: true,
                    optical_flow: false,
                }),
                Some(BlockBlend::Wedge {
                    index: 15,
                    sign: true,
                }),
            ),
            BlockData::Motion {
                motion: BlockMotion::IntraBlockCopy {
                    vector: VECTOR,
                    precision_eighths: Some(8),
                    difference: Some(VECTOR),
                    morph: true,
                    source: Some(RECT),
                },
            },
        ]
    }

    /// One record of each shape, with the largest values.
    fn every_record() -> Vec<BlockRecord> {
        let id = |tree| BlockId {
            tile: u32::MAX,
            tree,
            coded: RECT,
        };
        [
            BlockData::Partition {
                split: "PARTITION_NONE".into(),
            },
            coding(None),
            coding(Some(BlockPrediction::IntraBlockCopy)),
            coding(Some(BlockPrediction::Inter {
                mode: label("X"),
                references: [
                    Some(BlockReference::Frame {
                        list_index: u8::MAX,
                        slot: u32::MAX,
                        scaled: Some(true),
                    }),
                    Some(BlockReference::Tip),
                ],
                precision_eighths: Some(64),
                differences: [None, Some(VECTOR)],
                interpolation: label("Y"),
                inter_intra: Some(label("Z")),
                bawp: true,
                skip_mode: false,
                adaptive_mvd: true,
            })),
        ]
        .into_iter()
        .chain(every_intra())
        .chain(every_motion())
        .zip(
            [BlockTree::Shared, BlockTree::Luma, BlockTree::Chroma]
                .into_iter()
                .cycle(),
        )
        .map(|(data, tree)| BlockRecord {
            id: id(tree),
            parent: Some(id(BlockTree::Shared)),
            visible: Some(RECT),
            data,
        })
        .collect()
    }

    fn structure(records: Vec<BlockRecord>) -> BlockEvidence {
        BlockEvidence {
            query: query(),
            frame: Some(BlockFrame {
                coded_offset: query().coded_offset,
                sequence_offset: u64::MAX - 2,
                layers: DecodeLayers {
                    extended: 31,
                    embedded: 31,
                    temporal: 7,
                },
            }),
            coverage: BlockCoverage::Complete,
            replayed_through: u64::MAX,
            stages: Vec::new(),
            records,
            coefficients: None,
            operation: None,
            entropy: None,
        }
    }

    fn ready(evidence: BlockEvidence) -> Envelope<Event> {
        Envelope::new(
            u64::MAX,
            Event::AnalysisBlocksReady {
                document: u64::MAX,
                evidence: Box::new(evidence),
            },
        )
    }

    fn wire(event: &Envelope<Event>) -> Result<Vec<u8>, ProtocolError> {
        let mut bytes = Vec::new();
        write_inspect_event(&mut bytes, event)?;
        Ok(bytes)
    }

    #[test]
    fn a_frame_larger_than_one_message_round_trips_and_the_next_event_follows()
    -> Result<(), ProtocolError> {
        let every = every_record();
        let records: Vec<_> = every.iter().cycle().take(5000).cloned().collect();
        let map = ready(structure(records));
        let empty = ready(structure(Vec::new()));
        let last = Envelope::new(1, Event::Cancelled);
        let mut bytes = wire(&map)?;
        assert!(bytes.len() > 4 * MAX_MESSAGE_BYTES as usize);
        bytes.extend(wire(&empty)?);
        bytes.extend(wire(&last)?);
        let mut reader = bytes.as_slice();
        for expected in [map, empty, last] {
            assert_eq!(read_event(&mut reader)?, Some((expected, None)));
        }
        assert_eq!(read_event(&mut reader)?, None);
        Ok(())
    }

    #[test]
    fn transform_records_round_trip() -> Result<(), ProtocolError> {
        let coded = BlockRect {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        };
        let block = BlockId {
            tile: 0,
            tree: BlockTree::Shared,
            coded,
        };
        for plane in [SamplePlane::Y, SamplePlane::U, SamplePlane::V] {
            let id = BlockTransformId {
                block,
                plane,
                coded,
            };
            let details = BlockTransformDetails {
                has_coefficients: true,
                plane_tx_type: Some("DCT_DCT".into()),
                lossless: false,
            };
            for (detail, details) in [(None, None), (Some(id), Some(details))] {
                let mut evidence = structure(vec![BlockRecord {
                    id: block,
                    parent: None,
                    visible: None,
                    data: BlockData::Transform {
                        transform: BlockTransform {
                            id,
                            luma_coded: coded,
                            details,
                        },
                    },
                }]);
                evidence.query.kind = BlockEvidenceKind::Transforms;
                evidence.query.detail = detail;
                let event = ready(evidence);
                assert_eq!(
                    read_event(&mut wire(&event)?.as_slice())?,
                    Some((event, None))
                );
            }
        }
        Ok(())
    }

    #[test]
    fn evidence_must_agree_with_its_query() {
        let evidence = structure(every_record());
        let query = evidence.query;
        assert!(evidence.matches(query));
        let mut malformed = evidence.clone();
        malformed.records[0].visible = Some(BlockRect { x: 0, ..RECT });
        assert!(!malformed.matches(query));
        malformed.records[0].visible = Some(RECT);
        malformed.query.kind = BlockEvidenceKind::Partitions;
        assert!(!malformed.matches(malformed.query));
        assert!(matches!(
            wire(&ready(malformed.clone())),
            Err(ProtocolError::InvalidBlockRecords)
        ));
        malformed.query = BlockQuery {
            region: Some(BlockRect { x: 0, ..RECT }),
            ..query
        };
        assert!(!malformed.matches(malformed.query));
        let short = BlockQuery {
            max_events: 1,
            ..query
        };
        assert!(!evidence.matches(short));
    }

    /// Fails the test when the reader asks for more bytes than one message.
    struct Bounded<'a>(&'a [u8]);

    impl std::io::Read for Bounded<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            assert!(buffer.len() <= MAX_MESSAGE_BYTES as usize);
            self.0.read(buffer)
        }
    }

    #[test]
    fn corrupt_record_lengths_and_values_are_refused() -> Result<(), ProtocolError> {
        let event = ready(structure(every_record()));
        let bytes = wire(&event)?;
        let header = 4 + u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let read = |bytes: &[u8]| read_event(&mut Bounded(bytes));
        assert_eq!(read(&bytes)?, Some((event, None)));

        for len in [MAX_MESSAGE_BYTES + 1, u32::MAX] {
            let mut oversized = bytes.clone();
            oversized[header..header + 4].copy_from_slice(&len.to_le_bytes());
            assert!(matches!(
                read(&oversized),
                Err(ProtocolError::InvalidLength { len: found }) if found == len
            ));
        }
        for end in [
            header,
            header + 2,
            header + 4,
            bytes.len() - 5,
            bytes.len() - 1,
        ] {
            assert!(matches!(read(&bytes[..end]), Err(ProtocolError::Truncated)));
        }
        // A chunk must end with a whole record.
        let mut split = bytes.clone();
        let len = u32::try_from(bytes.len() - header - 8 - 1).unwrap_or_default();
        split[header..header + 4].copy_from_slice(&len.to_le_bytes());
        assert!(matches!(
            read(&split),
            Err(ProtocolError::InvalidBlockRecords)
        ));
        // The tile index comes first, then the tree, which has three values.
        let mut tag = bytes.clone();
        tag[header + 8] = 3;
        assert!(matches!(
            read(&tag),
            Err(ProtocolError::InvalidBlockRecords)
        ));
        // More records than the budget of the query.
        let text = String::from_utf8_lossy(&bytes[4..header]).replace(
            &format!("\"max_events\":{MAX_BLOCK_RECORDS}"),
            "\"max_events\":3",
        );
        let mut flood = u32::try_from(text.len())
            .unwrap_or_default()
            .to_le_bytes()
            .to_vec();
        flood.extend(text.as_bytes());
        flood.extend(&bytes[header..]);
        assert!(matches!(
            read(&flood),
            Err(ProtocolError::InvalidBlockRecords)
        ));
        // Records of a map never travel in the envelope.
        let mut inline = Vec::new();
        write_message(&mut inline, &ready(structure(every_record())))?;
        assert!(matches!(
            read(&inline),
            Err(ProtocolError::InvalidBlockRecords)
        ));
        Ok(())
    }

    fn full_coefficient_grid() -> BlockEvidence {
        let rect = BlockRect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        };
        let block = BlockId {
            tile: 0,
            tree: BlockTree::Shared,
            coded: rect,
        };
        let id = BlockTransformId {
            block,
            plane: SamplePlane::Y,
            coded: rect,
        };
        let query = BlockQuery {
            kind: BlockEvidenceKind::Coefficients,
            detail: Some(id),
            max_events: 1,
            ..query()
        };
        BlockEvidence {
            stages: Vec::new(),
            query,
            frame: Some(BlockFrame {
                coded_offset: query.coded_offset,
                sequence_offset: 0,
                layers: DecodeLayers {
                    extended: 0,
                    embedded: 0,
                    temporal: 0,
                },
            }),
            coverage: BlockCoverage::Complete,
            replayed_through: u64::MAX,
            records: vec![BlockRecord {
                id: block,
                parent: Some(block),
                visible: Some(rect),
                data: BlockData::Transform {
                    transform: BlockTransform {
                        id,
                        luma_coded: rect,
                        details: Some(BlockTransformDetails {
                            has_coefficients: true,
                            plane_tx_type: Some("DCT_DCT".into()),
                            lossless: false,
                        }),
                    },
                },
            }],
            operation: None,
            entropy: None,
            coefficients: Some(Box::new(BlockCoefficients {
                id,
                codec_revision: "a".repeat(40),
                width: 32,
                height: 32,
                domain: BlockCoefficientDomain::Plane,
                quantized: vec![i32::MIN; 1024],
                dequantized: vec![i32::MAX; 1024],
                scan: Some((0..1024).rev().collect()),
                eob: 1024,
                use_tcq: false,
                forward_scan: false,
                dc_parity_hidden: false,
                quantization: Some(BlockCoefficientQuantization {
                    qindex: 255,
                    dc_quant: 8000,
                    ac_quant: 8000,
                    denominator: 4,
                    bit_depth: 10,
                    matrix: None,
                }),
                secondary: None,
            })),
        }
    }

    #[test]
    fn largest_coefficient_result_fits_one_frame_and_round_trips() -> Result<(), ProtocolError> {
        let evidence = full_coefficient_grid();
        let query = evidence.query;
        let id = query
            .detail
            .unwrap_or_else(|| unreachable!("missing transform selection"));
        assert!(evidence.matches(query));
        let wrong_selection = BlockQuery {
            detail: Some(BlockTransformId {
                plane: SamplePlane::U,
                ..id
            }),
            ..query
        };
        assert!(!evidence.matches(wrong_selection));
        let mut duplicate_scan = evidence.clone();
        let Some(capture) = duplicate_scan.coefficients.as_deref_mut() else {
            unreachable!("missing capture")
        };
        capture.scan = Some(vec![0; 1024]);
        assert!(!duplicate_scan.matches(query));
        let mut wire = Vec::new();
        write_message(
            &mut wire,
            &Envelope::new(
                1,
                Event::AnalysisBlocksReady {
                    document: 1,
                    evidence: Box::new(evidence.clone()),
                },
            ),
        )?;
        assert!(matches!(
            read_message::<Event>(&mut wire.as_slice())?,
            Some(Envelope { body: Event::AnalysisBlocksReady { document: 1, evidence: actual }, .. })
                if *actual == evidence
        ));
        Ok(())
    }

    #[test]
    fn unknown_kind_and_invalid_regions_or_budgets_are_rejected() -> Result<(), ProtocolError> {
        let mut wire = Vec::new();
        let query = query();
        write_message(
            &mut wire,
            &Envelope::new(1, Command::AnalysisBlocks { document: 1, query }),
        )?;
        let body = std::str::from_utf8(&wire[4..])
            .unwrap_or_default()
            .replace("structure", "unexpected");
        let len = u32::try_from(body.len()).unwrap_or_default();
        assert!(matches!(
            read_message::<Command>(&mut len.to_le_bytes().as_slice().chain(body.as_bytes())),
            Err(ProtocolError::Malformed(_))
        ));
        assert!(
            !BlockQuery {
                max_bytes: MAX_BLOCK_BYTES + 1,
                ..query
            }
            .is_valid()
        );
        assert!(
            !BlockQuery {
                max_events: 0,
                ..query
            }
            .is_valid()
        );
        assert!(
            !BlockQuery {
                region: Some(BlockRect {
                    x: u32::MAX,
                    y: 0,
                    width: 2,
                    height: 1
                }),
                ..query
            }
            .is_valid()
        );
        Ok(())
    }
}
