// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The inputs of one step for one pixel.

use studio_domain::blocks::{
    BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockQuery, CcsoBranch, ResidualInput,
    SampleOperation, operation_budget,
};
use studio_domain::preview::SampleRect;
use studio_domain::stages::{
    DecodeStage, StageError, StageRegion, StageRequest, StageSamples, StageScope, StageStatus,
};

use super::{Document, Stages, steps::samples};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Explanation {
    Loading,
    /// The inputs, and the selected row of their list.
    Ready(Box<BlockEvidence>, usize),
    Failed(String),
}

/// The rows of the list of inputs: the reads, or the terms of a transform.
pub(crate) fn rows(evidence: &BlockEvidence) -> usize {
    match evidence.operation.as_deref() {
        Some(SampleOperation::Dct(dct)) => dct.vertical.len(),
        Some(SampleOperation::Prediction(prediction)) => prediction.operands.len(),
        Some(SampleOperation::Ccso {
            branch: CcsoBranch::Applied(lookup),
            ..
        }) => lookup.luma.len(),
        _ => 0,
    }
}

impl Document {
    /// The request for the inputs of the selected step. `None` for a step
    /// without a calculation, or while its result is not read.
    pub(super) fn operation_query(&self) -> Option<BlockQuery> {
        let area = self.stage_area()?;
        let (x, y) = self.stages.pixel;
        let stage = self.stage_steps().1;
        let max_bytes = operation_budget(stage, self.stages.plane);
        samples(area, stage)?.sample(x, y)?;
        (max_bytes > 0).then_some(BlockQuery {
            kind: BlockEvidenceKind::Explain(
                StageScope {
                    plane: self.stages.plane,
                    include_grain: false,
                    region: SampleRect {
                        x,
                        y,
                        width: 1,
                        height: 1,
                    },
                },
                stage,
            ),
            max_bytes,
            ..area.query
        })
    }

    pub(super) fn operation_request(&self) -> Option<StageRequest> {
        let BlockEvidenceKind::Explain(scope, stage) = self.operation_query()?.kind else {
            return None;
        };
        Some(StageRequest {
            capture: StageRegion {
                region: scope.region,
                include_grain: false,
                ..self.stage_region(stage)?
            },
            explain: true,
        })
    }

    /// The reconstruction of the pixel, from the samples on screen. It needs
    /// no request.
    pub(super) fn captured_sum(&self) -> Option<Box<BlockEvidence>> {
        let stages = &self.stages;
        if !stages.calculation
            || stages.explanation.is_some()
            || stages.codec.as_ref().is_none_or(String::is_empty)
        {
            return None;
        }
        let request = self.operation_request()?;
        if request.capture.stage != DecodeStage::Reconstruction {
            return None;
        }
        let area = self.stage_area()?;
        let (x, y) = stages.pixel;
        let read = samples(area, DecodeStage::Reconstruction)?;
        let result = StageSamples {
            samples: vec![read.sample(x, y)?],
            region: Some(request.capture.region),
            ..*read
        };
        let prediction = samples(area, DecodeStage::Prediction)?.sample(x, y)?;
        let residual = samples(area, DecodeStage::Residual)?;
        let sum = BlockEvidence {
            query: request.query()?,
            operation: Some(Box::new(SampleOperation::Reconstruction {
                prediction: prediction.try_into().ok()?,
                residual: if residual.status == StageStatus::Skipped {
                    ResidualInput::Skipped
                } else {
                    ResidualInput::Applied {
                        value: residual.sample(x, y)?,
                    }
                },
            })),
            stages: vec![result],
            frame: area.frame,
            coverage: area.coverage,
            replayed_through: area.replayed_through,
            records: Vec::new(),
            coefficients: None,
            entropy: None,
        };
        request.samples(&sum).is_ok().then(|| Box::new(sum))
    }

    /// Whether the inputs of the operation on screen are checked.
    pub(crate) fn stage_operation(&self) -> Option<(&BlockEvidence, usize)> {
        match &self.stages.explanation {
            Some(Explanation::Ready(evidence, row)) if self.stages.calculation => {
                Some((evidence, *row))
            }
            _ => None,
        }
    }
}

impl Stages {
    pub(super) fn choose_row(&mut self, to: impl Fn(i64) -> i64) {
        if let Some(Explanation::Ready(evidence, row)) = &mut self.explanation {
            let last = i64::try_from(rows(evidence)).unwrap_or_default() - 1;
            let to = to(i64::try_from(*row).unwrap_or_default());
            *row = usize::try_from(to.min(last)).unwrap_or_default();
        }
    }

    pub(super) fn accept_operands(
        &mut self,
        query: BlockQuery,
        evidence: Box<BlockEvidence>,
        stopped: bool,
    ) {
        let BlockEvidenceKind::Explain(scope, stage) = query.kind else {
            return;
        };
        let point = (scope.region.x, scope.region.y);
        let expected = self
            .areas
            .back()
            .and_then(|area| Some((area.frame, samples(area, stage)?.sample(point.0, point.1)?)));
        let result = if stopped {
            Err(StageError::Incomplete(BlockCoverage::Cancelled))
        } else if evidence.coverage != BlockCoverage::Complete {
            Err(StageError::Incomplete(evidence.coverage))
        } else {
            let [read] = evidence.stages.as_slice() else {
                self.explanation = Some(Explanation::Failed(unavailable(stage).into()));
                return;
            };
            expected
                .filter(|(frame, value)| evidence.frame == *frame && read.samples == [*value])
                .map(|_| ())
                .ok_or(StageError::Mismatch)
        };
        self.explanation = Some(match result {
            Ok(()) => self.verified_operation(evidence),
            Err(error) => {
                self.replay = None;
                Explanation::Failed(match error {
                    StageError::Incomplete(BlockCoverage::Cancelled) => super::STOPPED.into(),
                    StageError::Incomplete(BlockCoverage::Truncated) => {
                        "This calculation needs more memory than Studio allows.".into()
                    }
                    StageError::Incomplete(_) => unavailable(stage).into(),
                    _ => "The calculation does not match the values above.".into(),
                })
            }
        });
    }
}

const fn unavailable(stage: DecodeStage) -> &'static str {
    match stage {
        DecodeStage::Prediction => {
            "Studio cannot show this calculation. It supports the average of one edge and horizontal motion from one picture."
        }
        DecodeStage::Residual => {
            "Studio cannot show this calculation. It supports DCT blocks up to 32 × 32 without a quantizer matrix or a second transform."
        }
        DecodeStage::Reconstruction => "The decoder did not record all inputs of this calculation.",
        _ => "The decoder did not record this calculation.",
    }
}
