// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The value of one pixel after each step of the decoder.

use studio_domain::blocks::BlockEvidence;
use studio_domain::stages::{DecodeStage, StageSamples, StageStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    /// Nothing to compare with, or no values yet.
    None,
    By(i32),
    /// The decoder did not use this step here.
    NotUsed,
    /// The decoder did not record this step.
    Missing,
}

/// One row of the list. The residual has the value that the next step adds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) stage: DecodeStage,
    pub(crate) value: Option<i32>,
    pub(crate) change: Change,
}

pub(crate) fn samples(area: &BlockEvidence, stage: DecodeStage) -> Option<&StageSamples> {
    area.stages.iter().find(|samples| samples.stage == stage)
}

/// The picture that `stage` got: the result of the last step before it.
pub(crate) fn before(
    area: &BlockEvidence,
    stage: DecodeStage,
    (x, y): (u32, u32),
) -> Option<&StageSamples> {
    let at = DecodeStage::ALL.iter().position(|s| *s == stage)?;
    DecodeStage::ALL[..at]
        .iter()
        .rev()
        .filter(|stage| !stage.is_residual())
        .find_map(|stage| samples(area, *stage).filter(|s| s.sample(x, y).is_some()))
}

/// The picture after `stage`. It stays the same when the decoder did not use
/// a filter.
pub(crate) fn after(
    area: &BlockEvidence,
    stage: DecodeStage,
    pixel: (u32, u32),
) -> Option<&StageSamples> {
    let read = samples(area, stage)?;
    if read.region.is_some() {
        return Some(read);
    }
    let passes = read.status == StageStatus::Skipped
        && !matches!(stage, DecodeStage::Residual | DecodeStage::Grain);
    before(area, stage, pixel).filter(|_| passes)
}

/// The steps in decoder order. Film grain is a step only while it is on.
pub(crate) fn steps(values: Option<(&BlockEvidence, (u32, u32))>, grain: bool) -> Vec<Step> {
    DecodeStage::ALL
        .into_iter()
        .filter_map(|stage| {
            let Some((area, (x, y))) = values else {
                return (stage != DecodeStage::Grain).then_some(Step {
                    stage,
                    value: None,
                    change: Change::None,
                });
            };
            let read = samples(area, stage);
            let status = read.map_or(StageStatus::Uncaptured, |s| s.status);
            if stage == DecodeStage::Grain
                && (!grain || matches!(status, StageStatus::Skipped | StageStatus::Uncaptured))
            {
                return None;
            }
            let value = read.and_then(|s| s.sample(x, y));
            let last = before(area, stage, (x, y)).and_then(|s| s.sample(x, y));
            let change = match (status, value) {
                (StageStatus::Skipped, _) if stage != DecodeStage::Reference => Change::NotUsed,
                (_, None) => Change::Missing,
                (_, Some(_)) if stage.is_residual() => Change::None,
                (_, Some(value)) => last.map_or(Change::None, |last| Change::By(value - last)),
            };
            Some(Step {
                stage,
                value: value.filter(|_| change != Change::NotUsed),
                change,
            })
        })
        .collect()
}

/// The last step that changed the pixel. Film grain is only for the display.
pub(super) fn last_change(steps: &[Step]) -> DecodeStage {
    steps
        .iter()
        .rev()
        .find(|step| {
            step.stage != DecodeStage::Grain && matches!(step.change, Change::By(by) if by != 0)
        })
        .map_or(DecodeStage::Reconstruction, |step| step.stage)
}
