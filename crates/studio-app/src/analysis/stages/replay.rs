// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use serde::{Deserialize, Serialize};
use studio_domain::blocks::{BlockEvidence, BlockFrame, SampleOperation, operation_budget};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{SamplePlane, SamplePoint};
use studio_domain::protocol::PROTOCOL_VERSION;
use studio_domain::stages::DecodeStage;

use super::super::{LocateTarget, Purpose};
use super::{Analysis, Document, Effect, Explanation, Stages, TAB, navigation};

/// A request for fresh observation. The enclosing bookmark or report binds
/// the source digest. No sample values or worker identifiers are persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedOperation {
    pub(crate) codec: String,
    protocol: u32,
    build: String,
    pub(crate) frame: BlockFrame,
    selection: LayerDecodeSelection,
    depth: u8,
    point: SamplePoint,
    grain: bool,
    pair: [DecodeStage; 2],
    stage: DecodeStage,
    id: String,
    row: usize,
    read: Option<usize>,
}

fn build() -> String {
    format!(
        "{} · {}",
        env!("CARGO_PKG_VERSION"),
        crate::BUILD_COMMIT.unwrap_or("local")
    )
}

impl SavedOperation {
    pub(crate) fn valid(&self, offset: u64) -> bool {
        self.frame.coded_offset == offset
            && self.frame.sequence_offset <= offset
            && matches!(self.depth, 8 | 10)
            && operation_budget(self.stage, self.point.plane) > 0
            && !self.id.is_empty()
            && self.id.len() <= 128
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-'))
            && self
                .point
                .x
                .checked_add(studio_domain::stages::STAGE_SIDE)
                .is_some()
            && self
                .point
                .y
                .checked_add(studio_domain::stages::STAGE_SIDE)
                .is_some()
            && !self.build.is_empty()
            && self.build.len() <= 128
            && !self.build.contains(char::is_control)
            && self.row < 32
            && self.read.is_none_or(|i| i < 64)
    }

    pub(crate) fn label(&self) -> String {
        if let Some(i) = self.read {
            format!("{} · read {}", self.id, i.saturating_add(1))
        } else if self.stage == DecodeStage::Residual && self.id.ends_with("/dct-dct") {
            format!("{} · row {}", self.id, self.row)
        } else {
            self.id.clone()
        }
    }

    pub(crate) fn compatible(&self, codec: Option<&str>) -> bool {
        codec == Some(self.codec.as_str())
            && self.protocol == PROTOCOL_VERSION
            && self.build == build()
    }

    fn matches(&self, evidence: &BlockEvidence) -> bool {
        evidence.operation_id().as_ref() == Some(&self.id)
            && self
                .read
                .is_none_or(|i| i < navigation::read_count(evidence))
            && (self.row == 0
                || matches!(evidence.operation.as_deref(),Some(SampleOperation::Dct(d)) if self.row<d.vertical.len()))
    }

    pub(crate) fn replay(&self) -> Replay {
        Replay {
            offset: self.frame.coded_offset,
            sequence: self.frame.sequence_offset,
            selection: self.selection,
            point: self.point,
            depth: self.depth,
            grain: self.grain,
            saved: Some(Box::new(self.clone())),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replay {
    pub(crate) offset: u64,
    pub(crate) sequence: u64,
    pub(crate) selection: LayerDecodeSelection,
    pub(crate) point: SamplePoint,
    pub(crate) depth: u8,
    pub(crate) grain: bool,
    pub(crate) saved: Option<Box<SavedOperation>>,
}

impl Document {
    pub(crate) fn saved_operation(&self) -> Option<Box<SavedOperation>> {
        if self.evidence.tab != TAB || self.layers.shown || !self.can_explain() {
            return None;
        }
        let stages = &self.stages;
        let Explanation::Ready(evidence, row) = stages.explanation.as_ref()? else {
            return None;
        };
        let scope = &stages.browser.as_ref()?.scope;
        let (x, y) = stages.sample?;
        Some(Box::new(SavedOperation {
            codec: scope.codec_revision.clone(),
            protocol: PROTOCOL_VERSION,
            build: build(),
            frame: scope.frame,
            selection: scope.selection,
            depth: scope.bit_depth,
            point: SamplePoint {
                plane: scope.plane,
                x,
                y,
            },
            grain: scope.include_grain,
            pair: stages.selected(),
            stage: stages.operation_stage()?,
            id: evidence.operation_id()?,
            row: *row,
            read: stages.trail.read,
        }))
    }
}

impl Stages {
    pub(super) fn verified_operation(&mut self, evidence: Box<BlockEvidence>) -> Explanation {
        let Some(saved) = self.replay.take().and_then(|r| r.saved) else {
            return Explanation::Ready(evidence, 0);
        };
        if !saved.matches(&evidence) {
            return Explanation::Failed(
                "The new capture does not match the saved operation.".into(),
            );
        }
        let parent = Explanation::Ready(evidence, saved.row);
        if let Some(i) = saved.read {
            self.trail.reopen_read(saved.stage, &parent, i);
        }
        parent
    }
}

impl Analysis {
    pub(crate) fn explain_unavailable(&mut self) {
        if let Some(at) = self.open_index() {
            let doc = &mut self.documents[at];
            doc.notice = Some(
                if doc.digest().is_none() {
                    "Finish reading the source before you explain a sample."
                } else {
                    "Pause the picture and read a sample with a known coded frame."
                }
                .into(),
            );
            self.dirty = true;
        }
    }

    pub(crate) fn go_to_operation(&mut self, replay: Replay) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(at) = self.open_index() else {
            return out;
        };
        self.dirty = true;
        let doc = &mut self.documents[at];
        let offset = replay.offset;
        if doc.source_changed() || doc.digest().is_none_or(|d| offset >= d.bytes) {
            doc.notice = Some("Reopen the stream to verify the coded frame.".into());
            return out;
        }
        doc.notice = None;
        if doc.layers.select(replay.selection) {
            self.invalidate_timeline_policy(at, &mut out);
        }
        self.cancel_pending_selection(at);
        self.cancel_stages(at, &mut out);
        self.apply_evidence_tab(at, TAB, true, &mut out);
        let doc = &self.documents[at];
        if doc.block_query_ready() && doc.coded_offset() == Some(offset) && doc.place().is_some() {
            self.start_operation(at, replay, &mut out);
            return out;
        }
        self.focus_byte(at, offset);
        self.documents[at].stages.replay = Some(replay);
        self.locate(
            at,
            LocateTarget::Offset { offset },
            Purpose::Operation,
            &mut out,
        );
        self.fetch_bytes(at, &mut out);
        out
    }

    pub(in crate::analysis) fn start_operation(
        &mut self,
        at: usize,
        replay: Replay,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        if doc.evidence.tab != TAB
            || doc.coded_offset() != Some(replay.offset)
            || doc.layer_decode_selection() != replay.selection
            || !doc.block_query_ready()
        {
            doc.notice = Some("Studio could not select the coded frame for this sample.".into());
            return;
        }
        let SamplePoint { plane, x, y } = replay.point;
        let index = match plane {
            SamplePlane::Y => 0,
            SamplePlane::U => 1,
            SamplePlane::V => 2,
        };
        self.capture_stages(at, index, &x.to_string(), &y.to_string(), replay.grain, out);
        let stages = &mut self.documents[at].stages;
        if stages.busy() {
            stages.replay = Some(replay);
        }
    }

    pub(super) fn prepare_operation(&mut self, at: usize, out: &mut Vec<Effect>) {
        let stages = &mut self.documents[at].stages;
        let Some(replay) = stages.replay.take() else {
            return;
        };
        let SamplePoint { plane, x, y } = replay.point;
        self.browse(
            at,
            &[x.to_string(), y.to_string(), "1".into(), "1".into()],
            out,
        );
        let stages = &mut self.documents[at].stages;
        let Some(browser) = &stages.browser else {
            return;
        };
        let scope = &browser.scope;
        if scope.frame.coded_offset != replay.offset
            || scope.frame.sequence_offset != replay.sequence
            || scope.plane != plane
            || scope.bit_depth != replay.depth
            || replay
                .saved
                .as_ref()
                .is_some_and(|s| s.frame != scope.frame)
        {
            self.cancel_stages(at, out);
            self.documents[at].stages.failure =
                Some("The frame or plane does not match the selected sample.".into());
            return;
        }
        let first = if plane == SamplePlane::Y {
            DecodeStage::Reconstruction
        } else {
            DecodeStage::Ccso
        };
        let pair = replay
            .saved
            .as_ref()
            .map_or([first, DecodeStage::Reference], |s| s.pair);
        stages.selections = pair.map(|stage| {
            DecodeStage::ALL
                .iter()
                .position(|&s| s == stage)
                .unwrap_or_default()
        });
        stages.trail.stage = Some(replay.saved.as_ref().map_or(first, |s| s.stage));
        stages.replay = Some(replay);
    }

    pub(super) fn finish_operation(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if doc.stages.replay.is_none() || doc.stages.explanation.is_some() {
            return;
        }
        if doc.can_explain() {
            self.explain(at, out);
        } else {
            doc.stages.replay = None;
            doc.stages.explanation = Some(Explanation::Failed(
                "The decoder cannot explain this sample.".into(),
            ));
        }
    }
}
