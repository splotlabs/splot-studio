// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fmt::Debug;

use splot_decode::block_evidence::{
    BlockChromaAngleDelta, BlockChromaFromLuma, BlockChromaPrediction, BlockCompoundBlend,
    BlockInterMode, BlockLumaPrediction, BlockMotion as NativeMotion, BlockMotionPrecision,
    BlockMotionRefinement, BlockPrediction as NativePrediction, BlockReference as NativeReference,
    CompoundMode, InterMode, MotionVector,
};
use studio_domain::blocks::{
    BlockBlend, BlockMotion, BlockPrediction, BlockReference, BlockRefinement, BlockVector,
    IntraAngleDelta, IntraPredictor,
};

use super::{Refusal, unsupported, wire_rect};

pub(super) fn operands(
    native: splot_decode::block_evidence::PredictionEvidence,
) -> Result<studio_domain::blocks::PredictionEvidence, Refusal> {
    use splot_decode::block_evidence::PredictionOperation as Native;
    use studio_domain::blocks::{PredictionEvidence, PredictionOperand, PredictionOperation};

    let operation = match native.operation {
        Native::DcLeft { shift } => PredictionOperation::DcLeft { shift },
        Native::DcAbove { shift } => PredictionOperation::DcAbove { shift },
        Native::Horizontal {
            reference:
                NativeReference::Frame {
                    list_index,
                    slot,
                    scaled: Some(false),
                    ..
                },
            vector: mv,
            interpolation,
            filter,
        } => PredictionOperation::Horizontal {
            list_index,
            slot,
            vector: vector(mv),
            interpolation: format!("{interpolation:?}"),
            origin: filter.origin,
            phase: filter.phase,
            weights: filter.weights.to_vec(),
            shifts: filter.shifts,
        },
        _ => {
            return Err(unsupported(
                "Studio cannot display this prediction operation.",
            ));
        }
    };
    let coordinate =
        |n| u32::try_from(n).map_err(|_| unsupported("The reference coordinate is too large."));
    let operands = native
        .operands
        .into_iter()
        .map(|o| {
            Ok(PredictionOperand {
                x: coordinate(o.x)?,
                y: coordinate(o.y)?,
                value: o.value,
            })
        })
        .collect::<Result<_, Refusal>>()?;
    Ok(PredictionEvidence {
        block: super::stages::wire(native.block)?,
        operation,
        operands,
    })
}

pub(super) fn prediction(native: NativePrediction) -> Option<BlockPrediction> {
    Some(match native {
        NativePrediction::Intra(intra) => BlockPrediction::Intra {
            luma: intra.luma.and_then(luma),
            chroma: intra.chroma.and_then(chroma),
        },
        NativePrediction::Inter(inter) => BlockPrediction::Inter {
            mode: inter_mode(inter.mode)?,
            references: inter
                .references
                .map(|reference| reference.and_then(reference_of)),
            precision_eighths: inter.precision.and_then(precision),
            differences: inter
                .motion_differences
                .map(|difference| difference.map(vector)),
            interpolation: format!("{:?}", inter.interpolation),
            inter_intra: label(inter.inter_intra),
            bawp: inter.bawp,
            skip_mode: inter.skip_mode,
            adaptive_mvd: inter.adaptive_mvd,
        },
        NativePrediction::IntraBlockCopy => BlockPrediction::IntraBlockCopy,
        _ => return None,
    })
}

fn luma(prediction: BlockLumaPrediction) -> Option<IntraPredictor> {
    Some(match prediction {
        BlockLumaPrediction::Mode {
            mode,
            direction,
            dpcm,
            ..
        } => IntraPredictor::Mode {
            name: format!("{mode:?}"),
            angle_delta: direction.map(|direction| {
                if dpcm.is_some() {
                    IntraAngleDelta::DpcmZero
                } else {
                    IntraAngleDelta::DecodedLuma(direction.angle_delta)
                }
            }),
            angle_degrees: direction.map(|direction| direction.angle_degrees),
            reference_line: direction.map(|direction| direction.reference_line),
            above_reference_line: direction.map(|direction| direction.above_reference_line),
            secondary_reference_line: direction.map(|direction| direction.secondary_reference_line),
            dpcm: label(dpcm),
        },
        BlockLumaPrediction::Palette { color_count, .. } => IntraPredictor::Palette {
            colors: color_count,
        },
        BlockLumaPrediction::Dip {
            mode, transpose, ..
        } => IntraPredictor::Dip { mode, transpose },
        _ => return None,
    })
}

fn chroma(prediction: BlockChromaPrediction) -> Option<IntraPredictor> {
    Some(match prediction {
        BlockChromaPrediction::Mode {
            mode,
            angle_delta,
            dpcm,
            ..
        } => IntraPredictor::Mode {
            name: format!("{mode:?}"),
            angle_delta: angle_delta.and_then(chroma_delta),
            angle_degrees: None,
            reference_line: None,
            above_reference_line: None,
            secondary_reference_line: None,
            dpcm: label(dpcm),
        },
        BlockChromaPrediction::Cfl(mode) => {
            let (mode, alpha) = match mode {
                BlockChromaFromLuma::Explicit {
                    alpha_u, alpha_v, ..
                } => ("Explicit", Some([alpha_u, alpha_v])),
                BlockChromaFromLuma::DerivedAlpha => ("DerivedAlpha", None),
                BlockChromaFromLuma::MultiDirect => ("MultiDirect", None),
                BlockChromaFromLuma::MultiAbove => ("MultiAbove", None),
                BlockChromaFromLuma::MultiLeft => ("MultiLeft", None),
                _ => return None,
            };
            IntraPredictor::ChromaFromLuma {
                mode: mode.to_owned(),
                alpha,
            }
        }
        _ => return None,
    })
}

fn chroma_delta(delta: BlockChromaAngleDelta) -> Option<IntraAngleDelta> {
    Some(match delta {
        BlockChromaAngleDelta::FromLuma(delta) => IntraAngleDelta::ChromaFromLuma(delta),
        BlockChromaAngleDelta::Derived(delta) => IntraAngleDelta::ChromaDerived(delta),
        _ => return None,
    })
}

fn inter_mode(mode: BlockInterMode) -> Option<String> {
    Some(match mode {
        BlockInterMode::Single(mode) => match mode {
            InterMode::Near => "NEARMV",
            InterMode::Global => "GLOBALMV",
            InterMode::New => "NEWMV",
        }
        .to_owned(),
        BlockInterMode::Compound(mode) => match mode {
            CompoundMode::NearNear => "NEAR_NEARMV",
            CompoundMode::NearNew => "NEAR_NEWMV",
            CompoundMode::NewNear => "NEW_NEARMV",
            CompoundMode::GlobalGlobal => "GLOBAL_GLOBALMV",
            CompoundMode::JointNew => "JOINT_NEWMV",
            CompoundMode::NewNew => "NEW_NEWMV",
        }
        .to_owned(),
        BlockInterMode::Warp(source) => format!("Warp/{source:?}"),
        BlockInterMode::BlockRefresh => "BlockRefresh".to_owned(),
        _ => return None,
    })
}

fn vector(vector: MotionVector) -> BlockVector {
    BlockVector {
        col: vector.col,
        row: vector.row,
    }
}

fn label(value: Option<impl Debug>) -> Option<String> {
    value.map(|value| format!("{value:?}"))
}

fn reference_of(reference: NativeReference) -> Option<BlockReference> {
    Some(match reference {
        NativeReference::Frame {
            list_index,
            slot,
            scaled,
            ..
        } => BlockReference::Frame {
            list_index,
            slot,
            scaled,
        },
        NativeReference::Tip => BlockReference::Tip,
        _ => return None,
    })
}

fn precision(precision: BlockMotionPrecision) -> Option<u8> {
    Some(match precision {
        BlockMotionPrecision::EightPel => 64,
        BlockMotionPrecision::FourPel => 32,
        BlockMotionPrecision::TwoPel => 16,
        BlockMotionPrecision::OnePel => 8,
        BlockMotionPrecision::HalfPel => 4,
        BlockMotionPrecision::QuarterPel => 2,
        BlockMotionPrecision::EighthPel => 1,
        _ => return None,
    })
}

pub(super) fn motion(motion: NativeMotion) -> Result<BlockMotion, Refusal> {
    Ok(match motion {
        NativeMotion::Inter(inter) => BlockMotion::Inter {
            vectors: inter.vectors.map(|vector_value| vector_value.map(vector)),
            warp: inter.warp,
            refinement: refinement(inter.refinement),
            blend: inter.blend.and_then(blend),
        },
        NativeMotion::IntraBlockCopy(copy) => BlockMotion::IntraBlockCopy {
            vector: vector(copy.vector),
            precision_eighths: copy.precision.and_then(precision),
            difference: copy.difference.map(vector),
            morph: copy.morph,
            source: copy.source.map(wire_rect).transpose()?,
        },
        _ => {
            return Err(unsupported(
                "The decoder returned an unknown motion record.",
            ));
        }
    })
}

fn refinement(refinement: BlockMotionRefinement) -> Option<BlockRefinement> {
    Some(match refinement {
        BlockMotionRefinement::None => BlockRefinement::None,
        BlockMotionRefinement::Tip => BlockRefinement::Tip,
        BlockMotionRefinement::Compound {
            refine_mv,
            optical_flow,
            ..
        } => BlockRefinement::Compound {
            refine_mv,
            optical_flow,
        },
        _ => return None,
    })
}

fn blend(blend: BlockCompoundBlend) -> Option<BlockBlend> {
    Some(match blend {
        BlockCompoundBlend::Average {
            implicit_mask,
            weight,
            ..
        } => BlockBlend::Average {
            implicit_mask,
            weight,
        },
        BlockCompoundBlend::DifferenceWeighted { inverse, .. } => {
            BlockBlend::DifferenceWeighted { inverse }
        }
        BlockCompoundBlend::Wedge { index, sign, .. } => BlockBlend::Wedge { index, sign },
        _ => return None,
    })
}

#[test]
fn exhausted_prediction_budget_discards_the_stage_and_operands() -> Result<(), Refusal> {
    use studio_domain::blocks::{BlockCoverage, BlockEvidenceKind, BlockQuery};
    use studio_domain::layers::LayerDecodeSelection;
    use studio_domain::preview::{SamplePlane, SampleRect};
    use studio_domain::stages::StageScope;

    let bytes = include_bytes!("../../../tests/inspect/fixtures/syn-2frame-subpel-inter-64x64.ivf");
    let mut query = BlockQuery {
        coded_offset: 101,
        selection: LayerDecodeSelection::Default,
        kind: BlockEvidenceKind::Prediction(StageScope {
            plane: SamplePlane::Y,
            region: SampleRect {
                x: 1,
                y: 1,
                width: 1,
                height: 1,
            },
            include_grain: false,
        }),
        region: None,
        detail: None,
        max_events: 1,
        max_bytes: 2049,
    };
    assert!(!query.is_valid());
    query.max_bytes = 100;
    assert!(query.is_valid());
    let evidence = super::replay(
        &bytes[..],
        bytes.len() as u64,
        false,
        query,
        super::Cancellation::for_export(std::sync::Arc::default()),
    )?;
    assert_eq!(evidence.coverage, BlockCoverage::Truncated);
    assert!(evidence.prediction.is_none() && evidence.stages.is_empty());
    Ok(())
}
