// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Scoped block selection for the current Analyze picture.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::{
    BlockCoefficients, BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockFrame,
    BlockId, BlockMotion, BlockPrediction, BlockQuery, BlockRecord, BlockRect,
    BlockTransformDetails, BlockTransformId, BlockTree, MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{SamplePlane, SamplePoint, SampleRect};
use studio_domain::protocol::Command;

use super::block_cache::{
    CacheScope, FrameBlockCache, MAX_REFINEMENT_QUERIES_PER_VIEW, intersect_rect,
    rect_contains_point, split_rect,
};
use super::coefficients::CoefficientCapture;
use super::{Analysis, Asked, Effect};
use crate::preview::{BlockPicture, HistoryView};

/// A viewer action for decoder evidence.
#[derive(Debug, Clone, Copy)]
pub enum BlockOverlayInput {
    /// Select the map to display.
    Mode(i32),
    /// Select the plane used for the overlay.
    Plane(i32),
    /// Select a tool to show.
    Tool(i32),
    /// Select a visible record in the text list.
    Select(i32),
    /// Move the selection by one row or one page.
    Move(i32),
    /// Select a region using coordinates relative to the painted picture.
    Pick {
        /// Physical horizontal coordinate.
        x: i32,
        /// Physical vertical coordinate.
        y: i32,
        /// Painted width in physical pixels.
        width: i32,
        /// Painted height in physical pixels.
        height: i32,
    },
    /// Capture exact values for the selected transform.
    ReadCoefficients,
    /// Select a coefficient in raster order.
    SelectCoefficient(i32),
    /// Move the coefficient selection by a signed step.
    MoveCoefficient(i32),
    /// Select the immediate parent partition or owning block of the current selection.
    SelectParent,
    /// Cancel the current capture.
    Stop,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    #[default]
    Off,
    Partitions,
    Transforms,
    Quantizer,
    Segment,
    Tools,
}

impl Mode {
    const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Partitions,
            2 => Self::Transforms,
            3 => Self::Quantizer,
            4 => Self::Segment,
            5 => Self::Tools,
            _ => Self::Off,
        }
    }

    pub(crate) const fn kind(self) -> BlockEvidenceKind {
        match self {
            Self::Off | Self::Partitions => BlockEvidenceKind::Structure,
            Self::Transforms => BlockEvidenceKind::Transforms,
            Self::Quantizer | Self::Segment | Self::Tools => BlockEvidenceKind::Coding,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Key {
    Partition(BlockId),
    Coding(BlockId),
    Transform(BlockTransformId),
}

impl Key {
    fn of(record: &BlockRecord) -> Option<Self> {
        match &record.data {
            BlockData::Partition { .. } => Some(Self::Partition(record.id)),
            BlockData::Coding { .. } => Some(Self::Coding(record.id)),
            BlockData::Transform { transform } => Some(Self::Transform(transform.id)),
            BlockData::Motion { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct History {
    pub(super) document: u64,
    pub(crate) frame: BlockFrame,
    pub(super) output: u64,
    pub(super) policy: LayerDecodeSelection,
    pub(crate) key: Key,
    pub(super) point: (u32, u32),
    pub(super) mode: Mode,
    pub(super) plane: Option<SamplePlane>,
    pub(super) view: Option<HistoryView>,
}

/// A decoder block selection as a stream bookmark keeps it. The identity
/// of a block is a fact of one decoder revision. The selection applies
/// again only with the same revision, on the file of the same SHA-256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedBlock {
    /// The Splot revision of the decoder that gave the identity.
    pub codec_revision: String,
    /// The coded frame that holds the block.
    pub frame: BlockFrame,
    /// The output picture of the frame.
    pub output: u64,
    /// The operating point of the decode.
    pub layer: LayerDecodeSelection,
    /// The partition, coding block or transform.
    pub(crate) key: Key,
    /// The point that selected it, in samples of the picture.
    pub point: (u32, u32),
    /// The map that showed the selection.
    pub(crate) map: Mode,
    /// The plane of the map, when the user chose one.
    pub plane: Option<SamplePlane>,
}

impl SavedBlock {
    /// The selected block. A transform names its coding block.
    #[must_use]
    pub const fn block(&self) -> BlockId {
        match self.key {
            Key::Partition(id) | Key::Coding(id) => id,
            Key::Transform(transform) => transform.block,
        }
    }

    /// The selected transform, when the selection is a transform.
    #[must_use]
    pub const fn transform(&self) -> Option<BlockTransformId> {
        match self.key {
            Key::Transform(transform) => Some(transform),
            Key::Partition(_) | Key::Coding(_) => None,
        }
    }

    /// Whether the values can come from a selection: a block with an area,
    /// shown on a map that shows its kind.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let fits = match self.key {
            Key::Partition(_) => self.map == Mode::Partitions,
            Key::Coding(_) => !matches!(self.map, Mode::Off | Mode::Transforms),
            Key::Transform(transform) => self.map == Mode::Transforms && transform.coded.is_valid(),
        };
        fits && self.block().coded.is_valid()
    }

    /// The selection in words, for a bookmark title.
    #[must_use]
    pub fn describe(&self) -> String {
        let rect = match self.key {
            Key::Transform(transform) => transform.coded,
            Key::Partition(id) | Key::Coding(id) => id.coded,
        };
        let kind = match self.key {
            Key::Partition(_) => "partition",
            Key::Coding(_) => "block",
            Key::Transform(_) => "transform",
        };
        format!(
            "{kind} {}\u{d7}{} at {}, {}",
            rect.width, rect.height, rect.x, rect.y
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Capture {
    Region(BlockRect),
    /// A point pick. The flag is set for the pick of a mismatch jump.
    Point(u32, u32, Option<HistoryView>, bool),
    Details(BlockTransformId),
    Coefficients(BlockTransformId),
    Motion(BlockId, u32, u32),
}

#[derive(Debug, Default)]
pub(crate) struct Overlay {
    pub(crate) mode: Mode,
    pub(crate) plane: Option<SamplePlane>,
    pub(crate) tool: i32,
    pub(crate) picture: Option<BlockPicture>,
    pub(crate) cache: FrameBlockCache,
    refinement_queue: VecDeque<BlockRect>,
    refinement_queries_used: usize,
    pub(crate) details: Option<Box<BlockEvidence>>,
    coefficient_reply: Option<Box<CoefficientCapture>>,
    pub(crate) coefficient_index: usize,
    pub(crate) selected: Option<History>,
    pending: Option<(u64, Capture)>,
    /// A point pick whose capture a picture change stopped, with the picture
    /// of the pick. A stage resize replaces the picture of the same output,
    /// with no inspectable picture in between.
    held_pick: Option<(BlockPicture, u32, u32, Option<HistoryView>, bool)>,
    /// The block that the pick of a mismatch jump selected. A selection that
    /// the user made by hand never is.
    jump_block: Option<History>,
    pub(crate) notice: Option<String>,
}

impl Overlay {
    pub(crate) const fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn has_evidence(&self) -> bool {
        !self.cache.is_empty()
    }

    pub(crate) fn active_plane(&self) -> Option<SamplePlane> {
        self.plane
            .or(self.picture.map(|picture| picture.viewport.plane()))
    }

    pub(crate) fn uncovered_in_viewport(&self) -> Vec<BlockRect> {
        let Some(region) = self.picture.and_then(|p| p.viewport.region()) else {
            return Vec::new();
        };
        self.cache.uncovered_rects(block_rect(region))
    }

    pub(crate) fn records(&self) -> Vec<(&BlockRecord, Key)> {
        let mut records = Vec::new();
        let Some(plane) = self.active_plane() else {
            return records;
        };
        let Some(picture) = self.picture else {
            return records;
        };
        for record in self.cache.records() {
            if let Some(key) = Key::of(record)
                && (eligible(self.mode, plane, record)
                    || self
                        .selected
                        .is_some_and(|s| s.key == key && tree_visible(plane, record.id.tree)))
                && record
                    .visible
                    .and_then(|rect| picture.viewport.project(sample_rect(rect)))
                    .is_some()
            {
                records.push((record, key));
            }
        }
        records
    }

    pub(crate) fn can_select_parent(&self) -> bool {
        self.parent_key().is_some()
    }

    fn parent_key(&self) -> Option<(Key, BlockRect)> {
        let plane = self.active_plane()?;
        let picture = self.picture?;
        let record = self.selected_record()?;
        let parent_id = record.parent?;
        let candidate = Key::Partition(parent_id);
        self.cache.records().find_map(|rec| {
            let key = Key::of(rec)?;
            if key == candidate
                && tree_visible(plane, rec.id.tree)
                && rec
                    .visible
                    .and_then(|rect| picture.viewport.project(sample_rect(rect)))
                    .is_some()
            {
                Some((key, geometry(rec)))
            } else {
                None
            }
        })
    }

    fn hit(&self, x: u32, y: u32) -> Option<Key> {
        self.records()
            .into_iter()
            .filter(|(record, _)| record.visible.is_some_and(|r| rect_contains_point(r, x, y)))
            .min_by_key(|(record, key)| {
                let rect = geometry(record);
                (
                    matches!(key, Key::Partition(_)),
                    u64::from(rect.width) * u64::from(rect.height),
                    record.id.tile,
                    rect.y,
                    rect.x,
                )
            })
            .map(|(_, key)| key)
    }

    pub(crate) fn selected_record(&self) -> Option<&BlockRecord> {
        let selected = self.selected?;
        if self.picture.is_none_or(|picture| {
            picture.document != selected.document
                || picture.selection != selected.policy
                || !matches_picture(picture, selected.frame)
        }) {
            return None;
        }
        self.records()
            .into_iter()
            .find_map(|(record, key)| (key == selected.key).then_some(record))
    }

    pub(crate) fn selected_motion(&self) -> Option<BlockMotion> {
        let selected = self.selected?;
        let Key::Coding(block) = selected.key else {
            return None;
        };
        if let Some(motion) = self.cache.motion_for(block)
            && self.cache.frame() == Some(selected.frame)
        {
            return Some(motion);
        }
        self.details
            .as_deref()
            .filter(|evidence| evidence.frame == Some(selected.frame))
            .into_iter()
            .flat_map(|evidence| &evidence.records)
            .find_map(|record| match record.data {
                BlockData::Motion { motion } if record.id == block => Some(motion),
                _ => None,
            })
    }

    pub(crate) fn transform_selection(&self) -> Option<BlockTransformId> {
        match self.selected_record()?.data {
            BlockData::Transform { ref transform } => Some(transform.id),
            _ => None,
        }
    }

    pub(crate) fn selected_transform_details(&self) -> Option<&BlockTransformDetails> {
        let id = self.transform_selection()?;
        let selected = self.selected?;
        [
            self.coefficient_reply
                .as_ref()
                .map(|capture| &capture.evidence),
            self.details.as_ref(),
        ]
        .into_iter()
        .flatten()
        .filter(|reply| {
            reply.frame == Some(selected.frame) && reply.query.selection == selected.policy
        })
        .filter_map(|reply| reply.records.first())
        .find_map(|record| match &record.data {
            BlockData::Transform { transform } if transform.id == id => transform.details.as_ref(),
            _ => None,
        })
    }

    pub(crate) fn coefficients(&self) -> Option<(&CoefficientCapture, &BlockCoefficients)> {
        let selected = self.selected?;
        let capture = self.coefficient_reply.as_deref()?;
        let reply = &capture.evidence;
        let values = reply.coefficients.as_deref()?;
        (reply.frame == Some(selected.frame)
            && reply.query.selection == selected.policy
            && self.transform_selection() == Some(values.id))
        .then_some((capture, values))
    }

    fn clear_coefficients(&mut self) {
        self.coefficient_reply = None;
        self.coefficient_index = 0;
    }

    fn clear_picture(&mut self) {
        self.picture = None;
        self.cache.clear();
        self.refinement_queue.clear();
        self.refinement_queries_used = 0;
        self.details = None;
        self.clear_coefficients();
        self.notice = None;
    }

    pub(super) fn end(&mut self) {
        self.pending = None;
        self.held_pick = None;
        self.jump_block = None;
        self.selected = None;
        self.clear_picture();
    }
}

impl Analysis {
    pub(crate) fn overlay(&self) -> &Overlay {
        &self.overlay
    }

    /// The coded luma rectangle of the currently selected block, partition, or transform.
    #[must_use]
    pub fn selected_block_rect(&self) -> Option<SampleRect> {
        let selected = self.overlay.selected?;
        if self.shown()?.id() != selected.document {
            return None;
        }
        let record = self.overlay.selected_record()?;
        Some(sample_rect(geometry(record)))
    }

    /// The selected decoder block of the shown document: the file offset of
    /// its coded frame and its identity. A transform names its coding block.
    #[must_use]
    pub fn selected_block(&self) -> Option<(u64, BlockId)> {
        let selected = self.overlay.selected?;
        if self.shown()?.id() != selected.document || self.overlay.selected_record().is_none() {
            return None;
        }
        let block = match selected.key {
            Key::Partition(id) | Key::Coding(id) => id,
            Key::Transform(transform) => transform.block,
        };
        Some((selected.frame.coded_offset, block))
    }

    /// The selected decoder block of the shown document as a bookmark
    /// keeps it, with the decoder revision `codec_revision`.
    #[must_use]
    pub fn saved_block(&self, codec_revision: &str) -> Option<SavedBlock> {
        let selected = self.overlay.selected?;
        if self.shown()?.id() != selected.document || self.overlay.selected_record().is_none() {
            return None;
        }
        Some(SavedBlock {
            codec_revision: codec_revision.to_owned(),
            frame: selected.frame,
            output: selected.output,
            layer: selected.policy,
            key: selected.key,
            point: selected.point,
            map: selected.mode,
            plane: selected.plane,
        })
    }

    /// Selects the frame and the decoder block of `block` in the shown
    /// document. The caller checked the file digest and the decoder
    /// revision. The map shows the block when the evidence of the picture
    /// arrives.
    pub(crate) fn go_to_block(&mut self, block: &SavedBlock) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(at) = self.open_index() else {
            return out;
        };
        self.dirty = true;
        let doc = &mut self.documents[at];
        doc.notice = None;
        if doc.len().is_none_or(|len| block.frame.coded_offset >= len) {
            doc.notice = Some("The bookmark names a byte that this file does not have.".into());
            return out;
        }
        doc.layers.shown = false;
        if doc.layers.select(block.layer) {
            self.invalidate_timeline_policy(at, &mut out);
        }
        self.cancel_timeline_location(at);
        self.select_byte_at(at, block.frame.coded_offset, &mut out);
        let document = self.documents[at].id;
        self.restore_block_selection(
            Some(&History {
                document,
                frame: block.frame,
                output: block.output,
                policy: block.layer,
                key: block.key,
                point: block.point,
                mode: block.map,
                plane: block.plane,
                view: None,
            }),
            &mut out,
        );
        self.timeline_picture = Some((document, Some(block.output)));
        out
    }

    pub(crate) fn sync_overlay(&mut self, picture: Option<BlockPicture>) -> Vec<Effect> {
        let mut out = Vec::new();
        let overlay = &self.overlay;
        let picture = picture.filter(|picture| {
            overlay.mode != Mode::Off
                && self.shown().is_some_and(|doc| {
                    doc.id() == picture.document
                        && doc.layer_decode_selection() == picture.selection
                        && picture.output.coded_offset.is_some_and(|offset| {
                            doc.summary()
                                .and_then(|summary| summary.digest.as_deref())
                                .is_some_and(|digest| offset < digest.bytes)
                        })
                })
        });
        if overlay.picture == picture {
            return out;
        }
        // A pick with a selection is a restore. The region captures do it again.
        if let (Some(old), Some((_, Capture::Point(x, y, view, jump))), None) =
            (overlay.picture, overlay.pending, overlay.selected)
        {
            self.overlay.held_pick = Some((old, x, y, view, jump));
        }
        self.cancel_overlay(&mut out);
        self.overlay.refinement_queue.clear();
        self.overlay.refinement_queries_used = 0;
        self.overlay.picture = picture;
        self.overlay.notice = None;
        self.dirty = true;
        if let Some(picture) = picture {
            if self.overlay.selected.is_some_and(|selected| {
                picture.document != selected.document
                    || picture.selection != selected.policy
                    || !matches_picture(picture, selected.frame)
            }) {
                self.overlay.selected = None;
                self.overlay.clear_coefficients();
            }
            if let (Some(coded_offset), Some(sequence_offset)) =
                (picture.output.coded_offset, picture.output.sequence_offset)
            {
                self.overlay.cache.ensure_scope(CacheScope {
                    document: picture.document,
                    coded_offset,
                    sequence_offset,
                    selection: picture.selection,
                    kind: self.overlay.mode.kind(),
                });
            } else {
                self.overlay.cache.clear();
            }
            let uncovered = self.overlay.uncovered_in_viewport();
            if !uncovered.is_empty() {
                self.overlay.details = None;
                self.enqueue_refinements(uncovered);
                self.dispatch_next_refinement(&mut out);
            } else if self.overlay.details.is_none()
                && let Some(History {
                    key: Key::Transform(id),
                    ..
                }) = self.overlay.selected
                && self.overlay.selected_record().is_some()
            {
                self.request_overlay(Capture::Details(id), &mut out);
            }
            if let Some((old, x, y, view, jump)) = self.overlay.held_pick.take()
                && old.document == picture.document
                && old.output == picture.output
                && old.selection == picture.selection
            {
                self.pick_overlay(Some(picture), Some((x, y)), view, jump, &mut out);
            }
        } else {
            self.overlay.clear_coefficients();
        }
        out
    }

    /// The user moved to another output or document. A held pick, and a
    /// point pick that still waits for its capture, are of the output that
    /// the user left. The preview sync after the navigation must not hold
    /// the pick again, so its capture stops now. A block that the pick
    /// already selected goes too: the preview can return to that output
    /// before a picture of another output clears it. A block that the user
    /// selected by hand stays.
    #[must_use]
    pub(crate) fn forget_held_pick(&mut self) -> Vec<Effect> {
        self.overlay.held_pick = None;
        let jump_block = self.overlay.jump_block.take();
        if jump_block.is_some() && jump_block == self.overlay.selected {
            self.overlay.selected = None;
            self.overlay.details = None;
            self.overlay.clear_coefficients();
            self.dirty = true;
        }
        let mut out = Vec::new();
        if matches!(self.overlay.pending, Some((_, Capture::Point(..)))) {
            self.cancel_overlay(&mut out);
        }
        out
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn change_overlay(
        &mut self,
        input: BlockOverlayInput,
        picture: Option<BlockPicture>,
        point: Option<(u32, u32)>,
        view: Option<HistoryView>,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        // Each action replaces a pick that waits for its picture.
        self.overlay.held_pick = None;
        match input {
            BlockOverlayInput::Mode(index) => {
                let mode = Mode::from_index(index);
                if mode != Mode::Off {
                    self.workbench.task = super::AnalyzeTask::Inspect;
                    if self.workbench.inspect_detail != super::InspectDetail::Entropy {
                        self.workbench.inspect_detail = super::InspectDetail::Summary;
                    }
                    self.workbench.inspector_open = true;
                }
                if self.overlay.mode != mode {
                    let replace = self.overlay.mode == Mode::Off
                        || mode == Mode::Off
                        || self.overlay.mode.kind() != mode.kind()
                        || (self.overlay.cache.is_empty() && !self.overlay.busy());
                    self.overlay.mode = mode;
                    self.overlay.selected = None;
                    self.overlay.details = None;
                    self.overlay.clear_coefficients();
                    self.overlay.notice = None;
                    if replace {
                        self.cancel_overlay(&mut out);
                        self.overlay.clear_picture();
                    }
                    out.extend(self.sync_overlay(picture));
                }
            }
            BlockOverlayInput::Plane(index) => {
                self.overlay.plane = match index {
                    1 => Some(SamplePlane::Y),
                    2 => Some(SamplePlane::U),
                    3 => Some(SamplePlane::V),
                    _ => None,
                };
                self.overlay.selected = None;
                self.overlay.details = None;
                self.overlay.clear_coefficients();
                if self
                    .overlay
                    .pending
                    .is_some_and(|(_, capture)| !matches!(capture, Capture::Region(_)))
                {
                    self.cancel_overlay(&mut out);
                }
                if self.overlay.pending.is_none() {
                    self.dispatch_next_refinement(&mut out);
                }
            }
            BlockOverlayInput::Tool(index) => self.overlay.tool = index.clamp(0, 3),
            BlockOverlayInput::Pick { .. } => {
                self.pick_overlay(picture, point, view, false, &mut out);
            }
            BlockOverlayInput::Select(index) => {
                if let Ok(index) = usize::try_from(index) {
                    self.select_overlay_index(index, view, &mut out);
                }
            }
            BlockOverlayInput::Move(step) => {
                let records = self.overlay.records();
                if !records.is_empty() {
                    let selected = self.overlay.selected.and_then(|selected| {
                        records.iter().position(|(_, key)| *key == selected.key)
                    });
                    let index = selected.map_or(0, |selected| {
                        selected
                            .saturating_add_signed(step as isize)
                            .min(records.len() - 1)
                    });
                    self.select_overlay_index(index, view, &mut out);
                }
            }
            BlockOverlayInput::ReadCoefficients => {
                if !self.overlay.busy()
                    && let Some(id) = self.overlay.transform_selection()
                {
                    self.overlay.clear_coefficients();
                    self.request_overlay(Capture::Coefficients(id), &mut out);
                }
            }
            BlockOverlayInput::SelectCoefficient(index) => {
                if let Ok(index) = usize::try_from(index)
                    && self
                        .overlay
                        .coefficients()
                        .is_some_and(|(_, values)| index < values.quantized.len())
                {
                    self.overlay.coefficient_index = index;
                }
            }
            BlockOverlayInput::MoveCoefficient(step) => {
                if let Some((_, values)) = self.overlay.coefficients() {
                    self.overlay.coefficient_index = self
                        .overlay
                        .coefficient_index
                        .saturating_add_signed(step as isize)
                        .min(values.quantized.len() - 1);
                }
            }
            BlockOverlayInput::SelectParent => {
                if let Some((parent_key, parent_rect)) = self.overlay.parent_key() {
                    let point = self
                        .overlay
                        .selected
                        .map_or((parent_rect.x, parent_rect.y), |s| s.point);
                    self.select_overlay(parent_key, point, view, &mut out);
                }
            }
            BlockOverlayInput::Stop => {
                self.cancel_overlay(&mut out);
                self.overlay.refinement_queue.clear();
                self.overlay.notice = Some("Block capture stopped.".to_owned());
            }
        }
        // The picture sync of the action can hold the pick that it replaces.
        self.overlay.held_pick = None;
        self.dirty = true;
        out
    }

    /// Selects the coding block that owns a native sample in this output.
    pub(crate) fn select_mismatch_block(
        &mut self,
        picture: Option<BlockPicture>,
        point: SamplePoint,
        view: Option<HistoryView>,
    ) -> Vec<Effect> {
        // The Tools map contains coding records, so a partition cannot stand
        // in for a missing coding block.
        let mut out = self.change_overlay(BlockOverlayInput::Mode(5), picture, None, view);
        let plane = match point.plane {
            SamplePlane::Y => 1,
            SamplePlane::U => 2,
            SamplePlane::V => 3,
        };
        out.extend(self.change_overlay(BlockOverlayInput::Plane(plane), picture, None, view));
        self.overlay.jump_block = None;
        if let Some(coordinate) = picture.and_then(|picture| picture.viewport.native_point(point)) {
            self.pick_overlay(picture, Some(coordinate), view, true, &mut out);
        } else {
            self.overlay.notice = Some("This output has no block evidence for the sample.".into());
        }
        out
    }

    fn pick_overlay(
        &mut self,
        picture: Option<BlockPicture>,
        point: Option<(u32, u32)>,
        view: Option<HistoryView>,
        jump: bool,
        out: &mut Vec<Effect>,
    ) {
        // The point belongs to `picture`. The overlay can still hold an older
        // picture, or none after Analyze was hidden, when no mode change synced it.
        out.extend(self.sync_overlay(picture));
        let point = point.filter(|_| picture.is_some() && self.overlay.picture == picture);
        let covered = point.is_some_and(|(x, y)| self.overlay.cache.is_point_covered(x, y));
        let selected = point.and_then(|(x, y)| self.overlay.hit(x, y));
        match (point, selected) {
            (Some((x, y)), _) if !covered => {
                self.overlay.selected = None;
                self.overlay.details = None;
                self.overlay.clear_coefficients();
                self.request_overlay(Capture::Point(x, y, view, jump), out);
            }
            (Some(point), Some(key)) => {
                self.select_overlay(key, point, view, out);
                self.note_jump_block(jump);
            }
            _ => {
                self.overlay.selected = None;
                self.overlay.details = None;
                self.overlay.clear_coefficients();
                self.overlay.notice = Some("No decoded region at this point.".to_owned());
            }
        }
    }

    /// Marks the current selection as the block of the mismatch jump when a
    /// pick of that jump made it.
    /// A hand pick removes the mark, also when it selects the same block
    /// again, so leaving the output keeps that selection.
    fn note_jump_block(&mut self, jump: bool) {
        self.overlay.jump_block = if jump { self.overlay.selected } else { None };
    }

    fn select_overlay_index(
        &mut self,
        index: usize,
        view: Option<HistoryView>,
        out: &mut Vec<Effect>,
    ) {
        if let Some(&(record, key)) = self.overlay.records().get(index)
            && let Some(rect) = record.visible
            && let Some(crop) = self
                .overlay
                .picture
                .and_then(|picture| picture.viewport.region())
        {
            self.select_overlay(key, (rect.x.max(crop.x), rect.y.max(crop.y)), view, out);
        }
    }

    fn select_overlay(
        &mut self,
        key: Key,
        point: (u32, u32),
        view: Option<HistoryView>,
        out: &mut Vec<Effect>,
    ) {
        let Some(picture) = self.overlay.picture else {
            return;
        };
        let Some(frame) = self.overlay.cache.frame() else {
            return;
        };
        if self
            .overlay
            .selected
            .is_some_and(|s| s.key == key && s.frame == frame)
        {
            return;
        }
        let selected = History {
            document: picture.document,
            frame,
            output: picture.output.ordinal,
            policy: picture.selection,
            key,
            point,
            mode: self.overlay.mode,
            plane: self.overlay.plane,
            view,
        };
        self.overlay.selected = Some(selected);
        if let Some(doc) = self.documents.get_mut(self.shown) {
            doc.remember_selection();
            doc.history[doc.at].block = Some(selected);
        }
        self.overlay.notice = None;
        self.overlay.details = None;
        self.overlay.clear_coefficients();
        self.request_selected_details(out);
    }

    fn enqueue_refinements(&mut self, rects: Vec<BlockRect>) {
        let focus = self.overlay.selected.map(|s| s.point);
        for rect in rects {
            if focus.is_some_and(|(x, y)| rect_contains_point(rect, x, y)) {
                self.overlay.refinement_queue.push_front(rect);
            } else {
                self.overlay.refinement_queue.push_back(rect);
            }
        }
    }

    fn dispatch_next_refinement(&mut self, out: &mut Vec<Effect>) -> bool {
        let viewport = self
            .overlay
            .picture
            .and_then(|p| p.viewport.region())
            .map(block_rect);
        while let Some(next) = self.overlay.refinement_queue.pop_front() {
            let Some(clipped) = viewport.and_then(|vp| intersect_rect(next, vp)) else {
                continue;
            };
            if self.overlay.cache.is_rect_covered(clipped) {
                continue;
            }
            if self.overlay.refinement_queries_used >= MAX_REFINEMENT_QUERIES_PER_VIEW {
                self.overlay.refinement_queue.push_front(clipped);
                return false;
            }
            self.overlay.refinement_queries_used += 1;
            self.request_overlay(Capture::Region(clipped), out);
            return true;
        }
        false
    }

    fn request_selected_details(&mut self, out: &mut Vec<Effect>) {
        let Some(selected) = self.overlay.selected else {
            return;
        };
        match selected.key {
            Key::Transform(id) => self.request_overlay(Capture::Details(id), out),
            Key::Coding(block)
                if self.overlay.selected_motion().is_none()
                    && self.overlay.selected_record().is_some_and(|record| {
                        matches!(
                            record.data,
                            BlockData::Coding {
                                prediction: Some(
                                    BlockPrediction::Inter { .. } | BlockPrediction::IntraBlockCopy
                                ),
                                ..
                            }
                        )
                    }) =>
            {
                let (x, y) = selected.point;
                self.request_overlay(Capture::Motion(block, x, y), out);
            }
            _ => {}
        }
    }

    fn request_overlay(&mut self, capture: Capture, out: &mut Vec<Effect>) {
        let Some(picture) = self.overlay.picture else {
            return;
        };
        let Some(coded_offset) = picture.output.coded_offset else {
            return;
        };
        let region = match capture {
            Capture::Region(rect) => Some(rect),
            Capture::Point(x, y, ..) | Capture::Motion(_, x, y) => Some(BlockRect {
                x,
                y,
                width: 1,
                height: 1,
            }),
            Capture::Details(_) | Capture::Coefficients(_) => None,
        };
        let detail = match capture {
            Capture::Details(id) | Capture::Coefficients(id) => Some(id),
            _ => None,
        };
        let query = BlockQuery {
            coded_offset,
            selection: picture.selection,
            kind: match capture {
                Capture::Motion(..) => BlockEvidenceKind::Coding,
                Capture::Coefficients(_) => BlockEvidenceKind::Coefficients,
                _ => self.overlay.mode.kind(),
            },
            region,
            detail,
            max_events: if detail.is_some() {
                1
            } else {
                MAX_BLOCK_RECORDS
            },
            max_bytes: MAX_BLOCK_BYTES,
        };
        self.preempt_overlay(out);
        let request = self.send(picture.document, Asked::Overlay(query), out, |document| {
            Command::AnalysisBlocks { document, query }
        });
        self.overlay.pending = Some((request, capture));
        self.overlay.notice = None;
    }

    fn preempt_overlay(&mut self, out: &mut Vec<Effect>) {
        if let Some((_, Capture::Region(rect))) = self.overlay.pending {
            self.overlay.refinement_queue.push_front(rect);
        }
        self.cancel_overlay(out);
    }

    pub(super) fn cancel_overlay(&mut self, out: &mut Vec<Effect>) {
        let Some((request, _)) = self.overlay.pending.take() else {
            return;
        };
        if let Some((document, _)) = self.stop_request(request) {
            self.send(document, Asked::Cancel, out, |document| {
                Command::AnalysisCancelBlocks {
                    document,
                    blocks: request,
                }
            });
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn accept_overlay(
        &mut self,
        request: u64,
        query: BlockQuery,
        evidence: Box<BlockEvidence>,
        out: &mut Vec<Effect>,
    ) {
        let Some((id, capture)) = self.overlay.pending else {
            return;
        };
        if id != request {
            return;
        }
        self.overlay.pending = None;
        if !evidence.matches(query)
            || evidence.frame.is_some_and(|actual| {
                self.overlay
                    .picture
                    .is_none_or(|picture| !matches_picture(picture, actual))
            })
        {
            self.overlay.notice =
                Some("The decoder returned evidence for a different region.".to_owned());
            return;
        }
        match capture {
            Capture::Region(rect) => {
                let evicted = self.overlay.cache.insert(rect, &evidence);
                let viewport = self
                    .overlay
                    .picture
                    .and_then(|p| p.viewport.region())
                    .map(block_rect);
                if let Some(vp) = viewport {
                    let lost: Vec<BlockRect> = evicted
                        .into_iter()
                        .filter_map(|old| intersect_rect(old, vp))
                        .flat_map(|gap| self.overlay.cache.uncovered_rects(gap))
                        .collect();
                    if !lost.is_empty() {
                        self.enqueue_refinements(lost);
                    }
                }
                if evidence.coverage == BlockCoverage::Truncated {
                    let min_split = viewport
                        .filter(|vp| vp.width <= 64 && vp.height <= 64)
                        .map_or(16, |_| 8);
                    if let Some([first, second]) = split_rect(rect, min_split) {
                        let pieces = [first, second]
                            .into_iter()
                            .filter_map(|piece| viewport.and_then(|vp| intersect_rect(piece, vp)))
                            .collect();
                        self.enqueue_refinements(pieces);
                    }
                }
                if !self.dispatch_next_refinement(out)
                    && let Some(selected) = self.overlay.selected
                {
                    if self.overlay.selected_record().is_none() {
                        let (x, y) = selected.point;
                        if !self.overlay.cache.is_point_covered(x, y)
                            && self
                                .overlay
                                .picture
                                .and_then(|p| p.viewport.region())
                                .is_some_and(|region| rect_contains_point(block_rect(region), x, y))
                        {
                            self.request_overlay(Capture::Point(x, y, selected.view, false), out);
                        }
                    } else {
                        self.request_selected_details(out);
                    }
                }
            }
            Capture::Point(x, y, view, jump) => {
                self.overlay.cache.insert(
                    BlockRect {
                        x,
                        y,
                        width: 1,
                        height: 1,
                    },
                    &evidence,
                );
                if self.overlay.selected.is_some() {
                    if self.overlay.selected_record().is_some() {
                        self.request_selected_details(out);
                    }
                } else if let Some(key) = self.overlay.hit(x, y) {
                    self.select_overlay(key, (x, y), view, out);
                    self.note_jump_block(jump);
                } else {
                    self.overlay.notice =
                        Some("This capture returned no decoder record for the point.".to_owned());
                }
            }
            Capture::Details(id) => {
                if self
                    .overlay
                    .selected
                    .is_some_and(|s| s.key == Key::Transform(id))
                {
                    self.overlay.details = Some(evidence);
                }
            }
            Capture::Coefficients(id) => {
                if self.overlay.transform_selection() == Some(id) {
                    if evidence.coefficients.is_none() {
                        self.overlay.notice = Some(match evidence.coverage {
                            BlockCoverage::Truncated => "The capture reached its limit before it returned a coefficient grid.",
                            BlockCoverage::Cancelled => "Coefficient capture stopped.",
                            BlockCoverage::DecodeFailed => "The decoder failed during coefficient capture.",
                            BlockCoverage::AllocationFailed => "The decoder could not allocate the coefficient grid.",
                            _ => "No coefficient grid is available for this transform.",
                        }.to_owned());
                    }
                    self.overlay.coefficient_reply = self
                        .documents
                        .get(self.shown)
                        .and_then(|document| CoefficientCapture::new(evidence, document))
                        .map(Box::new);
                }
            }
            Capture::Motion(block, _, _) => {
                if self.overlay.selected.is_some_and(|selected| {
                    selected.key == Key::Coding(block) && evidence.frame == Some(selected.frame)
                }) {
                    self.overlay.details = Some(evidence);
                }
            }
        }
        if self.overlay.pending.is_none() {
            self.dispatch_next_refinement(out);
        }
    }

    pub(super) fn fail_overlay(
        &mut self,
        request: u64,
        code: Option<AnalysisFailure>,
        message: &str,
        out: &mut Vec<Effect>,
    ) {
        if let Some((pending, capture)) = self.overlay.pending
            && pending == request
        {
            self.overlay.pending = None;
            let stop_queue = code == Some(AnalysisFailure::Cancelled)
                || matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                )
                || matches!(capture, Capture::Region(_));
            if stop_queue {
                self.overlay.refinement_queue.clear();
            }
            self.overlay.notice = Some(if code == Some(AnalysisFailure::Cancelled) {
                "Block capture stopped.".to_owned()
            } else {
                format!("Studio could not read block evidence. {message}")
            });
            if !stop_queue {
                self.dispatch_next_refinement(out);
            }
        }
    }

    pub(super) fn restore_block_selection(
        &mut self,
        selected: Option<&History>,
        out: &mut Vec<Effect>,
    ) {
        if self.overlay.selected.as_ref() != selected {
            self.cancel_overlay(out);
            self.overlay.end();
            self.overlay.selected = selected.copied();
            if let Some(selected) = selected {
                self.overlay.mode = selected.mode;
                self.overlay.plane = selected.plane;
            }
        }
    }
}

fn matches_picture(picture: BlockPicture, frame: BlockFrame) -> bool {
    picture.output.coded_offset == Some(frame.coded_offset)
        && picture.output.sequence_offset == Some(frame.sequence_offset)
}

pub(crate) const fn geometry(record: &BlockRecord) -> BlockRect {
    match &record.data {
        BlockData::Transform { transform } => transform.luma_coded,
        _ => record.id.coded,
    }
}

pub(crate) const fn sample_rect(rect: BlockRect) -> SampleRect {
    SampleRect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

const fn block_rect(rect: SampleRect) -> BlockRect {
    BlockRect {
        x: rect.x,
        y: rect.y,
        width: rect.width,
        height: rect.height,
    }
}

fn eligible(mode: Mode, plane: SamplePlane, record: &BlockRecord) -> bool {
    if let BlockData::Transform { transform } = &record.data {
        return mode == Mode::Transforms && transform.id.plane == plane;
    }
    match (&record.data, mode) {
        (BlockData::Partition { .. }, Mode::Partitions) => {}
        (
            BlockData::Coding { has_chroma, .. },
            Mode::Partitions | Mode::Quantizer | Mode::Segment | Mode::Tools,
        ) => {
            if record.id.tree == BlockTree::Shared && plane != SamplePlane::Y && !has_chroma {
                return false;
            }
        }
        _ => return false,
    }
    tree_visible(plane, record.id.tree)
}

const fn tree_visible(plane: SamplePlane, tree: BlockTree) -> bool {
    match tree {
        BlockTree::Shared => true,
        BlockTree::Luma => matches!(plane, SamplePlane::Y),
        BlockTree::Chroma => !matches!(plane, SamplePlane::Y),
    }
}

#[cfg(test)]
mod tests {
    use studio_domain::blocks::{
        BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockId,
        BlockQuery, BlockRecord, BlockRect, BlockTree, MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS,
    };
    use studio_domain::identity::DecodeLayers;
    use studio_domain::job::ChromaLayout;
    use studio_domain::layers::LayerDecodeSelection;
    use studio_domain::preview::{
        ColorBasis, ColorMatrix, DocumentPictureInfo, OutputEvent, PictureHeader, PictureOptions,
        PictureOrigin, PictureView, SampleRect,
    };

    use super::*;
    use crate::preview::BlockViewport;

    #[test]
    fn mismatch_without_block_evidence_has_no_selection() {
        let mut analysis = Analysis::new();
        let point = SamplePoint {
            plane: SamplePlane::Y,
            x: 17,
            y: 9,
        };
        assert_eq!(analysis.select_mismatch_block(None, point, None), []);
        assert_eq!(analysis.selected_block(), None);
        assert_eq!(
            analysis.overlay().notice.as_deref(),
            Some("This output has no block evidence for the sample.")
        );
    }

    #[test]
    fn a_pick_that_the_overlay_cannot_use_says_so() {
        let mut analysis = Analysis::new();
        let _ = analysis.change_overlay(BlockOverlayInput::Mode(5), None, None, None);
        let pick = BlockOverlayInput::Pick {
            x: 17,
            y: 9,
            width: 64,
            height: 36,
        };
        assert_eq!(analysis.change_overlay(pick, None, Some((17, 9)), None), []);
        assert_eq!(analysis.selected_block(), None);
        assert_eq!(
            analysis.overlay().notice.as_deref(),
            Some("No decoded region at this point.")
        );
    }

    fn test_viewport() -> BlockViewport {
        let header = PictureHeader {
            planar: false,
            generation: 1,
            origin: PictureOrigin::Document,
            output: None,
            options: PictureOptions::default(),
            document_info: Some(Box::new(DocumentPictureInfo {
                bit_depth: 8,
                chroma: ChromaLayout::Yuv420,
                coded_width: 64,
                coded_height: 64,
                y: SampleRect {
                    x: 0,
                    y: 0,
                    width: 64,
                    height: 64,
                },
                u: Some(SampleRect {
                    x: 0,
                    y: 0,
                    width: 32,
                    height: 32,
                }),
                v: Some(SampleRect {
                    x: 0,
                    y: 0,
                    width: 32,
                    height: 32,
                }),
                color: None,
                chroma_position: None,
                film_grain: false,
            })),
            frame: 0,
            time: None,
            frame_count: Some(1),
            width: 64,
            height: 64,
            frame_width: 64,
            frame_height: 64,
            view: PictureView::Fit,
            basis: ColorBasis {
                matrix: ColorMatrix::Bt709,
                assumed: false,
            },
        };
        BlockViewport::from_header(&header).unwrap_or_else(|| unreachable!("valid block viewport"))
    }

    const fn block_id(width: u32, height: u32) -> BlockId {
        BlockId {
            tile: 0,
            tree: BlockTree::Shared,
            coded: BlockRect {
                x: 0,
                y: 0,
                width,
                height,
            },
        }
    }

    #[test]
    fn parent_partition_is_available_in_coding_oriented_overlay_modes() {
        let frame = BlockFrame {
            coded_offset: 71,
            sequence_offset: 47,
            layers: DecodeLayers {
                extended: 0,
                embedded: 0,
                temporal: 0,
            },
        };
        let parent_id = block_id(64, 64);
        let child_id = block_id(32, 64);
        let parent_rec = BlockRecord {
            id: parent_id,
            visible: Some(parent_id.coded),
            parent: None,
            data: BlockData::Partition {
                split: "PARTITION_VERT".to_owned(),
            },
        };
        let child_rec = BlockRecord {
            id: child_id,
            visible: Some(child_id.coded),
            parent: Some(parent_id),
            data: BlockData::Coding {
                prediction: None,
                segment: 0,
                qindex: 64,
                has_chroma: true,
            },
        };
        let evidence = BlockEvidence {
            query: BlockQuery {
                coded_offset: 71,
                selection: LayerDecodeSelection::Default,
                kind: BlockEvidenceKind::Structure,
                region: Some(parent_id.coded),
                detail: None,
                max_events: MAX_BLOCK_RECORDS,
                max_bytes: MAX_BLOCK_BYTES,
            },
            frame: Some(frame),
            replayed_through: 100,
            coverage: BlockCoverage::Complete,
            records: vec![parent_rec, child_rec],
            coefficients: None,
            stages: Vec::new(),
            operation: None,
            entropy: None,
        };
        let mut overlay = Overlay {
            mode: Mode::Quantizer,
            picture: Some(BlockPicture {
                document: 1,
                selection: LayerDecodeSelection::Default,
                output: OutputEvent {
                    ordinal: 0,
                    unit_offset: 0,
                    unit_len: 100,
                    coded_offset: Some(71),
                    showing_offset: Some(71),
                    sequence_offset: Some(47),
                    extended_layer: 0,
                    embedded_layer: 0,
                    temporal_layer: 0,
                    interval: None,
                },
                viewport: test_viewport(),
            }),
            selected: Some(History {
                document: 1,
                output: 0,
                policy: LayerDecodeSelection::Default,
                frame,
                mode: Mode::Quantizer,
                plane: None,
                key: Key::Coding(child_id),
                point: (0, 0),
                view: None,
            }),
            ..Overlay::default()
        };
        let _ = overlay.cache.insert(parent_id.coded, &evidence);
        assert!(overlay.can_select_parent());
        assert_eq!(
            overlay.parent_key(),
            Some((Key::Partition(parent_id), parent_id.coded))
        );
    }
}
