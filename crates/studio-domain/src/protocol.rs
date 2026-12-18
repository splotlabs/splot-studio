// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The control protocol between the app and the engine.
//!
//! A frame is a little-endian `u32` byte length followed by that many bytes of
//! UTF-8 JSON holding one [`Envelope`]. Pixels never travel inside JSON: an
//! [`Event::Picture`] frame is followed immediately by its raw pixel bytes,
//! whose length the header fixes and [`MAX_PICTURE_BYTES`] bounds. Use
//! [`write_picture`] and [`read_event`] for the engine-to-app direction.
//! The length is checked against [`MAX_MESSAGE_BYTES`] before any allocation,
//! and the protocol version before the body is interpreted, so a mismatched
//! app/engine pair fails with [`ProtocolError::IncompatibleVersion`] instead
//! of a confusing parse error.
//!
//! Three engine processes speak it: a job worker, the preview process and
//! the inspect process, which serves the [`crate::analysis`] commands.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::analysis::{
    AnalysisFailure, DocumentSummary, ExpectedFile, Framing, LocateTarget, Row, RowFilter,
    SourceDigest,
};
use crate::blocks::{BlockEvidence, BlockQuery, CcsoBranch, ResidualInput, SampleOperation};
use crate::compare::metrics::{
    MetricEnd, MetricReportFormat, MetricRequest, MetricRow, VmafCapability, VmafRuntimeIdentity,
};
use crate::compare::scan::{ScanEnd, ScanRequest};
use crate::compare::{
    ComparePlayRequest, DescribeInput, PairContent, PairHeader, PairPlaybackEndReason,
    PairPlaybackState, PairedOutput, Side, SideFacts, SideFiles,
};
use crate::export::{
    ExportArtifact, ExportOutcome, ExportProgress, ExportRequest, ExportStage, ExportTemp,
};
use crate::identity::{IdentityKind, IdentityPage, IdentitySummary};
use crate::job::{
    Failure, JobReport, JobSpec, Progress, SourceFacts, SourceFingerprint, Stage, WirePath,
};
use crate::layers::{LayerDecodeSelection, LayerEvidence, LayerRow};
use crate::options::{EffectiveOption, FieldError, OptionDescriptor, OptionRequest};
use crate::preview::{
    GrainPolicy, MAX_PICTURE_BYTES, PictureBox, PictureFailure, PictureFrame, PictureHeader,
    PictureOptions, PictureStage, PictureSurface, PictureTarget, PictureView, SamplePoint,
};
use crate::references::{ReferenceEvidence, ReferenceQuery};
use crate::settings::OutputKind;
use crate::syntax::{SyntaxEvent, SyntaxSummary};
use crate::timeline::{TimelinePage, TimelineSelection, TimelineTarget, TimelineView};
use crate::trace::pair::{MatchPage, PairQuery, PairRequest, PairSummary};
use crate::trace::query::{TracePage, TraceQuery};
use crate::trace::{TraceAssociation, TraceRefusal, TraceSummary};
use crate::validation::{
    BatchOutcome, Finding, ReportFormat, ValidationSettings, ValidationSummary,
};

/// The protocol version this build speaks. Bump on any incompatible change.
pub const PROTOCOL_VERSION: u32 = 67;

/// The largest accepted message body. Control messages are small.
pub const MAX_MESSAGE_BYTES: u32 = 64 * 1024;

/// A framing or decoding failure.
#[derive(Debug, Error)]
pub enum ProtocolError {
    /// The underlying stream failed.
    #[error("protocol stream failed: {0}")]
    Io(#[from] io::Error),
    /// The stream ended inside a frame.
    #[error("protocol stream ended inside a message")]
    Truncated,
    /// The declared length is zero or exceeds [`MAX_MESSAGE_BYTES`].
    #[error("message length {len} is outside 1..={MAX_MESSAGE_BYTES} bytes")]
    InvalidLength {
        /// The declared body length.
        len: u32,
    },
    /// The peer speaks another protocol version.
    #[error("peer speaks protocol version {theirs}, this build speaks {PROTOCOL_VERSION}")]
    IncompatibleVersion {
        /// The version the peer sent.
        theirs: u32,
    },
    /// A picture header's size is out of range or disagrees with its pixels.
    #[error("picture is {width}x{height} with {bytes} bytes of pixels")]
    InvalidPicture {
        /// The declared width.
        width: u16,
        /// The declared height.
        height: u16,
        /// The pixel bytes offered, or `0` when none were.
        bytes: usize,
    },
    /// The decoder stage samples disagree with their declared scope or format.
    #[error("invalid decoder stage samples")]
    InvalidStageSamples,
    /// The body is not a message this build understands.
    #[error("malformed or unknown message: {0}")]
    Malformed(#[from] serde_json::Error),
}

/// Who built one end of the connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildIdentity {
    /// The executable name, for example `splot-studio-engine`.
    pub name: String,
    /// The package version of that executable.
    pub version: String,
}

/// What an engine build can actually do. Empty lists mean "not implemented".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// The output kinds this engine can encode.
    pub encode_outputs: Vec<OutputKind>,
    /// The `FFmpeg` this engine reads ordinary media files with; `None` means
    /// only Y4M can be read.
    pub media_tool: Option<MediaTool>,
    /// The framings the inspect process reads.
    pub analysis_framings: Vec<Framing>,
    /// Syntax and validation schemas available from the inspect process.
    pub analysis_evidence: Option<AnalysisEvidenceIdentity>,
    /// The encoder option schema available from the job worker.
    pub options: Option<OptionsIdentity>,
    /// VMAF runtime and verified local model availability from the inspect process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf: Option<Box<VmafCapability>>,
}

/// Identifies the inspect process's syntax and validation evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisEvidenceIdentity {
    /// The syntax schema.
    pub syntax_schema: u16,
    /// The validation schema.
    pub validation_schema: u16,
    /// The full Git revision of Splot in this engine.
    pub codec_revision: String,
}

/// Identifies the job worker's encoder option metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionsIdentity {
    /// The schema version used by the option commands.
    pub schema: u32,
    /// The full Git revision of the encoder in this engine.
    pub codec_revision: String,
}

/// Where the engine found its `FFmpeg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaToolOrigin {
    /// Shipped beside the engine executable.
    Bundled,
    /// A development opt-in to whatever is installed on this machine.
    System,
}

/// The identity of the `FFmpeg` executables the engine runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaTool {
    /// The version string the tool reports.
    pub version: String,
    /// Where it was found.
    pub origin: MediaToolOrigin,
}

/// A request from the app to the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    /// Opens a session and asks for the engine's identity and capabilities.
    Hello {
        /// The app build.
        client: BuildIdentity,
    },
    /// Job worker only. Lists encoder option descriptors in schema order.
    DescribeOptions {
        /// The schema version from the handshake.
        schema: u32,
        /// The first descriptor index, starting at zero.
        first: u32,
        /// One through [`crate::options::MAX_OPTIONS_PAGE_ITEMS`] descriptors.
        count: u32,
    },
    /// Job worker only. Validates settings and lists their effective values.
    /// The reply can arrive after replies to later commands. The worker
    /// returns [`ErrorCode::Busy`] if one request is already waiting.
    ResolveOptions {
        /// The schema version from the handshake.
        schema: u32,
        /// The source facts returned by a probe.
        source: Box<SourceFacts>,
        /// The requested encoder settings.
        settings: OptionRequest,
        /// The first effective value index, starting at zero.
        first: u32,
        /// One through [`crate::options::MAX_OPTIONS_PAGE_ITEMS`] values.
        count: u32,
    },
    /// Reads a source's header and stream inventory. Answered by
    /// [`Event::Probed`] or [`Event::Failed`]. Nothing is decoded or written.
    Probe {
        /// The file to inspect.
        source: WirePath,
        /// The video stream to describe; `None` picks the first one that is
        /// not an attached picture.
        video_stream: Option<u32>,
    },
    /// Starts the one job this worker process runs. Followed by
    /// [`Event::Stage`] and [`Event::Progress`] events and exactly one of
    /// [`Event::Completed`], [`Event::Cancelled`] or [`Event::Failed`].
    Start {
        /// The job.
        job: JobSpec,
        /// Ask for [`Event::Picture`]s of the output so far, no larger than
        /// this box, with generation `0`; [`Self::LivePictures`] can change
        /// this while the job runs. They never delay the job: the engine
        /// sends the newest picture it has when the app can take one and
        /// skips the rest. An invalid box does not refuse the job: it runs
        /// without pictures after one [`Event::PictureUnavailable`] with
        /// generation `0`.
        live: Option<PictureBox>,
    },
    /// Starts a job that waits for confirmation of its complete policy before writing.
    StartChecked {
        /// The job.
        job: JobSpec,
        /// Optional live picture size, as in [`Self::Start`].
        live: Option<PictureBox>,
    },
    /// Job worker only. Changes the live pictures of the running encode
    /// job; use the request ID of its `Start` or `StartChecked`. The job
    /// applies it at its next temporal unit and picture. Later pictures
    /// carry `generation` and fit `size`; `None` stops them, and the engine
    /// then decodes nothing for them. Pictures that start again begin at
    /// the next random access point, so the first one can wait for the next
    /// key frame. The output is the same whatever is asked.
    ///
    /// The engine sends no reply to an accepted request. It ignores a
    /// request for a job that has ended or stops, as a request can cross
    /// the end, and a request for a job that makes no live pictures. It
    /// refuses a request without a job of that request ID with
    /// [`ErrorCode::WrongState`]. It answers a generation that is not
    /// greater than the last one, or a box outside the supported range,
    /// with one [`Event::PictureUnavailable`] with this generation, and the
    /// last request stays in effect.
    LivePictures {
        /// Chosen by the app and increasing; `0` is the request of `Start`.
        generation: u64,
        /// The largest picture wanted, or `None` for no pictures.
        size: Option<PictureBox>,
    },
    /// Confirms the complete policy from [`Event::JobPolicy`] on the same request ID.
    /// The worker resumes the job without a separate acknowledgement.
    ConfirmPolicy,
    /// Worker only. Prepare to export decoded samples or hashes.
    ExportPrepare {
        /// The immutable export request.
        export: Box<ExportRequest>,
    },
    /// Worker only. Call after saving the paths from [`Event::ExportPrepared`].
    /// Use the request ID of [`Self::ExportPrepare`].
    ExportProceed,
    /// Worker only. Permit the verified export to publish its files.
    /// Use the request ID from [`Event::ExportPublishReady`].
    ExportPublish,
    /// Answers [`Event::Working`], [`Event::BatchExportPrepared`] or
    /// [`Event::CompareMetricsExportPrepared`] with the request ID of that
    /// event. The engine writes no byte to the announced file before this
    /// answer. Send it when a journal that names the file is on disk, or at
    /// once when the app saves no journal. When the journal cannot be
    /// written, send it without a failure too: a missing record is no
    /// reason to stop the work. The engine refuses an answer for
    /// a file it does not wait for with [`ErrorCode::WrongState`] and keeps
    /// waiting. It ignores an answer for a job that has ended or stops, as
    /// an answer can cross a cancel, and sends no reply to an accepted
    /// answer. A cancel or the end of input stops the wait and removes the
    /// file.
    TempRecorded {
        /// The announced temporary file.
        partial: WirePath,
        /// Why the engine must not use the file: the app does not hold it
        /// (for example, an unknown path or a job that ended). The engine
        /// then removes the file and ends the job or the export with this
        /// reason.
        failure: Option<String>,
    },
    /// Asks the running job to stop. Use the export request ID to cancel an export.
    /// [`Event::CancelRequested`] acknowledges
    /// the request; only [`Event::Cancelled`] means the job has stopped.
    /// Closing the worker's input has the same effect.
    /// The inspect process refuses it: [`Command::AnalysisCancel`] names the
    /// document.
    Cancel,
    /// Preview process only. Asks for one picture. Answered by one
    /// [`Event::Picture`] or [`Event::PictureUnavailable`] with the same
    /// generation, unless a newer `Picture` or `Play` arrives first: then the
    /// engine may drop this request without answering. Stops playback.
    Picture {
        /// Chosen by the app and increasing; echoed on the answer.
        generation: u64,
        /// What to show.
        target: PictureTarget,
        /// Which frame.
        frame: PictureFrame,
        /// Which part of it.
        view: PictureView,
        /// Display surface and film grain policy.
        #[serde(default)]
        options: PictureOptions,
        /// The largest picture wanted.
        size: PictureBox,
    },
    /// Preview process only. Plays from `from` at the stream's own frame
    /// timing: a run of [`Event::Picture`]s with this generation, each sent
    /// when its frame is due, late frames skipped, ended by
    /// [`Event::PlaybackEnded`] or [`Event::PictureUnavailable`]. Video only.
    /// Any newer `Picture`, `Play` or `StopPlayback` ends it, and that end is
    /// still reported by [`Event::PlaybackEnded`] with this generation.
    Play {
        /// Chosen by the app and increasing; echoed on every answer.
        generation: u64,
        /// What to play.
        target: PictureTarget,
        /// The first frame, zero-based.
        from: u64,
        /// Which part of each frame.
        view: PictureView,
        /// Display surface and film grain policy.
        #[serde(default)]
        options: PictureOptions,
        /// The largest picture wanted.
        size: PictureBox,
    },
    /// Preview process only. Reads one document sample. Stops playback.
    PictureSample {
        /// Chosen by the app and echoed on the answer.
        generation: u64,
        /// The inspected document.
        target: PictureTarget,
        /// The decoder output ordinal.
        ordinal: u64,
        /// The same film grain policy as the displayed picture.
        grain: GrainPolicy,
        /// The visible coordinate to inspect.
        point: SamplePoint,
    },
    /// Read a native canvas sample and locate its contributor.
    CanvasSample {
        /// The request generation.
        generation: u64,
        /// The inspected document and decoder policy.
        target: PictureTarget,
        /// The displayed atlas.
        key: crate::preview::CanvasKey,
        /// The visible coordinate to inspect.
        point: SamplePoint,
    },
    /// Reopen two complete documents and sample their independent canvases.
    CompareCanvases {
        /// Generation of the comparison.
        generation: u64,
        /// Side A and side B.
        sides: Box<[crate::compare::canvas::CanvasRequest; 2]>,
        /// The same native coordinate on both sides.
        point: SamplePoint,
    },
    /// Preview process only. Asks for the pictures of one comparison row.
    /// Answered by one [`Event::ComparePictures`] or
    /// [`Event::PictureUnavailable`] with the same generation, unless a
    /// newer request arrives first: then the engine may drop this request
    /// without an answer. Stops playback. A row names one side or both.
    ComparePictures {
        /// Chosen by the app and increasing; echoed on the answer.
        generation: u64,
        /// The output of side A in this row.
        a: Option<PairedOutput>,
        /// The output of side B in this row.
        b: Option<PairedOutput>,
        /// The film grain policy for both sides.
        grain: GrainPolicy,
        /// The surface of both sides. A difference needs a native plane.
        surface: PictureSurface,
        /// Which pictures to make.
        content: PairContent,
        /// Which part of each picture.
        view: PictureView,
        /// The largest size of each picture.
        size: PictureBox,
    },
    /// Preview process only. Plays compatible comparison rows continuously
    /// from `request.from` along the verified `request.mapping` using one
    /// presentation clock. Emits [`Event::ComparePictures`] for each displayed
    /// row (carrying `row: Some(index)`), coalesced
    /// [`Event::ComparePlaybackStatus`] updates while buffering or dropping
    /// late pairs, and ends with [`Event::ComparePlaybackEnded`] or
    /// [`Event::PictureUnavailable`]. Any newer request or
    /// [`Command::StopPlayback`] ends playback and still reports
    /// [`Event::ComparePlaybackEnded`] with this generation.
    ComparePlay {
        /// The paired playback request.
        request: Box<ComparePlayRequest>,
    },
    /// Preview process only. Reads the exact sample of each named side at
    /// one coordinate. Answered by one [`Event::CompareSample`] or
    /// [`Event::PictureUnavailable`]. Stops playback.
    CompareSample {
        /// Chosen by the app and echoed on the answer.
        generation: u64,
        /// The output of side A.
        a: Option<PairedOutput>,
        /// The output of side B.
        b: Option<PairedOutput>,
        /// The film grain policy for both sides.
        grain: GrainPolicy,
        /// The visible coordinate to read on both sides.
        point: SamplePoint,
        /// Also subtract the samples. Both sides must then be named and
        /// have the same plane size and bit depth.
        difference: bool,
    },
    /// Preview process only. Stops playback; answered by
    /// [`Event::PlaybackEnded`] when something was playing.
    StopPlayback,
    /// Preview process only. Release the file and pictures for this document.
    CloseDocumentPlayback {
        /// The ID of the document to close.
        document: u64,
    },
    /// Inspect process only. Opens `source` read-only and reads all of its
    /// framing once. Answered by [`Event::AnalysisOpened`],
    /// [`Event::AnalysisChanged`] or [`Event::AnalysisFailed`]. Requests are
    /// served one at a time, in order, so a page asked for after this open
    /// waits for it.
    AnalysisOpen {
        /// Chosen by the app; greater than every id used before in this
        /// process.
        document: u64,
        /// The file. It is never modified.
        source: WirePath,
        /// The file that must be at the path. Another file is not read.
        expected: Option<ExpectedFile>,
    },
    /// Inspect process only. Opens a read-only document and scans its framing.
    /// If the scan continues after the first slice, the engine sends
    /// [`Event::AnalysisOpenProgress`], and sends it again at intervals while
    /// the scan continues. Page, locate, byte and syntax requests can use the
    /// document after the first such event. The engine answers them between
    /// scan slices, in the order they arrive, so more progress events can come
    /// before an answer. The final reply is [`Event::AnalysisOpened`],
    /// [`Event::AnalysisChanged`] or [`Event::AnalysisFailed`].
    AnalysisOpenProgressive {
        /// A document ID greater than each previously accepted ID.
        document: u64,
        /// The source file.
        source: WirePath,
        /// The file that must be at the path. Another file is not read.
        expected: Option<ExpectedFile>,
    },
    /// Inspect process only. Removes persistent index data owned by the engine.
    /// Answered by [`Event::AnalysisCacheCleared`] or [`Event::Error`].
    AnalysisClearCache,
    /// Inspect process only. Stops the [`Command::AnalysisOpen`] of
    /// `document` if it is not answered yet; other documents are not
    /// affected. Answered by [`Event::CancelRequested`], after which reading
    /// stops at the next unit and the open is answered with what it read: an
    /// [`Event::AnalysisOpened`] whose outcome is stopped by
    /// [`crate::analysis::ProblemKind::Cancelled`] (the whole document when
    /// reading ended first), [`AnalysisFailure::Cancelled`] when nothing was
    /// read yet, or the failure the open met anyway. Refused with
    /// [`ErrorCode::WrongState`] when the open was already answered or never
    /// sent.
    AnalysisCancel {
        /// The document whose open to stop.
        document: u64,
    },
    /// Inspect process only. Asks for rows `first..first + count` of the
    /// elements `filter` admits, in file order. Answered by
    /// [`Event::AnalysisPage`] or [`Event::AnalysisFailed`].
    AnalysisPage {
        /// The document.
        document: u64,
        /// Which elements are rows.
        filter: RowFilter,
        /// The first row: below the number of rows, or `0` when there are
        /// none.
        first: u64,
        /// At most [`crate::analysis::MAX_PAGE_ELEMENTS`], at least one.
        count: u32,
    },
    /// Inspect process only. Finds an element and its row among those
    /// `filter` admits. Answered by [`Event::AnalysisLocated`] or
    /// [`Event::AnalysisFailed`].
    AnalysisLocate {
        /// The document.
        document: u64,
        /// Which elements are rows.
        filter: RowFilter,
        /// A file byte, or an element index.
        target: LocateTarget,
    },
    /// Inspect process only. Asks for the file's bytes
    /// `offset..offset + len`, which must lie inside the file. Answered by
    /// [`Event::AnalysisBytes`] or [`Event::AnalysisFailed`].
    AnalysisBytes {
        /// The document.
        document: u64,
        /// The first byte.
        offset: u64,
        /// At most [`crate::analysis::MAX_BYTE_RANGE`], at least one.
        len: u32,
    },
    /// Inspect process only. Collects syntax for one indexed OBU.
    /// Use increasing request IDs for successive traces of a document.
    AnalysisSyntax {
        /// The document generation.
        document: u64,
        /// The unfiltered index of the OBU element.
        element: u64,
    },
    /// Inspect process only. Reads retained events from a syntax trace.
    AnalysisSyntaxPage {
        /// The document generation.
        document: u64,
        /// The request ID of the latest successful syntax request.
        trace: u64,
        /// The first event, or zero for an empty trace.
        first: u64,
        /// The maximum number of events, in `1..=MAX_PAGE_ELEMENTS`.
        count: u32,
    },
    /// Inspect process only. Validates the source with the requested settings.
    /// Use increasing request IDs for successive validations of a document.
    AnalysisValidate {
        /// The document generation.
        document: u64,
        /// The requested checks and context.
        settings: ValidationSettings,
    },
    /// Inspect process only. Requests cancellation of a pending validation.
    /// Acknowledges a pending request with [`Event::CancelRequested`].
    /// The validation can return a completed report if its work already ended.
    AnalysisCancelValidation {
        /// The document generation.
        document: u64,
        /// The request ID of the validation to stop.
        validation: u64,
    },
    /// Inspect process only. Reads retained findings from a validation.
    AnalysisFindings {
        /// The document generation.
        document: u64,
        /// The request ID of the latest successful validation request.
        validation: u64,
        /// The first finding, or zero for an empty report.
        first: u64,
        /// The maximum number of findings, in `1..=MAX_PAGE_ELEMENTS`.
        count: u32,
    },
    /// Inspect process only. Decode and index frame identities for an open document.
    AnalysisIdentityScan {
        /// The document generation.
        document: u64,
        /// The decoder's film grain policy.
        grain: GrainPolicy,
        /// The operating point requested for the identity scan.
        selection: LayerDecodeSelection,
    },
    /// Inspect process only. Stop a pending identity scan.
    AnalysisCancelIdentity {
        /// The document generation.
        document: u64,
        /// The request ID of the scan to stop.
        scan: u64,
    },
    /// Inspect process only. Page the current identity scan while it runs or after it stops.
    AnalysisIdentityPage {
        /// The document generation.
        document: u64,
        /// The request ID of the scan.
        scan: u64,
        /// The table to page.
        kind: IdentityKind,
        /// The first row.
        first: u64,
        /// The maximum number of rows, in `1..=MAX_IDENTITY_PAGE`.
        count: u32,
    },
    /// Inspect process only. Query exact or grouped timeline rows.
    AnalysisTimeline {
        /// The document generation.
        document: u64,
        /// The active identity scan.
        scan: u64,
        /// The timeline order and byte scope.
        view: TimelineView,
        /// Index of the first requested row.
        first: u64,
        /// Number of requested rows. The response clamps the range to available rows.
        limit: u64,
        /// Maximum number of displayed buckets.
        buckets: u32,
    },
    /// Inspect process only. Resolve exact timeline identities.
    AnalysisTimelineLocate {
        /// The document generation.
        document: u64,
        /// The active identity scan.
        scan: u64,
        /// The row or time to resolve.
        target: TimelineTarget,
    },
    /// Inspect process only. Analyze the coded-data smoothing buffer.
    AnalysisBuffer {
        /// Generation, digest, codec and timing policy.
        key: Box<crate::buffer::BufferKey>,
    },
    /// Read one retained page starting at a global event index.
    AnalysisBufferPage {
        /// Open document generation.
        document: u64,
        /// Original simulation request.
        pass: u64,
        /// Absolute event index.
        first: u32,
    },
    /// Stop a queued or active simulation.
    AnalysisCancelBuffer {
        /// Open document generation.
        document: u64,
        /// Original simulation request.
        pass: u64,
    },
    /// Inspect process only. Replay native AV2 layer evidence at an indexed OBU.
    AnalysisLayers {
        /// Document generation.
        document: u64,
        /// Indexed OBU element.
        element: u64,
        /// Decoder operating-point request to evaluate.
        selection: LayerDecodeSelection,
    },
    /// Inspect process only. Cancel a layer inspection.
    AnalysisCancelLayers {
        /// Document generation.
        document: u64,
        /// Request ID of the layer inspection.
        inspection: u64,
    },
    /// Inspect process only. Read retained layer evidence.
    AnalysisLayerPage {
        /// Document generation.
        document: u64,
        /// Request ID of the layer inspection.
        inspection: u64,
        /// First row.
        first: u64,
        /// Maximum number of rows.
        count: u32,
    },
    /// Inspect process only. Replay the source to inspect the selected frame's references.
    AnalysisReferences {
        /// The document generation.
        document: u64,
        /// The selected coded frame and decoder policy.
        query: ReferenceQuery,
    },
    /// Inspect process only. Stop a pending reference request.
    AnalysisCancelReferences {
        /// The document generation.
        document: u64,
        /// The request ID of the reference query to stop.
        reference: u64,
    },
    /// Inspect process only. Collect a bounded set of decoder block records.
    AnalysisBlocks {
        /// The document generation.
        document: u64,
        /// The selected coded frame and capture limits.
        query: BlockQuery,
    },
    /// Inspect process only. Replay one exact tile of a larger stage region.
    AnalysisStageTile {
        /// Selection and tile index.
        tile: Box<crate::stages::StageTile>,
    },
    /// Inspect process only. Stop a pending block or stage tile request.
    AnalysisCancelBlocks {
        /// The document generation.
        document: u64,
        /// The request ID of the block query to stop.
        blocks: u64,
    },
    /// Inspect process only. Checks validation options before starting a batch.
    BatchCheckSettings {
        /// The options to check.
        settings: ValidationSettings,
    },
    /// Inspect process only. Validates one file and retains its report.
    BatchValidate {
        /// The read-only source.
        source: WirePath,
        /// The immutable validation options for this file.
        settings: ValidationSettings,
    },
    /// Inspect process only. Cancels one pending file validation.
    BatchCancel {
        /// The request ID of the pending file validation.
        validation: u64,
    },
    /// Inspect process only. Read a retained batch buffer page.
    BatchBufferPage {
        /// Batch validation request ID, also used as document and pass ID.
        validation: u64,
        /// Page number, starting at zero across epochs.
        page: u32,
    },
    /// Inspect process only. Reads findings from a retained batch report.
    BatchFindings {
        /// The request ID that identifies the report.
        validation: u64,
        /// The first finding, or zero for an empty report.
        first: u64,
        /// The maximum number of findings, in `1..=MAX_PAGE_ELEMENTS`.
        count: u32,
    },
    /// Inspect process only. Publishes a complete retained report without overwriting a file.
    BatchExport {
        /// The request ID that identifies the report.
        validation: u64,
        /// The new local report file.
        destination: WirePath,
        /// The output representation.
        format: ReportFormat,
    },
    /// Inspect process only. Removes one retained report.
    BatchForget {
        /// The request ID that identifies the report.
        validation: u64,
    },
    /// Inspect process only. Reads one side of a comparison: a source is
    /// probed again and checked against its fingerprint, a stream is decoded
    /// once from its first byte to its last. Answered by
    /// [`Event::CompareDescribed`] or [`Event::CompareFailed`]. The read of a
    /// file also sends [`Event::CompareProgress`]. Closing the input stops
    /// the read.
    CompareDescribe {
        /// The file and the selected track or layers.
        input: DescribeInput,
    },
    /// Inspect process only. Aggregate a range in a verified coded index.
    /// Use a strictly increasing request ID for each statistics job in this process.
    Statistics {
        /// Selection and budgets.
        query: Box<crate::statistics::StatisticsQuery>,
    },
    /// Read a bounded page of matching coding leaves without decoder replay.
    StatisticsPage {
        /// Document generation.
        document: u64,
        /// Completed statistics request ID.
        job: u64,
        /// First match, starting at zero.
        first: u64,
        /// Maximum locators to return.
        count: u32,
    },
    /// Stop a statistics request and return its verified prefix.
    StatisticsCancel {
        /// Document generation.
        document: u64,
        /// Request ID of the job.
        job: u64,
    },
    /// Inspect process only. Match one output across verified AV2 identity scans.
    CompareHeaders {
        /// The streams, alignment policy and field page.
        query: Box<crate::compare::headers::HeaderQuery>,
    },
    /// Stop a pending header comparison.
    CompareHeadersCancel {
        /// The request ID of [`Command::CompareHeaders`].
        comparison: u64,
    },
    /// Inspect process only. Scans native sample values in mapping order.
    CompareScan {
        /// The resolved comparison and its expected mapping.
        request: Box<ScanRequest>,
    },
    /// Stop the scan with this request ID.
    CompareScanCancel {
        /// The request ID of [`Command::CompareScan`].
        scan: u64,
    },
    /// Inspect process only. Measures the sample error and optional
    /// structural quality of matched pictures. The request ID identifies the measurement.
    /// [`Event::CompareMetricRows`] carries the rows as they are measured.
    /// [`Event::CompareMeasured`] ends the measurement. The process keeps the
    /// rows of its newest measurement for [`Command::CompareMetricsExport`].
    CompareMeasure {
        /// The optional header proof from the description of side A.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y4m_header_proof: Option<[u8; 32]>,
        /// What to measure.
        request: Box<MetricRequest>,
    },
    /// Inspect process only. Stops a measurement. The rows before the stop are kept.
    CompareMeasureCancel {
        /// The request ID of the measurement.
        measurement: u64,
    },
    /// Inspect process only. Publishes the report of the retained
    /// measurement without overwriting a file.
    CompareMetricsExport {
        /// The request ID of the measurement.
        measurement: u64,
        /// The new local report file.
        destination: WirePath,
        /// The file format.
        format: MetricReportFormat,
    },
    /// Inspect process only. Checks that the decision trace of an encode job
    /// names exactly its output, source, settings and codec, as the files
    /// are now. Answered by [`Event::TraceAssociated`] or
    /// [`Event::TraceRefused`]. Closing the input stops the read.
    TraceAssociate {
        /// The job and its files.
        job: Box<TraceAssociation>,
    },
    /// Verify two complete captures in the inspect process. This replaces
    /// any single trace or pair. Closing the input stops verification.
    TracePair {
        /// Recorded jobs and their sidecar digests.
        pair: Box<PairRequest>,
    },
    /// Read one side or find its counterparts in the last verified pair.
    TracePairRead {
        /// Pair, direction and local selection.
        query: PairQuery,
    },
    /// Inspect process only. Reads the records of the trace that the last
    /// [`Event::TraceAssociated`] of this process attached. Answered by
    /// [`Event::TracePage`], or by [`Event::Error`] when no trace is attached
    /// or the query is outside the trace.
    TraceRead {
        /// The list or the block to read.
        query: TraceQuery,
    },
    /// Inspect process only. Closes a document. Answered by
    /// [`Event::AnalysisClosed`] or [`Event::AnalysisFailed`].
    AnalysisClose {
        /// The document.
        document: u64,
    },
}

/// Why the engine refused a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// The command's protocol version differs from the engine's.
    IncompatibleVersion,
    /// The frame or its body could not be decoded.
    Malformed,
    /// The reply exceeds the control message byte limit.
    PayloadLimit,
    /// The encoder option resolver's one waiting slot is full.
    Busy,
    /// A job is already running, there is none to cancel, or this kind of
    /// engine process does not serve the command.
    WrongState,
}

/// A message from the engine to the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Answers [`Command::Hello`].
    Hello {
        /// The engine build.
        engine: BuildIdentity,
        /// What this engine can do.
        capabilities: Capabilities,
    },
    /// The command was refused.
    Error {
        /// The machine-readable reason.
        code: ErrorCode,
        /// A human-readable explanation.
        message: String,
    },
    /// Answers [`Command::DescribeOptions`].
    OptionsDescribed {
        /// The first descriptor index.
        first: u32,
        /// The total number of descriptors.
        total: u32,
        /// The descriptors in this page.
        options: Vec<OptionDescriptor>,
    },
    /// Answers [`Command::ResolveOptions`].
    OptionsResolved {
        /// The first effective value index.
        first: u32,
        /// The total number of effective values.
        total: u32,
        /// The effective values in this page.
        values: Vec<EffectiveOption>,
    },
    /// Refuses an encoder option query.
    OptionsFailed {
        /// The field and reason for refusal.
        error: FieldError,
    },
    /// Answers [`Command::Probe`].
    Probed {
        /// What the source's header says.
        facts: Box<SourceFacts>,
    },
    /// The engine resolved this policy against the actual job source.
    JobPolicy {
        /// Index of the first option on this page.
        first: u32,
        /// Total number of effective options.
        total: u32,
        /// Effective options in canonical order.
        values: Vec<EffectiveOption>,
    },
    /// One temporary file now exists and can be recorded for crash recovery.
    /// The worker writes nothing to it before [`Command::ExportProceed`],
    /// which acknowledges all the files of the export.
    ExportTempCreated {
        /// The registered path and identity.
        file: ExportTemp,
    },
    /// The worker has reserved the temporary files and is waiting for acknowledgement.
    ExportPrepared {
        /// The paths the client must save before sending [`Command::ExportProceed`].
        files: Vec<ExportTemp>,
    },
    /// The export entered a phase.
    ExportStage {
        /// The current phase.
        stage: ExportStage,
    },
    /// The latest counts from a running export.
    ExportProgress {
        /// The measured counts.
        progress: ExportProgress,
    },
    /// Verification completed. The worker waits for [`Command::ExportPublish`].
    ExportPublishReady {
        /// The number of verified output pictures.
        frames: u64,
    },
    /// One file reached its destination.
    ExportPublished {
        /// The new file and the result of its sync check.
        file: ExportArtifact,
    },
    /// The only terminal event of an export.
    ExportFinished {
        /// The outcome and any published files.
        outcome: ExportOutcome,
    },
    /// The job created a temporary file beside the destination, before any
    /// output is written. The first is the output. A job with a decision
    /// trace then sends a second one for its sidecar
    /// (`.<sidecar name>.<random>.partial`). The job writes nothing to the
    /// file and announces no other file before [`Command::TempRecorded`]
    /// names it. If the worker dies without a terminal event, these files
    /// are what it leaves behind. After any terminal event they are gone.
    Working {
        /// The temporary file.
        partial: WirePath,
    },
    /// The job entered a stage.
    Stage {
        /// The stage.
        stage: Stage,
    },
    /// Counters of the running job. Coalesced: at most about ten a second,
    /// and any of them may be skipped.
    Progress {
        /// The counters.
        progress: Progress,
    },
    /// [`Command::Cancel`] was received. The job is still stopping. Also
    /// the acceptance of a [`Command::AnalysisCancel`], under its
    /// `request_id`.
    CancelRequested,
    /// One picture. Its pixels follow this frame on the stream; see
    /// [`PictureHeader`]. Pictures are skippable: the app shows only the
    /// newest of its newest generation.
    Picture {
        /// What the pixels are.
        picture: PictureHeader,
    },
    /// One exact value from a decoded plane.
    PictureSample {
        /// The generation of the sample request.
        generation: u64,
        /// The decoder output ordinal.
        ordinal: u64,
        /// The film grain policy used for this sample.
        grain: GrainPolicy,
        /// The visible coordinate sampled.
        point: SamplePoint,
        /// The decoded sample value.
        value: u16,
    },
    /// One exact sample from the composed atlas.
    CanvasSample {
        /// The request generation.
        generation: u64,
        /// The displayed atlas.
        key: crate::preview::CanvasKey,
        /// The visible coordinate sampled.
        point: SamplePoint,
        /// The native sample before conversion.
        value: u16,
        /// Locations and native values of the contributing samples.
        inputs: crate::preview::CanvasInputs,
    },
    /// Compatible compositions. Neither side contains preview RGB.
    ComparedCanvases {
        /// Generation of the comparison.
        generation: u64,
        /// The requested coordinate.
        point: SamplePoint,
        /// Side A and side B in one sample domain.
        readings: Box<[crate::compare::canvas::CanvasReading; 2]>,
    },
    /// The pictures of one comparison row. Their pixels follow this frame
    /// on the stream; see [`PairHeader`].
    ComparePictures {
        /// What the pixels are.
        pictures: PairHeader,
    },
    /// Exact values from the decoded planes of one comparison row.
    CompareSample {
        /// The generation of the sample request.
        generation: u64,
        /// The visible coordinate sampled.
        point: SamplePoint,
        /// The sample of side A, when the request named side A.
        a: Option<u16>,
        /// The sample of side B, when the request named side B.
        b: Option<u16>,
        /// The sample of side A minus the sample of side B, when asked for.
        difference: Option<i32>,
    },
    /// Progress while the preview worker prepares a document picture.
    PictureProgress {
        /// The generation that requested the picture.
        generation: u64,
        /// The operation and its unit of measure.
        stage: PictureStage,
        /// Bytes read or preceding output pictures decoded.
        completed: u64,
        /// The target in the same unit, when known.
        total: Option<u64>,
    },
    /// The requested picture or playback cannot be produced.
    PictureUnavailable {
        /// The generation of the request.
        generation: u64,
        /// The machine-readable reason.
        code: PictureFailure,
        /// A human-readable explanation.
        message: String,
        /// For [`PictureFailure::SourceChanged`]: the canonical path of the
        /// file that changed, as [`SideFacts::file`]. `None` when the engine
        /// did not resolve the path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<WirePath>,
        /// For a comparison request: the side of the file that changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        side: Option<Side>,
    },
    /// Playback stopped, at the end of the stream or on request.
    PlaybackEnded {
        /// The generation of the `Play` request.
        generation: u64,
        /// The last frame that was sent, if any was.
        frame: Option<u64>,
    },
    /// Buffering or drop-policy status during [`Command::ComparePlay`].
    /// Coalesced in the preview writer so it never builds a backlog.
    ComparePlaybackStatus {
        /// The generation of the `ComparePlay` request.
        generation: u64,
        /// The row being scheduled.
        row: u64,
        /// Current scheduling state (`Playing` or `Buffering`).
        state: PairPlaybackState,
        /// Cumulative rows displayed in this run.
        displayed: u64,
        /// Cumulative rows dropped as late under the drop policy in this run.
        dropped: u64,
    },
    /// Paired playback stopped, at EOF, an unmatched tail, a side refusal, or on request.
    ComparePlaybackEnded {
        /// The generation of the `ComparePlay` request.
        generation: u64,
        /// The last row index that was sent, if any was.
        row: Option<u64>,
        /// Why paired playback ended.
        reason: PairPlaybackEndReason,
        /// Cumulative rows displayed in this run.
        displayed: u64,
        /// Cumulative rows dropped as late under the drop policy in this run.
        dropped: u64,
    },
    /// Terminal: the verified file is at its destination.
    Completed {
        /// What was produced and checked.
        report: JobReport,
    },
    /// Terminal: the job stopped on request. No output file was published.
    Cancelled,
    /// Terminal for a job, or the answer to a failed probe. No output file
    /// was published.
    Failed {
        /// Why.
        failure: Failure,
        /// The canonical path of the source that the job or the probe
        /// opened, as [`SideFacts::file`]. `None` when it failed before it
        /// resolved the path to open it. When it ends because the path
        /// names another file, the canonical path of that file, or `None`
        /// when the path names no file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<WirePath>,
    },
    /// An interim reply to [`Command::AnalysisOpenProgressive`].
    AnalysisOpenProgress {
        /// The document.
        document: u64,
        /// Facts found so far.
        summary: Box<DocumentSummary>,
        /// The canonical path of the file that the engine opened, as
        /// [`SideFacts::file`]. `None` when the engine did not resolve the path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<WirePath>,
    },
    /// Answers [`Command::AnalysisOpen`]: the document is open.
    AnalysisOpened {
        /// The document.
        document: u64,
        /// What reading the file found.
        summary: Box<DocumentSummary>,
        /// The canonical path of the file that the engine opened, as
        /// [`SideFacts::file`]. `None` when the engine did not resolve the path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<WirePath>,
    },
    /// Answers [`Command::AnalysisOpen`]: the file at the path is not the
    /// expected file. Nothing was read and the document is not open.
    AnalysisChanged {
        /// The document.
        document: u64,
        /// The file that is at the path.
        found: SourceFingerprint,
        /// The canonical path of the file that is at the path, as
        /// [`SideFacts::file`]. `None` when the engine did not resolve the
        /// path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<WirePath>,
    },
    /// Answers [`Command::AnalysisClearCache`].
    AnalysisCacheCleared,
    /// Answers [`Command::AnalysisPage`].
    AnalysisPage {
        /// The document.
        document: u64,
        /// The first row.
        first: u64,
        /// The number of rows the filter admits.
        total: u64,
        /// Rows from `first` on: none only when `total` is zero.
        rows: Vec<Row>,
    },
    /// Answers [`Command::AnalysisLocate`].
    AnalysisLocated {
        /// The document.
        document: u64,
        /// Its row among those the filter admits; `None` when the filter
        /// does not admit it.
        row: Option<u64>,
        /// The element found. Boxed: it is the largest event.
        found: Box<Row>,
    },
    /// Answers [`Command::AnalysisBytes`].
    AnalysisBytes {
        /// The document.
        document: u64,
        /// The offset of the first byte.
        offset: u64,
        /// Exactly the bytes asked for.
        bytes: Vec<u8>,
    },
    /// Answers [`Command::AnalysisSyntax`]. The envelope request ID identifies the trace.
    AnalysisSyntaxReady {
        /// The document generation.
        document: u64,
        /// The unfiltered index of the OBU element.
        element: u64,
        /// The scope and outcome of observation.
        summary: Box<SyntaxSummary>,
        /// The number of retained events.
        total: u64,
    },
    /// Answers [`Command::AnalysisSyntaxPage`].
    AnalysisSyntaxPage {
        /// The document generation.
        document: u64,
        /// The request ID that identifies the trace.
        trace: u64,
        /// The unfiltered index of the OBU element.
        element: u64,
        /// The first event.
        first: u64,
        /// The total number of retained events.
        total: u64,
        /// The events from `first`. A page can start or end inside a scope.
        events: Vec<SyntaxEvent>,
    },
    /// Answers [`Command::AnalysisValidate`]. The envelope request ID identifies the report.
    AnalysisValidated {
        /// The document generation.
        document: u64,
        /// Requested checks, scope and completion.
        summary: Box<ValidationSummary>,
        /// The number of retained findings.
        total: u64,
    },
    /// Answers [`Command::AnalysisFindings`].
    AnalysisFindings {
        /// The document generation.
        document: u64,
        /// The request ID that identifies the report.
        validation: u64,
        /// The first finding.
        first: u64,
        /// The total number of retained findings.
        total: u64,
        /// The findings from `first`.
        findings: Vec<Finding>,
    },
    /// Terminal answer to [`Command::AnalysisIdentityScan`].
    AnalysisIdentityScanned {
        /// The document generation.
        document: u64,
        /// Coverage for the finished scan.
        summary: Box<IdentitySummary>,
    },
    /// Answers [`Command::AnalysisIdentityPage`].
    AnalysisIdentityPage {
        /// The document generation.
        document: u64,
        /// The request ID of the scan.
        scan: u64,
        /// The requested records and their coverage.
        page: Box<IdentityPage>,
    },
    /// Answers [`Command::AnalysisTimeline`].
    AnalysisTimeline {
        /// The document generation.
        document: u64,
        /// The active identity scan.
        scan: u64,
        /// Timeline coverage and entries.
        page: Box<TimelinePage>,
    },
    /// Answers [`Command::AnalysisTimelineLocate`].
    AnalysisTimelineLocated {
        /// The document generation.
        document: u64,
        /// The active identity scan.
        scan: u64,
        /// Linked identities and clock evidence.
        selection: Box<TimelineSelection>,
    },
    /// First or requested page of an AV2 buffer simulation.
    AnalysisBufferReady {
        /// Input identity, coverage and observations.
        report: Box<crate::buffer::BufferReport>,
    },
    /// Terminal answer to [`Command::AnalysisLayers`].
    AnalysisLayersReady {
        /// Document generation.
        document: u64,
        /// Position and coverage of the completed inspection.
        evidence: Box<LayerEvidence>,
        /// Number of retained rows.
        total: u64,
    },
    /// Answers [`Command::AnalysisLayerPage`].
    AnalysisLayerPage {
        /// Document generation.
        document: u64,
        /// Request ID of the layer inspection.
        inspection: u64,
        /// First row.
        first: u64,
        /// Number of retained rows.
        total: u64,
        /// Rows from the inspection.
        rows: Vec<LayerRow>,
    },
    /// Terminal answer to [`Command::AnalysisReferences`].
    AnalysisReferencesReady {
        /// The document generation.
        document: u64,
        /// Reference state and direct dependency candidates.
        evidence: Box<ReferenceEvidence>,
    },
    /// Terminal answer to [`Command::AnalysisBlocks`] or [`Command::AnalysisStageTile`].
    AnalysisBlocksReady {
        /// The document generation.
        document: u64,
        /// Native block facts and coverage.
        evidence: Box<BlockEvidence>,
    },
    /// Answers [`Command::BatchCheckSettings`] when the options are valid.
    BatchSettingsChecked,
    /// The file is open. Native validation is starting.
    BatchValidating {
        /// The request ID of the file validation.
        validation: u64,
    },
    /// Terminal answer to [`Command::BatchValidate`].
    BatchValidated {
        /// The execution evidence or the source failure. The request ID identifies the report.
        outcome: Box<BatchOutcome>,
    },
    /// One retained coded-buffer page from the original validation.
    BatchBufferPage {
        /// Batch validation request ID.
        validation: u64,
        /// Page number across epochs.
        page: u32,
        /// Identity of the source of the events.
        digest: SourceDigest,
        /// Observations with exact clock and source offsets.
        data: Box<crate::buffer::BufferPage>,
    },
    /// Answers [`Command::BatchFindings`].
    BatchFindings {
        /// The request ID that identifies the report.
        validation: u64,
        /// The first finding.
        first: u64,
        /// The total number of retained findings.
        total: u64,
        /// The findings from `first`.
        findings: Vec<Finding>,
    },
    /// The worker allocated the temporary file for a report export. It
    /// writes nothing to the file before [`Command::TempRecorded`] names it.
    BatchExportPrepared {
        /// The request ID that identifies the report.
        validation: u64,
        /// The precise temporary file the app can recover if the worker stops.
        partial: WirePath,
    },
    /// Answers [`Command::BatchExport`] after publication.
    BatchExported {
        /// The request ID that identifies the report.
        validation: u64,
        /// The report size.
        bytes: u64,
    },
    /// Answers [`Command::BatchForget`].
    BatchForgotten {
        /// The request ID of the report the worker removed.
        validation: u64,
    },
    /// Interim counts only. The final file check can still invalidate the job.
    StatisticsProgress {
        /// Coded frames visited.
        frames: u32,
        /// Selected frames in this range.
        selected: u32,
        /// Entropy pages read.
        pages: u32,
    },
    /// Locators and coverage of a filtered statistics request.
    StatisticsPage {
        /// Verified page for the requested job.
        page: Box<crate::statistics::HitPage>,
    },
    /// Verified statistics for the requested range.
    StatisticsReady {
        /// Scope, actual bytes, observations and coverage.
        report: Box<crate::statistics::Statistics>,
    },
    /// The terminal result of [`Command::CompareHeaders`].
    HeadersCompared {
        /// The matched observations or the reason no match was possible.
        report: Box<crate::compare::headers::HeaderReport>,
    },
    /// A [`Command::CompareHeaders`] failed or stopped.
    HeaderComparisonFailed {
        /// Reason for refusal.
        code: AnalysisFailure,
        /// Explanation for the user.
        message: String,
    },
    /// Answers [`Command::CompareDescribe`].
    CompareDescribed {
        /// The full Git revision of Splot in this engine.
        codec_revision: String,
        /// What the engine read.
        facts: Box<SideFacts>,
    },
    /// An interim reply to [`Command::CompareDescribe`] of a stream.
    /// Coalesced: at most about five a second, and any of them may be skipped.
    CompareProgress {
        /// The bytes of the file read so far.
        read: u64,
        /// The size of the file.
        total: u64,
    },
    /// A [`Command::CompareDescribe`] has no answer.
    CompareFailed {
        /// The machine-readable reason.
        code: AnalysisFailure,
        /// A human-readable explanation.
        message: String,
        /// The canonical path of the file that the path named when the
        /// read resolved it, as [`SideFacts::file`]. The read opens only
        /// that file. `None` when the engine did not resolve the path. When
        /// the read ends because the path names another file, the canonical
        /// path of that file, or `None` when the path names no file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<WirePath>,
    },
    /// Progress of a running [`Command::CompareScan`]. The worker still
    /// needs to check both inputs before the result is valid.
    CompareScanProgress {
        /// The number of pairs whose final sample was compared.
        scanned_pairs: u64,
        /// The number of sample pairs compared.
        scanned_samples: u64,
    },
    /// The terminal answer to [`Command::CompareScan`].
    CompareScanned {
        /// The scan outcome.
        end: ScanEnd,
        /// The canonical paths of the files that the paths named when the
        /// read resolved them, as [`SideFacts::file`]. The read opens only
        /// those files. When the read ends because a path names another
        /// file, the canonical path of that file, or `None` when the path
        /// names no file.
        #[serde(default, skip_serializing_if = "no_files")]
        files: SideFiles,
    },
    /// Rows of a running [`Command::CompareMeasure`], in request order.
    CompareMetricRows {
        /// The index of the first row in the measurement.
        first: u64,
        /// At most [`MAX_METRIC_ROWS_PER_MESSAGE`](crate::compare::metrics::MAX_METRIC_ROWS_PER_MESSAGE) rows.
        rows: Vec<MetricRow>,
    },
    /// Terminal answer to [`Command::CompareMeasure`].
    CompareMeasured {
        /// The number of rows that stay valid. Rows after it must be dropped.
        measured: u64,
        /// How the measurement ended.
        end: MetricEnd,
        /// The canonical paths of the files that the paths named when the
        /// read resolved them, as [`SideFacts::file`]. The read opens only
        /// those files. When the read ends because a path names another
        /// file, the canonical path of that file, or `None` when the path
        /// names no file.
        #[serde(default, skip_serializing_if = "no_files")]
        files: SideFiles,
        /// Exact runtime and verified model identity when VMAF ran.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vmaf_runtime: Option<Box<VmafRuntimeIdentity>>,
    },
    /// A metric report has a temporary file in the destination directory.
    /// The process writes nothing to the file before
    /// [`Command::TempRecorded`] names it.
    CompareMetricsExportPrepared {
        /// The request ID of the measurement.
        measurement: u64,
        /// The temporary file.
        partial: WirePath,
    },
    /// Answers [`Command::CompareMetricsExport`] after publication.
    CompareMetricsExported {
        /// The request ID of the measurement.
        measurement: u64,
        /// The report size.
        bytes: u64,
    },
    /// Answers [`Command::TraceAssociate`]: the sidecar is evidence for the job.
    TraceAssociated {
        /// What the sidecar holds.
        summary: Box<TraceSummary>,
    },
    /// Two verified captures with overlapping scope.
    TracePaired {
        /// Pair identity for all later reads.
        summary: Box<PairSummary>,
    },
    /// Correspondence for one record of the verified pair.
    TraceMatches {
        /// One page, including empty and unmatched results.
        page: Box<MatchPage>,
    },
    /// An association or a pair check failed.
    TraceRefused {
        /// Why the sidecar does not attach.
        refusal: TraceRefusal,
    },
    /// Answers [`Command::TraceRead`].
    TracePage {
        /// The rows that were asked for.
        page: Box<TracePage>,
    },
    /// Answers [`Command::AnalysisClose`].
    AnalysisClosed {
        /// The document.
        document: u64,
    },
    /// An analysis request has no answer.
    AnalysisFailed {
        /// The document of the request.
        document: u64,
        /// The machine-readable reason.
        code: AnalysisFailure,
        /// A human-readable explanation.
        message: String,
        /// For a failed open: the canonical path of the file that the path
        /// named when the open resolved it, as [`SideFacts::file`]. The
        /// open reads only that file. When the open ends because the path
        /// names another file, the canonical path of that file, or `None`
        /// when the path names no file. `None` for a later request, or when
        /// the engine did not resolve the path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<WirePath>,
    },
}

/// Whether a read resolved neither file, so its message leaves them out.
fn no_files(files: &SideFiles) -> bool {
    files.iter().all(Option::is_none)
}

/// One framed message: a [`Command`] or [`Event`] with its version and the
/// request it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    /// The sender's [`PROTOCOL_VERSION`].
    pub protocol_version: u32,
    /// Chosen by the app; the engine echoes it on every answer.
    pub request_id: u64,
    /// The command or event.
    pub body: T,
}

impl<T> Envelope<T> {
    /// Wraps `body` at this build's protocol version.
    pub const fn new(request_id: u64, body: T) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            request_id,
            body,
        }
    }
}

/// The envelope fields that must be readable at every protocol version.
#[derive(Deserialize)]
struct Header {
    protocol_version: u32,
}

/// Writes one frame and flushes it.
///
/// # Errors
/// Returns [`ProtocolError::InvalidLength`] when the encoded message exceeds
/// [`MAX_MESSAGE_BYTES`], or [`ProtocolError::Io`] when the stream fails.
pub fn write_message<T: Serialize>(
    writer: &mut impl Write,
    envelope: &Envelope<T>,
) -> Result<(), ProtocolError> {
    write_header(writer, envelope)?;
    writer.flush()?;
    Ok(())
}

fn write_header<T: Serialize>(
    writer: &mut impl Write,
    envelope: &Envelope<T>,
) -> Result<(), ProtocolError> {
    let body = serde_json::to_vec(envelope)?;
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength { len });
    }
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&body)?;
    Ok(())
}

/// Writes an inspect event, followed by any exact stage samples.
///
/// # Errors
/// Returns an error for invalid stage data, an oversized header, or an I/O failure.
pub fn write_inspect_event(
    writer: &mut impl Write,
    envelope: &Envelope<Event>,
) -> Result<(), ProtocolError> {
    if let Event::AnalysisBlocksReady { evidence, .. } = &envelope.body
        && (!evidence.stages.is_empty()
            || evidence.operation.is_some()
            || matches!(
                evidence.query.kind,
                crate::blocks::BlockEvidenceKind::Explain(..)
            ))
    {
        if !evidence.matches(evidence.query) {
            return Err(ProtocolError::InvalidStageSamples);
        }
        let mut samples: Vec<_> = evidence
            .stages
            .iter()
            .flat_map(crate::stages::StageSamples::native_bytes)
            .collect();
        if let Some(operation) = evidence.operation.as_deref() {
            append_inputs(&mut samples, operation);
        }
        write_header(writer, envelope)?;
        writer.write_all(&samples)?;
        writer.flush()?;
        return Ok(());
    }
    let result = write_message(writer, envelope);
    if let Err(ProtocolError::InvalidLength { len }) = result
        && let Event::AnalysisBlocksReady { document, evidence } = &envelope.body
        && evidence.entropy.is_some()
        && evidence.matches(evidence.query)
    {
        // A length refusal writes no bytes. Keep whole operations and the
        // original end ordinal so Read Next can resume at the same boundary.
        let mut page = evidence.clone();
        if let Some(entropy) = &mut page.entropy {
            let mut size = len as usize;
            if page.coverage == crate::blocks::BlockCoverage::Complete {
                size -= serde_json::to_vec(&page.coverage)?.len();
                page.coverage = crate::blocks::BlockCoverage::Truncated;
                size += serde_json::to_vec(&page.coverage)?.len();
            }
            while size > MAX_MESSAGE_BYTES as usize && entropy.symbols.len() > 1 {
                let Some(last) = entropy.symbols.pop() else {
                    break;
                };
                size -= serde_json::to_vec(&last)?.len() + 1;
            }
        }
        return write_message(
            writer,
            &Envelope::new(
                envelope.request_id,
                Event::AnalysisBlocksReady {
                    document: *document,
                    evidence: page,
                },
            ),
        );
    }
    result
}

fn append_inputs(bytes: &mut Vec<u8>, operation: &SampleOperation) {
    match operation {
        SampleOperation::Prediction(p) => {
            bytes.extend(p.operands.iter().flat_map(|o| o.value.to_le_bytes()));
        }
        SampleOperation::Reconstruction {
            prediction,
            residual,
        } => {
            bytes.extend(prediction.to_le_bytes());
            if let ResidualInput::Applied { value } = residual {
                bytes.extend(value.to_le_bytes());
            }
        }
        SampleOperation::Ccso { input, branch } => {
            bytes.extend(input.to_le_bytes());
            if let CcsoBranch::Applied(t) = branch {
                bytes.extend(t.luma.iter().flat_map(|o| o.value.to_le_bytes()));
            }
        }
        SampleOperation::Dct(_) | SampleOperation::SkippedResidual { .. } => {}
    }
}

fn read_inputs(
    reader: &mut impl Read,
    operation: &mut SampleOperation,
) -> Result<(), ProtocolError> {
    let mut sample = || -> Result<u16, ProtocolError> {
        let mut bytes = [0; 2];
        read_payload(reader, &mut bytes)?;
        Ok(u16::from_le_bytes(bytes))
    };
    match operation {
        SampleOperation::Prediction(p) => {
            for operand in &mut p.operands {
                operand.value = sample()?;
            }
        }
        SampleOperation::Reconstruction {
            prediction,
            residual,
        } => {
            *prediction = sample()?;
            if let ResidualInput::Applied { value } = residual {
                let mut bytes = [0; 4];
                read_payload(reader, &mut bytes)?;
                *value = i32::from_le_bytes(bytes);
            }
        }
        SampleOperation::Ccso { input, branch } => {
            *input = sample()?;
            if let CcsoBranch::Applied(t) = branch {
                for operand in &mut t.luma {
                    operand.value = sample()?;
                }
            }
        }
        SampleOperation::Dct(_) | SampleOperation::SkippedResidual { .. } => {}
    }
    Ok(())
}

/// Reads one frame's body. `Ok(None)` is a clean end of stream between frames.
///
/// # Errors
/// Returns [`ProtocolError::Truncated`] when the stream ends inside a frame,
/// [`ProtocolError::InvalidLength`] before allocating for a bad length, or
/// [`ProtocolError::Io`] when the stream fails.
pub fn read_frame(reader: &mut impl Read) -> Result<Option<Vec<u8>>, ProtocolError> {
    let mut prefix = [0_u8; 4];
    let mut filled = 0;
    while filled < prefix.len() {
        match reader.read(&mut prefix[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(ProtocolError::Truncated),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let len = u32::from_le_bytes(prefix);
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength { len });
    }
    // `len` is at most MAX_MESSAGE_BYTES, so this allocation is bounded.
    let mut body = vec![0_u8; len as usize];
    reader.read_exact(&mut body).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ProtocolError::Truncated,
        _ => ProtocolError::Io(e),
    })?;
    Ok(Some(body))
}

/// Decodes a frame body, checking the protocol version before the body.
///
/// # Errors
/// Returns [`ProtocolError::IncompatibleVersion`] when the peer's version
/// differs, or [`ProtocolError::Malformed`] for anything else unreadable,
/// including a message type this build does not know.
pub fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<Envelope<T>, ProtocolError> {
    let header: Header = serde_json::from_slice(frame)?;
    if header.protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::IncompatibleVersion {
            theirs: header.protocol_version,
        });
    }
    Ok(serde_json::from_slice(frame)?)
}

/// Reads and decodes one message. `Ok(None)` is a clean end of stream.
///
/// # Errors
/// See [`read_frame`] and [`decode`].
pub fn read_message<T: DeserializeOwned>(
    reader: &mut impl Read,
) -> Result<Option<Envelope<T>>, ProtocolError> {
    read_frame(reader)?.map(|frame| decode(&frame)).transpose()
}

/// Writes an [`Event::Picture`] frame followed by its pixels, then flushes.
///
/// # Errors
/// Returns [`ProtocolError::InvalidPicture`] when the header's size is out of
/// range or `pixels` is not exactly the length it promises, before anything
/// is written; otherwise see [`write_message`].
pub fn write_picture(
    writer: &mut impl Write,
    request_id: u64,
    picture: PictureHeader,
    pixels: &[u8],
) -> Result<(), ProtocolError> {
    if picture.payload_len().map(|len| len as usize) != Some(pixels.len()) {
        return Err(ProtocolError::InvalidPicture {
            width: picture.width,
            height: picture.height,
            bytes: pixels.len(),
        });
    }
    let envelope = Envelope::new(request_id, Event::Picture { picture });
    let body = serde_json::to_vec(&envelope)?;
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength { len });
    }
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&body)?;
    writer.write_all(pixels)?;
    writer.flush()?;
    Ok(())
}

/// Writes an [`Event::ComparePictures`] frame followed by its pixels, then
/// flushes. `pixels` holds the pictures of side A, side B and the
/// difference, in that order.
///
/// # Errors
/// Returns [`ProtocolError::InvalidPicture`] when a size is out of range or
/// `pixels` is not exactly the length the header promises, before anything
/// is written; otherwise see [`write_message`].
pub fn write_compare_pictures(
    writer: &mut impl Write,
    request_id: u64,
    pictures: PairHeader,
    pixels: &[u8],
) -> Result<(), ProtocolError> {
    let total = pictures
        .payload_lens()
        .map(|lens| lens.iter().sum::<u32>() as usize);
    if total != Some(pixels.len()) {
        return Err(invalid_pair(pixels.len()));
    }
    let envelope = Envelope::new(request_id, Event::ComparePictures { pictures });
    write_header(writer, &envelope)?;
    writer.write_all(pixels)?;
    writer.flush()?;
    Ok(())
}

const fn invalid_pair(bytes: usize) -> ProtocolError {
    ProtocolError::InvalidPicture {
        width: 0,
        height: 0,
        bytes,
    }
}

/// An event and its pixels: those of an [`Event::Picture`], or those of all
/// pictures of an [`Event::ComparePictures`] in the order of its header.
pub type EventFrame = (Envelope<Event>, Option<Vec<u8>>);

/// Reads one event and its binary payload, if any.
/// Read engine output with this function to consume picture and stage samples. `Ok(None)` is a clean end of stream.
///
/// # Errors
/// Returns [`ProtocolError::InvalidPicture`] before allocating for a picture
/// whose size is out of range, [`ProtocolError::InvalidStageSamples`] for
/// invalid stage data, or [`ProtocolError::Truncated`] for an incomplete payload.
/// For other errors see [`read_message`].
pub fn read_event(reader: &mut impl Read) -> Result<Option<EventFrame>, ProtocolError> {
    let Some(mut envelope) = read_message::<Event>(reader)? else {
        return Ok(None);
    };
    if let Event::AnalysisBlocksReady { evidence, .. } = &mut envelope.body {
        let lengths = evidence
            .stage_lengths()
            .ok_or(ProtocolError::InvalidStageSamples)?;
        for (stage, count) in evidence.stages.iter_mut().zip(lengths) {
            let mut raw = vec![0; count * 4];
            read_payload(reader, &mut raw)?;
            stage.samples = raw
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(i32::from_le_bytes)
                .collect();
            if !stage.values_are_valid() {
                return Err(ProtocolError::InvalidStageSamples);
            }
        }
        if let Some(operation) = evidence.operation.as_deref_mut() {
            read_inputs(reader, operation)?;
        }
        if evidence.operation.is_some() && !evidence.matches(evidence.query) {
            return Err(ProtocolError::InvalidStageSamples);
        }
    }
    if let Event::ComparePictures { pictures } = &envelope.body {
        let lens = pictures.payload_lens().ok_or(invalid_pair(0))?;
        // The sum is at most MAX_PAIR_BYTES, so this allocation is bounded.
        let mut pixels = vec![0_u8; lens.iter().sum::<u32>() as usize];
        read_payload(reader, &mut pixels)?;
        return Ok(Some((envelope, Some(pixels))));
    }
    let Event::Picture { picture } = &envelope.body else {
        return Ok(Some((envelope, None)));
    };
    let len = picture
        .payload_len()
        .filter(|len| *len <= MAX_PICTURE_BYTES)
        .ok_or(ProtocolError::InvalidPicture {
            width: picture.width,
            height: picture.height,
            bytes: 0,
        })?;
    // `len` is at most MAX_PICTURE_BYTES, so this allocation is bounded.
    let mut pixels = vec![0_u8; len as usize];
    read_payload(reader, &mut pixels)?;
    Ok(Some((envelope, Some(pixels))))
}

fn read_payload(reader: &mut impl Read, bytes: &mut [u8]) -> Result<(), ProtocolError> {
    reader.read_exact(bytes).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ProtocolError::Truncated,
        _ => ProtocolError::Io(e),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Envelope<Command> {
        Envelope::new(
            7,
            Command::Hello {
                client: BuildIdentity {
                    name: "test".into(),
                    version: "0".into(),
                },
            },
        )
    }

    fn framed(envelope: &Envelope<Command>) -> Vec<u8> {
        let mut bytes = Vec::new();
        assert!(write_message(&mut bytes, envelope).is_ok());
        bytes
    }

    /// Hands out one byte per `read`, as a slow pipe may.
    struct OneByte<'a>(&'a [u8]);

    impl Read for OneByte<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some((first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            buf[0] = *first;
            self.0 = rest;
            Ok(1)
        }
    }

    fn picture(width: u16, height: u16) -> PictureHeader {
        use crate::preview::{ColorBasis, ColorMatrix, PictureOrigin};
        PictureHeader {
            generation: 3,
            origin: PictureOrigin::Live,
            options: PictureOptions::default(),
            document_info: None,
            output: None,
            frame: 9,
            time: None,
            frame_count: None,
            width,
            height,
            frame_width: 64,
            frame_height: 32,
            view: PictureView::Fit,
            basis: ColorBasis {
                matrix: ColorMatrix::Bt709,
                assumed: false,
            },
        }
    }

    #[test]
    fn a_picture_carries_its_pixels_and_the_next_event_follows() {
        let pixels: Vec<u8> = (0..24).collect();
        let mut bytes = Vec::new();
        assert!(write_picture(&mut bytes, 5, picture(4, 2), &pixels).is_ok());
        assert!(write_message(&mut bytes, &Envelope::new(5, Event::Cancelled)).is_ok());
        let mut reader = OneByte(&bytes);
        let first = read_event(&mut reader);
        assert!(matches!(
            first,
            Ok(Some((ref envelope, Some(ref got))))
                if *got == pixels
                    && envelope.body == Event::Picture { picture: picture(4, 2) }
        ));
        assert!(matches!(
            read_event(&mut reader),
            Ok(Some((ref envelope, None))) if envelope.body == Event::Cancelled
        ));
        assert!(matches!(read_event(&mut reader), Ok(None)));
    }

    #[test]
    fn a_picture_with_the_wrong_pixels_is_never_written() {
        let mut bytes = Vec::new();
        for (header, pixels) in [(picture(4, 2), 23), (picture(0, 2), 0), (picture(4, 2), 0)] {
            let got = write_picture(&mut bytes, 1, header, &vec![0; pixels]);
            assert!(matches!(got, Err(ProtocolError::InvalidPicture { .. })));
        }
        assert_eq!(bytes, [] as [u8; 0]);
    }

    #[test]
    fn a_bad_picture_header_is_rejected_before_its_pixels_are_read() {
        let envelope = Envelope::new(
            1,
            Event::Picture {
                picture: picture(0, 9),
            },
        );
        let mut bytes = Vec::new();
        assert!(write_message(&mut bytes, &envelope).is_ok());
        assert!(matches!(
            read_event(&mut bytes.as_slice()),
            Err(ProtocolError::InvalidPicture {
                width: 0,
                height: 9,
                bytes: 0
            })
        ));
    }

    #[test]
    fn a_stream_that_ends_inside_the_pixels_is_truncated() {
        let mut bytes = Vec::new();
        assert!(write_picture(&mut bytes, 1, picture(4, 2), &[7; 24]).is_ok());
        bytes.truncate(bytes.len() - 1);
        assert!(matches!(
            read_event(&mut bytes.as_slice()),
            Err(ProtocolError::Truncated)
        ));
    }

    fn pair(a: Option<(u16, u16)>, b: Option<(u16, u16)>, difference: Option<u8>) -> PairHeader {
        use crate::compare::{DifferenceDisplay, DifferenceHeader};
        use crate::preview::SamplePlane;
        let side = |size: Option<(u16, u16)>| size.map(|(w, h)| Box::new(picture(w, h)));
        PairHeader {
            generation: 3,
            row: None,
            a: side(a),
            b: side(b),
            difference: difference.map(|gain| DifferenceHeader {
                plane: SamplePlane::Y,
                bit_depth: 10,
                display: DifferenceDisplay { signed: true, gain },
                width: 2,
                height: 2,
                frame_width: 64,
                frame_height: 32,
                view: PictureView::Fit,
            }),
            refused: [None, None],
        }
    }

    fn refusal() -> crate::compare::SideRefusal {
        crate::compare::SideRefusal {
            code: PictureFailure::Unsupported,
            message: "Side A: The range is not declared.".into(),
        }
    }

    #[test]
    fn one_side_can_carry_a_refusal_next_to_the_picture_of_the_other() {
        let header = PairHeader {
            refused: [Some(refusal()), None],
            ..pair(None, Some((2, 1)), None)
        };
        assert_eq!(header.payload_lens(), Some([0, 6, 0]));
        let mut bytes = Vec::new();
        assert!(write_compare_pictures(&mut bytes, 5, header.clone(), &[9; 6]).is_ok());
        assert!(matches!(
            read_event(&mut bytes.as_slice()),
            Ok(Some((ref envelope, Some(ref got))))
                if *got == [9; 6]
                    && envelope.body == Event::ComparePictures { pictures: header.clone() }
        ));
    }

    #[test]
    fn compare_play_messages_round_trip_with_row_tag() {
        use crate::compare::{
            ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, PairPlaybackPolicy, WaitingSide,
            align_by_offset,
        };
        use crate::job::SourceFingerprint;

        let target = PictureTarget::Source {
            source: crate::preview::SourceRef {
                path: WirePath::Utf8("/media/a.y4m".into()),
                fingerprint: SourceFingerprint {
                    len: 128,
                    modified: None,
                },
                video_stream: 0,
            },
        };
        let command = Envelope::new(
            11,
            Command::ComparePlay {
                request: Box::new(ComparePlayRequest {
                    generation: 11,
                    a: target.clone(),
                    b: target,
                    mapping: align_by_offset(10, 8, 0),
                    clock_a: Clock::constant(ASSUMED_PLAYBACK_RATE),
                    clock_b: Clock::Absent,
                    basis: AlignmentBasis::AssumedOffset { offset: 0 },
                    assumed_rate: ASSUMED_PLAYBACK_RATE,
                    policy: PairPlaybackPolicy::default(),
                    from: 2,
                    grain: GrainPolicy::Apply,
                    surface: PictureSurface::Rgb,
                    content: PairContent::Sides,
                    view: PictureView::Fit,
                    size: PictureBox::clamped(64, 48),
                }),
            },
        );
        let bytes = framed(&command);
        let decoded = read_frame(&mut bytes.as_slice())
            .ok()
            .flatten()
            .and_then(|frame| decode::<Command>(&frame).ok());
        assert_eq!(decoded, Some(command));

        let header = PairHeader {
            row: Some(4),
            ..pair(Some((2, 1)), Some((2, 1)), None)
        };
        let mut out = Vec::new();
        assert!(write_compare_pictures(&mut out, 11, header.clone(), &[5; 12]).is_ok());
        let status = Envelope::new(
            11,
            Event::ComparePlaybackStatus {
                generation: 11,
                row: 5,
                state: PairPlaybackState::Buffering {
                    waiting_for: WaitingSide::SideB,
                },
                displayed: 3,
                dropped: 1,
            },
        );
        assert!(write_message(&mut out, &status).is_ok());
        let ended = Envelope::new(
            11,
            Event::ComparePlaybackEnded {
                generation: 11,
                row: Some(7),
                reason: PairPlaybackEndReason::UnmatchedTail,
                displayed: 6,
                dropped: 1,
            },
        );
        assert!(write_message(&mut out, &ended).is_ok());

        let mut reader = OneByte(&out);
        assert!(matches!(
            read_event(&mut reader),
            Ok(Some((ref env, Some(ref got))))
                if *got == [5; 12]
                    && env.body == Event::ComparePictures { pictures: header.clone() }
        ));
        assert!(matches!(
            read_event(&mut reader),
            Ok(Some((ref env, None))) if *env == status
        ));
        assert!(matches!(
            read_event(&mut reader),
            Ok(Some((ref env, None))) if *env == ended
        ));
    }

    #[test]
    fn paired_pictures_carry_all_their_pixels_in_one_frame() {
        let header = pair(Some((4, 2)), Some((2, 1)), None);
        assert_eq!(header.payload_lens(), Some([24, 6, 0]));
        let pixels: Vec<u8> = (0..30).collect();
        let mut bytes = Vec::new();
        assert!(write_compare_pictures(&mut bytes, 5, header.clone(), &pixels).is_ok());
        assert!(write_message(&mut bytes, &Envelope::new(5, Event::Cancelled)).is_ok());
        let mut reader = OneByte(&bytes);
        assert!(matches!(
            read_event(&mut reader),
            Ok(Some((ref envelope, Some(ref got))))
                if *got == pixels
                    && envelope.body == Event::ComparePictures { pictures: header.clone() }
        ));
        assert!(matches!(
            read_event(&mut reader),
            Ok(Some((ref envelope, None))) if envelope.body == Event::Cancelled
        ));
        // A stream that ends inside the pixels is truncated.
        let mut cut = Vec::new();
        assert!(write_compare_pictures(&mut cut, 5, header, &pixels).is_ok());
        cut.truncate(cut.len() - 1);
        assert!(matches!(
            read_event(&mut cut.as_slice()),
            Err(ProtocolError::Truncated)
        ));
    }

    #[test]
    fn bad_paired_pictures_are_rejected_before_pixels_move() {
        let big = (
            crate::preview::MAX_PICTURE_WIDTH,
            crate::preview::MAX_PICTURE_HEIGHT,
        );
        assert_eq!(
            pair(Some(big), Some(big), None).payload_lens(),
            Some([MAX_PICTURE_BYTES, MAX_PICTURE_BYTES, 0])
        );
        assert_eq!(pair(None, None, Some(4)).payload_lens(), Some([0, 0, 12]));
        let bad = [
            // No picture, an empty side, an amplification outside the
            // range, and three pictures above the pair limit.
            pair(None, None, None),
            pair(Some((0, 2)), Some((4, 2)), None),
            pair(None, None, Some(0)),
            pair(None, None, Some(crate::compare::MAX_DIFFERENCE_GAIN + 1)),
            pair(Some(big), Some(big), Some(1)),
            // A side with a picture and a refusal, a difference with a
            // refusal, and a refusal with no picture at all.
            PairHeader {
                refused: [Some(refusal()), None],
                ..pair(Some((4, 2)), Some((4, 2)), None)
            },
            PairHeader {
                refused: [None, Some(refusal())],
                ..pair(None, None, Some(4))
            },
            PairHeader {
                refused: [Some(refusal()), None],
                ..pair(None, None, None)
            },
            // A changed file ends the whole request: it is no refusal of one
            // side. Only playback has no timing.
            PairHeader {
                refused: [
                    None,
                    Some(crate::compare::SideRefusal {
                        code: PictureFailure::SourceChanged,
                        ..refusal()
                    }),
                ],
                ..pair(Some((4, 2)), None, None)
            },
            PairHeader {
                refused: [
                    None,
                    Some(crate::compare::SideRefusal {
                        code: PictureFailure::NoTiming,
                        ..refusal()
                    }),
                ],
                ..pair(Some((4, 2)), None, None)
            },
        ];
        for header in bad {
            assert_eq!(header.payload_lens(), None, "{header:?}");
            let mut written = Vec::new();
            assert!(matches!(
                write_compare_pictures(&mut written, 1, header.clone(), &[0; 12]),
                Err(ProtocolError::InvalidPicture { .. })
            ));
            assert_eq!(written, [] as [u8; 0]);
            let envelope = Envelope::new(1, Event::ComparePictures { pictures: header });
            let mut bytes = Vec::new();
            assert!(write_message(&mut bytes, &envelope).is_ok());
            assert!(matches!(
                read_event(&mut bytes.as_slice()),
                Err(ProtocolError::InvalidPicture { bytes: 0, .. })
            ));
        }
        // The pixels must have exactly the promised length.
        let mut written = Vec::new();
        assert!(matches!(
            write_compare_pictures(&mut written, 1, pair(Some((4, 2)), None, None), &[0; 23]),
            Err(ProtocolError::InvalidPicture { bytes: 23, .. })
        ));
        assert_eq!(written, [] as [u8; 0]);
    }

    #[test]
    fn round_trips_through_partial_reads() {
        let bytes = framed(&hello());
        let mut reader = OneByte(&bytes);
        let got = read_message::<Command>(&mut reader);
        assert!(matches!(got, Ok(Some(ref envelope)) if *envelope == hello()));
        assert!(matches!(read_message::<Command>(&mut reader), Ok(None)));
    }

    #[test]
    fn truncation_is_not_a_clean_end() {
        let bytes = framed(&hello());
        for cut in [1, 3, 4, bytes.len() - 1] {
            let got = read_frame(&mut &bytes[..cut]);
            assert!(matches!(got, Err(ProtocolError::Truncated)), "cut at {cut}");
        }
    }

    #[test]
    fn bad_lengths_are_rejected_before_allocation() {
        for len in [0, MAX_MESSAGE_BYTES + 1, u32::MAX] {
            let got = read_frame(&mut len.to_le_bytes().as_slice());
            assert!(matches!(got, Err(ProtocolError::InvalidLength { len: l }) if l == len));
        }
    }

    #[test]
    fn version_is_checked_before_the_body() {
        let frame = br#"{"protocol_version":999,"request_id":1,"body":{"type":"from_the_future"}}"#;
        let got = decode::<Command>(frame);
        assert!(matches!(
            got,
            Err(ProtocolError::IncompatibleVersion { theirs: 999 })
        ));
    }

    #[test]
    fn unknown_messages_are_malformed() {
        let frame = format!(
            r#"{{"protocol_version":{PROTOCOL_VERSION},"request_id":1,"body":{{"type":"transmogrify"}}}}"#
        );
        assert!(matches!(
            decode::<Command>(frame.as_bytes()),
            Err(ProtocolError::Malformed(_))
        ));
        assert!(matches!(
            decode::<Command>(b"not json"),
            Err(ProtocolError::Malformed(_))
        ));
    }

    /// The facts of a probe, without the canonical path.
    fn probed(fingerprint: SourceFingerprint) -> SourceFacts {
        use crate::job::{ChromaLayout, Omissions, Rational, SourceReader};

        SourceFacts {
            reader: SourceReader::Y4m,
            fingerprint,
            video_stream: 0,
            video_tracks: Vec::new(),
            omissions: Omissions::default(),
            width: 2,
            height: 2,
            frame_rate: Rational { num: 1, den: 1 },
            pixel_aspect: None,
            bit_depth: 8,
            chroma: ChromaLayout::Monochrome,
            color: crate::job::SourceColor::default(),
            frame_count: None,
            disclosures: Vec::new(),
            file: None,
        }
    }

    /// One message of each kind that carries a canonical path, without the
    /// path.
    fn messages_with_canonical_paths() -> [Event; 11] {
        use crate::analysis::{Framing, ScanOutcome};
        use crate::compare::Clock;
        use crate::job::FailureCode;

        let fingerprint = SourceFingerprint {
            len: 4,
            modified: None,
        };
        let summary = DocumentSummary {
            fingerprint,
            digest: None,
            framing: Framing::Ivf,
            ivf_header: None,
            elements: 0,
            packets: 0,
            obus: 0,
            unparsed: 0,
            obu_types: Vec::new(),
            layers: Vec::new(),
            outcome: ScanOutcome::Scanning,
        };
        let facts = SideFacts {
            y4m_header_proof: None,
            file: None,
            fingerprint,
            digest: None,
            outputs: None,
            domain: None,
            clock: Clock::Absent,
            operating_points: Vec::new(),
        };
        let failure = Failure {
            code: FailureCode::SourceChanged,
            message: "m".into(),
        };
        [
            Event::CompareDescribed {
                codec_revision: "r".into(),
                facts: Box::new(facts),
            },
            Event::CompareFailed {
                code: AnalysisFailure::SourceChanged,
                message: "m".into(),
                file: None,
            },
            Event::CompareScanned {
                end: ScanEnd::Cancelled,
                files: [None, None],
            },
            Event::CompareMeasured {
                measured: 0,
                end: MetricEnd::Complete,
                files: [None, None],
                vmaf_runtime: None,
            },
            Event::PictureUnavailable {
                generation: 1,
                code: PictureFailure::SourceChanged,
                message: "m".into(),
                file: None,
                side: None,
            },
            Event::Failed {
                failure,
                file: None,
            },
            Event::Probed {
                facts: Box::new(probed(fingerprint)),
            },
            Event::AnalysisOpenProgress {
                document: 1,
                summary: Box::new(summary.clone()),
                file: None,
            },
            Event::AnalysisOpened {
                document: 1,
                summary: Box::new(summary),
                file: None,
            },
            Event::AnalysisFailed {
                document: 1,
                code: AnalysisFailure::SourceChanged,
                message: "m".into(),
                file: None,
            },
            Event::AnalysisChanged {
                document: 1,
                found: SourceFingerprint {
                    len: 1,
                    modified: None,
                },
                file: None,
            },
        ]
    }

    /// Item of #387: the messages of an engine that does not report the
    /// canonical paths still parse. The paths are then unknown.
    #[test]
    fn messages_without_canonical_paths_parse() -> Result<(), serde_json::Error> {
        let events = messages_with_canonical_paths();
        let file = WirePath::Utf8("/media/a.ivf".into());
        for event in events {
            // Without a path, the message is the message of an older engine.
            let old = serde_json::to_value(&event)?;
            assert!(
                old.as_object()
                    .is_some_and(|fields| !fields.contains_key("file")
                        && !fields.contains_key("files")
                        && fields
                            .get("facts")
                            .is_none_or(|facts| facts.get("file").is_none())),
                "{old}"
            );
            assert_eq!(serde_json::from_value::<Event>(old)?, event);
            // A path that the engine reports comes through.
            let mut reported = event;
            match &mut reported {
                Event::CompareDescribed { facts, .. } => facts.file = Some(file.clone()),
                Event::Probed { facts } => facts.file = Some(file.clone()),
                Event::CompareScanned { files, .. } | Event::CompareMeasured { files, .. } => {
                    files[1] = Some(file.clone());
                }
                Event::PictureUnavailable {
                    file: path, side, ..
                } => {
                    *path = Some(file.clone());
                    *side = Some(Side::B);
                }
                Event::CompareFailed { file: path, .. }
                | Event::Failed { file: path, .. }
                | Event::AnalysisOpenProgress { file: path, .. }
                | Event::AnalysisOpened { file: path, .. }
                | Event::AnalysisFailed { file: path, .. }
                | Event::AnalysisChanged { file: path, .. } => *path = Some(file.clone()),
                _ => unreachable!(),
            }
            let json = serde_json::to_string(&reported)?;
            assert_eq!(serde_json::from_str::<Event>(&json)?, reported);
        }
        let old = r#"{"type":"compare_failed","code":"source_changed","message":"m"}"#;
        assert_eq!(
            serde_json::from_str::<Event>(old)?,
            Event::CompareFailed {
                code: AnalysisFailure::SourceChanged,
                message: "m".into(),
                file: None,
            }
        );
        Ok(())
    }
}
