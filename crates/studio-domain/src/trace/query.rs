// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Bounded reads of a decision trace that an inspect process attached.
//!
//! The process keeps the records that it checked. Each answer has at most
//! [`MAX_TRACE_ROWS`] rows and the total of its list, so a reader always
//! sees how many rows it does not show. A filter selects rows. It never
//! changes a recorded value or outcome.

use serde::{Deserialize, Serialize};

use super::record::{TraceEvent, TraceFrame, TraceSuperblock};
use crate::blocks::{BlockId, BlockRect};

/// The most rows of one answer. The largest answer fits one control message.
pub const MAX_TRACE_ROWS: u32 = 32;

/// A run of bytes in the output file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRange {
    /// The first byte.
    pub offset: u64,
    /// The number of bytes.
    pub len: u64,
}

impl FileRange {
    /// Whether `offset` is one of the bytes.
    #[must_use]
    pub const fn contains(self, offset: u64) -> bool {
        offset >= self.offset && offset - self.offset < self.len
    }
}

/// The block events of a superblock that a list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct TraceEventFilter {
    /// Partition trials.
    pub partition_trials: bool,
    /// Mode trials.
    pub mode_trials: bool,
    /// Committed nodes.
    pub committed: bool,
    /// Only the events of the node with exactly this identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<BlockId>,
}

impl Default for TraceEventFilter {
    fn default() -> Self {
        Self {
            partition_trials: true,
            mode_trials: true,
            committed: true,
            block: None,
        }
    }
}

impl TraceEventFilter {
    /// Whether the list shows `event`. A frame or superblock event is never
    /// in the list of a superblock.
    #[must_use]
    pub fn admits(&self, event: &TraceEvent) -> bool {
        let kind = match event {
            TraceEvent::Partition(_) => self.partition_trials,
            TraceEvent::Mode(_) => self.mode_trials,
            TraceEvent::Committed(_) => self.committed,
            TraceEvent::Frame(_) | TraceEvent::Superblock(_) => false,
        };
        kind && self.block.is_none_or(|block| event.block() == Some(block))
    }
}

/// One read of an attached trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "list", rename_all = "snake_case")]
pub enum TraceQuery {
    /// Frame codings in coding order, replaced codings included.
    Codings {
        /// The first index in the frame table.
        first: u64,
        /// At most [`MAX_TRACE_ROWS`].
        count: u32,
    },
    /// The superblock searches of one coding.
    Superblocks {
        /// The index of the coding in the frame table.
        coding: u64,
        /// The first superblock of the coding, from zero.
        first: u64,
        /// At most [`MAX_TRACE_ROWS`].
        count: u32,
    },
    /// The block events of one superblock that `filter` admits, in search order.
    Events {
        /// The index of the superblock in the superblock table.
        superblock: u64,
        /// The events to list.
        filter: TraceEventFilter,
        /// The first admitted event, from zero.
        first: u64,
        /// At most [`MAX_TRACE_ROWS`].
        count: u32,
    },
    /// The recorded decisions of a block that the decoder read.
    Locate {
        /// The file offset of the coded frame, as decoder block evidence names it.
        coded_offset: u64,
        /// The block, as decoder block evidence names it.
        block: BlockId,
    },
}

impl TraceQuery {
    /// Checks the row count of a list.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        match *self {
            Self::Codings { count, .. }
            | Self::Superblocks { count, .. }
            | Self::Events { count, .. } => count > 0 && count <= MAX_TRACE_ROWS,
            Self::Locate { block, .. } => block.coded.is_valid(),
        }
    }
}

/// One coding of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceCoding {
    /// The index in the frame table.
    pub index: u64,
    /// Local event index of this attempt.
    pub first_event: u64,
    /// The frame event.
    pub frame: TraceFrame,
    /// The recorded events of the coding, its frame event included.
    pub events: u64,
    /// The index of its first superblock in the superblock table.
    pub first_superblock: u64,
    /// The recorded superblock searches.
    pub superblocks: u32,
    /// The bytes of the coding in the output file. Absent for a replaced
    /// coding, and when the packet that the trace names is not in the file.
    pub bytes: Option<FileRange>,
}

/// One superblock search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSuperblockRow {
    /// The index in the superblock table.
    pub index: u64,
    /// The index of its coding in the frame table.
    pub coding: u64,
    /// The superblock event: quantizer, multiplier and segment.
    pub search: TraceSuperblock,
    /// The block events of the superblock, its superblock event excluded.
    pub events: u32,
}

/// One block event with its place in the trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceEventRow {
    /// The index in the event records of the sidecar.
    pub index: u64,
    /// The event.
    pub event: TraceEvent,
}

/// What the trace has for a block that the decoder read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceLocation {
    /// The file offset of the coded frame that was asked for.
    pub coded_offset: u64,
    /// The block that was asked for.
    pub block: BlockId,
    /// The committed coding whose bytes hold the coded frame.
    pub coding: Option<TraceCoding>,
    /// The superblock search of that coding that holds the block.
    pub superblock: Option<TraceSuperblockRow>,
    /// The event index of the committed node with exactly this identity.
    pub committed: Option<u64>,
    /// The partition and mode trials of exactly this node.
    pub trials: u64,
}

/// The answer to one [`TraceQuery`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "list", rename_all = "snake_case")]
pub enum TracePage {
    /// Answers [`TraceQuery::Codings`].
    Codings {
        /// The index of the first row.
        first: u64,
        /// The codings in the trace.
        total: u64,
        /// The rows.
        rows: Vec<TraceCoding>,
    },
    /// Answers [`TraceQuery::Superblocks`].
    Superblocks {
        /// The coding.
        coding: u64,
        /// The position of the first row in the coding.
        first: u64,
        /// The superblock searches of the coding.
        total: u64,
        /// The rows.
        rows: Vec<TraceSuperblockRow>,
    },
    /// Answers [`TraceQuery::Events`].
    Events {
        /// The superblock.
        superblock: u64,
        /// The filter of the query.
        filter: TraceEventFilter,
        /// The position of the first row among the admitted events.
        first: u64,
        /// The admitted events of the superblock.
        total: u64,
        /// The rows.
        rows: Vec<TraceEventRow>,
    },
    /// Answers [`TraceQuery::Locate`].
    Located(Box<TraceLocation>),
}

/// Whether the rectangle `superblock` holds the first sample of `block`.
#[must_use]
pub const fn holds(superblock: BlockRect, block: BlockRect) -> bool {
    superblock.x <= block.x
        && superblock.y <= block.y
        && block.x - superblock.x < superblock.width
        && block.y - superblock.y < superblock.height
}

#[cfg(test)]
mod tests {
    use super::super::record::{
        TraceBlend, TraceCandidate, TraceCompound, TraceCompoundMode, TraceCost, TraceFilter,
        TraceFrameOutcome, TraceFrameType, TraceModeOutcome, TraceModeTrial, TracePartition,
        TracePartitionOutcome, TracePartitionTrial, TracePrediction, TraceStage, TraceTxPartition,
    };
    use super::*;
    use crate::blocks::{BlockTree, BlockVector};
    use crate::protocol::{Envelope, Event, MAX_MESSAGE_BYTES};

    fn block(x: u32) -> BlockId {
        BlockId {
            tile: u32::MAX,
            tree: BlockTree::Chroma,
            coded: BlockRect {
                x,
                y: u32::MAX - 128,
                width: 128,
                height: 128,
            },
        }
    }

    fn widest() -> TraceEvent {
        let vector = BlockVector {
            row: i32::MIN,
            col: i32::MIN,
        };
        TraceEvent::Mode(TraceModeTrial {
            block: block(u32::MAX - 128),
            candidate: TraceCandidate {
                prediction: TracePrediction::Compound(TraceCompound {
                    references: [255, 255],
                    mode: TraceCompoundMode::JointNew,
                    drl: [255, 255],
                    vectors: [vector, vector],
                    jmvd_scale_mode: 255,
                    amvd: true,
                    filter: TraceFilter::EightTapSmooth,
                    optflow: true,
                    refinemv: true,
                    local_warp: true,
                    blend: TraceBlend::DiffWeighted { inverse: true },
                }),
                tx_partition: TraceTxPartition::Horz5,
                lossless_tx_size: true,
            },
            planes: [true; 3],
            stage: TraceStage::Deadzone,
            cost: TraceCost {
                rate: u64::MAX,
                distortion: u64::MAX,
                cost: u128::MAX,
            },
            outcome: Some(TraceModeOutcome::Advanced),
        })
    }

    #[test]
    fn the_largest_answer_fits_a_control_message() -> Result<(), Box<dyn std::error::Error>> {
        let rows = (0..u64::from(MAX_TRACE_ROWS))
            .map(|index| TraceEventRow {
                index: u64::MAX - index,
                event: widest(),
            })
            .collect();
        let page = TracePage::Events {
            superblock: u64::MAX,
            filter: TraceEventFilter {
                block: Some(block(u32::MAX - 128)),
                ..TraceEventFilter::default()
            },
            first: u64::MAX,
            total: u64::MAX,
            rows,
        };
        let frame = TraceFrame {
            coding_index: u64::MAX,
            display_index: u64::MAX,
            planned_type: TraceFrameType::Inter,
            layer: u8::MAX,
            complexity: u64::MAX,
            min_complexity: u64::MAX,
            qindex_offset: i16::MIN,
            bit_depth: 10,
            pts: u64::MAX,
            attempt: u32::MAX,
            qindex: u32::MAX,
            bits: u64::MAX,
            buffer_room_bits: Some(u64::MAX),
            outcome: TraceFrameOutcome::Committed {
                frame_type: TraceFrameType::Inter,
                packet: u64::MAX,
                offset: u64::MAX,
                tip_output: true,
            },
        };
        let codings = TracePage::Codings {
            first: u64::MAX,
            total: u64::MAX,
            rows: (0..MAX_TRACE_ROWS)
                .map(|_| TraceCoding {
                    first_event: u64::MAX,
                    index: u64::MAX,
                    frame,
                    events: u64::MAX,
                    first_superblock: u64::MAX,
                    superblocks: u32::MAX,
                    bytes: Some(FileRange {
                        offset: u64::MAX,
                        len: u64::MAX,
                    }),
                })
                .collect(),
        };
        check_matches(frame)?;
        for page in [page, codings] {
            let envelope = Envelope::new(
                u64::MAX,
                Event::TracePage {
                    page: Box::new(page),
                },
            );
            let bytes = serde_json::to_vec(&envelope)?.len();
            assert!(bytes < MAX_MESSAGE_BYTES as usize, "{bytes}");
        }
        Ok(())
    }

    fn check_matches(frame: TraceFrame) -> Result<(), Box<dyn std::error::Error>> {
        use crate::trace::pair::{
            Correspondence, MAX_MATCHES, Match, MatchPage, PairId, PairQuery, Read, Side,
        };
        let coding = TraceCoding {
            first_event: u64::MAX,
            index: u64::MAX,
            frame,
            events: u64::MAX,
            first_superblock: u64::MAX,
            superblocks: u32::MAX,
            bytes: Some(FileRange {
                offset: u64::MAX,
                len: u64::MAX,
            }),
        };
        let row = TraceEventRow {
            index: u64::MAX,
            event: widest(),
        };
        let page = MatchPage {
            query: PairQuery {
                id: PairId {
                    a: [255; 32],
                    b: [255; 32],
                },
                side: Side::A,
                read: Read::Match {
                    event: u64::MAX,
                    first: u64::MAX,
                    count: MAX_MATCHES,
                },
            },
            selected: row,
            allocation: Some(crate::trace::difference::Allocation::between(
                &frame, &frame,
            )),
            incompatible_modes: u64::MAX,
            psy_rd: [Some(200); 2],
            coding,
            other: Some(coding),
            correspondence: Correspondence::Matched,
            total: u64::MAX,
            matches: vec![
                Match {
                    row,
                    overlap: Some(block(u32::MAX - 128).coded),
                    leaves: [Some(row); 2],
                    difference: {
                        use crate::trace::difference::{Change, Costs, Difference, Status};
                        let delta = Change::Decrease(u128::MAX);
                        Difference {
                            choice_changed: Some(false),
                            status: [Status::NotTried; 2],
                            qindex: Some(delta),
                            lambda_q16: Some(delta),
                            costs: Costs::Comparable {
                                rate: delta,
                                distortion: delta,
                                total: delta,
                            },
                        }
                    }
                };
                MAX_MATCHES as usize
            ],
        };
        let envelope = Envelope::new(
            u64::MAX,
            Event::TraceMatches {
                page: Box::new(page),
            },
        );
        let encoded = serde_json::to_vec(&envelope)?;
        assert!(encoded.len() < MAX_MESSAGE_BYTES as usize);
        Ok(())
    }

    #[test]
    fn a_filter_selects_kinds_and_one_exact_node() {
        let trial = |at: BlockId| {
            TraceEvent::Partition(TracePartitionTrial {
                block: at,
                partition: TracePartition::Split,
                cost: None,
                outcome: TracePartitionOutcome::PrunedEarlyExit,
            })
        };
        let all = TraceEventFilter::default();
        assert!(all.admits(&trial(block(0))));
        assert!(all.admits(&widest()));
        let only = TraceEventFilter {
            block: Some(block(0)),
            ..all
        };
        assert!(only.admits(&trial(block(0))));
        assert!(!only.admits(&trial(block(128))));
        // Another tree is another node.
        let mut other = block(0);
        other.tree = BlockTree::Luma;
        assert!(!only.admits(&trial(other)));
        let none = TraceEventFilter {
            partition_trials: false,
            ..all
        };
        assert!(!none.admits(&trial(block(0))));
    }

    #[test]
    fn a_superblock_holds_a_block_by_its_first_sample() {
        let sb = BlockRect {
            x: 64,
            y: 0,
            width: 64,
            height: 64,
        };
        let inside = BlockRect {
            x: 120,
            y: 60,
            width: 8,
            height: 4,
        };
        assert!(holds(sb, inside));
        assert!(!holds(sb, BlockRect { x: 128, ..inside }));
        assert!(!holds(sb, BlockRect { x: 0, ..inside }));
        assert!(FileRange { offset: 10, len: 2 }.contains(11));
        assert!(!FileRange { offset: 10, len: 2 }.contains(12));
        assert!(!FileRange { offset: 10, len: 0 }.contains(10));
    }
}
