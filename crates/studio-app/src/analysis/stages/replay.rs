// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use serde::{Deserialize, Serialize};
use studio_domain::blocks::{BlockEvidence, BlockFrame, operation_budget};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::SamplePoint;
use studio_domain::protocol::PROTOCOL_VERSION;
use studio_domain::stages::DecodeStage;

use super::super::{LocateTarget, Purpose};
use super::{Analysis, Document, Effect, Explanation, Stages, TAB};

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
    /// A read that an earlier version showed on its own screen.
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
            && evidence.frame == Some(self.frame)
            && evidence.stages.iter().all(|s| s.bit_depth == self.depth)
            && (self.row == 0 || self.row < super::rows(evidence))
    }

    pub(crate) fn replay(&self) -> Replay {
        Replay {
            offset: self.frame.coded_offset,
            selection: self.selection,
            point: self.point,
            grain: self.grain,
            saved: Some(Box::new(self.clone())),
        }
    }
}

/// A pixel to show once its coded frame is selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Replay {
    pub(crate) offset: u64,
    pub(crate) selection: LayerDecodeSelection,
    /// In samples of the plane, as the decoder counts them.
    pub(crate) point: SamplePoint,
    pub(crate) grain: bool,
    pub(crate) saved: Option<Box<SavedOperation>>,
}

impl Document {
    pub(crate) fn saved_operation(&self) -> Option<Box<SavedOperation>> {
        if !self.stages_open() {
            return None;
        }
        let stages = &self.stages;
        let (evidence, row) = self.stage_operation()?;
        let scope = self.operation_tile()?.capture;
        if scope.codec_revision.is_empty() {
            return None;
        }
        let (x, y) = stages.pixel;
        Some(Box::new(SavedOperation {
            codec: scope.codec_revision,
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
            grain: stages.include_grain,
            pair: stages.compared.map(|at| DecodeStage::ALL[at]),
            stage: scope.stage,
            id: evidence.operation_id()?,
            // The other steps have reads, and no row belongs to the result.
            row: if scope.stage == DecodeStage::Residual {
                row
            } else {
                0
            },
            read: None,
        }))
    }
}

impl Stages {
    fn open(&mut self, replay: Replay) {
        let SamplePoint { plane, x, y } = replay.point;
        self.plane = plane;
        self.choose((x, y));
        self.include_grain = replay.grain;
        self.input_error = None;
        self.failed = None;
        self.explanation = None;
        self.step = replay.saved.as_ref().map(|saved| saved.stage);
        if let Some(saved) = &replay.saved {
            self.calculation = true;
            for (at, stage) in self.compared.iter_mut().zip(saved.pair) {
                *at = DecodeStage::ALL
                    .iter()
                    .position(|s| *s == stage)
                    .unwrap_or_default();
            }
            self.mark_chosen();
        }
        self.replay = Some(replay);
    }

    /// The inputs of an operation. A saved one has to be the same again.
    pub(super) fn verified_operation(&mut self, evidence: Box<BlockEvidence>) -> Explanation {
        let Some(saved) = self.replay.take().and_then(|r| r.saved) else {
            return Explanation::Ready(evidence, 0);
        };
        if !saved.compatible(self.codec.as_deref()) {
            Explanation::Failed("Another version of Studio saved this calculation.".into())
        } else if saved.matches(&evidence) {
            Explanation::Ready(evidence, saved.row)
        } else {
            Explanation::Failed("The decoder gives another calculation than the saved one.".into())
        }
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
        doc.stages.open(replay);
        self.load_stages(at, out);
    }
}
