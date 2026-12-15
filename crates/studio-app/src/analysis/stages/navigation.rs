// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::collections::VecDeque;

use studio_domain::blocks::{
    BlockEvidence, CcsoBranch, PredictionOperation, ResidualInput, SampleOperation,
    operation_budget,
};
use studio_domain::stages::DecodeStage;

use super::{Analysis, Effect, Explanation, StageInput, Stages};

// Retain only the visited operations, never the surrounding stage tiles.
const HISTORY: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Visit {
    explanation: Explanation,
    stage: DecodeStage,
    read: Option<usize>,
}

#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub(crate) struct Trail {
    back: VecDeque<Visit>,
    forward: VecDeque<Visit>,
    pub(super) stage: Option<DecodeStage>,
    pub(super) expected: Option<i32>,
    pub(crate) read: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Link {
    Read(usize),
    Stage(DecodeStage, Option<i32>),
}

impl Trail {
    pub(crate) fn can_step(&self, forward: bool) -> bool {
        if forward {
            !self.forward.is_empty()
        } else {
            !self.back.is_empty()
        }
    }

    pub(super) fn reopen_read(&mut self, stage: DecodeStage, parent: &Explanation, index: usize) {
        self.back.push_back(Visit {
            explanation: parent.clone(),
            stage,
            read: None,
        });
        self.read = Some(index);
    }

    fn move_to(&mut self, current: Visit, forward: bool) -> Option<Visit> {
        let (from, to) = if forward {
            (&mut self.forward, &mut self.back)
        } else {
            (&mut self.back, &mut self.forward)
        };
        let next = from.pop_back()?;
        to.push_back(current);
        Some(next)
    }
}

pub(super) fn read_count(evidence: &BlockEvidence) -> usize {
    match evidence.operation.as_deref() {
        Some(SampleOperation::Prediction(p)) => p.operands.len(),
        Some(SampleOperation::Ccso {
            branch: CcsoBranch::Applied(_),
            ..
        }) => 3,
        _ => 0,
    }
}

impl Stages {
    pub(crate) fn links(&self) -> Vec<(String, Link)> {
        let mut links = Vec::new();
        let (Some(Explanation::Ready(evidence, _)), Some(browser)) =
            (&self.explanation, &self.browser)
        else {
            return links;
        };
        if self.trail.read.is_some() {
            return links;
        }
        let mut reads = |name: &str| {
            for i in 0..read_count(evidence) {
                links.push((format!("{name} {}", i + 1), Link::Read(i)));
            }
        };
        let mut inputs = None;
        match evidence.operation.as_deref() {
            Some(SampleOperation::Prediction(p)) => reads(
                if matches!(p.operation, PredictionOperation::Horizontal { .. }) {
                    "Reference read"
                } else {
                    "Edge read"
                },
            ),
            Some(SampleOperation::Ccso { .. }) => reads("Luma read"),
            Some(SampleOperation::Reconstruction {
                prediction,
                residual,
            }) => {
                inputs = Some((
                    i32::from(*prediction),
                    match residual {
                        ResidualInput::Skipped => None,
                        ResidualInput::Applied { value } => Some(*value),
                    },
                ));
            }
            _ => {}
        }
        let current = self.operation_stage();
        for (stage, name, expected) in [
            (DecodeStage::Prediction, "Prediction", inputs.map(|v| v.0)),
            (DecodeStage::Residual, "Residual", inputs.and_then(|v| v.1)),
            (DecodeStage::Reconstruction, "Reconstruction", None),
            (DecodeStage::Ccso, "CCSO", None),
        ] {
            if Some(stage) != current && operation_budget(stage, browser.scope.plane) != 0 {
                let relation = if expected.is_some() {
                    "Input"
                } else {
                    "Same sample"
                };
                links.push((format!("{relation} · {name}"), Link::Stage(stage, expected)));
            }
        }
        links
    }
}

impl Analysis {
    pub(super) fn navigate_operation(
        &mut self,
        at: usize,
        input: &StageInput,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        if !doc.can_explain() {
            return;
        }
        let stages = &mut doc.stages;
        let Some(stage) = stages.operation_stage() else {
            return;
        };
        let link = match *input {
            StageInput::Follow(index) => {
                let Some(link) = usize::try_from(index)
                    .ok()
                    .and_then(|i| stages.links().get(i).map(|v| v.1))
                else {
                    return;
                };
                Some(link)
            }
            StageInput::Step(forward) if stages.trail.can_step(forward) => None,
            _ => return,
        };
        let Some(explanation) = stages.explanation.take() else {
            return;
        };
        let trail = &mut stages.trail;
        let current = Visit {
            explanation,
            stage,
            read: trail.read,
        };
        trail.expected = None;
        if let Some(link) = link {
            trail.forward.clear();
            if trail.back.len() == HISTORY {
                trail.back.pop_front();
            }
            match link {
                Link::Read(i) => {
                    stages.explanation = Some(current.explanation.clone());
                    trail.read = Some(i);
                    trail.back.push_back(current);
                }
                Link::Stage(target, expected) => {
                    trail.back.push_back(current);
                    trail.stage = Some(target);
                    trail.read = None;
                    trail.expected = expected;
                    self.explain(at, out);
                }
            }
        } else if let StageInput::Step(forward) = *input
            && let Some(next) = trail.move_to(current, forward)
        {
            stages.explanation = Some(next.explanation);
            trail.stage = Some(next.stage);
            trail.read = next.read;
        }
    }
}
