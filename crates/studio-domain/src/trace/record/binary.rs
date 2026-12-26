// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The byte form of each record. A writer puts the fields of a value in the
//! order of its type. A reader takes them in the same order and refuses a
//! byte that has no meaning in its place.

use super::{
    EVENT_BYTES, FRAME_ENTRY_BYTES, FrameEntry, InvalidRecord, SUPERBLOCK_ENTRY_BYTES,
    SuperblockEntry, TraceBawp, TraceBlend, TraceCandidate, TraceChroma, TraceCommitted,
    TraceCommittedData, TraceCompound, TraceCompoundMode, TraceCost, TraceDip, TraceEvent,
    TraceFilter, TraceFrame, TraceFrameOutcome, TraceFrameType, TraceInterIntra, TraceInterMode,
    TraceIntra, TraceIntraMode, TraceModeOutcome, TraceModeTrial, TracePartition,
    TracePartitionOutcome, TracePartitionTrial, TracePrediction, TraceSingle, TraceStage,
    TraceSuperblock, TraceTxPartition, TraceWarp, TraceWarpModel,
};
use crate::blocks::{BlockId, BlockRect, BlockTree, BlockVector};

pub(super) struct Put {
    bytes: [u8; EVENT_BYTES],
    at: usize,
    valid: bool,
}

impl Put {
    const fn new() -> Self {
        Self {
            bytes: [0; EVENT_BYTES],
            at: 0,
            valid: true,
        }
    }

    fn bytes(&mut self, value: &[u8]) {
        match self.bytes.get_mut(self.at..self.at + value.len()) {
            Some(slot) => slot.copy_from_slice(value),
            None => self.valid = false,
        }
        self.at += value.len();
    }

    pub(super) fn u8(&mut self, value: Option<u8>) {
        self.valid &= value.is_some();
        self.bytes(&[value.unwrap_or_default()]);
    }

    fn flag(&mut self, value: bool) {
        self.bytes(&[u8::from(value)]);
    }

    fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    /// Writes the flag and the value. An absent value is written as `zero`.
    fn option<T>(&mut self, value: Option<T>, zero: T, put: impl FnOnce(&mut Self, T)) {
        self.flag(value.is_some());
        put(self, value.unwrap_or(zero));
    }

    fn byte(&mut self, value: u8) {
        self.bytes(&[value]);
    }

    fn vector(&mut self, value: BlockVector) {
        self.bytes(&value.col.to_le_bytes());
        self.bytes(&value.row.to_le_bytes());
    }

    fn block(&mut self, block: BlockId) {
        self.byte(match block.tree {
            BlockTree::Shared => 0,
            BlockTree::Luma => 1,
            BlockTree::Chroma => 2,
        });
        self.u32(block.tile);
        self.rect(block.coded);
    }

    fn rect(&mut self, rect: BlockRect) {
        for value in [rect.x, rect.y, rect.width, rect.height] {
            self.u32(value);
        }
    }

    fn cost(&mut self, cost: TraceCost) {
        self.u64(cost.rate);
        self.u64(cost.distortion);
        self.bytes(&cost.cost.to_le_bytes());
    }

    fn interintra(&mut self, value: Option<TraceInterIntra>) {
        self.flag(value.is_some());
        let value = value.unwrap_or(TraceInterIntra {
            mode: 0,
            wedge: None,
        });
        self.byte(value.mode);
        self.option(value.wedge, 0, Self::byte);
    }

    fn frame_type(&mut self, value: TraceFrameType) {
        self.flag(value == TraceFrameType::Inter);
    }
}

pub(super) struct Get<'a> {
    bytes: &'a [u8],
}

impl Get<'_> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N], InvalidRecord> {
        let (head, rest) = self.bytes.split_first_chunk().ok_or(InvalidRecord)?;
        self.bytes = rest;
        Ok(*head)
    }

    pub(super) fn u8(&mut self) -> Result<u8, InvalidRecord> {
        self.array().map(|[value]| value)
    }

    fn flag(&mut self) -> Result<bool, InvalidRecord> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(InvalidRecord),
        }
    }

    fn i8(&mut self) -> Result<i8, InvalidRecord> {
        self.array().map(i8::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32, InvalidRecord> {
        self.array().map(u32::from_le_bytes)
    }

    fn i32(&mut self) -> Result<i32, InvalidRecord> {
        self.array().map(i32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, InvalidRecord> {
        self.array().map(u64::from_le_bytes)
    }

    /// Reads the flag and the value. An absent value is `zero`.
    fn option<T: PartialEq>(
        &mut self,
        zero: &T,
        get: impl FnOnce(&mut Self) -> Result<T, InvalidRecord>,
    ) -> Result<Option<T>, InvalidRecord> {
        let present = self.flag()?;
        let value = get(self)?;
        match (present, value == *zero) {
            (true, _) => Ok(Some(value)),
            (false, true) => Ok(None),
            (false, false) => Err(InvalidRecord),
        }
    }

    fn vector(&mut self) -> Result<BlockVector, InvalidRecord> {
        Ok(BlockVector {
            col: self.i32()?,
            row: self.i32()?,
        })
    }

    fn block(&mut self) -> Result<BlockId, InvalidRecord> {
        let tree = match self.u8()? {
            0 => BlockTree::Shared,
            1 => BlockTree::Luma,
            2 => BlockTree::Chroma,
            _ => return Err(InvalidRecord),
        };
        let tile = self.u32()?;
        Ok(BlockId {
            tile,
            tree,
            coded: self.rect()?,
        })
    }

    fn rect(&mut self) -> Result<BlockRect, InvalidRecord> {
        let rect = BlockRect {
            x: self.u32()?,
            y: self.u32()?,
            width: self.u32()?,
            height: self.u32()?,
        };
        rect.is_valid().then_some(rect).ok_or(InvalidRecord)
    }

    fn cost(&mut self) -> Result<TraceCost, InvalidRecord> {
        Ok(TraceCost {
            rate: self.u64()?,
            distortion: self.u64()?,
            cost: self.array().map(u128::from_le_bytes)?,
        })
    }

    fn interintra(&mut self) -> Result<Option<TraceInterIntra>, InvalidRecord> {
        let present = self.flag()?;
        let value = TraceInterIntra {
            mode: self.u8()?,
            wedge: self.option(&0, Self::u8)?,
        };
        match (present, value.mode == 0 && value.wedge.is_none()) {
            (true, _) => Ok(Some(value)),
            (false, true) => Ok(None),
            (false, false) => Err(InvalidRecord),
        }
    }

    fn frame_type(&mut self) -> Result<TraceFrameType, InvalidRecord> {
        Ok(if self.flag()? {
            TraceFrameType::Inter
        } else {
            TraceFrameType::Key
        })
    }

    /// The rest of a record is zero.
    fn end(self) -> Result<(), InvalidRecord> {
        self.bytes
            .iter()
            .all(|byte| *byte == 0)
            .then_some(())
            .ok_or(InvalidRecord)
    }
}

const NO_VECTOR: BlockVector = BlockVector { col: 0, row: 0 };
const NO_COST: TraceCost = TraceCost {
    rate: 0,
    distortion: 0,
    cost: 0,
};

impl TraceIntra {
    fn put(&self, put: &mut Put) {
        self.y_mode.put(put);
        put.bytes(&self.angle_delta.to_le_bytes());
        match self.chroma {
            TraceChroma::Mode { mode } => {
                put.byte(0);
                mode.put(put);
                put.byte(0);
            }
            TraceChroma::Cfl { alpha_u, alpha_v } => {
                put.byte(1);
                put.bytes(&alpha_u.to_le_bytes());
                put.bytes(&alpha_v.to_le_bytes());
            }
            TraceChroma::CflDerived => put.bytes(&[2, 0, 0]),
            TraceChroma::Mhccp { direction } => put.bytes(&[3, direction, 0]),
        }
        put.byte(self.mrl_index);
        put.flag(self.mrl_secondary);
        put.flag(self.fsc);
        put.flag(self.dip.is_some());
        let dip = self.dip.unwrap_or(TraceDip {
            mode: 0,
            transpose: false,
        });
        put.byte(dip.mode);
        put.flag(dip.transpose);
        put.option(self.palette_colors, 0, Put::byte);
        put.flag(self.dpcm_y);
        put.flag(self.dpcm_uv);
    }

    fn get(get: &mut Get<'_>) -> Result<Self, InvalidRecord> {
        let y_mode = TraceIntraMode::get(get)?;
        let angle_delta = get.i8()?;
        let chroma = match (get.u8()?, get.array::<2>()?) {
            (0, [mode, 0]) => TraceChroma::Mode {
                mode: TraceIntraMode::get(&mut Get { bytes: &[mode] })?,
            },
            (1, [alpha_u, alpha_v]) => TraceChroma::Cfl {
                alpha_u: i8::from_le_bytes([alpha_u]),
                alpha_v: i8::from_le_bytes([alpha_v]),
            },
            (2, [0, 0]) => TraceChroma::CflDerived,
            (3, [direction, 0]) => TraceChroma::Mhccp { direction },
            _ => return Err(InvalidRecord),
        };
        let mrl_index = get.u8()?;
        let mrl_secondary = get.flag()?;
        let fsc = get.flag()?;
        let dip = match (get.flag()?, get.u8()?, get.flag()?) {
            (true, mode, transpose) => Some(TraceDip { mode, transpose }),
            (false, 0, false) => None,
            _ => return Err(InvalidRecord),
        };
        Ok(Self {
            y_mode,
            angle_delta,
            chroma,
            mrl_index,
            mrl_secondary,
            fsc,
            dip,
            palette_colors: get.option(&0, Get::u8)?,
            dpcm_y: get.flag()?,
            dpcm_uv: get.flag()?,
        })
    }
}

impl TraceSingle {
    fn put(&self, put: &mut Put) {
        put.byte(self.reference);
        self.mode.put(put);
        put.byte(self.drl);
        put.vector(self.vector);
        self.filter.put(put);
        put.option(self.precision, 0, Put::byte);
        put.flag(self.amvd);
        put.interintra(self.interintra);
        put.flag(self.bawp.is_some());
        let bawp = self.bawp.unwrap_or(TraceBawp {
            explicit_scale: None,
            chroma: false,
        });
        put.option(bawp.explicit_scale, false, Put::flag);
        put.flag(bawp.chroma);
    }

    fn get(get: &mut Get<'_>) -> Result<Self, InvalidRecord> {
        Ok(Self {
            reference: get.u8()?,
            mode: TraceInterMode::get(get)?,
            drl: get.u8()?,
            vector: get.vector()?,
            filter: TraceFilter::get(get)?,
            precision: get.option(&0, Get::u8)?,
            amvd: get.flag()?,
            interintra: get.interintra()?,
            bawp: match (get.flag()?, get.option(&false, Get::flag)?, get.flag()?) {
                (true, explicit_scale, chroma) => Some(TraceBawp {
                    explicit_scale,
                    chroma,
                }),
                (false, None, false) => None,
                _ => return Err(InvalidRecord),
            },
        })
    }
}

impl TraceCompound {
    fn put(&self, put: &mut Put) {
        put.bytes(&self.references);
        self.mode.put(put);
        put.bytes(&self.drl);
        for vector in self.vectors {
            put.vector(vector);
        }
        put.byte(self.jmvd_scale_mode);
        put.flag(self.amvd);
        self.filter.put(put);
        put.flag(self.optflow);
        put.flag(self.refinemv);
        put.flag(self.local_warp);
        match self.blend {
            TraceBlend::Average { cwp } => put.bytes(&[0, cwp, 0]),
            TraceBlend::Wedge { index, sign } => put.bytes(&[1, index, u8::from(sign)]),
            TraceBlend::DiffWeighted { inverse } => put.bytes(&[2, 0, u8::from(inverse)]),
        }
    }

    fn get(get: &mut Get<'_>) -> Result<Self, InvalidRecord> {
        Ok(Self {
            references: get.array()?,
            mode: TraceCompoundMode::get(get)?,
            drl: get.array()?,
            vectors: [get.vector()?, get.vector()?],
            jmvd_scale_mode: get.u8()?,
            amvd: get.flag()?,
            filter: TraceFilter::get(get)?,
            optflow: get.flag()?,
            refinemv: get.flag()?,
            local_warp: get.flag()?,
            blend: match get.array()? {
                [0, cwp, 0] => TraceBlend::Average { cwp },
                [1, index, sign @ 0..=1] => TraceBlend::Wedge {
                    index,
                    sign: sign == 1,
                },
                [2, 0, inverse @ 0..=1] => TraceBlend::DiffWeighted {
                    inverse: inverse == 1,
                },
                _ => return Err(InvalidRecord),
            },
        })
    }
}

impl TraceWarp {
    fn put(&self, put: &mut Put) {
        put.byte(self.reference);
        let (tag, high_precision, values) = match self.model {
            TraceWarpModel::Candidate => (0, false, [0; 4]),
            TraceWarpModel::Local => (1, false, [0; 4]),
            TraceWarpModel::Extend => (2, false, [0; 4]),
            TraceWarpModel::Delta {
                high_precision,
                values,
            } => (3, high_precision, values),
        };
        put.byte(tag);
        put.flag(high_precision);
        for value in values {
            put.bytes(&value.to_le_bytes());
        }
        put.byte(self.warp_idx);
        put.byte(self.drl);
        put.option(self.vector, NO_VECTOR, Put::vector);
        put.option(self.precision, 0, Put::byte);
        put.interintra(self.interintra);
    }

    fn get(get: &mut Get<'_>) -> Result<Self, InvalidRecord> {
        let reference = get.u8()?;
        let tag = get.u8()?;
        let high_precision = get.flag()?;
        let values = [get.i32()?, get.i32()?, get.i32()?, get.i32()?];
        let model = match (tag, high_precision, values) {
            (0, false, [0, 0, 0, 0]) => TraceWarpModel::Candidate,
            (1, false, [0, 0, 0, 0]) => TraceWarpModel::Local,
            (2, false, [0, 0, 0, 0]) => TraceWarpModel::Extend,
            (3, _, _) => TraceWarpModel::Delta {
                high_precision,
                values,
            },
            _ => return Err(InvalidRecord),
        };
        Ok(Self {
            reference,
            model,
            warp_idx: get.u8()?,
            drl: get.u8()?,
            vector: get.option(&NO_VECTOR, Get::vector)?,
            precision: get.option(&0, Get::u8)?,
            interintra: get.interintra()?,
        })
    }
}

impl TraceCandidate {
    fn put(&self, put: &mut Put) {
        self.tx_partition.put(put);
        put.flag(self.lossless_tx_size);
        match self.prediction {
            TracePrediction::Intra(intra) => {
                put.byte(0);
                intra.put(put);
            }
            TracePrediction::IntraBlockCopy { vector, drl, morph } => {
                put.byte(1);
                put.vector(vector);
                put.byte(drl);
                put.flag(morph);
            }
            TracePrediction::Single(single) => {
                put.byte(2);
                single.put(put);
            }
            TracePrediction::Compound(compound) => {
                put.byte(3);
                compound.put(put);
            }
            TracePrediction::Warp(warp) => {
                put.byte(4);
                warp.put(put);
            }
            TracePrediction::SkipMode { drl } => {
                put.byte(5);
                put.byte(drl);
            }
        }
    }

    fn get(get: &mut Get<'_>) -> Result<Self, InvalidRecord> {
        let tx_partition = TraceTxPartition::get(get)?;
        let lossless_tx_size = get.flag()?;
        let prediction = match get.u8()? {
            0 => TracePrediction::Intra(TraceIntra::get(get)?),
            1 => TracePrediction::IntraBlockCopy {
                vector: get.vector()?,
                drl: get.u8()?,
                morph: get.flag()?,
            },
            2 => TracePrediction::Single(TraceSingle::get(get)?),
            3 => TracePrediction::Compound(TraceCompound::get(get)?),
            4 => TracePrediction::Warp(TraceWarp::get(get)?),
            5 => TracePrediction::SkipMode { drl: get.u8()? },
            _ => return Err(InvalidRecord),
        };
        Ok(Self {
            prediction,
            tx_partition,
            lossless_tx_size,
        })
    }
}

impl TraceEvent {
    /// The block of a block event.
    #[must_use]
    pub const fn block(&self) -> Option<BlockId> {
        match self {
            Self::Frame(_) => None,
            Self::Superblock(event) => Some(event.block),
            Self::Partition(event) => Some(event.block),
            Self::Mode(event) => Some(event.block),
            Self::Committed(event) => Some(event.block),
        }
    }

    /// The record of the event.
    ///
    /// # Errors
    /// [`InvalidRecord`] when a value has no code. This is a defect.
    pub fn encode(&self) -> Result<[u8; EVENT_BYTES], InvalidRecord> {
        let mut put = Put::new();
        match self {
            Self::Frame(frame) => {
                put.byte(1);
                put.u64(frame.coding_index);
                put.u64(frame.display_index);
                put.frame_type(frame.planned_type);
                put.byte(frame.layer);
                put.u64(frame.complexity);
                put.u64(frame.min_complexity);
                put.bytes(&frame.qindex_offset.to_le_bytes());
                put.byte(frame.bit_depth);
                put.u64(frame.pts);
                put.u32(frame.attempt);
                put.u32(frame.qindex);
                put.u64(frame.bits);
                put.option(frame.buffer_room_bits, 0, Put::u64);
                match frame.outcome {
                    TraceFrameOutcome::Recoded => put.byte(0),
                    TraceFrameOutcome::Committed {
                        frame_type,
                        packet,
                        offset,
                        tip_output,
                    } => {
                        put.byte(1);
                        put.frame_type(frame_type);
                        put.u64(packet);
                        put.u64(offset);
                        put.flag(tip_output);
                    }
                }
            }
            Self::Superblock(superblock) => {
                put.byte(2);
                put.block(superblock.block);
                put.u32(superblock.qindex);
                put.u64(superblock.lambda_q16);
                put.option(superblock.segment, 0, Put::byte);
            }
            Self::Partition(trial) => {
                put.byte(3);
                put.block(trial.block);
                trial.partition.put(&mut put);
                put.option(trial.cost, NO_COST, Put::cost);
                put.u8(TracePartitionOutcome::ALL
                    .iter()
                    .position(|outcome| *outcome == trial.outcome)
                    .and_then(|at| u8::try_from(at).ok()));
            }
            Self::Mode(trial) => {
                put.byte(4);
                put.block(trial.block);
                for plane in trial.planes {
                    put.flag(plane);
                }
                put.u8(TraceStage::ALL
                    .iter()
                    .position(|stage| *stage == trial.stage)
                    .and_then(|at| u8::try_from(at).ok()));
                put.cost(trial.cost);
                // Zero is a trial without a recorded outcome.
                put.u8(trial.outcome.map_or(Some(0), |outcome| {
                    TraceModeOutcome::ALL
                        .iter()
                        .position(|value| *value == outcome)
                        .and_then(|at| u8::try_from(at + 1).ok())
                }));
                trial.candidate.put(&mut put);
            }
            Self::Committed(node) => {
                put.byte(5);
                put.block(node.block);
                match node.data {
                    TraceCommittedData::Partition(partition) => {
                        put.byte(0);
                        partition.put(&mut put);
                    }
                    TraceCommittedData::Block(candidate) => {
                        put.byte(1);
                        candidate.put(&mut put);
                    }
                }
            }
        }
        put.valid.then_some(put.bytes).ok_or(InvalidRecord)
    }

    /// Reads one record.
    ///
    /// # Errors
    /// [`InvalidRecord`] when a byte has no meaning in its place.
    pub fn decode(bytes: &[u8; EVENT_BYTES]) -> Result<Self, InvalidRecord> {
        let mut get = Get { bytes };
        let event = match get.u8()? {
            1 => Self::Frame(TraceFrame {
                coding_index: get.u64()?,
                display_index: get.u64()?,
                planned_type: get.frame_type()?,
                layer: get.u8()?,
                complexity: get.u64()?,
                min_complexity: get.u64()?,
                qindex_offset: get.array().map(i16::from_le_bytes)?,
                bit_depth: get.u8()?,
                pts: get.u64()?,
                attempt: get.u32()?,
                qindex: get.u32()?,
                bits: get.u64()?,
                buffer_room_bits: get.option(&0, Get::u64)?,
                outcome: match get.u8()? {
                    0 => TraceFrameOutcome::Recoded,
                    1 => TraceFrameOutcome::Committed {
                        frame_type: get.frame_type()?,
                        packet: get.u64()?,
                        offset: get.u64()?,
                        tip_output: get.flag()?,
                    },
                    _ => return Err(InvalidRecord),
                },
            }),
            2 => Self::Superblock(TraceSuperblock {
                block: get.block()?,
                qindex: get.u32()?,
                lambda_q16: get.u64()?,
                segment: get.option(&0, Get::u8)?,
            }),
            3 => Self::Partition(TracePartitionTrial {
                block: get.block()?,
                partition: TracePartition::get(&mut get)?,
                cost: get.option(&NO_COST, Get::cost)?,
                outcome: *TracePartitionOutcome::ALL
                    .get(usize::from(get.u8()?))
                    .ok_or(InvalidRecord)?,
            }),
            4 => {
                let block = get.block()?;
                let planes = [get.flag()?, get.flag()?, get.flag()?];
                let stage = *TraceStage::ALL
                    .get(usize::from(get.u8()?))
                    .ok_or(InvalidRecord)?;
                let cost = get.cost()?;
                let outcome = match get.u8()? {
                    0 => None,
                    code => Some(
                        *TraceModeOutcome::ALL
                            .get(usize::from(code - 1))
                            .ok_or(InvalidRecord)?,
                    ),
                };
                Self::Mode(TraceModeTrial {
                    block,
                    candidate: TraceCandidate::get(&mut get)?,
                    planes,
                    stage,
                    cost,
                    outcome,
                })
            }
            5 => Self::Committed(TraceCommitted {
                block: get.block()?,
                data: match get.u8()? {
                    0 => TraceCommittedData::Partition(TracePartition::get(&mut get)?),
                    1 => TraceCommittedData::Block(TraceCandidate::get(&mut get)?),
                    _ => return Err(InvalidRecord),
                },
            }),
            _ => return Err(InvalidRecord),
        };
        get.end()?;
        Ok(event)
    }
}

impl FrameEntry {
    /// The table entry.
    #[must_use]
    pub fn encode(&self) -> [u8; FRAME_ENTRY_BYTES] {
        let mut bytes = [0; FRAME_ENTRY_BYTES];
        let fields = [
            self.display_index,
            self.coding_index,
            self.first_event,
            self.events,
            self.first_superblock,
            u64::from(self.superblocks) | u64::from(self.attempt) << 32,
            u64::from(self.committed),
        ];
        for (slot, field) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(fields) {
            slot.copy_from_slice(&field.to_le_bytes());
        }
        bytes
    }

    /// Reads one table entry.
    ///
    /// # Errors
    /// [`InvalidRecord`] when a byte has no meaning in its place.
    pub fn decode(bytes: &[u8; FRAME_ENTRY_BYTES]) -> Result<Self, InvalidRecord> {
        let mut get = Get { bytes };
        Ok(Self {
            display_index: get.u64()?,
            coding_index: get.u64()?,
            first_event: get.u64()?,
            events: get.u64()?,
            first_superblock: get.u64()?,
            superblocks: get.u32()?,
            attempt: get.u32()?,
            committed: match get.u64()? {
                0 => false,
                1 => true,
                _ => return Err(InvalidRecord),
            },
        })
    }
}

impl SuperblockEntry {
    /// The table entry.
    #[must_use]
    pub fn encode(&self) -> [u8; SUPERBLOCK_ENTRY_BYTES] {
        let mut bytes = [0; SUPERBLOCK_ENTRY_BYTES];
        bytes[..8].copy_from_slice(&self.first_event.to_le_bytes());
        let fields = [
            self.events,
            self.tile,
            self.coded.x,
            self.coded.y,
            self.coded.width,
            self.coded.height,
        ];
        for (slot, field) in bytes[8..].as_chunks_mut::<4>().0.iter_mut().zip(fields) {
            slot.copy_from_slice(&field.to_le_bytes());
        }
        bytes
    }

    /// Reads one table entry.
    ///
    /// # Errors
    /// [`InvalidRecord`] when a byte has no meaning in its place.
    pub fn decode(bytes: &[u8; SUPERBLOCK_ENTRY_BYTES]) -> Result<Self, InvalidRecord> {
        let mut get = Get { bytes };
        Ok(Self {
            first_event: get.u64()?,
            events: get.u32()?,
            tile: get.u32()?,
            coded: get.rect()?,
        })
    }
}
