// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Analyze workbench layout, task switching, active-picture synchronization,
//! and zero-click document initialization.

use studio_domain::analysis::LocateTarget;
use studio_domain::layers::LayerDecodeSelection;

use super::{
    Analysis, Effect, Input, Position, Purpose, Selected, blocks, references, stages, statistics,
};
use crate::preview::BlockPicture;

/// The panels of Analyze that the user shows or hides. The tab of the
/// details pane and the byte view belong to each document.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Layout {
    /// The frame timeline is shown.
    pub timeline: bool,
    /// The table of the frame timeline is shown.
    pub timeline_table: bool,
}

/// Primary task subviews inside the Analyze workspace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AnalyzeTask {
    /// Picture-first visual inspection with contextual inspector and navigation dock.
    #[default]
    Inspect = 0,
    /// Structural OBU/packet navigator, Properties/Syntax, and linked hex bytes.
    Bitstream = 1,
    /// Full frame-size graphs, exact frame tables, and byte distribution accounting.
    Statistics = 2,
    /// Stream validation controls, filters, findings list, and linked byte evidence.
    Findings = 3,
}

impl AnalyzeTask {
    /// Converts a Slint integer task index into an [`AnalyzeTask`].
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Bitstream,
            2 => Self::Statistics,
            3 => Self::Findings,
            _ => Self::Inspect,
        }
    }

    /// The Slint integer index.
    #[must_use]
    pub const fn as_index(self) -> i32 {
        self as i32
    }
}

/// Contextual detail destination inside the right-hand inspector of `Inspect`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InspectDetail {
    /// Unified selection summary: sample readout, block/partition overlay details, motion, coefficients, and quick links.
    #[default]
    Summary = 0,
    /// Layers & operating point provenance.
    Layers = 3,
    /// Direct frame reference slots and follow links.
    References = 4,
    /// Bounded frame block records table.
    Blocks = 5,
    /// Native decoder pipeline stages comparison.
    Stages = 6,
    /// Arithmetic/entropy symbol capture.
    Entropy = 7,
    /// Native code histograms and waveform for the displayed output.
    Scopes = 8,
}

impl InspectDetail {
    /// Converts a Slint detail index into an [`InspectDetail`].
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            3 => Self::Layers,
            4 => Self::References,
            5 => Self::Blocks,
            6 => Self::Stages,
            7 => Self::Entropy,
            8 => Self::Scopes,
            _ => Self::Summary,
        }
    }

    /// The Slint integer index.
    #[must_use]
    pub const fn as_index(self) -> i32 {
        self as i32
    }
}

/// Resizable pane visibility and dimensions for the Analyze workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub struct WorkbenchLayout {
    /// Active primary Analyze task subview.
    pub task: AnalyzeTask,
    /// Active contextual detail view inside Inspect's right-hand inspector.
    pub inspect_detail: InspectDetail,
    /// Active tab of Bitstream: 0 for Properties, 1 for Syntax.
    pub bitstream_tab: i32,
    /// Whether the optional left structural navigator is visible in Inspect.
    pub navigator_open: bool,
    /// Whether the right contextual inspector is visible in Inspect.
    pub inspector_open: bool,
    /// Whether the bottom filmstrip/timeline navigation dock is visible in Inspect.
    pub dock_open: bool,
    /// Whether the optional hex byte drawer is open inside Inspect.
    pub inspect_bytes_open: bool,
    /// Logical width of the left structural navigator pane (`220..=420`).
    pub navigator_width: u16,
    /// Logical width of the right contextual inspector pane (`300..=520`).
    pub inspector_width: u16,
    /// Logical height of the bottom navigation dock (`120..=280`).
    pub dock_height: u16,
    /// Transient Focus Viewer mode (hides surrounding panes; Escape restores them).
    pub focus_viewer: bool,
}

impl Default for WorkbenchLayout {
    fn default() -> Self {
        Self {
            task: AnalyzeTask::Inspect,
            inspect_detail: InspectDetail::Summary,
            bitstream_tab: 1,
            navigator_open: false,
            inspector_open: true,
            dock_open: true,
            inspect_bytes_open: false,
            navigator_width: 320,
            inspector_width: 320,
            dock_height: 188,
            focus_viewer: false,
        }
    }
}

impl WorkbenchLayout {
    /// Minimum and maximum clamped bounds for the left structural navigator.
    pub const NAV_RANGE: (u16, u16) = (220, 420);
    /// Minimum and maximum clamped width for the contextual inspector.
    pub const INSPECTOR_RANGE: (u16, u16) = (300, 520);
    /// Minimum and maximum clamped height for the bottom navigation dock.
    pub const DOCK_RANGE: (u16, u16) = (120, 280);

    /// Clamps pane sizes into safe desktop bounds.
    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.navigator_width = self
            .navigator_width
            .clamp(Self::NAV_RANGE.0, Self::NAV_RANGE.1);
        self.inspector_width = self
            .inspector_width
            .clamp(Self::INSPECTOR_RANGE.0, Self::INSPECTOR_RANGE.1);
        self.dock_height = self
            .dock_height
            .clamp(Self::DOCK_RANGE.0, Self::DOCK_RANGE.1);
        self
    }
}

fn resize_pane(current: u16, delta: i32, range: (u16, u16)) -> u16 {
    let next = i32::from(current).saturating_add(delta);
    u16::try_from(next.max(0))
        .unwrap_or(u16::MAX)
        .clamp(range.0, range.1)
}

impl Analysis {
    /// Authoritative byte-drawer visibility for document `at` in the active task.
    #[must_use]
    pub(crate) fn bytes_visible(&self, at: usize) -> bool {
        let Some(doc) = self.documents.get(at) else {
            return false;
        };
        match self.workbench.task {
            AnalyzeTask::Inspect => self.workbench.inspect_bytes_open,
            AnalyzeTask::Bitstream | AnalyzeTask::Findings => doc.bytes.shown,
            AnalyzeTask::Statistics => false,
        }
    }

    pub(super) fn workbench_input(&mut self, input: &Input, out: &mut Vec<Effect>) -> bool {
        match *input {
            Input::TimelineLayout(layout) => {
                self.layout = layout;
                if layout.timeline {
                    self.workbench.task = AnalyzeTask::Statistics;
                    self.workbench.focus_viewer = false;
                } else if self.workbench.task == AnalyzeTask::Statistics {
                    self.workbench.task = AnalyzeTask::Inspect;
                }
            }
            Input::ChooseTask(index) => self.choose_task(AnalyzeTask::from_index(index), out),
            Input::ChooseInspectDetail(index) => {
                self.choose_inspect_detail(InspectDetail::from_index(index), out);
            }
            Input::SetNavigatorOpen(open) => {
                self.workbench.navigator_open = open;
                self.workbench.focus_viewer = false;
            }
            Input::SetInspectorOpen(open) => {
                self.workbench.inspector_open = open;
                self.workbench.focus_viewer = false;
            }
            Input::SetDockOpen(open) => {
                self.workbench.dock_open = open;
                self.workbench.focus_viewer = false;
            }
            Input::SetInspectBytesOpen(open) => {
                self.workbench.inspect_bytes_open = open;
                if open && self.shown < self.documents.len() {
                    self.fetch_bytes(self.shown, out);
                }
            }
            Input::ResizeNavigator(delta) => {
                self.workbench.navigator_width = resize_pane(
                    self.workbench.navigator_width,
                    delta,
                    WorkbenchLayout::NAV_RANGE,
                );
            }
            Input::NavigatorView { first, rows } => self.view_navigator(first, rows, out),
            Input::ByteView { first, lines } => self.view_bytes(first, lines, out),
            Input::ByteScroll(share) => self.scroll_bytes(share, out),
            Input::TimelineBars(bars) => self.set_timeline_bars(bars),
            Input::EvidenceRows { first, rows } => {
                let rows = u64::try_from(rows)
                    .unwrap_or(1)
                    .clamp(1, super::MAX_VISIBLE_ROWS);
                self.fitting_evidence = usize::try_from(rows).unwrap_or(1);
                if let Some(at) = self.open_index() {
                    self.documents[at].evidence.first = usize::try_from(first).unwrap_or(0);
                }
            }
            Input::ResizeInspector(delta) => {
                self.workbench.inspector_width = resize_pane(
                    self.workbench.inspector_width,
                    delta,
                    WorkbenchLayout::INSPECTOR_RANGE,
                );
            }
            Input::ResizeDock(delta) => {
                self.workbench.dock_height = resize_pane(
                    self.workbench.dock_height,
                    delta,
                    WorkbenchLayout::DOCK_RANGE,
                );
            }
            Input::SetFocusViewer(on) => {
                if on {
                    self.workbench.task = AnalyzeTask::Inspect;
                }
                self.workbench.focus_viewer = on;
            }
            Input::ResetLayout => {
                self.workbench = WorkbenchLayout {
                    task: self.workbench.task,
                    bitstream_tab: self.workbench.bitstream_tab,
                    ..WorkbenchLayout::default()
                };
            }
            _ => return false,
        }
        true
    }

    pub(super) fn travel(&mut self, at: usize, forward: bool, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let to = if !forward && let Some(jump) = doc.timeline.statistics.jump.take() {
            doc.restore_query_origin(jump.origin);
            doc.at
        } else {
            let Some(to) = doc.at.checked_add_signed(if forward { 1 } else { -1 }) else {
                return;
            };
            to
        };
        let Some(place) = doc.history.get(to).cloned() else {
            return;
        };
        self.clear_frame_evidence(at, out);
        self.restore_block_selection(place.block.as_ref(), out);
        let doc = &mut self.documents[at];
        doc.at = to;
        doc.wanted = None;
        doc.locating = None;
        doc.bytes.offset = place.window;
        doc.bytes.cursor = place.cursor;
        doc.selected = place.row.map(|row| Selected {
            row,
            position: Position::Unknown,
        });
        doc.evidence.selected = place.evidence.filter(|pick| doc.evidence.keeps(*pick));
        doc.evidence.tab = place.evidence_tab;
        doc.bytes.shown = place.bytes_shown;
        let mut filter = None;
        let mut policy_changed = false;
        if let Some(reference) = place.reference {
            doc.layers.shown = place.evidence_tab == super::layers::TAB;
            policy_changed = doc.layers.select(reference.selection);
            self.reference_view = reference.view.map(|view| (doc.id, view));
            filter = Some(reference.filter).filter(|filter| *filter != doc.filter);
        }
        if let Some(block) = place.block {
            doc.layers.shown = false;
            policy_changed |= doc.layers.select(block.policy);
        }
        if policy_changed {
            self.invalidate_timeline_policy(at, out);
        }
        let doc = &mut self.documents[at];
        let timeline = place
            .timeline
            .filter(|(scan, _)| Some(*scan) == doc.timeline.scan());
        doc.timeline.restore_selection(timeline);
        if let Some(view) = place.view.filter(|view| view.atlas_view()) {
            self.timeline_picture = None;
            self.reference_view = Some((doc.id, view));
            doc.playback = super::document::ViewerVisibility::Open;
            doc.layers.shown = false;
            self.workbench.inspect_detail = InspectDetail::Summary;
        } else if let Some(
            statistics::History::Query { playback, .. }
            | statistics::History::Buffer { playback, .. },
        ) = place.statistics
        {
            self.restore_query_picture(at, playback, place.view);
        } else if let Some(block) = place.block {
            self.timeline_picture = Some((doc.id, Some(block.output)));
            self.reference_view = block.view.or(place.view).map(|view| (doc.id, view));
        } else if let Some((_, selection)) = timeline {
            self.timeline_picture = Some((doc.id, selection.output_ordinal));
            if self.reference_view.is_none() {
                self.reference_view = place.view.map(|view| (doc.id, view));
            }
        } else if let Some(reference) = place.reference {
            self.timeline_picture = Some((
                doc.id,
                reference.view.and_then(crate::preview::HistoryView::output),
            ));
            if self.reference_view.is_none() {
                self.reference_view = reference.view.or(place.view).map(|view| (doc.id, view));
            }
        } else if let Some(view) = place.view {
            self.reference_view = Some((doc.id, view));
        }
        self.documents[at].evidence.reveal_selection();
        self.restore_statistics(at, place.statistics, out);
        if let Some(filter) = filter {
            self.refilter(at, filter, out);
        } else {
            self.position_selection(at, out);
        }
        self.fetch_bytes(at, out);
        self.ensure_syntax(at, out);
    }

    pub(super) fn choose_task(&mut self, task: AnalyzeTask, out: &mut Vec<Effect>) {
        self.workbench.task = task;
        self.workbench.focus_viewer = false;
        let Some(at) = self.open_index() else {
            return;
        };
        if task != AnalyzeTask::Inspect {
            self.cancel_inspect_evidence(at, out);
        }
        match task {
            AnalyzeTask::Inspect => {
                if self.workbench.inspect_detail != InspectDetail::Summary {
                    self.apply_evidence_tab(
                        at,
                        self.workbench.inspect_detail.as_index(),
                        false,
                        out,
                    );
                }
                self.fetch_bytes(at, out);
            }
            AnalyzeTask::Bitstream => {
                self.documents[at].layers.shown = false;
                self.select_shown_picture(at, out);
                self.fetch_bytes(at, out);
                self.ensure_syntax(at, out);
            }
            AnalyzeTask::Statistics => {
                self.layout.timeline = true;
                self.layout.timeline_table = true;
                if !self.documents[at].timeline.shown() && !self.documents[at].timeline.busy() {
                    self.timeline_input(at, &Input::TimelineBuild, out);
                }
            }
            AnalyzeTask::Findings => {
                self.documents[at].layers.shown = false;
                self.documents[at].evidence.tab = 2;
                self.documents[at].evidence.first = 0;
                self.documents[at].evidence.reveal_selection();
                self.fetch_bytes(at, out);
                self.ensure_syntax(at, out);
            }
        }
    }

    /// Selects the element of the shown picture when nothing is selected.
    fn select_shown_picture(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if doc.selected.is_none()
            && let Some(offset) = doc.shown_picture_byte_offset()
            && doc.len().is_some_and(|len| offset < len)
        {
            doc.bytes.show(offset, self.byte_lines);
            self.locate(
                at,
                LocateTarget::Offset { offset },
                Purpose::Select { from_list: false },
                out,
            );
        }
    }

    pub(super) fn choose_inspect_detail(&mut self, detail: InspectDetail, out: &mut Vec<Effect>) {
        self.workbench.task = AnalyzeTask::Inspect;
        self.workbench.inspect_detail = detail;
        self.workbench.inspector_open = true;
        self.workbench.focus_viewer = false;
        let Some(at) = self.open_index() else {
            return;
        };
        self.overlay.off_for_entropy = false;
        match detail {
            InspectDetail::Summary | InspectDetail::Scopes => {
                self.documents[at].layers.shown = false;
                self.cancel_inspect_evidence(at, out);
            }
            InspectDetail::Layers
            | InspectDetail::References
            | InspectDetail::Blocks
            | InspectDetail::Stages
            | InspectDetail::Entropy => {
                self.evidence_input(at, Input::EvidenceView(detail.as_index()), out);
            }
        }
    }

    fn cancel_inspect_evidence(&mut self, at: usize, out: &mut Vec<Effect>) {
        if self.documents[at].evidence.tab == references::TAB {
            self.cancel_references(at, out);
        }
        if self.documents[at].evidence.tab == stages::TAB {
            self.cancel_stages(at, out);
        }
        if self.documents[at].evidence.tab == blocks::TAB {
            self.cancel_blocks(at, out);
        }
    }

    /// Starts the frame timeline once per fresh read when a playable AV2
    /// summary (with a verified digest, sequence header, and coded frame) is
    /// shown in Analyze at the default operating point.
    ///
    /// Returns the initialized document id and inspect commands to send, or
    /// `None` if already initialized or not yet playable.
    pub(crate) fn auto_init_shown(&mut self) -> Option<(u64, Vec<Effect>)> {
        let at = self.open_index()?;
        let doc = &mut self.documents[at];
        if doc.auto_init != super::document::AutoInit::Pending {
            return None;
        }
        let summary = doc.summary()?;
        let playable = summary.digest.is_some()
            && summary
                .obu_types
                .iter()
                .any(|t| t.type_name == "OBU_SEQUENCE_HEADER")
            && summary.obu_types.iter().any(|t| t.frame_bearing);
        if !playable {
            return None;
        }
        let document_id = doc.id;
        doc.auto_init = super::document::AutoInit::Done;
        // Preserve explicit user viewer close, Compare output targets, and
        // pre-existing restored/manual selections instead of forcing output 0.
        if doc.playback == super::document::ViewerVisibility::Unset && doc.output_target.is_none() {
            if doc.selected.is_none() && doc.locating.is_none() {
                doc.playback = super::document::ViewerVisibility::Open;
                doc.auto_init = super::document::AutoInit::SelectFirstPicture;
            } else {
                doc.auto_init = super::document::AutoInit::SyncSelectionWhenIndexed;
            }
        }
        let mut out = Vec::new();
        if doc.layer_decode_selection() == LayerDecodeSelection::Default
            && !doc.timeline.shown()
            && !doc.timeline.busy()
        {
            self.timeline_input(at, &Input::TimelineBuild, &mut out);
        }
        self.dirty = true;
        Some((document_id, out))
    }

    /// Synchronizes the currently displayed paused picture identity into the
    /// shown document so `Refs`, `Blocks`, `Stages`, and `Show in Bitstream`
    /// work immediately upon zero-click open even when block overlays are off.
    pub(crate) fn sync_shown_picture(&mut self, picture: Option<BlockPicture>) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(at) = self.open_index() else {
            return out;
        };
        let next = picture
            .filter(|p| p.document == self.documents[at].id)
            .map(|p| (p.selection, p.output));
        if let Some((_, output)) = next {
            self.select_first_picture(at, output.ordinal, &mut out);
        }
        let prev_offset = self.documents[at].coded_offset();
        if self.documents[at].shown_picture == next {
            return out;
        }
        self.documents[at].shown_picture = next;
        if self.documents[at].evidence.tab == references::TAB {
            self.dirty = true;
            if self.documents[at].references.extracting() {
                self.cancel_references(at, &mut out);
            }
        }
        let next_offset = self.documents[at].coded_offset();
        if prev_offset != next_offset {
            self.dirty = true;
            self.clear_frame_evidence(at, &mut out);
        }
        self.load_shown_detail(&mut out);
        out
    }

    /// Selects the picture that a new file opens on, as a step to it does.
    /// The user's own selection ends the wait, also when it finds nothing.
    fn select_first_picture(&mut self, at: usize, output: u64, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if doc.auto_init != super::document::AutoInit::SelectFirstPicture
            || doc.timeline.scan().is_none()
        {
            return;
        }
        doc.auto_init = super::document::AutoInit::Done;
        if !doc.user_selected
            && doc.selected.is_none()
            && doc.locating.is_none()
            && doc.output_target.is_none()
            && doc.timeline.selection().is_none()
            && !doc.timeline.selection_pending()
        {
            self.sync_timeline_output(at, output, out);
        }
    }

    /// Asks for what the shown panel displays and the engine has not sent.
    /// A read that failed or that the user stopped waits for the user.
    pub(crate) fn load_shown_detail(&mut self, out: &mut Vec<Effect>) {
        self.sync_entropy(out);
        let Some(at) = self.open_index() else {
            return;
        };
        self.align_evidence_tab(at, out);
        self.fit_timeline(at, out);
        match self.workbench.task {
            AnalyzeTask::Statistics => {
                self.load_statistics(at, out);
                self.load_buffer(at, out);
            }
            AnalyzeTask::Findings => self.load_findings(at, out),
            AnalyzeTask::Inspect
                if self.workbench.inspector_open
                    && !self.workbench.focus_viewer
                    && !self.documents[at].timeline.resolving() =>
            {
                match self.workbench.inspect_detail {
                    // The cursor is at the picture once it was asked for.
                    InspectDetail::Layers
                        if self.documents[at].locating.is_none()
                            && self.documents[at].shown_picture_byte_offset()
                                != Some(self.documents[at].bytes.cursor) =>
                    {
                        self.select_shown_picture(at, out);
                    }
                    InspectDetail::References if self.documents[at].references.wanted() => {
                        self.request_references(at, out);
                    }
                    InspectDetail::Blocks if self.documents[at].blocks.wanted() => {
                        self.request_blocks(at, out);
                    }
                    InspectDetail::Stages => self.load_stages(at, out),
                    InspectDetail::Entropy => self.load_entropy(out),
                    InspectDetail::Summary => self.load_motion_references(at, out),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// The Inspect and Bitstream panels are one for all documents, and each
    /// document has its own tab. A document that comes on screen takes the tab
    /// of the panel.
    fn align_evidence_tab(&mut self, at: usize, out: &mut Vec<Effect>) {
        let wanted = match (self.workbench.task, self.workbench.inspect_detail) {
            (AnalyzeTask::Bitstream, _) => self.workbench.bitstream_tab,
            (AnalyzeTask::Inspect, detail)
                if !matches!(detail, InspectDetail::Summary | InspectDetail::Scopes) =>
            {
                detail.as_index()
            }
            _ => return,
        };
        let doc = &self.documents[at];
        let tab = if doc.layers.shown {
            super::layers::TAB
        } else {
            doc.evidence.tab
        };
        if tab != wanted {
            self.apply_evidence_tab(at, wanted, false, out);
        }
    }

    /// The Scopes panel is on screen.
    pub(crate) fn shows_scopes(&self) -> bool {
        self.workbench.task == AnalyzeTask::Inspect
            && self.workbench.inspect_detail == InspectDetail::Scopes
            && self.workbench.inspector_open
            && !self.workbench.focus_viewer
            && self.open_index().is_some()
    }

    /// Toggles playback open/closed on the currently shown Analyze document.
    pub(crate) fn toggle_shown_playback(&mut self) -> Option<u64> {
        let doc = self.documents.get_mut(self.shown)?;
        doc.playback = match doc.playback {
            super::document::ViewerVisibility::Open => super::document::ViewerVisibility::Closed,
            super::document::ViewerVisibility::Unset
            | super::document::ViewerVisibility::Closed => super::document::ViewerVisibility::Open,
        };
        self.dirty = true;
        doc.playback_open().then_some(doc.id)
    }

    /// Marks playback open for the document with id `document`.
    pub(crate) fn set_document_playback_open(&mut self, document: u64, open: bool) {
        let next = if open {
            super::document::ViewerVisibility::Open
        } else {
            super::document::ViewerVisibility::Closed
        };
        if let Some(doc) = self.documents.iter_mut().find(|d| d.id == document)
            && doc.playback != next
        {
            doc.playback = next;
            self.dirty = true;
        }
    }
}
