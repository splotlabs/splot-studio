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
use std::sync::Arc;

use studio_domain::analysis::{
    AnalysisFailure, DocumentSummary, KindFilter, LayerFilter, LocateTarget, ProblemKind, Row,
    RowFilter, ScanOutcome,
};
use studio_domain::blocks::BlockEvidence;
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::preview::{GrainPolicy, PictureSurface};
use studio_domain::protocol::{Command, Event};
use studio_domain::timeline::{TimelineTarget, TimelineView};

mod batch;
pub(crate) mod block_map;
mod block_motion;
pub(crate) mod block_overlay;
pub(crate) mod blocks;
mod bookmark;
pub(crate) mod stages;
pub use stages::{SavedOperation, StageInput};
pub(crate) mod buffer;
pub use buffer::{BufferInput, BufferLink};
mod bytes;
mod chart;
pub use chart::{ChartInput, ChartView};
pub(crate) mod coefficients;
mod document;
mod frames;
pub use frames::Rows;
mod memory;
pub(crate) mod statistics;
pub use statistics::{CodingReport, FrameRange, StatisticsInput};
mod timeline_links;
mod workbench;

use timeline_links::Request as TimelineRequest;
pub use timeline_links::Timeline;
pub use workbench::{AnalyzeTask, InspectDetail, Layout, WorkbenchLayout};
pub(crate) mod entropy;
pub(crate) mod evidence;
pub(crate) mod layers;
pub(crate) mod references;
#[cfg(test)]
pub(crate) mod tests;

use block_map::FrameMap;
pub use block_motion::BlockMotionInput;
pub(crate) use block_motion::SelectedMotion;
pub use block_overlay::{BlockOverlayInput, SavedBlock};
pub use bookmark::{OutputTarget, Place};
pub use document::{
    Bytes, Document, Origin, Phase, Position, ReadEnd, Restore, ResultOf, Saved, Selected, extent,
    parse_offset, same_file, whole_digest,
};
use entropy::EntropyCapture;
pub use entropy::{EntropyFile, EntropyInput, EntropyReply};
use evidence::{DEFAULT_VIEW_ROWS, Pick, Request as EvidenceRequest};
pub use layers::LayerInput;

use crate::recovery::RestoredView;

/// Files read at once when many are opened together. Studio reads each other
/// file when it is shown, so that no open fills the request queue of the engine.
pub const FILES_READ_TOGETHER: usize = 4;

/// Rows the navigator shows until the view reports its height.
pub const DEFAULT_ROWS: u64 = 12;

/// The most rows the navigator shows at once; only shown rows are drawn.
const MAX_VISIBLE_ROWS: u64 = 256;

/// Rows asked for in one page request.
pub const PAGE_ROWS: u32 = 64;

/// Rows kept per document, around the visible ones.
pub const KEPT_ROWS: u64 = 1024;

/// Bytes on one line of the byte view.
pub const LINE_BYTES: u64 = 16;

/// History entries kept per document.
pub const HISTORY: usize = 64;

/// A long answer of the inspect process. The thread that reads the process
/// makes it, so that the UI thread only takes it.
#[derive(Debug)]
pub enum BlockList {
    /// The block records of one frame.
    Frame(Arc<FrameMap>),
    /// The entropy symbols of one scope.
    Symbols(Arc<EntropyCapture>),
}

impl BlockList {
    pub(crate) fn new(evidence: Box<BlockEvidence>) -> Self {
        if evidence.query.kind.is_map() {
            Self::Frame(Arc::new(FrameMap::new(evidence)))
        } else {
            Self::Symbols(Arc::new(EntropyCapture::new(evidence)))
        }
    }
}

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

/// What the user did in the Analyze workspace.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// Files picked for analysis.
    Open(Vec<PathBuf>),
    /// Reuse an open file only when it matches the saved digest.
    OpenVerified(PathBuf, studio_domain::analysis::SourceDigest),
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
    /// The navigator shows this many whole rows, from the first one on.
    NavigatorView {
        /// The first row in view.
        first: i32,
        /// The whole rows that fit.
        rows: i32,
    },
    /// The Syntax or Findings list shows this many whole rows, from the first
    /// one on.
    EvidenceRows {
        /// The first row in view.
        first: i32,
        /// The whole rows that fit.
        rows: i32,
    },
    /// The byte view shows this many whole lines, from the first one on.
    ByteView {
        /// The first line in view.
        first: i32,
        /// The whole lines that fit.
        lines: i32,
    },
    /// The scrollbar of the byte view moved to this share of a file with more
    /// lines than the view counts.
    ByteScroll(f32),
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
    /// Select the previous or next matching finding.
    FindingStep(i32),
    /// Validate the current source.
    Validate,
    /// Stop validation of the current source.
    CancelValidation,
    /// Choose a view of Statistics: the frames, the coding tools or the buffer.
    StatisticsView(i32),
    /// Query the coding decisions of the current timeline.
    Statistics(StatisticsInput),
    /// Analyze the coded-data buffer of the current source.
    Buffer(BufferInput),
    /// Build decoded timeline facts for the shown document.
    TimelineBuild,
    /// Stop collecting timeline facts.
    TimelineCancel,
    /// Refresh indexed rows during an active timeline scan.
    TimelineRefresh,
    /// Show the frames in this order.
    TimelineOrder(TimelineView),
    /// The frame size chart has room for this many bars.
    TimelineBars(i32),
    /// Scroll or zoom the frame size chart.
    Chart(ChartInput),
    /// Select the frame at this zero-based place in the order on screen.
    TimelinePick(i32),
    /// Select the frame with this number, or the frame at this time.
    TimelineGoTo(String),
    /// Select an exact target in the current timeline.
    TimelineSelect(TimelineTarget),
    /// Synchronize timeline and navigator selection from a preview/filmstrip output step
    /// without requesting a seek back to the preview worker.
    SyncTimelineOutput(u64),
    /// Step to the preceding or following timeline entry.
    TimelineStep(i32),
    /// Show the findings for the selected timeline entry.
    TimelineLinkFindings,
    /// Request reference evidence for the selected coded frame.
    InspectReferences,
    /// Verify the independent range for the selected direct output.
    PreviewExtraction,
    /// Move through the retained units in the current preview.
    ExtractionStep(i32),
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
    VerifySource,
    Evidence(EvidenceRequest),
    Timeline(TimelineRequest),
    Statistics,
    Buffer,
    Layers(layers::Request),
    CancelLayers,
    References(studio_domain::references::ReferenceQuery),
    Extraction(studio_domain::references::ReferenceQuery),
    Blocks(studio_domain::blocks::BlockQuery),
    StageIdentity,
    Overlay(studio_domain::blocks::BlockQuery),
    Entropy(studio_domain::blocks::BlockQuery),
    ReferencePreview(references::ReferencePreviewQuery),
    Cancel,
    Release,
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
    /// Apply the query's block and picture only with its matching OBU.
    InspectHit,
    Operation,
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
    /// Requests that Studio stopped and the engine did not answer yet:
    /// request id to engine document id.
    stopped: HashMap<u64, u64>,
    cache_clear: Option<u64>,
    timeline_picture: Option<(u64, Option<u64>)>,
    /// Bars that fit in the frame size chart; zero until it reports them.
    timeline_bars: u32,
    /// Rows that fit in the navigator; zero until the view reports it.
    fitting_rows: u64,
    /// The whole lines that the byte view shows; zero until it reports them.
    byte_lines: u64,
    /// Rows that fit in the Syntax and Findings lists; zero until the view
    /// reports it.
    fitting_evidence: usize,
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

    /// The documents of the last session, not read yet, with the shown one
    /// shown. Each file and origin is kept once; the notice says how many
    /// were not kept, and when the view could not be read at all.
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
        let statistics = view.layout.timeline;
        self.set_documents(view, "the investigation");
        // Investigation files store the timeline layout but no workbench.
        // Session journals restore the active task independently.
        if statistics {
            self.workbench.task = AnalyzeTask::Statistics;
            self.workbench.focus_viewer = false;
        }
        out
    }

    fn set_documents(&mut self, view: RestoredView, from: &str) {
        let RestoredView {
            documents: saved,
            shown,
            mut dropped,
            unreadable,
            ..
        } = view;
        let wanted = saved.get(shown).map(|s| (s.path.clone(), s.origin.clone()));
        let mut documents: Vec<Document> = Vec::new();
        for saved in saved {
            let twin = documents
                .iter()
                .any(|d| d.path == saved.path && d.origin == saved.origin);
            if twin {
                dropped += 1;
            } else {
                documents.push(Document::new(saved.path, saved.origin, saved.restore));
            }
        }
        let why = "a path written on another kind of system, or a second copy of a document";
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

    /// Bars that fit in the frame size chart. The first frame is drawn before
    /// the chart can report its size.
    pub(crate) fn chart_room(&self) -> u32 {
        if self.timeline_bars == 0 {
            100
        } else {
            self.timeline_bars
        }
    }

    /// What a saved investigation keeps about the panels.
    #[must_use]
    pub fn layout(&self) -> Layout {
        let statistics = self.workbench.task == AnalyzeTask::Statistics;
        Layout {
            timeline: statistics,
            timeline_table: statistics,
        }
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

    /// Documents that can be restored, and the shown one's index. Without
    /// a verified view, a pending digest would be lost on the next launch.
    #[must_use]
    pub fn saved(&self) -> (Vec<Saved>, usize) {
        let mut saved = Vec::new();
        let mut shown = 0;
        for (i, doc) in self.documents.iter().enumerate() {
            let entry = doc.saved();
            if let Some(expected) = &doc.relinking
                && entry.restore.as_ref().and_then(|view| view.digest.as_ref()) != Some(expected)
            {
                continue;
            }
            if i == self.shown {
                shown = saved.len();
            }
            saved.push(entry);
        }
        (saved, shown)
    }

    /// Reads the shown document when it is not read yet; the others wait
    /// until they are shown, so none of them delays it. The engine answers
    /// [`Phase::Missing`] when nothing is at its path, and [`Phase::Changed`]
    /// without a scan when the file is not the one its restored view expects.
    pub fn read_shown(&mut self) -> Vec<Effect> {
        self.read_if_unread(self.shown)
    }

    pub(crate) fn read_if_unread(&mut self, at: usize) -> Vec<Effect> {
        let mut out = Vec::new();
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
        self.cache_clear.is_some()
            || self.documents.iter().any(Document::in_engine)
            || self
                .pending
                .values()
                .any(|(_, asked)| *asked == Asked::VerifySource)
    }

    /// The inspect process was let go while no document needed it: what
    /// was asked of it has nobody to answer.
    pub fn engine_released(&mut self) {
        self.pending.clear();
        self.stopped.clear();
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

    /// Shows a problem that is about no single document, after one that is
    /// shown already.
    pub(crate) fn show_notice(&mut self, notice: &str) {
        let shown = self.notice.get_or_insert_default();
        if !shown.is_empty() {
            shown.push(' ');
        }
        shown.push_str(notice);
        self.dirty = true;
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

    /// What a panel waits for. The jobs name the read of a file, and the
    /// block outlines have their own entry.
    pub(crate) fn work(&self) -> Option<&'static str> {
        let rank = |asked: &Asked| {
            Some(match asked {
                Asked::Extraction(_) => (0, "Making the clip"),
                Asked::References(_) => (1, "Reading the references"),
                Asked::Entropy(_) => (2, "Reading the entropy decoder"),
                Asked::Blocks(_) => (3, "Reading the blocks"),
                Asked::ReferencePreview(_) => (4, "Reading the reference block"),
                Asked::Layers(_) => (5, "Reading the layers"),
                Asked::Evidence(_) => (6, "Reading the syntax"),
                Asked::Buffer => (7, "Checking the decoder buffer"),
                Asked::Statistics => (8, "Counting coding tools"),
                Asked::Timeline(_) => (9, "Reading the pictures"),
                Asked::VerifySource => (10, "Checking the file"),
                Asked::Open
                | Asked::CancelLayers
                | Asked::StageIdentity
                | Asked::Overlay(_)
                | Asked::Cancel
                | Asked::Release
                | Asked::Close
                | Asked::Page { .. }
                | Asked::Locate { .. }
                | Asked::Bytes { .. } => return None,
            })
        };
        let first = self.pending.values().filter_map(|(_, asked)| rank(asked));
        first.min().map(|(_, text)| text)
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

    /// Rows the navigator shows at once.
    #[must_use]
    pub const fn visible_rows(&self) -> u64 {
        match self.fitting_rows {
            0 => DEFAULT_ROWS,
            rows => rows,
        }
    }

    /// Rows the Syntax and Findings lists show at once.
    pub(crate) const fn evidence_rows(&self) -> usize {
        match self.fitting_evidence {
            0 => DEFAULT_VIEW_ROWS,
            rows => rows,
        }
    }

    /// The navigator scrolled or changed its height.
    fn view_navigator(&mut self, first: i32, rows: i32, out: &mut Vec<Effect>) {
        self.fitting_rows = u64::try_from(rows).unwrap_or(1).clamp(1, MAX_VISIBLE_ROWS);
        if let Some(at) = self.open_index() {
            self.documents[at].top = u64::try_from(first).unwrap_or(0);
            self.fill(at, out);
        }
    }

    /// The user did something.
    pub fn input(&mut self, input: Input) -> Vec<Effect> {
        self.input_with_view(input, None)
    }

    pub(crate) fn input_with_view(
        &mut self,
        input: Input,
        view: Option<crate::preview::HistoryView>,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        self.dirty = true;
        if self.workbench_input(&input, &mut out) {
            self.finish_input(&mut out);
            return out;
        }
        match input {
            Input::Open(paths) => {
                for path in paths {
                    self.open(path, Origin::File, &mut out);
                }
            }
            Input::OpenVerified(path, digest) => {
                self.open_verified(path, digest, None, &mut out);
            }
            Input::OpenResult(result) => {
                let path = result.output.clone();
                self.open(path, Origin::Result(result), &mut out);
            }
            Input::Show(index) => {
                if let Some(index) = usize::try_from(index)
                    .ok()
                    .filter(|i| *i < self.documents.len())
                {
                    self.show_document(index, &mut out);
                }
            }
            Input::Close => self.close(&mut out),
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
                if let Some(doc) = self.documents.get_mut(self.shown)
                    && doc.id == document
                    && doc.len().is_some_and(|len| offset < len)
                {
                    doc.notice = None;
                    doc.user_selected = true;
                    doc.bytes.shown = true;
                    self.workbench.inspect_bytes_open = true;
                    self.workbench.focus_viewer = false;
                    self.cancel_pending_selection(self.shown);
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
                    self.document_input(at, other, view, &mut out);
                }
            }
        }
        self.finish_input(&mut out);
        out
    }

    fn finish_input(&mut self, out: &mut Vec<Effect>) {
        // A cancelled locate can be part of a history change. Synchronize
        // only after the input has installed the destination.
        if let Some(at) = self.open_index() {
            self.maybe_sync_deferred_selection(at, out);
        }
        self.ensure_layers(out);
        self.load_shown_detail(out);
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
    fn document_input(
        &mut self,
        at: usize,
        input: Input,
        view: Option<crate::preview::HistoryView>,
        out: &mut Vec<Effect>,
    ) {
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
            Input::StatisticsView(index) => {
                let doc = &mut self.documents[at];
                doc.timeline.buffer.visible = index == 2 && doc.has_decoder_timing();
                doc.timeline.statistics.visible = index == 1;
            }
            Input::Buffer(action) => self.buffer_input(at, action, view, out),
            Input::Statistics(action) => self.statistics_input(at, action, view, out),
            Input::Back => self.travel(at, false, out),
            Input::Forward => self.travel(at, true, out),
            Input::GoTo(text) => self.go_to(at, &text, out),
            Input::InspectBlocks => self.request_blocks(at, out),
            Input::StopBlocks => self.stop_blocks(at, out),
            Input::Stage(input) => self.stage_input(at, input, out),
            Input::InspectReferences => self.request_references(at, out),
            Input::PreviewExtraction => self.request_extraction(at, out),
            Input::ExtractionStep(step) => self.documents[at].references.step(step),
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
            | Input::FindingStep(_)
            | Input::Validate
            | Input::CancelValidation => self.evidence_input(at, input, out),
            Input::TimelineBuild
            | Input::TimelineCancel
            | Input::TimelineRefresh
            | Input::TimelineOrder(_)
            | Input::Chart(_)
            | Input::TimelinePick(_)
            | Input::TimelineGoTo(_)
            | Input::TimelineSelect(_)
            | Input::SyncTimelineOutput(_)
            | Input::TimelineStep(_)
            | Input::TimelineLinkFindings => {
                self.timeline_input(at, &input, out);
            }
            Input::Open(_)
            | Input::OpenVerified(..)
            | Input::OpenResult(_)
            | Input::Show(_)
            | Input::Close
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
            | Input::NavigatorView { .. }
            | Input::ByteView { .. }
            | Input::ByteScroll(_)
            | Input::TimelineBars(_)
            | Input::EvidenceRows { .. }
            | Input::ClearCache => {}
        }
    }

    pub(super) fn apply_evidence_tab(
        &mut self,
        at: usize,
        tab: i32,
        update_task: bool,
        out: &mut Vec<Effect>,
    ) {
        if tab != references::TAB && self.documents[at].evidence.tab == references::TAB {
            self.cancel_references(at, out);
        }
        if tab != stages::TAB && self.documents[at].evidence.tab == stages::TAB {
            self.cancel_stages(at, out);
        }
        if tab != blocks::TAB && self.documents[at].evidence.tab == blocks::TAB {
            self.cancel_blocks(at, out);
        }
        if update_task {
            match tab {
                0 | 1 => {
                    self.workbench.task = AnalyzeTask::Bitstream;
                    self.workbench.bitstream_tab = tab;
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

    fn evidence_input(&mut self, at: usize, input: Input, out: &mut Vec<Effect>) {
        match input {
            Input::EvidenceView(tab) => self.apply_evidence_tab(at, tab, true, out),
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
                let row = usize::try_from(slot).ok().and_then(|slot| {
                    let rows = evidence.matching();
                    rows.get(evidence.first.saturating_add(slot)).copied()
                });
                if let Some(index) = row {
                    self.pick_evidence(at, index, out);
                }
            }
            Input::EvidenceMove(step) => self.move_evidence(at, step, out),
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

    fn switch_document(&mut self, at: usize, out: &mut Vec<Effect>) {
        if at != self.shown
            && let Some(document) = self.documents.get(self.shown)
        {
            let (references, blocks) = (document.references.busy(), document.blocks.busy());
            if document.timeline.statistics.jump.is_some() {
                self.cancel_pending_selection(self.shown);
            } else {
                self.cancel_timeline_location(self.shown);
            }
            if references {
                self.cancel_references(self.shown, out);
            }
            if blocks {
                self.cancel_blocks(self.shown, out);
            }
            self.cancel_stages(self.shown, out);
            self.documents[self.shown].left = self.next_request;
        }
        self.shown = at;
        self.trim_results(memory::MAX_RESULT_BYTES, out);
    }

    fn show_document(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.switch_document(at, out);
        if at < self.documents.len() {
            self.fetch_bytes(at, out);
        }
    }

    /// The document of `path`, whatever its origin. A document whose read
    /// failed or whose file is missing is not used again.
    fn document_of(&self, path: &Path) -> Option<usize> {
        self.documents.iter().position(|d| {
            d.path == path && !matches!(d.phase, Phase::Failed { .. } | Phase::Missing)
        })
    }

    /// A trial must not navigate to a different open stream while a new
    /// check is pending. Fresh reads hide all data until the digest matches.
    pub(crate) fn open_trial_file(
        &mut self,
        path: PathBuf,
        published: Option<&studio_domain::job::PublishedFile>,
        digest: studio_domain::analysis::SourceDigest,
        target: Option<OutputTarget>,
    ) -> Result<Vec<Effect>, String> {
        if published.is_some_and(|file| file.digest != digest) {
            return Err("The measurement and the published output have different digests.".into());
        }
        if let Some(at) = self.document_of(&path) {
            let doc = &self.documents[at];
            if matches!(doc.phase, Phase::Open(_))
                && (doc.digest() != Some(&digest) || doc.changed_on_disk())
            {
                return Err(
                    "Analyze has a different or unverified file at this path. Close that document and try again.".into(),
                );
            }
        }
        let mut out = Vec::new();
        self.dirty = true;
        // A trial identifies content. Opening a result from Jobs also
        // checks the original publication on disk.
        self.open_verified(path, digest, target, &mut out);
        if let Some(why) = self.notice.take() {
            return Err(why);
        }
        self.finish_input(&mut out);
        Ok(out)
    }

    fn open_verified(
        &mut self,
        path: PathBuf,
        digest: studio_domain::analysis::SourceDigest,
        target: Option<OutputTarget>,
        out: &mut Vec<Effect>,
    ) {
        self.notice = None;
        let Some(at) = self
            .document_of(&path)
            .or_else(|| self.documents.iter().position(|doc| doc.path == path))
        else {
            let at = self.documents.len();
            self.open(path, Origin::File, out);
            if let Some(doc) = self.documents.get_mut(at) {
                doc.relinking = Some(digest);
                doc.output_target = target;
            }
            return;
        };
        let doc = &mut self.documents[at];
        if doc.relinking.is_some() && doc.in_engine() {
            self.notice = Some("Wait for the current source check.".into());
            return;
        }
        // A progressive read may still own a pending Compare selection.
        // Leave that read in control until its final digest is available.
        if matches!(doc.phase, Phase::Opening | Phase::Cancelling) {
            self.notice =
                Some("Wait for Analyze to finish the current read. Then try again.".into());
            return;
        }
        // Even identical bytes can belong to a replacement file. A fresh
        // engine byte request checks the held handle and change stamp twice.
        // A frame target needs a fresh read of the path before the timeline
        // can select the output, including when a link changed its destination.
        if target.is_none() && doc.digest().is_some_and(|d| d.bytes > 0) {
            doc.notice = None;
            doc.relinking = Some(digest);
            let id = doc.id;
            self.send(id, Asked::VerifySource, out, |document| {
                Command::AnalysisBytes {
                    document,
                    offset: 0,
                    len: 1,
                }
            });
        } else {
            self.read_relinked(at, digest, out);
            self.documents[at].output_target = target;
        }
        self.show_document(at, out);
    }

    fn read_relinked(
        &mut self,
        at: usize,
        digest: studio_domain::analysis::SourceDigest,
        out: &mut Vec<Effect>,
    ) {
        self.clear_frame_evidence(at, out);
        // The engine has released its old validation. Keep the matching view
        // through a failed or cancelled read, but never reuse a validation id.
        let doc = &self.documents[at];
        let restore = doc
            .restore()
            .filter(|view| view.digest.as_ref() == Some(&digest));
        let fresh = Document::new(doc.path.clone(), Origin::File, restore);
        let old = std::mem::replace(&mut self.documents[at], fresh);
        self.release_document(&old, out);
        self.read(at, out);
        self.documents[at].relinking = Some(digest);
    }

    fn checked_source(&mut self, at: usize, event: Event, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let Some(expected) = doc.relinking.take() else {
            return;
        };
        if !doc.in_engine() {
            self.read_relinked(at, expected, out);
            return;
        }
        match event {
            Event::AnalysisBytes { bytes, .. } if bytes.len() == 1 => {
                if doc.digest() != Some(&expected) {
                    doc.notice = Some(
                        "The open stream differs from the saved file. Check the source again."
                            .into(),
                    );
                } else if let Some(view) = &mut doc.restore
                    && view.digest.is_none()
                {
                    // A legacy selection can outlive the read that verified its content.
                    view.digest = Some(expected);
                }
            }
            Event::AnalysisFailed {
                code: AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument,
                ..
            } => {
                self.read_relinked(at, expected, out);
            }
            Event::AnalysisFailed { message, .. } | Event::Error { message, .. } => {
                doc.notice = Some(message);
            }
            _ => self.broken(at, "an invalid source check", out),
        }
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
        self.notice = None;
        self.documents.push(Document::new(path, origin, None));
        self.show_document(self.documents.len() - 1, out);
        let reading = |doc: &&Document| doc.phase == Phase::Opening;
        if self.documents.iter().filter(reading).count() < FILES_READ_TOGETHER {
            self.read(self.shown, out);
        }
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
            // Compare can have verified a replacement at this path. Its
            // digest must match after the read, before navigation.
            _ => output_target
                .as_ref()
                .and_then(|target| target.digest.as_ref())
                .map(|digest| studio_domain::analysis::ExpectedFile::Size { len: digest.bytes })
                .or_else(|| restore.as_ref().map(Restore::expected)),
        };
        let mut doc = Document::new(path, origin, restore);
        // A refresh, batch read or retry must still prove the requested file.
        doc.relinking.clone_from(&old.relinking);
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
        self.release_document(&doc, out);
        self.shown = self.shown.min(self.documents.len().saturating_sub(1));
        self.notice = None;
        if self.documents.is_empty() {
            self.workbench.task = AnalyzeTask::Inspect;
            self.workbench.inspect_detail = InspectDetail::Summary;
            self.workbench.focus_viewer = false;
        }
    }

    fn release_document(&mut self, doc: &Document, out: &mut Vec<Effect>) {
        // Its answers have nobody to go to now.
        self.pending.retain(|_, (document, _)| *document != doc.id);
        if doc.phase == Phase::Opening {
            self.send(doc.id, Asked::Cancel, out, |document| {
                Command::AnalysisCancel { document }
            });
        }
        // A cancelled read keeps what it read, so the engine holds it until
        // it is closed. The close waits behind the open in the engine's
        // queue, so the engine lets go of the file.
        if doc.in_engine() {
            self.release(doc.id, doc.evidence.running, out);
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

    /// Stops waiting for `request`. Its answer is ignored, except a source
    /// change: see [`Self::stopped_reply`].
    fn stop_request(&mut self, request: u64) -> Option<(u64, Asked)> {
        let stopped = self.pending.remove(&request)?;
        self.stopped.insert(request, stopped.0);
        Some(stopped)
    }

    /// The answer to a request that Studio stopped. The engine closes a
    /// document when it finds that its source changed, also for a stopped
    /// request, so that answer still fails the document as changed.
    fn stopped_reply(&mut self, request_id: u64, event: &Event) {
        if matches!(event, Event::StatisticsProgress { .. }) {
            return;
        }
        let Some(document) = self.stopped.remove(&request_id) else {
            return;
        };
        if let Event::AnalysisFailed {
            document: answered,
            code: code @ AnalysisFailure::SourceChanged,
            message,
            ..
        } = event
            && *answered == document
            && let Some(at) = self.index_of(document)
        {
            self.dirty = true;
            fail_or_notice(&mut self.documents[at], Some(*code), message);
        }
    }

    /// The block records of a whole frame, or the entropy symbols of a scope,
    /// from the inspect process.
    pub(crate) fn block_list(
        &mut self,
        request_id: u64,
        document: u64,
        list: BlockList,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(&(asked_for, asked)) = self.pending.get(&request_id) else {
            self.stopped.remove(&request_id);
            return out;
        };
        if document != asked_for {
            return out;
        }
        self.pending.remove(&request_id);
        let Some(at) = self.index_of(document) else {
            return out;
        };
        self.dirty = true;
        match (asked, list) {
            (Asked::Blocks(query), BlockList::Frame(map)) => {
                self.documents[at].accept_block_map(request_id, query, map);
            }
            (Asked::Overlay(query), BlockList::Frame(map)) => {
                self.accept_frame(request_id, query, map, &mut out);
            }
            (Asked::Entropy(query), BlockList::Symbols(capture)) => {
                self.accept_entropy(request_id, query, capture);
            }
            _ => self.broken(at, "an unexpected list of block evidence", &mut out),
        }
        self.after_answer(document, &mut out);
        out
    }

    /// Asks for what the shown document needs after an answer.
    fn after_answer(&mut self, document: u64, out: &mut Vec<Effect>) {
        self.ensure_layers(out);
        if let Some(at) = self.index_of(document) {
            self.advance_output(at, out);
        }
        self.load_shown_detail(out);
    }

    /// An answer from the inspect process.
    pub fn event(&mut self, request_id: u64, event: Event) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.cache_clear == Some(request_id) {
            self.cache_clear_event(event);
            return out;
        }
        self.count_held(&event);
        let Some(&(document, asked)) = self.pending.get(&request_id) else {
            self.stopped_reply(request_id, &event);
            return out;
        };
        if reply_document(&event).is_some_and(|d| d != document) {
            return out;
        }
        if !matches!(
            (asked, &event),
            (Asked::Open, Event::AnalysisOpenProgress { .. })
                | (Asked::Statistics, Event::StatisticsProgress { .. })
        ) {
            self.pending.remove(&request_id);
        }
        let Some(at) = self.index_of(document) else {
            return out;
        };
        self.dirty = true;
        match (asked, event) {
            (Asked::VerifySource, event) => self.checked_source(at, event, &mut out),
            (Asked::Entropy(_), event) => {
                self.entropy_event(at, request_id, event, &mut out);
            }
            (Asked::StageIdentity, Event::Hello { capabilities, .. }) => {
                let codec = capabilities
                    .analysis_evidence
                    .map(|identity| identity.codec_revision);
                self.stage_identity(at, request_id, codec);
            }
            (asked, event) => self.event_for_document(at, request_id, asked, event, &mut out),
        }
        self.after_answer(document, &mut out);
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
        keep_opened_file(&mut self.documents[at], asked, &event);
        match (asked, event) {
            (Asked::Open, Event::AnalysisOpenProgress { summary, .. }) => {
                let doc = &mut self.documents[at];
                if doc.in_engine()
                    && doc.relinking.is_none()
                    && doc.restore.as_ref().is_none_or(|view| {
                        view.digest.is_none() && same_file(view.fingerprint, summary.fingerprint)
                    })
                {
                    doc.update_partial(*summary);
                    self.fill(at, out);
                    self.fetch_bytes(at, out);
                }
            }
            (Asked::Open, Event::AnalysisOpened { summary, .. }) => {
                self.opened(at, *summary, out);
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
                self.documents[at].bytes.asked = false;
                if bytes.len() == len as usize {
                    self.documents[at].bytes.data = (offset, bytes);
                    self.fetch_bytes(at, out);
                } else {
                    self.broken(at, "a byte range of another length than asked for", out);
                }
            }
            (Asked::Extraction(query), Event::AnalysisExtractionReady { plan, .. }) => {
                self.documents[at].accept_extraction(request_id, query, plan);
            }
            (Asked::References(query), Event::AnalysisReferencesReady { evidence, .. }) => {
                self.documents[at]
                    .references
                    .accept(request_id, query, evidence);
            }
            (Asked::Blocks(query), Event::AnalysisBlocksReady { evidence, .. }) => {
                self.documents[at].accept_block_query(request_id, query, evidence);
            }
            (Asked::Overlay(query), Event::AnalysisBlocksReady { evidence, .. }) => {
                self.accept_coefficients(request_id, query, evidence);
            }
            (
                Asked::ReferencePreview(query),
                Event::AnalysisTimelineLocated {
                    scan, selection, ..
                },
            ) => self.accept_reference_preview(at, request_id, query, scan, *selection),
            (_, Event::AnalysisFailed { code, message, .. }) => {
                self.failed(at, request_id, asked, Some(code), message, out);
                self.retry_timeline_after_failure(at, asked, out);
            }
            // A refused cancel: the open was answered first, and decides.
            (Asked::Cancel, Event::Error { .. }) => {}
            (_, Event::Error { message, .. }) => {
                self.failed(at, request_id, asked, None, message, out);
                self.retry_timeline_after_failure(at, asked, out);
            }
            (Asked::Buffer, event) => self.buffer_event(at, request_id, event, out),
            (Asked::Statistics, event) => self.statistics_event(at, request_id, event, out),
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
            (Asked::Cancel | Asked::Release | Asked::Close | Asked::CancelLayers, _) => {}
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
                doc.fail(message, ReadEnd::SourceChanged);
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
        if let Some(expected) = &doc.relinking
            && whole_digest(&summary) != Some(expected)
        {
            doc.fail(
                "Analyze could not verify the entire file. Check the source and try again.".into(),
                ReadEnd::SourceChanged,
            );
            self.send(document, Asked::Close, out, |document| {
                Command::AnalysisClose { document }
            });
            return;
        }
        doc.relinking = None;
        let partial = doc.partial.take().is_some();
        let batch = doc.pending_batch.take();
        doc.found = whole_digest(&summary).cloned();
        doc.changed_on_disk = false;
        if let Origin::Result(ResultOf {
            file: Some(file), ..
        }) = &doc.origin
            && whole_digest(&summary).is_some_and(|digest| *digest != file.digest)
        {
            // The engine found the size, time and file id of the result
            // before the scan; the content is another.
            let message = not_the_result(&doc.path, None);
            doc.fail(message, ReadEnd::SourceChanged);
            self.send(document, Asked::Close, out, |document| {
                Command::AnalysisClose { document }
            });
            return;
        }
        if let Some(caution) = result_caution(&doc.origin, &summary) {
            doc.caution = Some(caution);
        }
        if let Some(target) = &doc.output_target
            && let Some(expected) = &target.digest
            && whole_digest(&summary) == Some(expected)
            && doc
                .restore
                .as_ref()
                .is_some_and(|view| !view.applies_to(&summary))
        {
            // The new content is verified. Discard only the old file's view.
            doc.restore = None;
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
                    self.attach_batch(at, *report, out);
                }
            }
        }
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
        let position = if current {
            Position::of(row)
        } else {
            Position::Unknown
        };
        match purpose {
            Purpose::Select { .. }
            | Purpose::Restore
            | Purpose::InspectHit
            | Purpose::Operation => {
                if doc.locating != Some(request_id) {
                    return;
                }
                doc.locating = None;
                let operation = (purpose == Purpose::Operation)
                    .then(|| doc.stages.replay.take())
                    .flatten();
                if purpose == Purpose::Operation && operation.is_none() {
                    self.maybe_sync_deferred_selection(at, out);
                    return;
                }
                // Preserve view settings on restoration.
                let kept = (purpose == Purpose::Restore)
                    .then(|| doc.restore.take())
                    .flatten();
                if purpose == Purpose::InspectHit && !self.commit_inspect_hit(at, &found, out) {
                    self.refuse_inspect_hit(at, out);
                    return;
                }
                let from_list = matches!(
                    purpose,
                    Purpose::Select { from_list: true } | Purpose::Restore
                );
                let syntax = self.buffer_syntax_destination(at);
                if let Some(offset) = syntax
                    && !matches!(&found.element, studio_domain::analysis::Element::Obu { obu } if obu.header.offset == offset)
                {
                    self.documents[at].notice = Some(
                        "The index does not match the buffer event. Reopen the source.".into(),
                    );
                    return;
                }
                self.select(at, found, position, from_list, out);
                self.finish_canvas_link(at, request_id);
                if let Some(offset) = syntax {
                    let doc = &mut self.documents[at];
                    doc.history[doc.at].statistics = Some(statistics::History::Syntax(offset));
                    self.reveal_buffer_time(at, out);
                }
                if let Some(operation) = operation {
                    self.start_operation(at, operation, out);
                }
                if purpose == Purpose::InspectHit {
                    let doc = &mut self.documents[at];
                    doc.history[doc.at].statistics =
                        Some(statistics::History::Inspect(self.workbench.inspect_detail));
                }
                if kept.is_some() {
                    self.documents[at].restore = kept;
                }
                if !current {
                    self.position_selection(at, out);
                }
                self.maybe_sync_deferred_selection(at, out);
            }
            Purpose::Evidence { pick, offset } => {
                if doc.locating != Some(request_id) {
                    return;
                }
                doc.locating = None;
                if !doc.evidence.has_finding(pick) {
                    self.maybe_sync_deferred_selection(at, out);
                    return;
                }
                self.select_evidence(at, found, position, pick, Some(offset), out);
                if !current {
                    self.position_selection(at, out);
                }
                self.maybe_sync_deferred_selection(at, out);
            }
            Purpose::Timeline => {
                self.timeline_located(at, request_id, found, position, out);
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
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let fatal = matches!(
            code,
            Some(AnalysisFailure::SourceChanged | AnalysisFailure::UnknownDocument)
        );
        match asked {
            Asked::Open => match code {
                Some(AnalysisFailure::Missing) => doc.phase = Phase::Missing,
                Some(AnalysisFailure::Cancelled) => doc.fail(
                    "Reading was cancelled before anything was read.".to_owned(),
                    ReadEnd::Cancel,
                ),
                Some(AnalysisFailure::SourceChanged) => {
                    doc.changed_on_disk = true;
                    doc.fail(message, ReadEnd::SourceChanged);
                }
                _ => doc.fail(message, ReadEnd::Failure),
            },
            Asked::Page { generation, first } => {
                doc.asked.retain(|a| *a != (generation, first));
                fail_or_notice(doc, code, &message);
            }
            Asked::Bytes { .. } => {
                doc.bytes.asked = false;
                fail_or_notice(doc, code, &message);
            }
            Asked::Locate { purpose, .. } => {
                // Only the selecting locate's own failure stops it.
                let cleared = doc.locating == Some(request_id);
                if cleared {
                    doc.locating = None;
                    if purpose == Purpose::Timeline {
                        doc.timeline.fail_link(message.clone());
                        doc.timeline.statistics.retire_destination();
                    }
                }
                fail_or_notice(doc, code, &message);
                if cleared && purpose == Purpose::InspectHit && !fatal {
                    self.refuse_inspect_hit(at, out);
                }
                if cleared && purpose != Purpose::Timeline {
                    self.maybe_sync_deferred_selection(at, out);
                }
            }
            Asked::Evidence(_)
            | Asked::Statistics
            | Asked::Buffer
            | Asked::Timeline(_)
            | Asked::Layers(_)
            | Asked::Extraction(_)
            | Asked::References(_)
            | Asked::StageIdentity
            | Asked::Blocks(_)
            | Asked::ReferencePreview(_)
                if fatal =>
            {
                fail_or_notice(doc, code, &message);
            }
            Asked::Evidence(request) => {
                doc.evidence.fail(request_id, request, message);
                self.request_syntax(at, out);
            }
            Asked::Buffer => doc.timeline.buffer.fail(message),
            Asked::Statistics => doc.timeline.statistics.fail(request_id, message),
            Asked::Timeline(request) => doc.timeline.fail(request_id, request, message),
            Asked::Layers(request) => doc.layers.fail(request_id, request, message),
            Asked::Extraction(_) | Asked::References(_) => {
                doc.references.fail(request_id, code, &message);
            }
            Asked::StageIdentity => doc.stages.fail(request_id, code, &message),
            Asked::Blocks(query) => doc.fail_block_query(request_id, query, code, &message),
            Asked::ReferencePreview(_) => self.fail_reference_preview(at, request_id, message),
            Asked::Overlay(_) => {
                if fatal {
                    fail_or_notice(doc, code, &message);
                }
                self.fail_overlay(request_id, code, &message);
            }
            Asked::VerifySource
            | Asked::Cancel
            | Asked::Release
            | Asked::Close
            | Asked::CancelLayers
            | Asked::Entropy(_) => {}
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
        self.stopped.clear();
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
        self.apply_evidence_tab(at, restore.tab, false, out);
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
        if doc.timeline.statistics.jump.is_none()
            && doc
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
        let lines = self.byte_lines;
        let doc = &mut self.documents[at];
        // A new selection replaces a restored view kept; the restored
        // element's own locate puts it back (`Purpose::Restore`).
        doc.restore = None;
        let start = extent(&row.element).0;
        if from_list {
            doc.bytes.show(start, lines);
        }
        doc.selected = Some(Selected { row, position });
        let from_query = doc.timeline.statistics.jump.is_some();
        doc.remember_selection();
        if from_query {
            let block = self.overlay.selected.filter(|block| {
                block.document == doc.id
                    && block.policy == doc.layer_decode_selection()
                    && Some(block.frame.coded_offset) == doc.selected_coded_offset()
            });
            doc.history[doc.at].block = block;
        }
        if let Position::Row(position) = position {
            self.reveal(at, position);
        }
        self.fill(at, out);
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
        | Purpose::InspectHit
        | Purpose::Operation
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
            (Step::PageUp, Some(p)) => p.saturating_sub(self.visible_rows() - 1),
            (Step::PageDown, Some(p)) => p.saturating_add(self.visible_rows() - 1).min(last),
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

    /// Keeps `position` among the visible rows. During a scan the row can be
    /// past the total of the last page.
    fn reveal(&mut self, at: usize, position: u64) {
        let visible = self.visible_rows();
        let doc = &mut self.documents[at];
        doc.total = doc.total.map(|total| total.max(position.saturating_add(1)));
        if position < doc.top {
            doc.top = position;
        } else if position >= doc.top.saturating_add(visible) {
            doc.top = position.saturating_add(1).saturating_sub(visible);
        }
        self.clamp_top(at);
    }

    fn clamp_top(&mut self, at: usize) {
        let visible = self.visible_rows();
        let doc = &mut self.documents[at];
        if let Some(total) = doc.total {
            doc.top = doc.top.min(total.saturating_sub(visible));
        }
    }

    /// Asks for the first visible row that has not arrived and is not
    /// asked for, and lets go of rows far from the visible ones.
    fn fill(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.clamp_top(at);
        // A cut row can show at each edge of the list.
        let drawn = self.visible_rows() + 2;
        let doc = &mut self.documents[at];
        if doc.summary().is_none() {
            return;
        }
        let top = doc.top;
        let keep = top.saturating_sub(KEPT_ROWS / 2)..top.saturating_add(KEPT_ROWS / 2);
        doc.rows.retain(|position, _| keep.contains(position));
        let generation = doc.filter_generation;
        let end = doc
            .total
            .map_or(top.saturating_add(1), |t| t.min(top.saturating_add(drawn)));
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

/// Keeps the canonical path of the file that the open of `doc` read, from
/// an answer of the open.
fn keep_opened_file(doc: &mut Document, asked: Asked, event: &Event) {
    if let (
        Asked::Open,
        Event::AnalysisOpenProgress { file, .. }
        | Event::AnalysisOpened { file, .. }
        | Event::AnalysisFailed { file, .. }
        | Event::AnalysisChanged { file, .. },
    ) = (asked, event)
    {
        doc.file.clone_from(file);
    }
}

/// A failure of a request on an open document.
fn fail_or_notice(doc: &mut Document, code: Option<AnalysisFailure>, message: &str) {
    match code {
        Some(AnalysisFailure::SourceChanged) => {
            doc.changed_on_disk = true;
            doc.fail(
                "The file changed or was replaced since it was opened. Reopen it to read it again."
                    .to_owned(),
                ReadEnd::SourceChanged,
            );
        }
        // The engine closed the document, so it does not know the requests
        // that came after. The document already says why.
        Some(AnalysisFailure::UnknownDocument) if !doc.in_engine() => {}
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
        | Event::AnalysisExtractionReady { document: d, .. }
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
