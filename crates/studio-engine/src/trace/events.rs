// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The values of the codec's decision events as sidecar values.
//!
//! Each function copies what the encoder recorded. `None` means that the
//! codec returned a value that this build has no name for. The caller then
//! writes no sidecar.

use splot_decode::encoder_syntax::{
    BlockEvidenceId, ChromaMode, CompoundMode, CompoundType, InterIntra, InterMode,
    InterPrediction, IntraMode, MotionVector, Partition, TxPartition, WarpModel,
};
use splot_encode::FrameType;
use splot_encode::trace::{
    CommittedData, DecisionEvent, FrameOutcome, LeafCandidate, LeafPrediction, ModeOutcome,
    ModeStage, PartitionOutcome, PartitionPruning, TrialCost,
};
use splot_recon::InterpolationFilter;
use studio_domain::blocks::{BlockId, BlockVector};
use studio_domain::trace::record::{
    TraceBawp, TraceBlend, TraceCandidate, TraceChroma, TraceCommitted, TraceCommittedData,
    TraceCompound, TraceCompoundMode, TraceCost, TraceDip, TraceEvent, TraceFilter, TraceFrame,
    TraceFrameOutcome, TraceFrameType, TraceInterIntra, TraceInterMode, TraceIntra, TraceIntraMode,
    TraceModeOutcome, TraceModeTrial, TracePartition, TracePartitionOutcome, TracePartitionTrial,
    TracePrediction, TraceSingle, TraceStage, TraceSuperblock, TraceTxPartition, TraceWarp,
    TraceWarpModel,
};

use crate::inspect::blocks::block_id;

pub(super) fn event(event: &DecisionEvent) -> Option<TraceEvent> {
    Some(match *event {
        DecisionEvent::Frame(attempt) => TraceEvent::Frame(TraceFrame {
            coding_index: attempt.plan.frame_index,
            display_index: attempt.plan.display_index,
            planned_type: frame_type(attempt.plan.frame_type)?,
            layer: attempt.plan.layer,
            complexity: attempt.plan.complexity,
            min_complexity: attempt.plan.min_complexity,
            qindex_offset: attempt.plan.qindex_offset,
            bit_depth: attempt.plan.bit_depth.bits(),
            pts: attempt.pts,
            attempt: attempt.attempt,
            qindex: attempt.qindex,
            bits: attempt.bits,
            buffer_room_bits: attempt.buffer_room_bits,
            outcome: match attempt.outcome {
                FrameOutcome::Recoded => TraceFrameOutcome::Recoded,
                FrameOutcome::Committed(committed) => TraceFrameOutcome::Committed {
                    frame_type: frame_type(committed.frame_type)?,
                    packet: committed.packet,
                    offset: u64::try_from(committed.offset).ok()?,
                    tip_output: committed.tip_output,
                },
                _ => return None,
            },
        }),
        DecisionEvent::Superblock(search) => TraceEvent::Superblock(TraceSuperblock {
            block: block(search.block)?,
            qindex: search.qindex,
            lambda_q16: search.lambda_q16,
            segment: search.segment,
        }),
        DecisionEvent::Partition(trial) => TraceEvent::Partition(TracePartitionTrial {
            block: block(trial.block)?,
            partition: partition(trial.partition),
            cost: trial.cost.map(cost),
            outcome: match trial.outcome {
                PartitionOutcome::Selected => TracePartitionOutcome::Selected,
                PartitionOutcome::Rejected => TracePartitionOutcome::Rejected,
                PartitionOutcome::OverBound => TracePartitionOutcome::OverBound,
                PartitionOutcome::Replayed => TracePartitionOutcome::Replayed,
                PartitionOutcome::Pruned(PartitionPruning::ExtendedMargin) => {
                    TracePartitionOutcome::PrunedExtendedMargin
                }
                PartitionOutcome::Pruned(PartitionPruning::EarlyExit) => {
                    TracePartitionOutcome::PrunedEarlyExit
                }
                PartitionOutcome::Pruned(PartitionPruning::NoneBreakout) => {
                    TracePartitionOutcome::PrunedNoneBreakout
                }
                _ => return None,
            },
        }),
        DecisionEvent::Mode(trial) => TraceEvent::Mode(TraceModeTrial {
            block: block(trial.block)?,
            candidate: candidate(trial.candidate)?,
            planes: trial.planes,
            stage: match trial.stage {
                ModeStage::Deadzone => TraceStage::Deadzone,
                ModeStage::Full => TraceStage::Full,
                ModeStage::Estimated => TraceStage::Estimated,
                _ => return None,
            },
            cost: cost(trial.cost),
            outcome: match trial.outcome {
                None => None,
                Some(ModeOutcome::Selected) => Some(TraceModeOutcome::Selected),
                Some(ModeOutcome::Rejected) => Some(TraceModeOutcome::Rejected),
                Some(ModeOutcome::Advanced) => Some(TraceModeOutcome::Advanced),
                Some(ModeOutcome::Pruned) => Some(TraceModeOutcome::Pruned),
                Some(_) => return None,
            },
        }),
        DecisionEvent::Committed(node) => TraceEvent::Committed(TraceCommitted {
            block: block(node.block)?,
            data: match node.data {
                CommittedData::Partition(shape) => TraceCommittedData::Partition(partition(shape)),
                CommittedData::Block(leaf) => TraceCommittedData::Block(candidate(leaf)?),
                _ => return None,
            },
        }),
        _ => return None,
    })
}

fn block(id: BlockEvidenceId) -> Option<BlockId> {
    block_id(id).ok()
}

const fn frame_type(frame_type: FrameType) -> Option<TraceFrameType> {
    match frame_type {
        FrameType::Key => Some(TraceFrameType::Key),
        FrameType::Inter => Some(TraceFrameType::Inter),
        _ => None,
    }
}

const fn cost(cost: TrialCost) -> TraceCost {
    TraceCost {
        rate: cost.rate,
        distortion: cost.distortion,
        cost: cost.cost,
    }
}

const fn partition(partition: Partition) -> TracePartition {
    match partition {
        Partition::None => TracePartition::None,
        Partition::Horz => TracePartition::Horz,
        Partition::Vert => TracePartition::Vert,
        Partition::Horz3 => TracePartition::Horz3,
        Partition::Vert3 => TracePartition::Vert3,
        Partition::Horz4A => TracePartition::Horz4A,
        Partition::Horz4B => TracePartition::Horz4B,
        Partition::Vert4A => TracePartition::Vert4A,
        Partition::Vert4B => TracePartition::Vert4B,
        Partition::Split => TracePartition::Split,
    }
}

const fn intra_mode(mode: IntraMode) -> TraceIntraMode {
    match mode {
        IntraMode::Dc => TraceIntraMode::Dc,
        IntraMode::Vertical => TraceIntraMode::Vertical,
        IntraMode::Horizontal => TraceIntraMode::Horizontal,
        IntraMode::D45 => TraceIntraMode::D45,
        IntraMode::D135 => TraceIntraMode::D135,
        IntraMode::D113 => TraceIntraMode::D113,
        IntraMode::D157 => TraceIntraMode::D157,
        IntraMode::D203 => TraceIntraMode::D203,
        IntraMode::D67 => TraceIntraMode::D67,
        IntraMode::Smooth => TraceIntraMode::Smooth,
        IntraMode::SmoothVertical => TraceIntraMode::SmoothVertical,
        IntraMode::SmoothHorizontal => TraceIntraMode::SmoothHorizontal,
        IntraMode::Paeth => TraceIntraMode::Paeth,
    }
}

const fn filter(filter: InterpolationFilter) -> TraceFilter {
    match filter {
        InterpolationFilter::EightTap => TraceFilter::EightTap,
        InterpolationFilter::EightTapSmooth => TraceFilter::EightTapSmooth,
        InterpolationFilter::EightTapSharp => TraceFilter::EightTapSharp,
        InterpolationFilter::Bilinear => TraceFilter::Bilinear,
    }
}

const fn vector(vector: MotionVector) -> BlockVector {
    BlockVector {
        col: vector.col,
        row: vector.row,
    }
}

fn index(value: usize) -> Option<u8> {
    u8::try_from(value).ok()
}

fn interintra(value: Option<InterIntra>) -> Option<TraceInterIntra> {
    value.map(|value| TraceInterIntra {
        mode: value.mode,
        wedge: value.wedge,
    })
}

fn inter(prediction: InterPrediction) -> Option<TracePrediction> {
    Some(match prediction {
        InterPrediction::Single(modes) => TracePrediction::Single(TraceSingle {
            reference: index(modes.ref_frame)?,
            mode: match modes.mode {
                InterMode::Near => TraceInterMode::Near,
                InterMode::Global => TraceInterMode::Global,
                InterMode::New => TraceInterMode::New,
            },
            drl: index(modes.drl)?,
            vector: vector(modes.mv),
            filter: filter(modes.filter),
            precision: modes.precision,
            amvd: modes.amvd,
            interintra: interintra(modes.interintra),
            bawp: modes.bawp.map(|bawp| TraceBawp {
                explicit_scale: bawp.explicit_scale,
                chroma: bawp.chroma,
            }),
        }),
        InterPrediction::Compound(modes) => TracePrediction::Compound(TraceCompound {
            references: [index(modes.refs.0)?, index(modes.refs.1)?],
            mode: match modes.mode {
                CompoundMode::NearNear => TraceCompoundMode::NearNear,
                CompoundMode::NearNew => TraceCompoundMode::NearNew,
                CompoundMode::NewNear => TraceCompoundMode::NewNear,
                CompoundMode::GlobalGlobal => TraceCompoundMode::GlobalGlobal,
                CompoundMode::JointNew => TraceCompoundMode::JointNew,
                CompoundMode::NewNew => TraceCompoundMode::NewNew,
            },
            drl: [index(modes.drl[0])?, index(modes.drl[1])?],
            vectors: modes.mvs.map(vector),
            jmvd_scale_mode: modes.jmvd_scale_mode,
            amvd: modes.amvd,
            filter: filter(modes.filter),
            optflow: modes.optflow,
            refinemv: modes.refinemv,
            local_warp: modes.local_warp,
            blend: match modes.blend {
                CompoundType::Average { cwp } => TraceBlend::Average { cwp },
                CompoundType::Wedge { index, sign } => TraceBlend::Wedge { index, sign },
                CompoundType::DiffWeighted { inverse } => TraceBlend::DiffWeighted { inverse },
            },
        }),
        InterPrediction::Warp(modes) => TracePrediction::Warp(TraceWarp {
            reference: index(modes.ref_frame)?,
            model: match modes.model {
                WarpModel::Candidate => TraceWarpModel::Candidate,
                WarpModel::Local => TraceWarpModel::Local,
                WarpModel::Extend => TraceWarpModel::Extend,
                WarpModel::Delta {
                    high_precision,
                    values,
                } => TraceWarpModel::Delta {
                    high_precision,
                    values,
                },
            },
            warp_idx: index(modes.warp_idx)?,
            drl: index(modes.drl)?,
            vector: modes.mv.map(vector),
            precision: modes.precision,
            interintra: interintra(modes.interintra),
        }),
        InterPrediction::SkipMode { drl } => TracePrediction::SkipMode { drl: index(drl)? },
    })
}

fn candidate(leaf: LeafCandidate) -> Option<TraceCandidate> {
    let prediction = match leaf.prediction {
        LeafPrediction::Intra { modes, dpcm } => TracePrediction::Intra(TraceIntra {
            y_mode: intra_mode(modes.y_mode),
            angle_delta: modes.angle_delta,
            chroma: match modes.uv_mode {
                ChromaMode::Intra(mode) => TraceChroma::Mode {
                    mode: intra_mode(mode),
                },
                ChromaMode::Cfl { alpha_u, alpha_v } => TraceChroma::Cfl { alpha_u, alpha_v },
                ChromaMode::CflDerived => TraceChroma::CflDerived,
                ChromaMode::Mhccp { direction } => TraceChroma::Mhccp { direction },
            },
            mrl_index: modes.mrl.index,
            mrl_secondary: modes.mrl.secondary,
            fsc: modes.fsc,
            dip: modes.dip.map(|dip| TraceDip {
                mode: dip.mode,
                transpose: dip.transpose,
            }),
            palette_colors: modes.palette.map(|palette| palette.size),
            dpcm_y: dpcm.y,
            dpcm_uv: dpcm.uv,
        }),
        LeafPrediction::IntraBlockCopy(modes) => TracePrediction::IntraBlockCopy {
            vector: vector(modes.bv),
            drl: index(modes.drl)?,
            morph: modes.morph,
        },
        LeafPrediction::Inter(prediction) => inter(prediction)?,
        _ => return None,
    };
    Some(TraceCandidate {
        prediction,
        tx_partition: match leaf.tx_partition {
            TxPartition::None => TraceTxPartition::None,
            TxPartition::Split => TraceTxPartition::Split,
            TxPartition::Horz => TraceTxPartition::Horz,
            TxPartition::Vert => TraceTxPartition::Vert,
            TxPartition::Horz4 => TraceTxPartition::Horz4,
            TxPartition::Vert4 => TraceTxPartition::Vert4,
            TxPartition::Horz5 => TraceTxPartition::Horz5,
            TxPartition::Vert5 => TraceTxPartition::Vert5,
        },
        lossless_tx_size: leaf.lossless_tx_size,
    })
}
