// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Scoped block selection for the current Analyze picture.

use std::cell::RefCell;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::{
    BlockCoefficients, BlockCoverage, BlockData, BlockEvidence, BlockEvidenceKind, BlockFrame,
    BlockId, BlockMotion, BlockQuery, BlockRecord, BlockRect, BlockTransformDetails,
    BlockTransformId, BlockTree, MAX_BLOCK_BYTES, MAX_BLOCK_RECORDS,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{SamplePlane, SamplePoint, SampleRect};
use studio_domain::protocol::Command;

use super::block_map::{FrameMap, Scope, geometry};
use super::coefficients::CoefficientCapture;
use super::{Analysis, Asked, Effect};
use crate::preview::{BlockPicture, BlockViewport, HistoryView};

const WRONG_REGION: &str = "The decoder returned evidence for a different region.";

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

    /// The evidence for the map. The maps of the block structure share one
    /// capture, which also has the parents and the motion of their blocks.
    pub(crate) const fn kind(self) -> BlockEvidenceKind {
        match self {
            Self::Transforms => BlockEvidenceKind::Transforms,
            _ => BlockEvidenceKind::Structure,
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
    /// The records of the whole frame.
    Frame(Scope),
    /// The details and the coefficients of the selected transform.
    Coefficients(BlockTransformId),
}

/// A point pick that waits for the records of its frame.
#[derive(Debug, Clone, Copy)]
struct HeldPick {
    picture: BlockPicture,
    point: (u32, u32),
    view: Option<HistoryView>,
    /// The pick of a mismatch jump.
    jump: bool,
}

/// What selects the records in view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListingKey {
    pub(crate) mode: Mode,
    pub(crate) plane: SamplePlane,
    viewport: BlockViewport,
    /// A selected record that the map does not show itself, such as the
    /// parent partition of a block on the quantizer map.
    extra: Option<usize>,
}

/// The records of the map that meet the painted crop, in list order.
#[derive(Debug)]
pub(crate) struct Listing {
    pub(crate) key: ListingKey,
    pub(crate) map: Arc<FrameMap>,
    /// Indices of the records in the map, in ascending order.
    pub(crate) rows: Vec<usize>,
}

impl Listing {
    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn record(&self, row: usize) -> Option<&BlockRecord> {
        self.map.records().get(*self.rows.get(row)?)
    }

    /// The row of a record of the map.
    pub(crate) fn row_of(&self, record: usize) -> Option<usize> {
        self.rows.binary_search(&record).ok()
    }

    pub(crate) const fn viewport(&self) -> BlockViewport {
        self.key.viewport
    }
}

#[derive(Debug, Default)]
pub(crate) struct Overlay {
    pub(crate) mode: Mode,
    pub(crate) plane: Option<SamplePlane>,
    pub(crate) tool: i32,
    pub(crate) picture: Option<BlockPicture>,
    map: Option<(Scope, Arc<FrameMap>)>,
    /// The last result of [`Self::listing`].
    listing: RefCell<Option<Arc<Listing>>>,
    /// The scope of a capture that stopped or failed. Only an action of the
    /// user reads it again.
    ended: Option<Scope>,
    /// The details of the selected transform.
    details: Option<BlockTransformDetails>,
    coefficient_reply: Option<Arc<CoefficientCapture>>,
    /// The coefficient capture of the selection ended without values.
    coefficients_ended: bool,
    pub(crate) coefficient_index: usize,
    pub(crate) selected: Option<History>,
    pending: Option<(u64, Capture)>,
    held_pick: Option<HeldPick>,
    /// The block that the pick of a mismatch jump selected. A selection that
    /// the user made by hand never is.
    jump_block: Option<History>,
    pub(crate) notice: Option<String>,
    /// The picture on screen is the one before `picture`, so its outlines
    /// stay.
    pub(crate) kept: bool,
    /// The user turned the overlay off while Entropy was on screen, so that
    /// panel does not turn it on again.
    pub(super) off_for_entropy: bool,
}

impl Overlay {
    pub(crate) const fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// The records of the frame are on their way.
    pub(crate) const fn reads_frame(&self) -> bool {
        self.picture.is_some() && matches!(self.pending, Some((_, Capture::Frame(_))))
    }

    /// The records of the frame that the picture shows, after their capture.
    pub(crate) fn map(&self) -> Option<&Arc<FrameMap>> {
        self.map
            .as_ref()
            .filter(|(scope, _)| self.scope() == Some(*scope))
            .map(|(_, map)| map)
    }

    /// The complete records that already answer `query`.
    pub(super) fn frame_map_for(&self, document: u64, query: BlockQuery) -> Option<Arc<FrameMap>> {
        self.map
            .as_ref()
            .filter(|(scope, map)| {
                scope.document == document
                    && map.coverage() == BlockCoverage::Complete
                    && map.matches(query)
            })
            .map(|(_, map)| Arc::clone(map))
    }

    /// What a capture for the picture and the mode has to answer.
    fn scope(&self) -> Option<Scope> {
        let picture = self.picture?;
        Some(Scope {
            document: picture.document,
            coded_offset: picture.output.coded_offset?,
            sequence_offset: picture.output.sequence_offset?,
            selection: picture.selection,
            kind: self.mode.kind(),
        })
    }

    pub(crate) fn active_plane(&self) -> Option<SamplePlane> {
        self.plane
            .or(self.picture.map(|picture| picture.viewport.plane()))
    }

    /// The records in view. The list is made again only when the map, the
    /// view, the mode or the plane changes.
    pub(crate) fn listing(&self) -> Option<Arc<Listing>> {
        let map = self.map()?;
        let plane = self.active_plane()?;
        let extra = self.selected_index().filter(|&index| {
            let record = &map.records()[index];
            !eligible(self.mode, plane, record) && tree_visible(plane, record.id.tree)
        });
        let key = ListingKey {
            mode: self.mode,
            plane,
            viewport: self.picture?.viewport,
            extra,
        };
        let mut last = self.listing.borrow_mut();
        if let Some(listing) = &*last
            && listing.key == key
            && Arc::ptr_eq(&listing.map, map)
        {
            return Some(Arc::clone(listing));
        }
        let rows = map
            .records()
            .iter()
            .enumerate()
            .filter(|(index, record)| {
                (eligible(self.mode, plane, record) || extra == Some(*index))
                    && record
                        .visible
                        .is_some_and(|rect| key.viewport.project(sample_rect(rect)).is_some())
            })
            .map(|(index, _)| index)
            .collect();
        let listing = Arc::new(Listing {
            key,
            map: Arc::clone(map),
            rows,
        });
        *last = Some(Arc::clone(&listing));
        Some(listing)
    }

    pub(crate) fn can_select_parent(&self) -> bool {
        self.parent_key().is_some()
    }

    fn parent_key(&self) -> Option<(Key, BlockRect)> {
        let map = self.map()?;
        let parent = &map.records()[map.partition(self.selected_record()?.parent?)?];
        self.shows(parent)
            .then(|| (Key::Partition(parent.id), geometry(parent)))
    }

    /// Whether a record is in the tree of the plane and in the painted crop.
    fn shows(&self, record: &BlockRecord) -> bool {
        self.active_plane()
            .is_some_and(|plane| tree_visible(plane, record.id.tree))
            && self
                .picture
                .zip(record.visible)
                .is_some_and(|(picture, rect)| {
                    picture.viewport.project(sample_rect(rect)).is_some()
                })
    }

    fn hit(&self, x: u32, y: u32) -> Option<Key> {
        let listing = self.listing()?;
        listing
            .rows
            .iter()
            .map(|&index| &listing.map.records()[index])
            .filter(|record| record.visible.is_some_and(|rect| contains(rect, x, y)))
            .min_by_key(|record| {
                let rect = geometry(record);
                (
                    matches!(record.data, BlockData::Partition { .. }),
                    u64::from(rect.width) * u64::from(rect.height),
                    record.id.tile,
                    rect.y,
                    rect.x,
                )
            })
            .and_then(Key::of)
    }

    /// The selection of `key` at `point` in the shown frame.
    fn selection(&self, key: Key, point: (u32, u32), view: Option<HistoryView>) -> Option<History> {
        let picture = self.picture?;
        Some(History {
            document: picture.document,
            frame: self.map()?.frame()?,
            output: picture.output.ordinal,
            policy: picture.selection,
            key,
            point,
            mode: self.mode,
            plane: self.plane,
            view,
        })
    }

    /// The selected record in the map, in view or not.
    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected?;
        let map = self.map()?;
        if self.picture?.document != selected.document
            || self.picture?.selection != selected.policy
            || map.frame() != Some(selected.frame)
        {
            return None;
        }
        match selected.key {
            Key::Partition(id) => map.partition(id),
            Key::Coding(id) => map.coding(id),
            Key::Transform(id) => map.transform(id),
        }
    }

    /// The selected record, when the painted crop shows it.
    pub(crate) fn selected_record(&self) -> Option<&BlockRecord> {
        let record = &self.map()?.records()[self.selected_index()?];
        self.shows(record).then_some(record)
    }

    /// The row of the selected record in the list.
    pub(crate) fn selected_row(&self, listing: &Listing) -> Option<usize> {
        listing.row_of(self.selected_index()?)
    }

    pub(crate) fn selected_motion(&self) -> Option<BlockMotion> {
        let Key::Coding(block) = self.selected?.key else {
            return None;
        };
        self.selected_index()?;
        let map = self.map()?;
        match map.records()[map.motion(block)?].data {
            BlockData::Motion { motion } => Some(motion),
            _ => None,
        }
    }

    pub(crate) fn transform_selection(&self) -> Option<BlockTransformId> {
        match self.selected_record()?.data {
            BlockData::Transform { ref transform } => Some(transform.id),
            _ => None,
        }
    }

    pub(crate) fn selected_transform_details(&self) -> Option<&BlockTransformDetails> {
        self.transform_selection()?;
        self.details.as_ref()
    }

    pub(crate) fn coefficients(&self) -> Option<(&Arc<CoefficientCapture>, &BlockCoefficients)> {
        let selected = self.selected?;
        let capture = self.coefficient_reply.as_ref()?;
        let reply = &capture.evidence;
        let values = reply.coefficients.as_deref()?;
        (reply.frame == Some(selected.frame)
            && reply.query.selection == selected.policy
            && self.transform_selection() == Some(values.id))
        .then_some((capture, values))
    }

    /// The capture for the selected transform ended without coefficients, so
    /// only the user reads it again.
    pub(crate) const fn can_read_coefficients(&self) -> bool {
        self.coefficients_ended && self.pending.is_none()
    }

    fn clear_coefficients(&mut self) {
        self.details = None;
        self.coefficient_reply = None;
        self.coefficients_ended = false;
        self.coefficient_index = 0;
    }

    fn clear_selection(&mut self) {
        self.selected = None;
        self.clear_coefficients();
    }

    fn clear_picture(&mut self) {
        self.picture = None;
        self.map = None;
        self.listing.take();
        self.ended = None;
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

    /// The document of the map or of the capture that runs.
    fn captured_document(&self) -> Option<u64> {
        match self.pending {
            Some((_, Capture::Frame(scope))) => Some(scope.document),
            _ => self.map.as_ref().map(|(scope, _)| scope.document),
        }
    }

    /// Records that a capture ended without its evidence, and why.
    fn end_capture(&mut self, capture: Capture, notice: &str) {
        let hint = match capture {
            Capture::Frame(scope) => {
                self.ended = Some(scope);
                self.held_pick = None;
                " Select a point in the picture to read the frame again."
            }
            Capture::Coefficients(_) => {
                self.coefficients_ended = true;
                ""
            }
        };
        self.notice = Some(format!("{notice}{hint}"));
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
        self.overlay.picture = picture;
        self.dirty = true;
        let Some(picture) = picture else {
            // The preview has no picture to inspect while it reads another
            // size or view of the same output, so the map and its capture stay.
            // They end with their document.
            if self.shown().map(super::Document::id) != self.overlay.captured_document() {
                self.cancel_overlay(&mut out);
                self.overlay.map = None;
                self.overlay.held_pick = None;
            }
            return out;
        };
        if self.overlay.selected.is_some_and(|selected| {
            picture.document != selected.document
                || picture.selection != selected.policy
                || !matches_picture(picture, selected.frame)
        }) {
            self.overlay.clear_selection();
        }
        if self.overlay.held_pick.is_some_and(|held| {
            held.picture.document != picture.document
                || held.picture.output != picture.output
                || held.picture.selection != picture.selection
        }) {
            self.overlay.held_pick = None;
        }
        let scope = self.overlay.scope();
        if self.overlay.ended != scope {
            self.overlay.ended = None;
            self.overlay.notice = None;
        }
        if self.overlay.map().is_none() {
            self.overlay.map = scope.and_then(|scope| Some((scope, self.read_frame(scope)?)));
            if self.overlay.map.is_some() {
                // A capture of an earlier picture must not replace the map.
                self.cancel_overlay(&mut out);
            }
            if self.overlay.map.is_none() && self.overlay.ended.is_none() {
                self.request_frame(&mut out);
            }
        }
        self.settle_frame(&mut out);
        out
    }

    /// Whether the previous picture is on screen, with its outlines.
    pub(crate) const fn keep_outlines(&mut self, kept: bool) {
        self.dirty |= self.overlay.kept != kept;
        self.overlay.kept = kept;
    }

    /// The user moved to another output or document. A held pick is of the
    /// output that the user left. A block that the pick of a mismatch jump
    /// already selected goes too: the preview can return to that output
    /// before a picture of another output clears it. A block that the user
    /// selected by hand stays.
    pub(crate) fn forget_held_pick(&mut self) {
        self.overlay.held_pick = None;
        let jump_block = self.overlay.jump_block.take();
        if jump_block.is_some() && jump_block == self.overlay.selected {
            self.overlay.clear_selection();
            self.dirty = true;
        }
    }

    fn set_overlay_mode(
        &mut self,
        mode: Mode,
        picture: Option<BlockPicture>,
        out: &mut Vec<Effect>,
    ) {
        if mode != Mode::Off {
            self.workbench.task = super::AnalyzeTask::Inspect;
            // These panels follow the selected block or pixel too.
            if !matches!(
                self.workbench.inspect_detail,
                super::InspectDetail::Entropy | super::InspectDetail::Stages
            ) {
                self.workbench.inspect_detail = super::InspectDetail::Summary;
            }
            self.workbench.inspector_open = true;
        }
        if self.overlay.mode != mode {
            // A change of the map also reads an incomplete frame again.
            let kept = self.overlay.busy()
                || self
                    .overlay
                    .map()
                    .is_some_and(|map| map.coverage() == BlockCoverage::Complete);
            let replace = self.overlay.mode == Mode::Off
                || mode == Mode::Off
                || self.overlay.mode.kind() != mode.kind()
                || !kept;
            self.overlay.mode = mode;
            self.overlay.clear_selection();
            self.overlay.notice = None;
            if replace {
                self.cancel_overlay(out);
                self.overlay.clear_picture();
            } else {
                self.cancel_coefficients(out);
            }
            out.extend(self.sync_overlay(picture));
        }
    }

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
                self.overlay.off_for_entropy = mode == Mode::Off
                    && self.workbench.task == super::AnalyzeTask::Inspect
                    && self.workbench.inspect_detail == super::InspectDetail::Entropy;
                self.set_overlay_mode(mode, picture, &mut out);
            }
            BlockOverlayInput::Plane(index) => {
                self.overlay.plane = match index {
                    1 => Some(SamplePlane::Y),
                    2 => Some(SamplePlane::U),
                    3 => Some(SamplePlane::V),
                    _ => None,
                };
                self.overlay.clear_selection();
                self.cancel_coefficients(&mut out);
            }
            BlockOverlayInput::Tool(index) => self.overlay.tool = index.clamp(0, 3),
            BlockOverlayInput::Pick { .. } => {
                self.pick_overlay(picture, point, view, false, &mut out);
            }
            BlockOverlayInput::Select(index) => {
                if let Ok(row) = usize::try_from(index) {
                    self.select_overlay_row(row, view, &mut out);
                }
            }
            BlockOverlayInput::Move(step) => {
                if let Some(listing) = self.overlay.listing()
                    && let Some(last) = listing.len().checked_sub(1)
                {
                    let row = self
                        .overlay
                        .selected_row(&listing)
                        .map_or(0, |row| row.saturating_add_signed(step as isize).min(last));
                    self.select_overlay_row(row, view, &mut out);
                }
            }
            BlockOverlayInput::ReadCoefficients => {
                if self.overlay.can_read_coefficients() {
                    self.overlay.clear_coefficients();
                    self.settle_frame(&mut out);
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
                if let Some((_, capture)) = self.overlay.pending {
                    self.cancel_overlay(&mut out);
                    self.overlay.end_capture(capture, "Block capture stopped.");
                }
            }
        }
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
        self.overlay.held_pick = None;
        if let (Some(picture), Some(point)) = (picture, point)
            && self.overlay.map().is_none()
        {
            // The pick waits for the records of the frame. It also reads them
            // again after a stop or a failure.
            self.overlay.clear_selection();
            self.overlay.held_pick = Some(HeldPick {
                picture,
                point,
                view,
                jump,
            });
            if !self.overlay.busy() {
                self.request_frame(out);
            }
            return;
        }
        if let Some(point) = point
            && let Some(key) = self.overlay.hit(point.0, point.1)
        {
            self.select_overlay(key, point, view, out);
            self.note_jump_block(jump);
        } else {
            self.overlay.clear_selection();
            self.cancel_coefficients(out);
            self.overlay.notice = Some("No decoded region at this point.".to_owned());
        }
    }

    /// Marks the current selection as the block of the mismatch jump when a
    /// pick of that jump made it.
    /// A hand pick removes the mark, also when it selects the same block
    /// again, so leaving the output keeps that selection.
    fn note_jump_block(&mut self, jump: bool) {
        self.overlay.jump_block = if jump { self.overlay.selected } else { None };
    }

    fn select_overlay_row(&mut self, row: usize, view: Option<HistoryView>, out: &mut Vec<Effect>) {
        if let Some(listing) = self.overlay.listing()
            && let Some(record) = listing.record(row)
            && let Some(key) = Key::of(record)
            && let Some(rect) = record.visible
            && let Some(crop) = listing.viewport().region()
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
        let Some(selected) = self.overlay.selection(key, point, view) else {
            return;
        };
        if self
            .overlay
            .selected
            .is_some_and(|s| s.key == key && s.frame == selected.frame)
        {
            return;
        }
        self.overlay.selected = Some(selected);
        if let Some(doc) = self.documents.get_mut(self.shown) {
            doc.remember_selection();
            doc.history[doc.at].block = Some(selected);
        }
        self.overlay.notice = None;
        self.overlay.clear_coefficients();
        self.cancel_coefficients(out);
        self.settle_frame(out);
    }

    /// Shows a block to a panel that needs one and has none: the block in the
    /// middle of the view. The user did not choose it, so Back has no entry
    /// for it.
    pub(super) fn select_middle_block(&mut self) {
        let overlay = &mut self.overlay;
        if overlay.mode == Mode::Off {
            if overlay.off_for_entropy {
                return;
            }
            // The records arrive after the next picture sync.
            overlay.mode = Mode::Partitions;
            self.dirty = true;
            return;
        }
        // A click that found no block has its own message.
        if overlay.selected.is_some() || overlay.held_pick.is_some() || overlay.notice.is_some() {
            return;
        }
        let Some(view) = overlay.picture.and_then(|p| p.viewport.region()) else {
            return;
        };
        let middle = (view.x + view.width / 2, view.y + view.height / 2);
        if let Some(key) = overlay.hit(middle.0, middle.1) {
            overlay.selected = overlay.selection(key, middle, None);
            self.dirty = true;
        }
    }

    /// The records of the frame that the Blocks panel already has.
    fn read_frame(&self, scope: Scope) -> Option<Arc<FrameMap>> {
        let map = self
            .shown()
            .filter(|doc| doc.id() == scope.document)?
            .blocks
            .map
            .as_ref()?;
        let query = map.evidence().query;
        (map.coverage() == BlockCoverage::Complete
            && (query.coded_offset, query.selection, query.kind)
                == (scope.coded_offset, scope.selection, scope.kind)
            && map
                .frame()
                .is_some_and(|frame| frame.sequence_offset == scope.sequence_offset))
        .then(|| Arc::clone(map))
    }

    /// Asks for the records of the whole frame, unless that capture runs.
    fn request_frame(&mut self, out: &mut Vec<Effect>) {
        if let Some(scope) = self.overlay.scope()
            && !matches!(self.overlay.pending, Some((_, Capture::Frame(asked))) if asked == scope)
        {
            self.request_overlay(Capture::Frame(scope), out);
        }
    }

    /// Continues with the records of the frame when they are there: a pick
    /// that waited for them selects its block, and a selected transform reads
    /// its details and coefficients.
    fn settle_frame(&mut self, out: &mut Vec<Effect>) {
        if self.overlay.map().is_none() {
            return;
        }
        if let Some(held) = self.overlay.held_pick.take() {
            self.pick_overlay(
                self.overlay.picture,
                Some(held.point),
                held.view,
                held.jump,
                out,
            );
        } else if let Some(id) = self.overlay.transform_selection()
            && self.overlay.pending.is_none()
            && self.overlay.details.is_none()
            && !self.overlay.coefficients_ended
        {
            self.request_overlay(Capture::Coefficients(id), out);
        }
    }

    fn request_overlay(&mut self, capture: Capture, out: &mut Vec<Effect>) {
        let Some(scope) = self.overlay.scope() else {
            return;
        };
        let (kind, detail, max_events) = match capture {
            Capture::Frame(scope) => (scope.kind, None, MAX_BLOCK_RECORDS),
            Capture::Coefficients(id) => (BlockEvidenceKind::Coefficients, Some(id), 1),
        };
        let query = BlockQuery {
            coded_offset: scope.coded_offset,
            selection: scope.selection,
            kind,
            region: None,
            detail,
            max_events,
            max_bytes: MAX_BLOCK_BYTES,
        };
        self.cancel_overlay(out);
        let request = self.send(scope.document, Asked::Overlay(query), out, |document| {
            Command::AnalysisBlocks { document, query }
        });
        self.overlay.pending = Some((request, capture));
        self.overlay.ended = None;
        self.overlay.notice = None;
    }

    fn cancel_coefficients(&mut self, out: &mut Vec<Effect>) {
        if matches!(self.overlay.pending, Some((_, Capture::Coefficients(_)))) {
            self.cancel_overlay(out);
        }
    }

    pub(crate) fn cancel_overlay(&mut self, out: &mut Vec<Effect>) {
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

    /// The records of the whole frame.
    pub(super) fn accept_frame(
        &mut self,
        request: u64,
        query: BlockQuery,
        map: Arc<FrameMap>,
        out: &mut Vec<Effect>,
    ) {
        let Some((_, capture)) = self
            .overlay
            .pending
            .take_if(|(pending, _)| *pending == request)
        else {
            return;
        };
        match capture {
            Capture::Frame(scope)
                if map.matches(query)
                    && map
                        .frame()
                        .is_none_or(|frame| frame.sequence_offset == scope.sequence_offset) =>
            {
                self.overlay.map = Some((scope, map));
                self.settle_frame(out);
            }
            _ => self.overlay.end_capture(capture, WRONG_REGION),
        }
    }

    /// The details and the coefficients of the selected transform.
    pub(super) fn accept_coefficients(
        &mut self,
        request: u64,
        query: BlockQuery,
        evidence: Box<BlockEvidence>,
    ) {
        let Some((_, capture)) = self
            .overlay
            .pending
            .take_if(|(pending, _)| *pending == request)
        else {
            return;
        };
        let Capture::Coefficients(id) = capture else {
            self.overlay.end_capture(capture, WRONG_REGION);
            return;
        };
        if !evidence.matches(query) {
            self.overlay.end_capture(capture, WRONG_REGION);
            return;
        }
        if self
            .overlay
            .selected
            .is_none_or(|selected| selected.key != Key::Transform(id))
        {
            return;
        }
        self.overlay.details = evidence
            .records
            .first()
            .and_then(|record| match &record.data {
                BlockData::Transform { transform } => transform.details.clone(),
                _ => None,
            });
        let coverage = evidence.coverage;
        self.overlay.coefficient_reply = self
            .documents
            .get(self.shown)
            .and_then(|document| CoefficientCapture::new(evidence, document))
            .map(Arc::new);
        if self.overlay.coefficient_reply.is_none() {
            self.overlay.end_capture(
                capture,
                match coverage {
                    BlockCoverage::Truncated => {
                        "The capture reached its limit before it returned a coefficient grid."
                    }
                    BlockCoverage::Cancelled => "Coefficient capture stopped.",
                    BlockCoverage::DecodeFailed => "The decoder failed during coefficient capture.",
                    BlockCoverage::AllocationFailed => {
                        "The decoder could not allocate the coefficient grid."
                    }
                    _ => "No coefficient grid is available for this transform.",
                },
            );
        }
    }

    pub(super) fn fail_overlay(
        &mut self,
        request: u64,
        code: Option<AnalysisFailure>,
        message: &str,
    ) {
        if let Some((_, capture)) = self
            .overlay
            .pending
            .take_if(|(pending, _)| *pending == request)
        {
            if code == Some(AnalysisFailure::Cancelled) {
                self.overlay.end_capture(capture, "Block capture stopped.");
            } else {
                self.overlay.end_capture(
                    capture,
                    &format!("Studio could not read block evidence. {message}"),
                );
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

const fn contains(rect: BlockRect, x: u32, y: u32) -> bool {
    x >= rect.x && y >= rect.y && x - rect.x < rect.width && y - rect.y < rect.height
}

fn matches_picture(picture: BlockPicture, frame: BlockFrame) -> bool {
    picture.output.coded_offset == Some(frame.coded_offset)
        && picture.output.sequence_offset == Some(frame.sequence_offset)
}

pub(crate) const fn sample_rect(rect: BlockRect) -> SampleRect {
    SampleRect {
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
        overlay.map = overlay
            .scope()
            .map(|scope| (scope, Arc::new(FrameMap::new(Box::new(evidence)))));
        assert!(overlay.can_select_parent());
        assert_eq!(
            overlay.parent_key(),
            Some((Key::Partition(parent_id), parent_id.coded))
        );
    }
}
