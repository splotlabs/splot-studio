// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Keep one operation tied to the current native sample.

use studio_domain::blocks::{BlockCoverage, BlockEvidence};
use studio_domain::preview::SampleRect;
use studio_domain::protocol::Command;
use studio_domain::stages::{DecodeStage, StageRegion, StageTile, TileError};

use super::{Analysis, Asked, Document, Effect, Stages};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Explanation {
    Loading,
    Ready(Box<BlockEvidence>, usize),
    Failed(String),
}

impl Stages {
    pub(crate) fn operation_stage(&self) -> Option<DecodeStage> {
        let browser = self.browser.as_ref()?;
        let (x, y) = self.sample?;
        if let Some(stage) = self.trail.stage {
            return (studio_domain::blocks::operation_budget(stage, browser.scope.plane) != 0)
                .then_some(stage);
        }
        self.selected().into_iter().find(|&stage| {
            studio_domain::blocks::operation_budget(stage, browser.scope.plane) != 0
                && browser
                    .at(stage, (x, y))
                    .and_then(|s| s.sample(x, y))
                    .is_some()
        })
    }

    fn operation_tile(&self) -> Option<(StageTile, Option<i32>)> {
        let browser = self.browser.as_ref()?;
        let (x, y) = self.sample?;
        let stage = self.operation_stage()?;
        let expected = browser.at(stage, (x, y)).and_then(|s| s.sample(x, y));
        Some((
            StageTile {
                capture: StageRegion {
                    stage,
                    region: SampleRect {
                        x,
                        y,
                        width: 1,
                        height: 1,
                    },
                    include_grain: false,
                    ..browser.scope.clone()
                },
                index: 0,
                explain: true,
            },
            expected,
        ))
    }

    pub(super) fn accept_operation(&mut self, evidence: Box<BlockEvidence>, stopped: bool) {
        if self.explanation != Some(Explanation::Loading) {
            return;
        }
        let Some((tile, expected)) = self.operation_tile() else {
            self.explanation = None;
            return;
        };
        let result = if stopped {
            Err(TileError::Incomplete(BlockCoverage::Cancelled))
        } else {
            tile.samples(&evidence).and_then(|stage| {
                (expected.is_none_or(|value| stage.samples == [value])
                    && self
                        .trail
                        .expected
                        .is_none_or(|value| stage.samples == [value]))
                .then_some(())
                .ok_or(TileError::Mismatch)
            })
        };
        if result.is_err() {
            self.replay = None;
        }
        self.explanation = Some(match result {
            Ok(()) => self.verified_operation(evidence),
            Err(error) => Explanation::Failed(match error {
                TileError::Incomplete(BlockCoverage::Unavailable) => match tile.capture.stage {
                    DecodeStage::Prediction => "Prediction operands unavailable. This capture supports single-edge DC and horizontal subpixel motion on one unscaled reference.",
                    DecodeStage::Residual => "Residual operands unavailable. Select skipped luma or a primary luma DCT up to 32 × 32 without a quantization matrix or secondary transform.",
                    DecodeStage::Reconstruction => "The decoder did not capture all inputs for luma reconstruction.",
                    DecodeStage::Ccso => "The decoder did not capture a complete CCSO decision for this sample.",
                    _ => "Studio cannot explain this stage.",
                }.into(),
                TileError::Incomplete(BlockCoverage::Truncated) => "The operation exceeded the capture budget.".into(),
                TileError::Incomplete(BlockCoverage::Cancelled) => "Sample inspection stopped.".into(),
                _ => format!("Sample operation unavailable. {error}"),
            }),
        });
    }
}

impl Document {
    pub(crate) fn can_explain(&self) -> bool {
        let stages = &self.stages;
        !stages.busy()
            && stages.failure.is_none()
            && !self.source_changed()
            && self.block_query_ready()
            && stages.operation_stage().is_some()
            && stages.browser.as_ref().is_some_and(|browser| {
                let s = &browser.scope;
                self.id() == s.document
                    && !s.codec_revision.is_empty()
                    && self.coded_offset() == Some(s.frame.coded_offset)
                    && self.layer_decode_selection() == s.selection
                    && self.summary().and_then(|d| d.digest.as_deref()) == Some(&s.digest)
            })
    }
}

impl Analysis {
    pub(super) fn explain(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if doc.stages.busy() || doc.stages.explanation.take().is_some() || !doc.can_explain() {
            return;
        }
        let Some((tile, _)) = doc.stages.operation_tile() else {
            return;
        };
        let Some(query) = tile.query() else { return };
        let document = doc.id();
        let request = self.send(document, Asked::Blocks(query), out, |_| {
            Command::AnalysisStageTile {
                tile: Box::new(tile),
            }
        });
        let stages = &mut self.documents[at].stages;
        stages.explanation = Some(Explanation::Loading);
        stages.pending = Some(request);
    }
}
