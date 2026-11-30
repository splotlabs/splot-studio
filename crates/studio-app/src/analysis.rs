// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Analyze workspace without a window: the open documents, and for
//! each one its rows, its selection, its history and its byte window.
//!
//! [`Analysis`] is a state machine like [`crate::preview::Preview`]: user
//! [`Input`] and engine events change it and return the [`Effect`]s
//! (commands) for the one inspect process. Nothing here starts processes.
//!
//! Selection rules:
//! - Each document owns one selection: an element, identified by its index
//!   in the document. Clicking a row and clicking a byte both end in
//!   [`Analysis`]'s one `select`; a byte asks the engine for the innermost
//!   element that holds it first. Selecting the element already selected
//!   changes nothing, so nothing can loop.
//! - Every new selection is a history entry with the byte window and
//!   cursor it was made in; Back and Forward restore them.
//! - A filter decides which elements are rows. A selection the filter does
//!   not admit stays selected and is reported hidden, never moved.
//!
//! Transport rules:
//! - Rows arrive a page at a time and are kept by row position, at most
//!   [`KEPT_ROWS`] per document around the visible ones; a page answers for
//!   one filter generation and is dropped once the filter changed.
//! - Every request is recorded by its request id with its document; an
//!   answer with no record, or for another document, is dropped. Documents
//!   are engine ids that only increase, so a closed document's answers can
//!   never reach a newer one.
//! - A process that ends takes its documents with it: they fail and say
//!   so, and Reopen reads them again with a new id.
//!
//! Lifecycle rules:
//! - A document is not its read. A read that fails, stops or is cancelled
//!   leaves the document, with what the read kept, and keeps its view (the
//!   selection, filter and byte view) as a [`Restore`] for the next read.
//! - A restored document ([`Analysis::restored`]) shows nothing about its
//!   file until it is read again, and it is read only once it is shown
//!   ([`Analysis::read_shown`]). Its view applies only when the new read
//!   is of the same file ([`same_file`]); otherwise the document waits as
//!   [`Phase::Changed`] until the user reads it as a new file. The open
//!   sends the file that the view expects ([`Restore::expected`]): the
//!   engine compares it before it scans, so a size or modification time
//!   that already differs is a change found without a scan, and the window
//!   thread reads no file metadata. A path with nothing at it is
//!   [`Phase::Missing`] until the user locates the file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use studio_domain::analysis::{
    AnalysisFailure, DocumentSummary, KindFilter, LayerFilter, LocateTarget, ProblemKind, Row,
    RowFilter, ScanOutcome,
};
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::preview::{GrainPolicy, PictureSurface};
use studio_domain::protocol::{Command, Event};
use studio_domain::timeline::{TimelineTarget, TimelineView};

mod batch;
pub(crate) mod block_cache;
mod block_motion;
pub(crate) mod block_overlay;
pub(crate) mod blocks;
mod bookmark;
pub(crate) mod stages;
pub use stages::StageInput;
mod bytes;
mod coefficients;
mod document;
mod timeline_links;

use timeline_links::Request as TimelineRequest;
pub use timeline_links::{Timeline, TimelineRange};
pub(crate) mod entropy;
pub(crate) mod evidence;
pub(crate) mod layers;
pub(crate) mod references;
#[cfg(test)]
mod tests;

pub use block_motion::BlockMotionInput;
pub(crate) use block_motion::SelectedMotion;
pub use block_overlay::{BlockOverlayInput, SavedBlock};
pub use bookmark::{OutputTarget, Place};
pub use document::{
    Bytes, Document, Origin, Phase, Position, ReadEnd, Restore, ResultOf, Saved, Selected, extent,
    parse_offset, same_file, whole_digest,
};
use document::{in_window, line_of};
pub use entropy::EntropyInput;
use evidence::{Pick, Request as EvidenceRequest, VIEW_ROWS};
pub use layers::LayerInput;

use crate::recovery::RestoredView;

/// Documents open at once: the inspect process keeps at most four.
pub const MAX_DOCUMENTS: usize = 4;

/// Rows the navigator shows at once; only these are drawn.
pub const VISIBLE_ROWS: u64 = 12;

/// Rows asked for in one page request.
pub const PAGE_ROWS: u32 = 64;

/// Rows kept per document, around the visible ones.
pub const KEPT_ROWS: u64 = 1024;

/// Bytes on one line of the byte view.
pub const LINE_BYTES: u64 = 16;

/// Lines of the byte view; the byte window is this many lines.
pub const WINDOW_LINES: u64 = 8;

/// History entries kept per document.
pub const HISTORY: usize = 64;

/// The bytes the byte view shows at once.
pub const WINDOW_BYTES: u64 = LINE_BYTES * WINDOW_LINES;

/// A command for the inspect process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    /// The envelope's request id.
    pub request_id: u64,
    /// The command.
    pub command: Command,
}

/// A movement in the navigator or the byte view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// One row or line up.
    Up,
    /// One row or line down.
    Down,
    /// One screen up.
    PageUp,
    /// One screen down.
    PageDown,
    /// To the first.
    Home,
    /// To the last.
    End,
    /// Navigator: to the packet that holds the selection. Byte view: one
    /// byte back.
    Left,
    /// Navigator: to the selection's first nested row. Byte view: one byte
    /// on.
    Right,
}

/// The last tab of the details pane, as [`Input::EvidenceView`] takes it.
pub(crate) const DETAILS_TABS: i32 = entropy::TAB;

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
    /// Whether the optional left structural navigator is visible in Inspect.
    pub navigator_open: bool,
    /// Whether the right contextual inspector is visible in Inspect.
    pub inspector_open: bool,
    /// Whether the bottom filmstrip/timeline navigation dock is visible in Inspect.
    pub dock_open: bool,
    /// Whether the optional hex byte drawer is open inside Inspect.
    pub inspect_bytes_open: bool,
    /// Logical width of the left structural navigator pane (`180..=420`).
    pub navigator_width: u16,
    /// Logical width of the right contextual inspector pane (`260..=560`).
    pub inspector_width: u16,
    /// Logical height of the bottom navigation dock (`132..=320`).
    pub dock_height: u16,
    /// Transient Focus Viewer mode (hides surrounding panes; Escape restores them).
    pub focus_viewer: bool,
}

impl Default for WorkbenchLayout {
    fn default() -> Self {
        Self {
            task: AnalyzeTask::Inspect,
            inspect_detail: InspectDetail::Summary,
            navigator_open: false,
            inspector_open: true,
            dock_open: true,
            inspect_bytes_open: false,
            navigator_width: 220,
            inspector_width: 320,
            dock_height: 188,
            focus_viewer: false,
        }
    }
}

impl WorkbenchLayout {
    /// Minimum and maximum clamped bounds for each resizable pane.
    pub const NAV_RANGE: (u16, u16) = (180, 420);
    /// Minimum and maximum clamped width for the contextual inspector.
    pub const INSPECTOR_RANGE: (u16, u16) = (260, 560);
    /// Minimum and maximum clamped height for the bottom navigation dock.
    pub const DOCK_RANGE: (u16, u16) = (132, 320);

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

/// What the user did in the Analyze workspace.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// Files picked for analysis.
    Open(Vec<PathBuf>),
    /// A converted file, handed over from Encode.
    OpenResult(ResultOf),
    /// Show the document at this index of [`Analysis::documents`].
    Show(i32),
    /// Close the shown document.
    Close,
    /// Read the shown document again, after it failed or its read was
    /// cancelled.
    Reopen,
    /// Stop reading the shown document.
    Cancel,
    /// Stop reading the document at this index of [`Analysis::documents`].
    CancelDocument(i32),
    /// The shown document's way out of [`Phase::Changed`] or
    /// [`Phase::Missing`]: a changed file is read as a new one; for a
    /// missing one, the caller asks where it is now and sends
    /// [`Input::Relink`].
    Resolve,
    /// Read the missing document of path `missing` from file `to` instead.
    /// It is shown, and checked and read by [`Analysis::read_shown`].
    Relink {
        /// Where it was.
        missing: PathBuf,
        /// Where it is now, as the user located it.
        to: PathBuf,
    },
    /// A visible navigator row, by its slot from the top.
    RowClicked(i32),
    /// Move the navigator selection.
    Move(Step),
    /// Scroll the navigator by this many rows.
    Scroll(i32),
    /// Scroll the navigator to this share of its rows.
    ScrollTo(f32),
    /// A byte of the byte window, by its slot.
    ByteClicked(i32),
    /// Move the byte cursor.
    Cursor(Step),
    /// Select the element that holds the byte cursor.
    SelectAtCursor,
    /// Show or hide the byte view.
    ToggleBytes,
    /// Show or hide playback for this inspection read.
    TogglePlayback,
    /// Select the source byte linked to an output picture.
    PlaybackByte {
        /// The current inspection read.
        document: u64,
        /// The byte offset in the source file.
        offset: u64,
    },
    /// Back in the selection history.
    Back,
    /// Forward in the selection history.
    Forward,
    /// Go to a byte offset, as typed: decimal, or hexadecimal after `0x`.
    GoTo(String),
    /// The type filter, by index into [`Analysis::type_choices`].
    TypeFilter(i32),
    /// The layer filter, by index into [`Analysis::layer_choices`].
    LayerFilter(i32),
    /// Admit every element again.
    ClearFilters,
    /// Show Properties, Syntax, Findings or Layers.
    EvidenceView(i32),
    /// Switch the primary Analyze task subview (`Inspect`, `Bitstream`, `Statistics`, `Findings`).
    ChooseTask(i32),
    /// Switch the contextual detail destination in Inspect (`Summary`, `Layers`, `References`, `Blocks`, `Stages`, `Entropy`).
    ChooseInspectDetail(i32),
    /// Toggle the optional left structural navigator in Inspect.
    SetNavigatorOpen(bool),
    /// Toggle the right contextual inspector in Inspect.
    SetInspectorOpen(bool),
    /// Toggle the bottom navigation dock in Inspect.
    SetDockOpen(bool),
    /// Toggle the optional hex byte drawer inside Inspect.
    SetInspectBytesOpen(bool),
    /// Adjust left navigator width by a signed logical pixel delta.
    ResizeNavigator(i32),
    /// Adjust right inspector width by a signed logical pixel delta.
    ResizeInspector(i32),
    /// Adjust bottom dock height by a signed logical pixel delta.
    ResizeDock(i32),
    /// Enter or exit Focus Viewer mode.
    SetFocusViewer(bool),
    /// Reset all resizable workbench panes and exit Focus Viewer.
    ResetLayout,
    /// Operate the layer inspector.
    Layer(LayerInput),
    /// Search the open evidence view.
    EvidenceSearch(String),
    /// Filter finding rule IDs.
    EvidenceRule(String),
    /// Select a finding severity filter.
    EvidenceSeverity(i32),
    /// Select a finding layer filter.
    EvidenceLayer(i32),
    /// Select a visible evidence row.
    EvidencePick(i32),
    /// Move the selection within the current evidence list.
    EvidenceMove(Step),
    /// Change the current evidence page.
    EvidencePage(i32),
    /// Select the previous or next matching finding.
    FindingStep(i32),
    /// Validate the current source.
    Validate,
    /// Stop validation of the current source.
    CancelValidation,
    /// Show or hide the timeline panel and its table.
    TimelineLayout(Layout),
    /// Build decoded timeline facts for the shown document.
    TimelineBuild,
    /// Stop collecting timeline facts.
    TimelineCancel,
    /// Refresh indexed rows during an active timeline scan.
    TimelineRefresh,
    /// Request a range in the selected order.
    TimelineRange {
        /// The timeline order.
        view: TimelineView,
        /// The first zero-based ordinal.
        first: u64,
        /// The number of rows to include.
        limit: u64,
        /// The maximum number of graph buckets.
        buckets: u32,
    },
    /// Select an exact target in the current timeline.
    TimelineSelect(TimelineTarget),
    /// Step to the preceding or following timeline entry.
    TimelineStep(i32),
    /// Show the findings for the selected timeline entry.
    TimelineLinkFindings,
    /// Request reference evidence for the selected coded frame.
    InspectReferences,
    /// Stop reading the reference evidence.
    StopReferences,
    /// Request block evidence for the selected coded frame.
    InspectBlocks,
    /// Stop reading block evidence.
    StopBlocks,
    /// Interact with the decoder stage inspector.
    Stage(StageInput),
    /// Follow the direct dependency at this row.
    FollowReference(i32),
    /// Inspect motion or follow a reference from the selected coding block.
    BlockMotion(BlockMotionInput),
    /// Inspect entropy observations for the selected decoder region.
    Entropy(EntropyInput),
    /// Remove the indexes saved on disk.
    ClearCache,
}

/// What a request was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Asked {
    Open,
    Evidence(EvidenceRequest),
    Timeline(TimelineRequest),
    Layers(layers::Request),
    CancelLayers,
    References(studio_domain::references::ReferenceQuery),
    Blocks(studio_domain::blocks::BlockQuery),
    Overlay(studio_domain::blocks::BlockQuery),
    Entropy(studio_domain::blocks::BlockQuery),
    ReferencePreview(references::ReferencePreviewQuery),
    Cancel,
    Close,
    Page { generation: u64, first: u64 },
    Locate { generation: u64, purpose: Purpose },
    Bytes { offset: u64, len: u32 },
}

/// What a locate answer does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// Select what it found. From a byte or an offset the byte window
    /// stays; from the list it moves to the element.
    Select {
        from_list: bool,
    },
    /// Select the element of a restored view, as from the list. Unlike a
    /// selection of the user's, it keeps a restored view the read could
    /// not apply in full.
    Restore,
    Evidence {
        pick: Pick,
        offset: u64,
    },
    /// Select the OBU for a timeline entry.
    Timeline,
    /// Learn the selection's row under the filter.
    Position,
}

/// The Analyze workspace's documents and requests.
#[derive(Debug, Default)]
pub struct Analysis {
    documents: Vec<Document>,
    shown: usize,
    next_document: u64,
    next_request: u64,
    /// Requests not answered: request id to engine document id and purpose.
    pending: HashMap<u64, (u64, Asked)>,
    cache_clear: Option<u64>,
    timeline_picture: Option<(u64, Option<u64>)>,
    layout: Layout,
    workbench: WorkbenchLayout,
    notice: Option<String>,
    /// Why the documents cannot be saved, while that is so.
    storage: Option<String>,
    dirty: bool,
    reference_view: Option<(u64, crate::preview::HistoryView)>,
    overlay: block_overlay::Overlay,
    motion_preview: Option<block_motion::PreviewSelection>,
    entropy: entropy::Entropy,
    show_motion: bool,
}

impl Analysis {
    /// No documents.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The documents of the last session, not read yet, with the shown
    /// one shown. At most [`MAX_DOCUMENTS`] are kept, each file and origin
    /// once; the notice says how many were not, and when the view could
    /// not be read at all.
    #[must_use]
    pub fn restored(view: RestoredView) -> Self {
        let mut analysis = Self::default();
        analysis.set_documents(view, "the last session");
        analysis
    }

    /// Closes every document and takes the documents of an opened
    /// investigation in their place, not read yet. Request and document
    /// ids go on counting, so an answer for a closed document reaches none
    /// of the new ones.
    pub(crate) fn replace(&mut self, view: RestoredView) -> Vec<Effect> {
        let mut out = Vec::new();
        while !self.documents.is_empty() {
            self.shown = 0;
            self.close(&mut out);
        }
        self.set_documents(view, "the investigation");
        out
    }

    fn set_documents(&mut self, view: RestoredView, from: &str) {
        let RestoredView {
            documents: saved,
            shown,
            mut dropped,
            unreadable,
            layout,
            ..
        } = view;
        self.layout = layout;
        let wanted = saved.get(shown).map(|s| (s.path.clone(), s.origin.clone()));
        let mut documents: Vec<Document> = Vec::new();
        for saved in saved {
            let twin = documents
                .iter()
                .any(|d| d.path == saved.path && d.origin == saved.origin);
            if !twin && documents.len() < MAX_DOCUMENTS {
                documents.push(Document::new(saved.path, saved.origin, saved.restore));
            } else {
                dropped += 1;
            }
        }
        let why = "a path written on another kind of system, a second copy of a document, or \
                   more than four";
        self.notice = match (unreadable, dropped) {
            (Some(copy), _) => Some(format!(
                "The documents of {from} could not be read, so none was restored. \
                 The saved list as it was is kept at {}.",
                copy.display()
            )),
            (None, 0) => None,
            (None, 1) => Some(format!("1 document of {from} was not restored ({why}).")),
            (None, n) => Some(format!(
                "{n} documents of {from} were not restored ({why})."
            )),
        };
        // The shown one, wherever it is in the list kept.
        self.shown = wanted
            .and_then(|(path, origin)| {
                documents
                    .iter()
                    .position(|d| d.path == path && d.origin == origin)
            })
            .unwrap_or(0);
        self.documents = documents;
        self.dirty = true;
    }

    /// The panels that are shown.
    #[must_use]
    pub const fn layout(&self) -> Layout {
        self.layout
    }

    /// The Analyze workbench task and pane layout.
    #[must_use]
    pub const fn workbench(&self) -> WorkbenchLayout {
        self.workbench
    }

    /// Applies a persisted workbench layout (clamped to valid bounds, transient Focus Viewer off).
    pub fn set_workbench(&mut self, mut workbench: WorkbenchLayout) {
        workbench.focus_viewer = false;
        self.workbench = workbench.clamped();
        self.dirty = true;
    }

    /// The picture view of document `document` uses `grain`, `surface` and
    /// `zoom`. Returns whether that changed the view.
    pub(crate) fn set_picture_view(
        &mut self,
        document: u64,
        grain: GrainPolicy,
        surface: PictureSurface,
        zoom: u8,
    ) -> bool {
        let Some(doc) = self.index_of(document).map(|at| &mut self.documents[at]) else {
            return false;
        };
        let changed = (doc.grain, doc.surface, doc.zoom) != (grain, surface, zoom);
        (doc.grain, doc.surface, doc.zoom) = (grain, surface, zoom);
        changed
    }

    /// Every document as the journal keeps it, and the shown one's index.
    #[must_use]
    pub fn saved(&self) -> (Vec<Saved>, usize) {
        (
            self.documents.iter().map(Document::saved).collect(),
            self.shown,
        )
    }

    /// Reads the shown document when it is not read yet; the others wait
    /// until they are shown, so none of them delays it. The engine answers
    /// [`Phase::Missing`] when nothing is at its path, and [`Phase::Changed`]
    /// without a scan when the file is not the one its restored view expects.
    pub fn read_shown(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        let at = self.shown;
        if self
            .documents
            .get(at)
            .is_some_and(|doc| doc.phase == Phase::Unread)
        {
            self.dirty = true;
            self.read(at, &mut out);
        }
        out
    }

    /// Whether any document needs the inspect process: one is being read,
    /// or is open there.
    #[must_use]
    pub fn needs_engine(&self) -> bool {
        self.cache_clear.is_some() || self.documents.iter().any(Document::in_engine)
    }

    /// The inspect process was let go while no document needed it: what
    /// was asked of it has nobody to answer.
    pub fn engine_released(&mut self) {
        self.pending.clear();
    }

    /// Whether the shown document can be read again: its read was cancelled
    /// and kept only the start of the file.
    #[must_use]
    pub fn can_read_again(&self) -> bool {
        self.shown().and_then(Document::summary).is_some_and(|s| {
            matches!(&s.outcome, ScanOutcome::Stopped { problem } if problem.kind == ProblemKind::Cancelled)
        })
    }

    /// Every document, in the order they were opened.
    #[must_use]
    pub fn documents(&self) -> &[Document] {
        &self.documents
    }

    /// The index of the shown document.
    #[must_use]
    pub const fn shown_index(&self) -> usize {
        self.shown
    }

    /// The shown document.
    #[must_use]
    pub fn shown(&self) -> Option<&Document> {
        self.documents.get(self.shown)
    }

    /// A problem that is about no single document.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The one notice the workspace shows: the shown document's request
    /// problem, then a problem about no single document, then why the
    /// documents are not saved, then what stays true of the shown file.
    #[must_use]
    pub fn notice_line(&self) -> Option<&str> {
        let doc = self.shown();
        doc.and_then(Document::notice)
            .or(self.notice.as_deref())
            .or(self.storage.as_deref())
            .or_else(|| doc.and_then(Document::caution))
    }

    /// Records why the documents cannot be saved (`None` once they can).
    pub fn set_storage_problem(&mut self, problem: Option<String>) {
        if self.storage != problem {
            self.storage = problem;
            self.dirty = true;
        }
    }

    /// Whether a request to the inspect process is not answered yet.
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.cache_clear.is_some() || !self.pending.is_empty()
    }

    /// Whether the cache clear request is still pending.
    #[must_use]
    pub const fn clearing_cache(&self) -> bool {
        self.cache_clear.is_some()
    }

    /// Whether anything changed since the last call.
    pub const fn take_dirty(&mut self) -> bool {
        let dirty = self.dirty;
        self.dirty = false;
        dirty
    }

    /// The type filter's choices for the shown document: every element,
    /// unparsed regions when there are any, then each OBU type present.
    #[must_use]
    pub fn type_choices(&self) -> Vec<KindFilter> {
        kind_choices(self.shown().and_then(Document::summary))
    }

    /// The layer filter's choices for the shown document: every layer, then
    /// each layer pair present.
    #[must_use]
    pub fn layer_choices(&self) -> Vec<Option<LayerFilter>> {
        layer_choices(self.shown().and_then(Document::summary))
    }

    /// The user did something.
    #[allow(clippy::too_many_lines)]
    pub fn input(&mut self, input: Input) -> Vec<Effect> {
        let mut out = Vec::new();
        self.dirty = true;
        match input {
            Input::Open(paths) => {
                for path in paths {
                    self.open(path, Origin::File, &mut out);
                }
            }
            Input::OpenResult(result) => {
                let path = result.output.clone();
                self.open(path, Origin::Result(result), &mut out);
            }
            Input::Show(index) => {
                self.cancel_timeline_location(self.shown);
                if let Some(index) = usize::try_from(index)
                    .ok()
                    .filter(|i| *i < self.documents.len())
                {
                    self.show_document(index, &mut out);
                }
            }
            Input::Close => self.close(&mut out),
            Input::TimelineLayout(layout) => {
                self.layout = layout;
                if layout.timeline {
                    self.workbench.task = AnalyzeTask::Statistics;
                    self.workbench.focus_viewer = false;
                } else if self.workbench.task == AnalyzeTask::Statistics {
                    self.workbench.task = AnalyzeTask::Inspect;
                }
            }
            Input::ChooseTask(index) => self.choose_task(AnalyzeTask::from_index(index), &mut out),
            Input::ChooseInspectDetail(index) => {
                self.choose_inspect_detail(InspectDetail::from_index(index), &mut out);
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
                if open && let Some(at) = self.open_index() {
                    self.documents[at].bytes.shown = true;
                    self.fetch_bytes(at, &mut out);
                }
            }
            Input::ResizeNavigator(delta) => {
                let width = i32::from(self.workbench.navigator_width).saturating_add(delta);
                self.workbench.navigator_width = u16::try_from(width.max(0))
                    .unwrap_or(u16::MAX)
                    .clamp(WorkbenchLayout::NAV_RANGE.0, WorkbenchLayout::NAV_RANGE.1);
            }
            Input::ResizeInspector(delta) => {
                let width = i32::from(self.workbench.inspector_width).saturating_add(delta);
                self.workbench.inspector_width =
                    u16::try_from(width.max(0)).unwrap_or(u16::MAX).clamp(
                        WorkbenchLayout::INSPECTOR_RANGE.0,
                        WorkbenchLayout::INSPECTOR_RANGE.1,
                    );
            }
            Input::ResizeDock(delta) => {
                let height = i32::from(self.workbench.dock_height).saturating_add(delta);
                self.workbench.dock_height = u16::try_from(height.max(0))
                    .unwrap_or(u16::MAX)
                    .clamp(WorkbenchLayout::DOCK_RANGE.0, WorkbenchLayout::DOCK_RANGE.1);
            }
            Input::SetFocusViewer(on) => {
                if on {
                    self.workbench.task = AnalyzeTask::Inspect;
                }
                self.workbench.focus_viewer = on;
            }
            Input::ResetLayout => {
                let task = self.workbench.task;
                self.workbench = WorkbenchLayout {
                    task,
                    ..WorkbenchLayout::default()
                };
            }
            Input::Reopen => self.reopen(&mut out),
            Input::Cancel => self.cancel(self.shown, &mut out),
            Input::CancelDocument(index) => {
                if let Ok(at) = usize::try_from(index) {
                    self.cancel(at, &mut out);
                }
            }
            Input::Resolve => {
                let at = self.shown;
                if let Some(doc) = self.documents.get_mut(at)
                    && let Phase::Changed { .. } = doc.phase
                {
                    doc.restore = None;
                    self.read(at, &mut out);
                }
            }
            Input::Relink { missing, to } => {
                let at = self
                    .documents
                    .iter()
                    .position(|d| d.phase == Phase::Missing && d.path == missing);
                if let Some(at) = at {
                    let doc = &mut self.documents[at];
                    if let Origin::Result(result) = &mut doc.origin {
                        result.output.clone_from(&to);
                    }
                    doc.path = to;
                    doc.phase = Phase::Unread;
                    self.show_document(at, &mut out);
                }
            }
            Input::PlaybackByte { document, offset } => {
                self.cancel_timeline_location(self.shown);
                if let Some(doc) = self.documents.get_mut(self.shown)
                    && doc.id == document
                    && doc.len().is_some_and(|len| offset < len)
                {
                    doc.notice = None;
                    doc.user_selected = true;
                    doc.bytes.shown = true;
                    self.workbench.inspect_bytes_open = true;
                    self.workbench.focus_viewer = false;
                    self.select_byte_at(self.shown, offset, &mut out);
                }
            }
            Input::TogglePlayback => {}
            Input::ClearCache => {
                if self.cache_clear.is_none() {
                    self.next_request += 1;
                    self.cache_clear = Some(self.next_request);
                    self.notice = None;
                    out.push(Effect {
                        request_id: self.next_request,
                        command: Command::AnalysisClearCache,
                    });
                }
            }
            other => {
                if let Some(at) = self.open_index() {
                    self.document_input(at, other, &mut out);
                }
            }
        }
        self.ensure_layers(&mut out);
        out
    }

    fn reopen(&mut self, out: &mut Vec<Effect>) {
        let at = self.shown;
        if self.can_read_again() {
            self.read_again(at, out);
        } else if matches!(
            self.documents.get(at).map(Document::phase),
            Some(Phase::Failed { .. })
        ) {
            self.read(at, out);
        }
    }

    /// Reads document `at` again while the engine still holds the part
    /// that was read. The engine gives that read back. Its view stays in
    /// `restore`.
    fn read_again(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.restore_from_live(at);
        let document = self.documents[at].id;
        self.pending.retain(|_, (d, _)| *d != document);
        let validation = self.documents[at].evidence.running;
        self.release(document, validation, out);
        self.read(at, out);
    }

    /// The shown document's index, when it is open.
    fn open_index(&self) -> Option<usize> {
        self.documents
            .get(self.shown)
            .filter(|d| d.summary().is_some())
            .map(|_| self.shown)
    }

    #[allow(clippy::too_many_lines)] // Most lines name each input: the match stays exhaustive.
    fn document_input(&mut self, at: usize, input: Input, out: &mut Vec<Effect>) {
        self.cancel_timeline_if_selection_changes(at, &input);
        if matches!(
            input,
            Input::RowClicked(_)
                | Input::Move(_)
                | Input::ByteClicked(_)
                | Input::SelectAtCursor
                | Input::GoTo(_)
                | Input::TimelineSelect(_)
                | Input::TimelineStep(_)
                | Input::FollowReference(_)
        ) {
            self.documents[at].user_selected = true;
        }
        // A problem stays in view until the user does something else here.
        self.documents[at].notice = None;
        match input {
            Input::RowClicked(slot) => {
                let Ok(slot) = u64::try_from(slot) else {
                    return;
                };
                let doc = &self.documents[at];
                let position = doc.top.saturating_add(slot);
                if let Some(row) = doc.rows.get(&position).cloned() {
                    self.select(at, row, Position::Row(position), true, out);
                }
            }
            Input::Move(step) => self.step(at, step, out),
            Input::Scroll(rows) => {
                let top = self.documents[at]
                    .top
                    .saturating_add_signed(i64::from(rows));
                self.scroll_navigator(at, top, out);
            }
            Input::ScrollTo(share) => self.scroll_navigator_to(at, share, out),
            Input::ByteClicked(slot) => {
                let Ok(slot) = u64::try_from(slot) else {
                    return;
                };
                let doc = &mut self.documents[at];
                let offset = doc.bytes.offset.saturating_add(slot);
                if doc.len().is_some_and(|len| offset < len) {
                    doc.bytes.cursor = offset;
                    self.locate(
                        at,
                        LocateTarget::Offset { offset },
                        Purpose::Select { from_list: false },
                        out,
                    );
                }
            }
            Input::Cursor(step) => self.move_cursor(at, step, out),
            Input::SelectAtCursor => {
                let offset = self.documents[at].bytes.cursor;
                self.locate(
                    at,
                    LocateTarget::Offset { offset },
                    Purpose::Select { from_list: false },
                    out,
                );
            }
            Input::ToggleBytes => {
                let bytes = &mut self.documents[at].bytes;
                bytes.shown = !bytes.shown;
                self.fetch_bytes(at, out);
            }
            Input::Back => self.travel(at, false, out),
            Input::Forward => self.travel(at, true, out),
            Input::GoTo(text) => self.go_to(at, &text, out),
            Input::InspectBlocks => self.request_blocks(at, out),
            Input::StopBlocks => self.stop_blocks(at, out),
            Input::Stage(input) => self.stage_input(at, input, out),
            Input::InspectReferences => self.request_references(at, out),
            Input::StopReferences => self.stop_references(at, out),
            Input::FollowReference(index) => self.follow_reference(at, index, out),
            Input::BlockMotion(input) => self.block_motion_input(at, input, out),
            Input::Entropy(input) => self.entropy_input(input, out),
            Input::TypeFilter(index) => self.choose_kind(at, index, out),
            Input::LayerFilter(index) => self.choose_layer(at, index, out),
            Input::ClearFilters => self.refilter(at, RowFilter::default(), out),
            Input::Layer(input) => self.layer_input(at, input, out),
            Input::EvidenceView(_)
            | Input::EvidenceSearch(_)
            | Input::EvidenceRule(_)
            | Input::EvidenceSeverity(_)
            | Input::EvidenceLayer(_)
            | Input::EvidencePick(_)
            | Input::EvidenceMove(_)
            | Input::EvidencePage(_)
            | Input::FindingStep(_)
            | Input::Validate
            | Input::CancelValidation => self.evidence_input(at, input, out),
            Input::TimelineBuild
            | Input::TimelineCancel
            | Input::TimelineRefresh
            | Input::TimelineRange { .. }
            | Input::TimelineSelect(_)
            | Input::TimelineStep(_)
            | Input::TimelineLinkFindings => {
                self.timeline_input(at, &input, out);
            }
            Input::Open(_)
            | Input::OpenResult(_)
            | Input::Show(_)
            | Input::Close
            | Input::TimelineLayout(_)
            | Input::ChooseTask(_)
            | Input::ChooseInspectDetail(_)
            | Input::SetNavigatorOpen(_)
            | Input::SetInspectorOpen(_)
            | Input::SetDockOpen(_)
            | Input::SetInspectBytesOpen(_)
            | Input::ResizeNavigator(_)
            | Input::ResizeInspector(_)
            | Input::ResizeDock(_)
            | Input::SetFocusViewer(_)
            | Input::ResetLayout
            | Input::Reopen
            | Input::Cancel
            | Input::CancelDocument(_)
            | Input::Resolve
            | Input::Relink { .. }
            | Input::TogglePlayback
            | Input::PlaybackByte { .. }
            | Input::ClearCache => {}
        }
    }

    fn scroll_navigator(&mut self, at: usize, top: u64, out: &mut Vec<Effect>) {
        self.documents[at].top = top;
        self.clamp_top(at);
        self.fill(at, out);
    }

    fn scroll_navigator_to(&mut self, at: usize, share: f32, out: &mut Vec<Effect>) {
        let last = self.documents[at]
            .total
            .unwrap_or(0)
            .saturating_sub(VISIBLE_ROWS);
        // The index row limit is below the largest integer represented exactly by f64.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let top = (f64::from(share.clamp(0.0, 1.0)) * last as f64).round() as u64;
        self.scroll_navigator(at, top, out);
    }

    fn choose_task(&mut self, task: AnalyzeTask, out: &mut Vec<Effect>) {
        self.workbench.task = task;
        self.workbench.focus_viewer = false;
        let Some(at) = self.open_index() else {
            return;
        };
        match task {
            AnalyzeTask::Inspect => {}
            AnalyzeTask::Bitstream => {
                self.documents[at].layers.shown = false;
                if self.documents[at].evidence.tab > 1 {
                    self.documents[at].evidence.tab = 0;
                }
                self.documents[at].bytes.shown = true;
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
                self.documents[at].bytes.shown = true;
                self.fetch_bytes(at, out);
            }
        }
    }

    fn choose_inspect_detail(&mut self, detail: InspectDetail, out: &mut Vec<Effect>) {
        self.workbench.task = AnalyzeTask::Inspect;
        self.workbench.inspect_detail = detail;
        self.workbench.inspector_open = true;
        self.workbench.focus_viewer = false;
        let Some(at) = self.open_index() else {
            return;
        };
        match detail {
            InspectDetail::Summary => {
                self.documents[at].layers.shown = false;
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
            InspectDetail::Layers
            | InspectDetail::References
            | InspectDetail::Blocks
            | InspectDetail::Stages
            | InspectDetail::Entropy => {
                self.evidence_input(at, Input::EvidenceView(detail.as_index()), out);
            }
        }
    }

    fn evidence_input(&mut self, at: usize, input: Input, out: &mut Vec<Effect>) {
        match input {
            Input::EvidenceView(tab) => {
                if tab != references::TAB && self.documents[at].evidence.tab == references::TAB {
                    self.cancel_references(at, out);
                }
                if tab != stages::TAB && self.documents[at].evidence.tab == stages::TAB {
                    self.cancel_stages(at, out);
                }
                if tab != blocks::TAB && self.documents[at].evidence.tab == blocks::TAB {
                    self.cancel_blocks(at, out);
                }
                match tab {
                    0 | 1 => {
                        self.workbench.task = AnalyzeTask::Bitstream;
                        self.workbench.focus_viewer = false;
                    }
                    2 => {
                        self.workbench.task = AnalyzeTask::Findings;
                        self.workbench.focus_viewer = false;
                    }
                    3..=7 => {
                        self.workbench.task = AnalyzeTask::Inspect;
                        self.workbench.inspect_detail = InspectDetail::from_index(tab);
                        self.workbench.inspector_open = true;
                        self.workbench.focus_viewer = false;
                    }
                    _ => {}
                }
                self.documents[at].layers.shown = tab == layers::TAB;
                if tab == layers::TAB {
                    return;
                }
                let evidence = &mut self.documents[at].evidence;
                evidence.tab = tab.clamp(0, entropy::TAB);
                let doc = &mut self.documents[at];
                if doc.evidence.selected.is_none()
                    && let Some(place) = doc.history.get_mut(doc.at)
                {
                    place.evidence_tab = doc.evidence.tab;
                }
                let evidence = &mut doc.evidence;
                evidence.first = 0;
                evidence.reveal_selection();
                self.ensure_syntax(at, out);
            }
            Input::EvidenceSearch(query) => {
                let evidence = &mut self.documents[at].evidence;
                if evidence.tab == 2 {
                    evidence.finding_query = query;
                } else {
                    evidence.syntax_query = query;
                }
                evidence.first = 0;
            }
            Input::EvidenceRule(rule) => {
                self.documents[at].evidence.rule_query = rule;
                self.documents[at].evidence.first = 0;
            }
            Input::EvidenceSeverity(severity) => {
                self.documents[at].evidence.severity = severity;
                self.documents[at].evidence.first = 0;
            }
            Input::EvidenceLayer(layer) => {
                self.documents[at].evidence.layer = layer;
                self.documents[at].evidence.first = 0;
            }
            Input::EvidencePick(slot) => {
                let evidence = &self.documents[at].evidence;
                if let Ok(slot) = usize::try_from(slot)
                    && let Some(&index) =
                        evidence.matching().get(evidence.first.saturating_add(slot))
                {
                    self.pick_evidence(at, index, out);
                }
            }
            Input::EvidenceMove(step) => self.move_evidence(at, step, out),
            Input::EvidencePage(direction) => {
                let evidence = &mut self.documents[at].evidence;
                if direction < 0 {
                    evidence.first = evidence.first.saturating_sub(VIEW_ROWS);
                } else if evidence.first + VIEW_ROWS < evidence.matching().len() {
                    evidence.first += VIEW_ROWS;
                }
            }
            Input::FindingStep(direction) => {
                self.move_evidence(at, if direction < 0 { Step::Up } else { Step::Down }, out);
            }
            Input::Validate => {
                self.workbench.task = AnalyzeTask::Findings;
                self.workbench.focus_viewer = false;
                self.start_validation(
                    at,
                    studio_domain::validation::ValidationSettings::default(),
                    out,
                );
            }
            Input::CancelValidation => self.stop_validation(at, out),
            _ => {}
        }
    }

    fn choose_kind(&mut self, at: usize, index: i32, out: &mut Vec<Effect>) {
        let choice = usize::try_from(index)
            .ok()
            .and_then(|i| self.type_choices().get(i).copied());
        if let Some(kind) = choice {
            let filter = RowFilter {
                kind,
                ..self.documents[at].filter
            };
            self.refilter(at, filter, out);
        }
    }

    fn choose_layer(&mut self, at: usize, index: i32, out: &mut Vec<Effect>) {
        let choice = usize::try_from(index)
            .ok()
            .and_then(|i| self.layer_choices().get(i).copied());
        if let Some(layer) = choice {
            let filter = RowFilter {
                layer,
                ..self.documents[at].filter
            };
            self.refilter(at, filter, out);
        }
    }

    fn show_document(&mut self, at: usize, out: &mut Vec<Effect>) {
        if at != self.shown
            && let Some(document) = self.documents.get(self.shown)
        {
            let (references, blocks) = (document.references.busy(), document.blocks.busy());
            if references {
                self.cancel_references(self.shown, out);
            }
            if blocks {
                self.cancel_blocks(self.shown, out);
            }
            self.cancel_stages(self.shown, out);
        }
        self.shown = at;
    }

    /// The document of `path`, whatever its origin. A document whose read
    /// failed or whose file is missing is not used again.
    fn document_of(&self, path: &Path) -> Option<usize> {
        self.documents.iter().position(|d| {
            d.path == path && !matches!(d.phase, Phase::Failed { .. } | Phase::Missing)
        })
    }

    /// Opens `path`, or shows it when it is already open or opening, also
    /// from another origin: one file has one document. A file opened as a
    /// file takes the converted result of `origin`.
    fn open(&mut self, path: PathBuf, origin: Origin, out: &mut Vec<Effect>) {
        if let Some(at) = self.document_of(&path) {
            let doc = &mut self.documents[at];
            if doc.origin == Origin::File && matches!(origin, Origin::Result(_)) {
                if let Some(why) = unproven(&origin, doc.summary(), &path) {
                    doc.notice = Some(why);
                } else {
                    doc.origin = origin;
                    if let Some(summary) = doc.summary() {
                        doc.caution = result_caution(&doc.origin, summary);
                    }
                }
            }
            self.show_document(at, out);
            return;
        }
        if self.documents.len() >= MAX_DOCUMENTS {
            self.notice = Some(format!(
                "At most {MAX_DOCUMENTS} documents can be open. Close one to open {}.",
                crate::present::file_name(&path)
            ));
            return;
        }
        self.notice = None;
        self.documents.push(Document::new(path, origin, None));
        self.show_document(self.documents.len() - 1, out);
        self.read(self.shown, out);
    }

    /// Starts a new read of document `at` with a new engine id. Everything
    /// the last read showed is dropped; its view stays in `restore`.
    fn read(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.clear_frame_evidence(at, out);
        self.next_document += 1;
        let id = self.next_document;
        let old = &self.documents[at];
        let (path, origin, restore) = (old.path.clone(), old.origin.clone(), old.restore.clone());
        let output_target = old.output_target.clone();
        let source = WirePath::from_path(&path);
        let expected = match &origin {
            Origin::Result(ResultOf {
                file: Some(file), ..
            }) => Some(file.expected()),
            _ => restore.as_ref().map(Restore::expected),
        };
        let mut doc = Document::new(path, origin, restore);
        doc.output_target = output_target;
        doc.id = id;
        doc.phase = Phase::Opening;
        self.documents[at] = doc;
        self.send(id, Asked::Open, out, move |document| {
            Command::AnalysisOpenProgressive {
                document,
                source,
                expected,
            }
        });
    }

    /// Keeps the view on document `at`'s current read for its next one.
    fn restore_from_live(&mut self, at: usize) {
        let doc = &mut self.documents[at];
        doc.restore = doc.restore();
    }

    /// Stops reading document `at`.
    fn cancel(&mut self, at: usize, out: &mut Vec<Effect>) {
        if let Some(doc) = self.documents.get_mut(at)
            && doc.phase == Phase::Opening
        {
            self.dirty = true;
            doc.phase = Phase::Cancelling;
            let document = doc.id;
            self.send(document, Asked::Cancel, out, |document| {
                Command::AnalysisCancel { document }
            });
        }
    }

    fn close(&mut self, out: &mut Vec<Effect>) {
        if self.shown >= self.documents.len() {
            return;
        }
        self.clear_frame_evidence(self.shown, out);
        let doc = self.documents.remove(self.shown);
        // Its answers have nobody to go to now.
        self.pending.retain(|_, (document, _)| *document != doc.id);
        if doc.phase == Phase::Opening {
            self.send(doc.id, Asked::Cancel, out, |document| {
                Command::AnalysisCancel { document }
            });
        }
        // A cancelled read keeps what it read, so the engine holds it until
        // it is closed. The close waits behind the open in the engine's
        // queue, so the slot is free before any later open.
        if doc.in_engine() {
            self.release(doc.id, doc.evidence.running, out);
        }
        self.shown = self.shown.min(self.documents.len().saturating_sub(1));
        self.notice = None;
        if self.documents.is_empty() {
            self.workbench.task = AnalyzeTask::Inspect;
            self.workbench.inspect_detail = InspectDetail::Summary;
            self.workbench.focus_viewer = false;
        }
    }

    fn release(&mut self, document: u64, validation: Option<u64>, out: &mut Vec<Effect>) {
        if let Some(validation) = validation {
            self.send(
                document,
                Asked::Evidence(EvidenceRequest::Cancel),
                out,
                |document| Command::AnalysisCancelValidation {
                    document,
                    validation,
                },
            );
        }
        self.send(document, Asked::Close, out, |document| {
            Command::AnalysisClose { document }
        });
    }

    fn send(
        &mut self,
        document: u64,
        asked: Asked,
        out: &mut Vec<Effect>,
        command: impl FnOnce(u64) -> Command,
    ) -> u64 {
        self.next_request += 1;
        let request_id = self.next_request;
        self.pending.insert(request_id, (document, asked));
        out.push(Effect {
            request_id,
            command: command(document),
        });
        request_id
    }

    fn index_of(&self, document: u64) -> Option<usize> {
        self.documents.iter().position(|d| d.id == document)
    }

    /// An answer from the inspect process.
    pub fn event(&mut self, request_id: u64, event: Event) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.cache_clear == Some(request_id) {
            self.cache_clear_event(event);
            return out;
        }
        let Some(&(document, asked)) = self.pending.get(&request_id) else {
            return out;
        };
        if reply_document(&event).is_some_and(|d| d != document) {
            return out;
        }
        if !matches!(event, Event::AnalysisOpenProgress { .. }) {
            self.pending.remove(&request_id);
        }
        let Some(at) = self.index_of(document) else {
            return out;
        };
        self.dirty = true;
        if let Asked::Entropy(query) = asked {
            self.entropy_event(at, request_id, query, event, &mut out);
        } else {
            self.event_for_document(at, request_id, asked, event, &mut out);
        }
        self.ensure_layers(&mut out);
        if let Some(at) = self.index_of(document) {
            self.advance_output(at, &mut out);
        }
        out
    }

    fn event_for_document(
        &mut self,
        at: usize,
        request_id: u64,
        asked: Asked,
        event: Event,
        out: &mut Vec<Effect>,
    ) {
        match (asked, event) {
            (Asked::Open, Event::AnalysisOpenProgress { summary, .. }) => {
                let doc = &mut self.documents[at];
                if doc.in_engine()
                    && doc
                        .restore
                        .as_ref()
                        .is_none_or(|view| same_file(view.fingerprint, summary.fingerprint))
                {
                    doc.update_partial(summary);
                    self.fill(at, out);
                    self.fetch_bytes(at, out);
                }
            }
            (Asked::Open, Event::AnalysisOpened { summary, .. }) => {
                self.opened(at, summary, out);
            }
            (Asked::Open, Event::AnalysisChanged { found, .. }) => self.changed(at, found),
            (
                Asked::Page { generation, first },
                Event::AnalysisPage {
                    first: answered,
                    total,
                    rows,
                    ..
                },
            ) => {
                let asked = (generation, first);
                self.paged(at, asked, answered, total, rows, out);
            }
            (
                Asked::Locate {
                    generation,
                    purpose,
                },
                Event::AnalysisLocated { row, found, .. },
            ) => {
                self.located(at, request_id, generation, purpose, row, *found, out);
            }
            (Asked::Bytes { offset, len }, Event::AnalysisBytes { bytes, .. }) => {
                let doc = &mut self.documents[at];
                if doc.bytes.asked == Some((request_id, offset)) {
                    doc.bytes.asked = None;
                }
                if bytes.len() != len as usize {
                    self.broken(at, "a byte range of another length than asked for", out);
                } else if doc.bytes.offset == offset {
                    doc.bytes.data = Some(bytes);
                }
            }
            (Asked::References(query), Event::AnalysisReferencesReady { evidence, .. }) => {
                let references = &mut self.documents[at].references;
                if evidence.query == query && evidence.frame.coded_offset == query.coded_offset {
                    references.accept(request_id, evidence);
                } else {
                    references.fail(
                        request_id,
                        None,
                        "The result had a different frame or selection.",
                    );
                }
            }
            (Asked::Blocks(query), Event::AnalysisBlocksReady { evidence, .. }) => {
                self.documents[at].accept_block_query(request_id, query, evidence);
            }
            (Asked::Overlay(query), Event::AnalysisBlocksReady { evidence, .. }) => {
                self.accept_overlay(request_id, query, evidence, out);
            }
            (
                Asked::ReferencePreview(query),
                Event::AnalysisTimelineLocated {
                    scan, selection, ..
                },
            ) => self.accept_reference_preview(at, request_id, query, scan, *selection),
            (_, Event::AnalysisFailed { code, message, .. }) => {
                self.failed(at, request_id, asked, Some(code), message);
                self.retry_timeline_after_failure(at, asked, out);
            }
            // A refused cancel: the open was answered first, and decides.
            (Asked::Cancel, Event::Error { .. }) => {}
            (_, Event::Error { message, .. }) => {
                self.failed(at, request_id, asked, None, message);
                self.retry_timeline_after_failure(at, asked, out);
            }
            (Asked::Timeline(request), event) => {
                self.timeline_event(at, request_id, request, event, out);
            }
            (Asked::Layers(request), event) => {
                self.layer_event(at, request_id, request, event, out);
            }
            (Asked::Evidence(request), event) => {
                self.evidence_event(at, request_id, request, event, out);
            }
            // An answer of the wrong kind breaks the protocol.
            (Asked::Cancel | Asked::Close | Asked::CancelLayers, _) => {}
            _ => self.broken(at, "an answer of the wrong kind", out),
        }
    }

    fn cache_clear_event(&mut self, event: Event) {
        self.cache_clear = None;
        self.dirty = true;
        self.notice = Some(match event {
            Event::AnalysisCacheCleared => "Studio cleared the index cache.".into(),
            Event::Error { message, .. } => {
                format!("Studio could not clear the index cache. {message}")
            }
            _ => "Studio could not confirm that the engine cleared the index cache.".into(),
        });
    }

    /// The engine found another file than the document expects, before it
    /// scanned. It holds no read of the file. A converted result is refused;
    /// a restored view waits.
    fn changed(&mut self, at: usize, found: SourceFingerprint) {
        let doc = &mut self.documents[at];
        if !doc.in_engine() {
            return;
        }
        doc.pending_batch = None;
        match &doc.origin {
            Origin::Result(ResultOf {
                file: Some(file), ..
            }) => {
                let message = not_the_result(&doc.path, Some((file.fingerprint, found)));
                doc.fail(message, ReadEnd::Failure);
            }
            _ => doc.phase = Phase::Changed { now: found },
        }
    }

    /// Apply the final summary and restore the view for this source.
    fn opened(&mut self, at: usize, summary: DocumentSummary, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if !doc.in_engine() {
            return;
        }
        let document = doc.id;
        let partial = doc.partial.take().is_some();
        let batch = doc.pending_batch.take();
        if let Origin::Result(ResultOf {
            file: Some(file), ..
        }) = &doc.origin
            && whole_digest(&summary).is_some_and(|digest| *digest != file.digest)
        {
            // The engine found the size, time and file id of the result
            // before the scan; the content is another.
            let message = not_the_result(&doc.path, None);
            doc.fail(message, ReadEnd::Failure);
            self.send(document, Asked::Close, out, |document| {
                Command::AnalysisClose { document }
            });
            return;
        }
        if let Some(caution) = result_caution(&doc.origin, &summary) {
            doc.caution = Some(caution);
        }
        match doc.restore.take() {
            Some(restore) if !restore.applies_to(&summary) => {
                // Never trust the path alone: the view waits. The
                // engine gives the read back, so nothing of it
                // outlives the change, an engine stop included.
                doc.restore = Some(restore);
                doc.phase = Phase::Changed {
                    now: summary.fingerprint,
                };
                self.send(document, Asked::Close, out, |document| {
                    Command::AnalysisClose { document }
                });
            }
            restore => {
                doc.phase = Phase::Open(Box::new(summary));
                doc.refresh_total |= partial;
                if let Some(restore) = restore {
                    self.apply(at, restore, out);
                }
                self.fill(at, out);
                self.fetch_bytes(at, out);
                self.ensure_syntax(at, out);
                if let Some(report) = batch {
                    self.attach_batch(at, *report);
                }
            }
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
        if doc.auto_initialized {
            return None;
        }
        let summary = doc.summary()?;
        let playable = summary.digest.is_some()
            && summary.obu_types.iter().any(|t| t.obu_type == 1)
            && summary
                .obu_types
                .iter()
                .any(|t| matches!(t.obu_type, 4 | 5 | 6 | 7 | 10 | 11 | 12 | 13 | 14 | 19 | 21));
        if !playable {
            return None;
        }
        let document_id = doc.id;
        doc.auto_initialized = true;
        let mut out = Vec::new();
        if doc.layer_decode_selection() == studio_domain::layers::LayerDecodeSelection::Default
            && !doc.timeline.shown()
            && !doc.timeline.busy()
        {
            self.timeline_input(at, &Input::TimelineBuild, &mut out);
        }
        self.dirty = true;
        Some((document_id, out))
    }

    /// A page answered the request for `(generation, first)`.
    fn paged(
        &mut self,
        at: usize,
        (generation, first): (u64, u64),
        answered: u64,
        total: u64,
        rows: Vec<Row>,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        doc.asked.retain(|a| *a != (generation, first));
        if generation == doc.filter_generation {
            if answered != first || !page_fits(first, total, rows.len()) {
                self.broken(at, "a page that does not fit the rows it counts", out);
                return;
            }
            doc.total = Some(total);
            for (position, row) in (first..).zip(rows) {
                doc.rows.insert(position, row);
            }
            self.clamp_top(at);
            self.take_wanted(at, out);
        }
        self.fill(at, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn located(
        &mut self,
        at: usize,
        request_id: u64,
        generation: u64,
        purpose: Purpose,
        row: Option<u64>,
        found: Row,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let current = generation == doc.filter_generation;
        match purpose {
            Purpose::Select { .. } | Purpose::Restore => {
                if doc.locating != Some(request_id) {
                    return;
                }
                doc.locating = None;
                let position = if current {
                    Position::of(row)
                } else {
                    Position::Unknown
                };
                // The restored element is no choice of the user's: what
                // was kept of the restored view stays.
                let kept = (purpose == Purpose::Restore)
                    .then(|| doc.restore.take())
                    .flatten();
                let from_list = !matches!(purpose, Purpose::Select { from_list: false });
                self.select(at, found, position, from_list, out);
                if kept.is_some() {
                    self.documents[at].restore = kept;
                }
                if !current {
                    self.position_selection(at, out);
                }
            }
            Purpose::Evidence { pick, offset } => {
                if doc.locating != Some(request_id) {
                    return;
                }
                doc.locating = None;
                if !doc.evidence.has_finding(pick) {
                    return;
                }
                let position = if current {
                    Position::of(row)
                } else {
                    Position::Unknown
                };
                self.select_evidence(at, found, position, pick, Some(offset), out);
                if !current {
                    self.position_selection(at, out);
                }
            }
            Purpose::Timeline => {
                self.timeline_located(
                    at,
                    request_id,
                    found,
                    if current {
                        Position::of(row)
                    } else {
                        Position::Unknown
                    },
                    out,
                );
            }
            Purpose::Position => {
                let same = doc
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.row.index == found.index);
                if current && same {
                    if let Some(selected) = &mut doc.selected {
                        selected.position = Position::of(row);
                    }
                    if let Some(position) = row {
                        self.reveal(at, position);
                        self.fill(at, out);
                    }
                }
            }
        }
    }

    /// A request failed, with the engine's reason (`None` for a refused
    /// command). A changed or unknown document fails as a whole; a failed
    /// open is the document's answer; anything else is a notice.
    fn failed(
        &mut self,
        at: usize,
        request_id: u64,
        asked: Asked,
        code: Option<AnalysisFailure>,
        message: String,
    ) {
        let doc = &mut self.documents[at];
        match asked {
            Asked::Open => match code {
                Some(AnalysisFailure::Missing) => doc.phase = Phase::Missing,
                Some(AnalysisFailure::Cancelled) => doc.fail(
                    "Reading was cancelled before anything was read.".to_owned(),
                    ReadEnd::Cancel,
                ),
                _ => doc.fail(message, ReadEnd::Failure),
            },
            Asked::Page { generation, first } => {
                doc.asked.retain(|a| *a != (generation, first));
                fail_or_notice(doc, code, &message);
            }
            Asked::Bytes { offset, .. } => {
                if doc.bytes.asked == Some((request_id, offset)) {
                    doc.bytes.asked = None;
                }
                fail_or_notice(doc, code, &message);
            }
            Asked::Locate { purpose, .. } => {
                // Only the selecting locate's own failure stops it.
                if doc.locating == Some(request_id) {
                    doc.locating = None;
                    if purpose == Purpose::Timeline {
                        doc.timeline.fail_link(message.clone());
                    }
                }
                fail_or_notice(doc, code, &message);
            }
            Asked::Evidence(request) => {
                if matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                ) {
                    fail_or_notice(doc, code, &message);
                } else {
                    doc.evidence.fail(request_id, request, message);
                }
            }
            Asked::Timeline(request) => {
                if matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                ) {
                    fail_or_notice(doc, code, &message);
                } else {
                    doc.timeline.fail(request_id, request, message);
                }
            }
            Asked::Layers(request) => {
                if matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                ) {
                    fail_or_notice(doc, code, &message);
                } else {
                    doc.layers.fail(request_id, request, message);
                }
            }
            Asked::References(_) => {
                if matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                ) {
                    fail_or_notice(doc, code, &message);
                } else {
                    doc.references.fail(request_id, code, &message);
                }
            }
            Asked::Blocks(query) => {
                if matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                ) {
                    fail_or_notice(doc, code, &message);
                } else {
                    doc.fail_block_query(request_id, query, code, &message);
                }
            }
            Asked::Overlay(_) => {
                if matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                ) {
                    fail_or_notice(doc, code, &message);
                }
                self.fail_overlay(request_id, code, &message);
            }
            Asked::ReferencePreview(_) => {
                if matches!(
                    code,
                    Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
                ) {
                    fail_or_notice(doc, code, &message);
                } else {
                    self.fail_reference_preview(at, request_id, message);
                }
            }
            Asked::Cancel | Asked::Close | Asked::CancelLayers | Asked::Entropy(_) => {}
        }
    }

    /// The engine broke the protocol for document `at`: nothing more it
    /// says about it is trusted, and its engine slot is given back.
    fn broken(&mut self, at: usize, what: &str, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        doc.fail(
            format!("The engine sent {what}. Reopen the file to read it again."),
            ReadEnd::Failure,
        );
        let document = doc.id;
        self.pending.retain(|_, (d, _)| *d != document);
        self.send(document, Asked::Close, out, |document| {
            Command::AnalysisClose { document }
        });
    }

    /// The inspect process ended: every document it held is gone.
    pub fn process_ended(&mut self, detail: &str) {
        self.end_reads(
            &format!("The inspection engine stopped ({detail}). Reopen the file to read it again."),
            ReadEnd::EngineStopped,
        );
    }

    /// The inspect process could not be started: no read began.
    pub fn engine_failed(&mut self, why: &str) {
        self.end_reads(
            &format!("The inspection engine did not start ({why}). Reopen the file to try again."),
            ReadEnd::Failure,
        );
    }

    /// Every document in the engine fails with `message`.
    fn end_reads(&mut self, message: &str, by: ReadEnd) {
        self.pending.clear();
        self.overlay.end();
        if self.cache_clear.take().is_some() {
            self.notice = Some(format!("Studio could not clear the index cache. {message}"));
            self.dirty = true;
        }
        for doc in &mut self.documents {
            if doc.in_engine() {
                doc.fail(message.to_owned(), by);
                self.dirty = true;
            }
        }
    }

    /// Puts back the view `restore` on document `at`, just read from the
    /// same file. A filter the document offers no choice for, and an
    /// element past its end (a read that stopped early may not reach it),
    /// are not applied. Whenever any part is not applied, the whole view
    /// is kept for the journal and the next read until the user chooses a
    /// selection or filter of their own.
    fn apply(&mut self, at: usize, restore: Restore, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        doc.bytes.shown = restore.bytes_shown;
        doc.grain = restore.grain;
        doc.surface = restore.surface;
        doc.zoom = restore.zoom;
        // The same file declares the same operating points. The decoder
        // reports a request that it cannot serve.
        if doc.layers.select(restore.layer) {
            self.invalidate_timeline_policy(at, out);
        }
        self.evidence_input(at, Input::EvidenceView(restore.tab), out);
        let doc = &mut self.documents[at];
        let summary = doc.summary();
        let filter = restore.filter;
        let offered = kind_choices(summary).contains(&filter.kind)
            && layer_choices(summary).contains(&filter.layer);
        let elements = summary.map_or(0, |s| s.elements);
        let selected = restore.selected.filter(|i| *i < elements);
        if offered {
            doc.filter = filter;
        }
        if !offered || selected != restore.selected {
            doc.restore = Some(restore);
        }
        if let Some(index) = selected {
            self.locate(at, LocateTarget::Element { index }, Purpose::Restore, out);
        }
    }

    /// Makes `row` the selection of document `at`. `position` is its row
    /// under the current filter when known. A row from the list moves the
    /// byte window to its first byte; a byte keeps the window where it is.
    fn select(
        &mut self,
        at: usize,
        row: Row,
        position: Position,
        from_list: bool,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        doc.wanted = None;
        doc.locating = None;
        doc.evidence.selected = None;
        doc.timeline.clear_selection();
        if doc
            .selected
            .as_ref()
            .is_some_and(|s| s.row.index == row.index)
        {
            if let Some(selected) = &mut doc.selected
                && position != Position::Unknown
            {
                selected.position = position;
            }
            return;
        }
        self.clear_frame_evidence(at, out);
        let doc = &mut self.documents[at];
        // A new selection replaces a restored view kept; the restored
        // element's own locate puts it back (`Purpose::Restore`).
        doc.restore = None;
        let start = extent(&row.element).0;
        if from_list {
            doc.bytes.cursor = start;
            if !in_window(doc.bytes.offset, start) {
                doc.bytes.offset = line_of(start);
                doc.bytes.data = None;
            }
        }
        doc.selected = Some(Selected { row, position });
        doc.remember_selection();
        if let Position::Row(position) = position {
            self.reveal(at, position);
        }
        self.fill(at, out);
        self.fetch_bytes(at, out);
        self.ensure_syntax(at, out);
    }

    fn travel(&mut self, at: usize, forward: bool, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let to = if forward {
            doc.at + 1
        } else {
            match doc.at.checked_sub(1) {
                Some(to) => to,
                None => return,
            }
        };
        let Some(place) = doc.history.get(to).cloned() else {
            return;
        };
        self.clear_frame_evidence(at, out);
        self.restore_block_selection(place.block, out);
        let doc = &mut self.documents[at];
        doc.at = to;
        doc.wanted = None;
        doc.locating = None;
        if doc.bytes.offset != place.window {
            doc.bytes.offset = place.window;
            doc.bytes.data = None;
        }
        doc.bytes.cursor = place.cursor;
        doc.selected = place.row.map(|row| Selected {
            row,
            position: Position::Unknown,
        });
        doc.evidence.selected = place.evidence.filter(|pick| {
            !matches!(pick, Pick::Finding { .. }) || doc.evidence.has_finding(*pick)
        });
        doc.evidence.tab = place.evidence_tab;
        doc.bytes.shown = place.bytes_shown;
        let mut filter = None;
        let mut policy_changed = false;
        if let Some(reference) = place.reference {
            doc.layers.shown = false;
            if doc.layer_decode_selection() != reference.selection {
                doc.layers.selection = reference.selection;
                doc.layers.decode = None;
                policy_changed = true;
            }
            self.reference_view = reference.view.map(|view| (doc.id, view));
            filter = Some(reference.filter).filter(|filter| *filter != doc.filter);
        }
        if let Some(block) = place.block {
            doc.layers.shown = false;
            if doc.layer_decode_selection() != block.policy {
                doc.layers.selection = block.policy;
                doc.layers.decode = None;
                policy_changed = true;
            }
        }
        if policy_changed {
            self.invalidate_timeline_policy(at, out);
        }
        let doc = &mut self.documents[at];
        let timeline = place
            .timeline
            .filter(|(scan, _)| Some(*scan) == doc.timeline.scan());
        doc.timeline.restore_selection(timeline);
        if let Some(block) = place.block {
            self.timeline_picture = Some((doc.id, Some(block.output)));
            self.reference_view = block.view.map(|view| (doc.id, view));
        } else if let Some((_, selection)) = timeline {
            self.timeline_picture = Some((doc.id, selection.output_ordinal));
        } else if let Some(reference) = place.reference {
            self.timeline_picture = Some((
                doc.id,
                reference.view.and_then(crate::preview::HistoryView::output),
            ));
        }
        doc.evidence.reveal_selection();
        if let Some(filter) = filter {
            self.refilter(at, filter, out);
        } else {
            self.position_selection(at, out);
        }
        self.fetch_bytes(at, out);
        self.ensure_syntax(at, out);
    }

    /// Asks where the selection is under the current filter.
    fn position_selection(&mut self, at: usize, out: &mut Vec<Effect>) {
        if let Some(index) = self.documents[at].selected.as_ref().map(|s| s.row.index) {
            self.locate(at, LocateTarget::Element { index }, Purpose::Position, out);
        }
    }

    fn locate(&mut self, at: usize, target: LocateTarget, purpose: Purpose, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let (filter, generation) = (doc.filter, doc.filter_generation);
        let id = self.send(
            doc.id,
            Asked::Locate {
                generation,
                purpose,
            },
            out,
            move |document| Command::AnalysisLocate {
                document,
                filter,
                target,
            },
        );
        if let Purpose::Select { .. }
        | Purpose::Restore
        | Purpose::Evidence { .. }
        | Purpose::Timeline = purpose
        {
            self.documents[at].locating = Some(id);
        }
    }

    fn refilter(&mut self, at: usize, filter: RowFilter, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if doc.filter == filter {
            return;
        }
        // A filter of the user's own replaces a restored view kept.
        doc.restore = None;
        doc.filter = filter;
        doc.filter_generation += 1;
        doc.total = None;
        doc.rows.clear();
        doc.top = 0;
        doc.wanted = None;
        if let Some(selected) = &mut doc.selected {
            selected.position = Position::Unknown;
        }
        self.position_selection(at, out);
        self.fill(at, out);
    }

    fn step(&mut self, at: usize, step: Step, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let Some(total) = doc.total else {
            // No page has answered for this filter yet: ask again, so a key
            // press restarts paging that failed.
            self.fill(at, out);
            return;
        };
        if total == 0 {
            return;
        }
        let last = total - 1;
        let current = doc.selected.as_ref().and_then(|s| s.position.row());
        let target = match (step, current) {
            (Step::Left, _) => {
                let parent = doc.selected.as_ref().and_then(|s| s.row.parent);
                if let Some(index) = parent {
                    let purpose = Purpose::Select { from_list: true };
                    self.locate(at, LocateTarget::Element { index }, purpose, out);
                }
                return;
            }
            (Step::Right, Some(position)) => {
                let index = doc.selected.as_ref().map(|s| s.row.index);
                let next = position.saturating_add(1);
                match doc.rows.get(&next) {
                    Some(row) if row.parent.is_some() && row.parent == index => next,
                    _ => return,
                }
            }
            (Step::Right, None) => return,
            (Step::End, _) => last,
            (Step::Home, _) | (_, None) => 0,
            (Step::Up, Some(p)) => p.saturating_sub(1),
            (Step::Down, Some(p)) => p.saturating_add(1).min(last),
            (Step::PageUp, Some(p)) => p.saturating_sub(VISIBLE_ROWS - 1),
            (Step::PageDown, Some(p)) => p.saturating_add(VISIBLE_ROWS - 1).min(last),
        };
        if let Some(row) = doc.rows.get(&target).cloned() {
            self.select(at, row, Position::Row(target), true, out);
        } else {
            self.documents[at].wanted = Some(target);
            self.reveal(at, target);
            self.fill(at, out);
        }
    }

    /// Selects the row the keyboard moved to, once it has arrived.
    fn take_wanted(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        if let Some(position) = doc.wanted
            && let Some(row) = doc.rows.get(&position).cloned()
        {
            self.select(at, row, Position::Row(position), true, out);
        }
    }

    /// Keeps `position` among the visible rows.
    fn reveal(&mut self, at: usize, position: u64) {
        let doc = &mut self.documents[at];
        if position < doc.top {
            doc.top = position;
        } else if position >= doc.top.saturating_add(VISIBLE_ROWS) {
            doc.top = position.saturating_add(1).saturating_sub(VISIBLE_ROWS);
        }
        self.clamp_top(at);
    }

    fn clamp_top(&mut self, at: usize) {
        let doc = &mut self.documents[at];
        if let Some(total) = doc.total {
            doc.top = doc.top.min(total.saturating_sub(VISIBLE_ROWS));
        }
    }

    /// Asks for the first visible row that has not arrived and is not
    /// asked for, and lets go of rows far from the visible ones.
    fn fill(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if doc.summary().is_none() {
            return;
        }
        let top = doc.top;
        let keep = top.saturating_sub(KEPT_ROWS / 2)..top.saturating_add(KEPT_ROWS / 2);
        doc.rows.retain(|position, _| keep.contains(position));
        let generation = doc.filter_generation;
        let end = doc.total.map_or(top.saturating_add(1), |t| {
            t.min(top.saturating_add(VISIBLE_ROWS))
        });
        let asked = |p: u64| {
            doc.asked.iter().any(|&(g, f)| {
                g == generation && (f..f.saturating_add(u64::from(PAGE_ROWS))).contains(&p)
            })
        };
        let refresh = doc.refresh_total && !asked(top);
        let missing = if refresh {
            Some(top)
        } else {
            (top..end).find(|p| !doc.rows.contains_key(p) && !asked(*p))
        };
        // Two pages in flight per document at most, of any filter; the
        // engine queues 64.
        if let Some(first) = missing.filter(|_| doc.asked.len() < 2) {
            if refresh {
                doc.refresh_total = false;
            }
            doc.asked.push((generation, first));
            let (id, filter) = (doc.id, doc.filter);
            self.send(
                id,
                Asked::Page { generation, first },
                out,
                move |document| Command::AnalysisPage {
                    document,
                    filter,
                    first,
                    count: PAGE_ROWS,
                },
            );
        }
    }
}

/// The caution for a converted result of an older engine, which recorded
/// only the size of its file.
fn result_caution(origin: &Origin, summary: &DocumentSummary) -> Option<String> {
    match origin {
        Origin::Result(result @ ResultOf { file: None, .. }) => {
            Some(if summary.fingerprint.len == result.bytes {
                "The conversion of this file recorded only its size, so Studio checked only \
                 the size."
                    .to_owned()
            } else {
                format!(
                    "This file is {} bytes now; the conversion wrote {} bytes. It may have \
                     changed since. The conversion recorded only its size.",
                    summary.fingerprint.len, result.bytes
                )
            })
        }
        _ => None,
    }
}

/// Why `summary`, a read without the expected file, is not a read of the
/// converted result of `origin` at `path`: only a read of the whole file
/// with its digest can tell. A result of an older engine is checked by its
/// size later.
fn unproven(origin: &Origin, summary: Option<&DocumentSummary>, path: &Path) -> Option<String> {
    let Origin::Result(ResultOf {
        file: Some(file), ..
    }) = origin
    else {
        return None;
    };
    let name = crate::present::file_name(path);
    match summary.and_then(whole_digest) {
        Some(digest) if *digest == file.digest => None,
        Some(_) => Some(format!(
            "The content of {name} in this document is not the content that the conversion \
             wrote, so Studio does not show it as the converted result."
        )),
        None => Some(format!(
            "Studio did not read all of {name} in this document, so it cannot show it as the \
             converted result. Close the document, then open the result again."
        )),
    }
}

/// Why the file at `path` is not shown as the converted result. `sizes`
/// are the file the conversion wrote and the file found, when the engine
/// refused it before the scan.
fn not_the_result(path: &Path, sizes: Option<(SourceFingerprint, SourceFingerprint)>) -> String {
    let why = match sizes {
        Some((wrote, found)) if wrote.len != found.len => format!(
            "It is {} bytes now; the conversion wrote {} bytes.",
            found.len, wrote.len
        ),
        Some((wrote, found)) if wrote.modified != found.modified => {
            "Its modification time is not the one after the conversion.".to_owned()
        }
        Some(_) => "Another file of the same size and modification time replaced it.".to_owned(),
        None => "Its content is not the content that the conversion wrote.".to_owned(),
    };
    format!(
        "{} is not the file that the conversion wrote. {why} Studio does not show it as the \
         converted result. To read the file as it is now, close this document and open the \
         file.",
        crate::present::file_name(path)
    )
}

/// A failure of a request on an open document.
fn fail_or_notice(doc: &mut Document, code: Option<AnalysisFailure>, message: &str) {
    match code {
        Some(AnalysisFailure::SourceChanged) => doc.fail(
            "The file changed or was replaced since it was opened. Reopen it to read it again."
                .to_owned(),
            ReadEnd::Failure,
        ),
        Some(AnalysisFailure::UnknownDocument) => doc.fail(
            "The engine no longer has this document open. Reopen it to read it again.".to_owned(),
            ReadEnd::Failure,
        ),
        _ => doc.notice = Some(format!("The engine could not answer: {message}")),
    }
}

/// The type filter's choices for `summary`: every element, unparsed
/// regions when there are any, then each OBU type present.
fn kind_choices(summary: Option<&DocumentSummary>) -> Vec<KindFilter> {
    let mut choices = vec![KindFilter::All];
    if let Some(summary) = summary {
        if summary.unparsed > 0 {
            choices.push(KindFilter::Unparsed);
        }
        choices.extend(summary.obu_types.iter().map(|t| KindFilter::Obu {
            obu_type: t.obu_type,
        }));
    }
    choices
}

/// The layer filter's choices for `summary`: every layer, then each layer
/// pair present.
fn layer_choices(summary: Option<&DocumentSummary>) -> Vec<Option<LayerFilter>> {
    let mut choices = vec![None];
    if let Some(summary) = summary {
        choices.extend(summary.layers.iter().map(|l| {
            Some(LayerFilter {
                temporal: l.temporal,
                embedded: l.embedded,
            })
        }));
    }
    choices
}

/// Whether a page of `len` rows from `first` fits `total` rows: no more
/// than asked for, none past the end, and none missing at the start.
fn page_fits(first: u64, total: u64, len: usize) -> bool {
    let len = len as u64;
    let end = first.checked_add(len);
    len <= u64::from(PAGE_ROWS)
        && end.is_some_and(|end| end <= total)
        && (len > 0 || first >= total)
}

fn reply_document(event: &Event) -> Option<u64> {
    match event {
        Event::AnalysisOpened { document: d, .. }
        | Event::AnalysisChanged { document: d, .. }
        | Event::AnalysisOpenProgress { document: d, .. }
        | Event::AnalysisPage { document: d, .. }
        | Event::AnalysisLocated { document: d, .. }
        | Event::AnalysisBytes { document: d, .. }
        | Event::AnalysisIdentityScanned { document: d, .. }
        | Event::AnalysisTimeline { document: d, .. }
        | Event::AnalysisTimelineLocated { document: d, .. }
        | Event::AnalysisLayersReady { document: d, .. }
        | Event::AnalysisLayerPage { document: d, .. }
        | Event::AnalysisSyntaxReady { document: d, .. }
        | Event::AnalysisReferencesReady { document: d, .. }
        | Event::AnalysisBlocksReady { document: d, .. }
        | Event::AnalysisSyntaxPage { document: d, .. }
        | Event::AnalysisValidated { document: d, .. }
        | Event::AnalysisFindings { document: d, .. }
        | Event::AnalysisClosed { document: d }
        | Event::AnalysisFailed { document: d, .. } => Some(*d),
        _ => None,
    }
}
