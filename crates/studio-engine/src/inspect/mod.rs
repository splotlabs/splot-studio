// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The inspect process: read-only analysis [`document`]s of local AV2 IVF
//! and Annex B files, over the same framed protocol as the worker.
//!
//! The reader accepts commands and processes cancellation without opening files.
//! The work thread serves an ordered, bounded command queue. It advances active
//! progressive scans in round-robin order between commands. A scan keeps the
//! facts it has found if the reader requests cancellation.
//!
//! A report export announces its temporary file and waits until the reader
//! receives `TempRecorded` for it or the input ends.
//!
//! The [`Ledger`] serializes cancellation and terminal replies. Both threads
//! write complete replies under one lock. One additional thread can collect
//! document evidence while the work thread serves foreground queries.

mod batch;
pub(crate) mod blocks;
mod buffer;
pub(crate) mod compare;
pub mod document;
pub(crate) mod extraction;
mod headers;
mod identity;
pub(crate) mod layers;
mod metrics;
pub(crate) use metrics::replay as replay_scan;
mod references;
pub(crate) mod report;
mod statistics;
mod syntax;
mod trace;
pub(crate) mod validation;

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use studio_domain::analysis::{
    AnalysisFailure, ExpectedFile, LocateTarget, RowFilter, ScanOutcome, SourceDigest,
};
use studio_domain::blocks::{BlockEvidence, BlockEvidenceKind, BlockQuery};
use studio_domain::buffer::BufferKey;
use studio_domain::compare::DescribeInput;
use studio_domain::identity::IdentityKind;
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{
    AnalysisEvidenceIdentity, Command, Envelope, ErrorCode, Event, ProtocolError, decode,
    read_command_lists, read_frame, write_inspect_event, write_message,
};
use studio_domain::references::{ReferenceEvidence, ReferenceQuery};
use studio_domain::stages::StageRequest;
use studio_domain::syntax::SYNTAX_SCHEMA;
use studio_domain::timeline::{TimelineTarget, TimelineView};
use studio_domain::trace::TraceAssociation;
use studio_domain::trace::pair::{PairQuery, PairRequest};
use studio_domain::trace::query::TraceQuery;
use studio_domain::validation::{VALIDATION_SCHEMA, ValidationEvidence, ValidationSettings};

use self::document::{Document, OpeningDocument, Refusal};
use crate::job::{JOB_STACK_BYTES, Stop};
use crate::worker::{SessionError, request_id_of};
use crate::{build_identity, capabilities};
use crate::{output, source};

/// Analysis requests waiting for the work thread.
pub const REQUEST_BACKLOG: usize = 64;

/// Serves the inspect protocol on `input` and `output` until the input ends.
/// Every frame gets a terminal reply with its `request_id`.
/// Progressive opens, batch validation and report export can also report progress.
///
/// # Errors
/// [`SessionError::Read`] on an unrecoverable input frame or failure,
/// [`SessionError::Write`] when the output fails.
pub fn run(input: &mut impl Read, output: impl Write + Send) -> Result<(), SessionError> {
    run_session(input, &Shared::new(output))
}

fn run_session<W: Write + Send>(
    input: &mut impl Read,
    shared: &Shared<W>,
) -> Result<(), SessionError> {
    let (requests, queue) = mpsc::sync_channel(REQUEST_BACKLOG);
    thread::scope(|scope| {
        let replies = requests.clone();
        let work = thread::Builder::new()
            .name("studio-inspect".to_owned())
            .stack_size(JOB_STACK_BYTES)
            .spawn_scoped(scope, move || {
                crate::job::run_or_exit(|| {
                    thread::scope(|scope| work(&queue, &replies, shared, scope));
                });
            });
        let read = match work {
            Ok(work) => {
                let read = serve(input, &requests, shared);
                shared.stopped.store(true, Ordering::SeqCst);
                // A source reader sees the flag of its request only.
                for (_, flag) in &shared.ledger().pending {
                    flag.store(true, Ordering::SeqCst);
                }
                // The flag is set before that lock, so a report that waits
                // for its record cannot miss this.
                shared.recorded.notify_all();
                // The validation producer may still send a result through the queue.
                let _ = requests.send((0, 0, Request::ReaderStopped));
                // The work body returns on this request. A panic ends the process.
                let _ = work.join();
                read
            }
            Err(error) => Err(ProtocolError::Io(error)),
        };
        let written = match shared.out().error.take() {
            Some(error) => Err(error),
            None => Ok(()),
        };
        read.map_err(SessionError::Read)
            .and(written.map_err(SessionError::Write))
    })
}

/// One request for the work thread.
#[derive(Debug)]
enum Request {
    Benchmark(Box<studio_domain::benchmark::ReadBenchmark>),
    Open {
        source: WirePath,
        expected: Option<ExpectedFile>,
        progressive: bool,
    },
    Evidence(EvidenceRequest),
    EvidenceDone(EvidenceResult),
    ReaderStopped,
    Inspect(Query),
    Batch(batch::Request),
    Compare(DescribeInput),
    Headers(Box<studio_domain::compare::headers::HeaderQuery>),
    Reduction(Box<studio_domain::reduction::ReductionRequest>),
    Metrics(metrics::Request),
    Trace(Box<TraceAssociation>),
    TraceRead(TraceQuery),
    TracePair(Box<PairRequest>),
    TracePairRead(PairQuery),
    Release,
    Close,
    ClearCache,
}

/// Reads the selected document on the work thread.
#[derive(Debug, Clone, Copy)]
enum Query {
    Buffer {
        pass: u64,
        first: u32,
    },
    Hits {
        job: u64,
        first: u64,
        count: u32,
    },
    Page {
        filter: RowFilter,
        first: u64,
        count: u32,
    },
    Locate {
        filter: RowFilter,
        target: LocateTarget,
    },
    Bytes {
        offset: u64,
        len: u32,
    },
    Syntax {
        element: u64,
    },
    SyntaxPage {
        trace: u64,
        first: u64,
        count: u32,
    },
    Findings {
        validation: u64,
        first: u64,
        count: u32,
    },
    Timeline {
        scan: u64,
        query: TimelineQuery,
    },
    LayerPage {
        inspection: u64,
        first: u64,
        count: u32,
    },
    IdentityPage {
        scan: u64,
        first: u64,
        count: u32,
        kind: IdentityKind,
    },
}

#[derive(Debug, Clone, Copy)]
enum TimelineQuery {
    Range {
        view: TimelineView,
        first: u64,
        limit: u64,
        buckets: u32,
    },
    Locate(TimelineTarget),
}

/// A queued request: its `request_id`, its document and what it asks.
type Queued = (u64, u64, Request);
type ValidationResult = Result<(ValidationEvidence, SourceDigest), Refusal>;

#[derive(Debug)]
enum EvidenceRequest {
    Buffer(Box<BufferKey>),
    Statistics {
        query: Box<studio_domain::statistics::StatisticsQuery>,
        resume: Option<u64>,
    },
    References(ReferenceQuery),
    Extraction(ReferenceQuery),
    Blocks(BlockQuery),
    Stage(Box<StageRequest>),
    Validate(ValidationSettings),
    Identity {
        grain: GrainPolicy,
        selection: LayerDecodeSelection,
    },
    Layers {
        element: u64,
        selection: LayerDecodeSelection,
    },
}

impl EvidenceRequest {
    fn pending(&self, document: u64, id: u64) -> Pending {
        match self {
            Self::Buffer(_) => Pending::Buffer { document, pass: id },
            Self::Statistics { .. } => Pending::Statistics { document, job: id },
            Self::Validate(_) => Pending::Validation {
                document,
                validation: id,
            },
            Self::Identity { .. } => Pending::Identity { document, scan: id },
            Self::Blocks(_) | Self::Stage(_) => Pending::Blocks {
                document,
                blocks: id,
            },
            Self::References(_) | Self::Extraction(_) => Pending::References {
                document,
                reference: id,
            },
            Self::Layers { .. } => Pending::Layers {
                document,
                inspection: id,
            },
        }
    }

    fn prepare(self, doc: &mut Document, id: u64) -> Result<EvidenceTask, Refusal> {
        Ok(match self {
            Self::Buffer(key) => {
                EvidenceTask::Buffer(Box::new(buffer::Task::prepare(doc, key, id)?))
            }
            Self::Statistics { query, resume } => {
                EvidenceTask::Statistics(statistics::prepare(doc, query, resume)?)
            }
            Self::Validate(settings) => {
                if settings.buffer {
                    return Err(Refusal::new(
                        AnalysisFailure::InvalidRequest,
                        "Use the buffer analysis command for an open document.",
                    ));
                }
                EvidenceTask::Validate(doc.prepare_validation(id)?, settings)
            }
            Self::Layers { element, selection } => {
                let (file, query) = doc.prepare_layers(id, element, selection)?;
                EvidenceTask::Layers(file, query)
            }
            Self::Blocks(query) => {
                if matches!(query.kind, BlockEvidenceKind::Explain(..)) {
                    return Err(Refusal::new(
                        AnalysisFailure::InvalidRequest,
                        "Request sample operands with a stage request for the current source and codec.",
                    ));
                }
                EvidenceTask::blocks(doc, query, None)?
            }
            Self::Stage(request) => {
                let capture = &request.capture;
                if capture.codec_revision != env!("SPLOT_CODEC_REVISION")
                    || doc.summary().digest.as_deref() != Some(&capture.digest)
                {
                    return Err(Refusal::new(
                        AnalysisFailure::InvalidRequest,
                        "Select the current source and codec for stage capture.",
                    ));
                }
                let query = request.query().ok_or_else(|| {
                    Refusal::new(
                        AnalysisFailure::InvalidRequest,
                        "Select a valid region inside the native plane.",
                    )
                })?;
                EvidenceTask::blocks(doc, query, Some(request))?
            }
            Self::Extraction(query) => {
                let (file, limit) = doc.prepare_replay(query.coded_offset)?;
                let digest = doc
                    .summary()
                    .digest
                    .clone()
                    .filter(|_| limit == doc.summary().fingerprint.len)
                    .ok_or_else(|| {
                        Refusal::new(
                            AnalysisFailure::Unsupported,
                            "Preview requires a complete source hash.",
                        )
                    })?;
                EvidenceTask::Extraction {
                    file,
                    query,
                    digest,
                }
            }
            Self::References(query) => {
                let (file, limit) = doc.prepare_replay(query.coded_offset)?;
                EvidenceTask::References {
                    file,
                    query,
                    limit,
                    partial: limit < doc.summary().fingerprint.len,
                }
            }
            Self::Identity { grain, selection } => {
                let file = doc.open_evidence_source()?;
                let index = doc.begin_identity(id, grain, selection)?;
                let digest = doc.summary().digest.clone();
                EvidenceTask::Identity {
                    file,
                    index,
                    digest,
                }
            }
        })
    }
}

enum EvidenceTask {
    Buffer(Box<buffer::Task>),
    Statistics(Box<statistics::Task>),
    Validate(File, ValidationSettings),
    Layers(File, layers::Query),
    Extraction {
        file: File,
        query: ReferenceQuery,
        digest: Box<SourceDigest>,
    },
    References {
        file: File,
        query: ReferenceQuery,
        limit: u64,
        partial: bool,
    },
    Blocks {
        file: File,
        start: u64,
        query: BlockQuery,
        stage: Option<Box<StageRequest>>,
        limit: u64,
        partial: bool,
    },
    Identity {
        file: File,
        index: identity::IdentityIndex,
        digest: Option<Box<SourceDigest>>,
    },
}

impl EvidenceTask {
    fn blocks(
        doc: &Document,
        query: BlockQuery,
        stage: Option<Box<StageRequest>>,
    ) -> Result<Self, Refusal> {
        if !query.is_valid() {
            return Err(Refusal::new(
                AnalysisFailure::InvalidRequest,
                "Use a valid region and positive budgets within the block capture limits.",
            ));
        }
        let (file, limit) = doc.prepare_replay(query.coded_offset)?;
        Ok(Self::Blocks {
            file,
            start: doc.start_before(query.coded_offset),
            query,
            stage,
            limit,
            partial: limit < doc.summary().fingerprint.len,
        })
    }

    fn run(self, cancellation: Cancellation, progress: impl FnMut(Event)) -> EvidenceResult {
        let cancelled = &|| cancellation.is_set();
        match self {
            Self::Buffer(task) => EvidenceResult::Buffer(task.run(cancelled).map(Box::new)),
            Self::Statistics(task) => EvidenceResult::Statistics(task.run(&cancellation, progress)),
            Self::Validate(mut file, settings) => EvidenceResult::Validation(Box::new(
                validation::validate(&mut file, &settings, cancelled),
            )),
            Self::Layers(file, query) => {
                EvidenceResult::Layers(Box::new(layers::inspect(file, query, cancelled)))
            }
            Self::Blocks {
                file,
                start,
                query,
                stage,
                limit,
                partial,
            } => EvidenceResult::Blocks(
                match stage {
                    Some(request) => {
                        blocks::replay_stage(file, start, partial, &request, cancellation)
                    }
                    None => blocks::replay(file, start, limit, partial, query, cancellation),
                }
                .map(Box::new),
            ),
            Self::Extraction {
                file,
                query,
                digest,
            } => EvidenceResult::Extraction(extraction::preview(file, query, *digest, cancelled)),
            Self::References {
                file,
                query,
                limit,
                partial,
            } => EvidenceResult::References(
                references::replay(file, limit, partial, query, cancelled).map(Box::new),
            ),
            Self::Identity {
                mut file,
                index,
                digest,
            } => EvidenceResult::Identity(index.scan(&mut file, digest.as_deref(), cancelled)),
        }
    }
}

#[derive(Debug)]
enum EvidenceResult {
    Buffer(Result<Box<buffer::Index>, Refusal>),
    Statistics(statistics::Outcome),
    Validation(Box<ValidationResult>),
    Identity(Result<(), Refusal>),
    Layers(Box<Result<layers::Report, Refusal>>),
    Extraction(Result<Box<studio_domain::extraction::ExtractionPlan>, Refusal>),
    References(Result<Box<ReferenceEvidence>, Refusal>),
    Blocks(Result<Box<BlockEvidence>, Refusal>),
    Aborted(Pending),
}

enum EvidenceIndex {
    Buffer(Box<buffer::Index>),
    Statistics(statistics::Index),
}

impl EvidenceResult {
    fn finish(
        self,
        doc: &mut Document,
        document: u64,
        id: u64,
    ) -> Result<(Event, Option<EvidenceIndex>), Refusal> {
        let event = match self {
            Self::Buffer(result) => {
                doc.verify_replay()?;
                let index = result?;
                let answer = index.answer(doc, 0)?;
                return Ok((answer, Some(EvidenceIndex::Buffer(index))));
            }
            Self::Statistics(outcome) => {
                let (event, index) = outcome.finish(doc, id)?;
                return Ok((event, Some(EvidenceIndex::Statistics(index))));
            }
            Self::Validation(result) => {
                let (summary, total) = doc.complete_validation(id, *result)?;
                Ok(Event::AnalysisValidated {
                    document,
                    summary: Box::new(summary),
                    total,
                })
            }
            Self::Layers(result) => {
                let (evidence, total) = doc.complete_layers(id, *result)?;
                Ok(Event::AnalysisLayersReady {
                    document,
                    evidence: Box::new(evidence),
                    total,
                })
            }
            Self::Identity(result) => {
                let summary = doc.complete_identity(id, result)?;
                Ok(Event::AnalysisIdentityScanned {
                    document,
                    summary: Box::new(summary),
                })
            }
            Self::Blocks(result) => {
                doc.verify_replay()?;
                Ok(Event::AnalysisBlocksReady {
                    document,
                    evidence: result?,
                })
            }
            Self::Extraction(result) => {
                doc.verify_replay()?;
                Ok(Event::AnalysisExtractionReady {
                    document,
                    plan: result?,
                })
            }
            Self::References(result) => {
                doc.verify_replay()?;
                Ok(Event::AnalysisReferencesReady {
                    document,
                    evidence: result?,
                })
            }
            Self::Aborted(operation) => {
                if matches!(operation, Pending::Identity { .. }) {
                    doc.drop_identity(id);
                }
                Err(Refusal::new(
                    AnalysisFailure::Io,
                    "The evidence thread stopped.",
                ))
            }
        }?;
        Ok((event, None))
    }
}

struct Shared<W> {
    out: Mutex<Out<W>>,
    ledger: Mutex<Ledger>,
    /// Signals a change of [`Ledger::record`].
    recorded: Condvar,
    /// The input ended or the output failed. Cancel all pending operations.
    stopped: Arc<AtomicBool>,
    foreground: Arc<Foreground>,
    #[cfg(test)]
    reference_read_gate: Option<cancellation_tests::ReferenceReadGate>,
}

struct Out<W> {
    writer: W,
    /// The output failed; everything after is discarded.
    error: Option<ProtocolError>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    Open(u64),
    BatchValidation(u64),
    Metrics(u64),
    Reduction(u64),
    CompareScan(u64),
    Headers(u64),
    Buffer { document: u64, pass: u64 },
    Statistics { document: u64, job: u64 },
    Validation { document: u64, validation: u64 },
    Identity { document: u64, scan: u64 },
    Layers { document: u64, inspection: u64 },
    References { document: u64, reference: u64 },
    Blocks { document: u64, blocks: u64 },
}

impl Pending {
    fn is_statistics(self) -> bool {
        matches!(self, Self::Statistics { .. })
    }

    fn belongs_to(self, member: u64) -> bool {
        match self {
            Self::Buffer { document, .. }
            | Self::Statistics { document, .. }
            | Self::Validation { document, .. }
            | Self::Identity { document, .. }
            | Self::Layers { document, .. }
            | Self::References { document, .. }
            | Self::Blocks { document, .. } => document == member,
            _ => false,
        }
    }
}

/// Long operations that the reader can cancel.
#[derive(Debug, Default)]
struct Ledger {
    /// The newest document id an open was queued for.
    newest: u64,
    newest_statistics: Option<u64>,
    /// At most the queued requests and active scans and evidence pass.
    pending: Vec<(Pending, Arc<AtomicBool>)>,
    /// The temporary report file that the work thread announced and the
    /// answer to it.
    record: Option<Record>,
}

#[derive(Debug)]
enum Record {
    /// The request ID and the file, until [`Command::TempRecorded`].
    Waiting(u64, WirePath),
    /// Why the app refused the file, if it did.
    Answered(Option<String>),
}

impl Ledger {
    fn admits(&self, document: u64) -> bool {
        document > self.newest
    }

    fn queue_open(&mut self, document: u64) {
        self.newest = document;
        self.queue(Pending::Open(document));
    }

    fn contains(&self, request: Pending) -> bool {
        self.pending.iter().any(|(pending, _)| *pending == request)
    }

    fn queue(&mut self, request: Pending) {
        self.pending.push((request, Arc::default()));
    }

    fn flag(&self, request: Pending) -> Option<&Arc<AtomicBool>> {
        self.pending
            .iter()
            .find_map(|(id, flag)| (*id == request).then_some(flag))
    }

    fn cancel(&self, request: Pending) -> bool {
        if let Some(flag) = self.flag(request) {
            flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    fn is_cancelled(&self, request: Pending) -> bool {
        self.flag(request)
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
    }

    fn settle(&mut self, request: Pending) {
        self.pending.retain(|(id, _)| *id != request);
    }
}

/// Says whether an evidence read other than statistics is under way.
#[derive(Default)]
struct Foreground {
    busy: Mutex<bool>,
    changed: Condvar,
}

impl Foreground {
    fn busy(&self) -> MutexGuard<'_, bool> {
        self.busy.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, busy: bool) {
        *self.busy() = busy;
        self.changed.notify_all();
    }

    /// Lets a paused read see that it was cancelled.
    fn wake(&self) {
        // The lock makes sure that the read does not miss the signal.
        drop(self.busy());
        self.changed.notify_all();
    }
}

#[derive(Clone, Default)]
pub(crate) struct Cancellation {
    stopped: Arc<AtomicBool>,
    requested: Arc<AtomicBool>,
    /// Never busy for a read that does not give way.
    foreground: Arc<Foreground>,
}

impl Cancellation {
    pub(crate) fn for_export(requested: Arc<AtomicBool>) -> Self {
        Self {
            requested,
            ..Self::default()
        }
    }

    /// Pauses a statistics read while other evidence is read, and keeps the
    /// state of its decoder.
    fn give_way(&self) {
        let mut busy = self.foreground.busy();
        while *busy && !self.is_set() {
            busy = self
                .foreground
                .changed
                .wait(busy)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn is_set(&self) -> bool {
        self.stopped.load(Ordering::SeqCst) || self.requested.load(Ordering::SeqCst)
    }
}

impl<W: Write> Shared<W> {
    fn new(writer: W) -> Self {
        Self {
            out: Mutex::new(Out {
                writer,
                error: None,
            }),
            ledger: Mutex::new(Ledger::default()),
            recorded: Condvar::new(),
            stopped: Arc::default(),
            foreground: Arc::default(),
            #[cfg(test)]
            reference_read_gate: None,
        }
    }

    fn out(&self) -> MutexGuard<'_, Out<W>> {
        self.out.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, request_id: u64, event: Event) {
        let mut out = self.out();
        if out.error.is_some() {
            return;
        }
        let mut written = write_inspect_event(&mut out.writer, &Envelope::new(request_id, event));
        if matches!(written, Err(ProtocolError::InvalidLength { .. })) {
            // An oversized reply has written no bytes. Keep the stream usable.
            let reply = refusal(
                ErrorCode::PayloadLimit,
                "The reply exceeds the message limit.",
            );
            written = write_message(&mut out.writer, &Envelope::new(request_id, reply));
        }
        if let Err(error) = written {
            out.error = Some(error);
            // Nobody can hear an open finish any more.
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Sends `event`, which announces the temporary report file `partial`,
    /// and waits until the app has recorded it.
    fn announce(&self, request_id: u64, event: Event, partial: &Path) -> Result<(), Stop> {
        // Set before the send, so the answer cannot come first.
        self.ledger().record = Some(Record::Waiting(request_id, WirePath::from_path(partial)));
        self.send(request_id, event);
        let mut ledger = self.ledger();
        loop {
            if self.stopped() {
                ledger.record = None;
                return Err(Stop::Cancelled);
            }
            match ledger.record.take() {
                Some(Record::Answered(None)) => return Ok(()),
                Some(Record::Answered(Some(reason))) => return Err(output::output(reason)),
                waiting => ledger.record = waiting,
            }
            ledger = self
                .recorded
                .wait(ledger)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Ends the wait of [`Self::announce`] when `partial` is its file;
    /// refuses the answer otherwise.
    fn recorded(&self, request_id: u64, partial: &WirePath, failure: Option<String>) {
        let mut ledger = self.ledger();
        if matches!(&ledger.record, Some(Record::Waiting(id, file)) if *id == request_id && file == partial)
        {
            ledger.record = Some(Record::Answered(failure));
            drop(ledger);
            self.recorded.notify_all();
            return;
        }
        drop(ledger);
        self.send(
            request_id,
            refusal(
                ErrorCode::WrongState,
                "No report waits for the record of this temporary file.",
            ),
        );
    }

    fn reduction(&self, id: u64, request: &studio_domain::reduction::ReductionRequest) -> Event {
        let op = Pending::Reduction(id);
        let stop = self.ledger().flag(op).cloned().unwrap_or_default();
        let result = crate::export::reduction::preview(request, &stop, &|| self.stopped());
        let mut ledger = self.ledger();
        let cancelled = ledger.is_cancelled(op);
        ledger.settle(op);
        if cancelled {
            Event::Cancelled
        } else {
            match result {
                Ok(preview) => Event::ReductionReady { preview },
                Err(crate::job::Stop::Failed(failure)) => Event::Failed {
                    failure,
                    file: None,
                },
                Err(crate::job::Stop::Cancelled) => Event::Cancelled,
            }
        }
    }

    fn cancelled(&self, request: Pending) -> bool {
        self.stopped() || self.ledger().is_cancelled(request)
    }

    fn cancel(&self, id: u64, request: Pending) {
        let ledger = self.ledger();
        let reply = if ledger.cancel(request) {
            Event::CancelRequested
        } else {
            refusal(ErrorCode::WrongState, "The operation is no longer pending.")
        };
        self.foreground.wake();
        // Serialize the acknowledgement with the terminal response.
        self.send(id, reply);
        drop(ledger);
    }
}

/// The failure of a request on `document`. `file` is the canonical path
/// of the file that an open read, as [`source::resolve`] gives it, and
/// `None` for every other request. Another file than the expected file is
/// also at that path.
fn failed(document: u64, refusal: Refusal, file: Option<WirePath>) -> Event {
    match refusal.found {
        Some(found) => Event::AnalysisChanged {
            document,
            found,
            file,
        },
        None => Event::AnalysisFailed {
            document,
            code: refusal.code,
            message: refusal.message,
            file,
        },
    }
}

/// The refusal of an open whose path names another file at its end. `now`
/// is the key of the file at the path then. That file is not the file that
/// the open read, so the answer is [`Event::AnalysisChanged`] with it: it is
/// no change of the bytes of a file. The fingerprint is read through `now`,
/// not through the path, so both describe one file even if the path moves
/// again. A path that names no file is a change.
fn retargeted(now: Option<&WirePath>) -> Refusal {
    let mut refusal = Refusal::new(AnalysisFailure::SourceChanged, source::RETARGETED);
    refusal.found = now
        .and_then(|key| key.to_path_buf().ok())
        .and_then(|path| std::fs::metadata(path).ok())
        .filter(std::fs::Metadata::is_file)
        .map(|metadata| SourceFingerprint::of(&metadata));
    refusal
}

fn refusal(code: ErrorCode, message: impl Into<String>) -> Event {
    Event::Error {
        code,
        message: message.into(),
    }
}

fn serve<W: Write>(
    input: &mut impl Read,
    requests: &SyncSender<Queued>,
    shared: &Shared<W>,
) -> Result<(), ProtocolError> {
    loop {
        let Some(frame) = read_frame(input)? else {
            return Ok(());
        };
        let envelope = match decode::<Command>(&frame) {
            Ok(mut envelope) => {
                read_command_lists(input, &mut envelope.body)?;
                envelope
            }
            Err(error) => {
                let code = match error {
                    ProtocolError::IncompatibleVersion { .. } => ErrorCode::IncompatibleVersion,
                    _ => ErrorCode::Malformed,
                };
                shared.send(request_id_of(&frame), refusal(code, error.to_string()));
                continue;
            }
        };
        match envelope.body {
            Command::TempRecorded { partial, failure } => {
                shared.recorded(envelope.request_id, &partial, failure);
            }
            command => route(shared, requests, envelope.request_id, command),
        }
    }
}

fn cancellation_target(command: &Command) -> Option<Pending> {
    Some(match *command {
        Command::AnalysisCancel { document } => Pending::Open(document),
        Command::AnalysisCancelValidation {
            document,
            validation,
        } => Pending::Validation {
            document,
            validation,
        },
        Command::AnalysisCancelBuffer { document, pass } => Pending::Buffer { document, pass },
        Command::AnalysisCancelLayers {
            document,
            inspection,
        } => Pending::Layers {
            document,
            inspection,
        },
        Command::AnalysisCancelIdentity { document, scan } => Pending::Identity { document, scan },
        Command::AnalysisCancelReferences {
            document,
            reference,
        } => Pending::References {
            document,
            reference,
        },
        Command::AnalysisCancelBlocks { document, blocks } => Pending::Blocks { document, blocks },
        Command::BatchCancel { validation } => Pending::BatchValidation(validation),
        Command::CompareMeasureCancel { measurement } => Pending::Metrics(measurement),
        Command::StatisticsCancel { document, job } => Pending::Statistics { document, job },
        Command::CompareHeadersCancel { comparison } => Pending::Headers(comparison),
        Command::CancelReduction { search } => Pending::Reduction(search),
        Command::CompareScanCancel { scan } => Pending::CompareScan(scan),
        _ => return None,
    })
}

fn route<W: Write>(shared: &Shared<W>, requests: &SyncSender<Queued>, id: u64, command: Command) {
    if let Some(operation) = cancellation_target(&command) {
        shared.cancel(id, operation);
        return;
    }
    let evidence = |document, request| queue_evidence(shared, requests, id, document, request);
    match command {
        Command::Hello { .. } => shared.send(id, analysis_hello()),
        Command::AnalysisClearCache => {
            if requests.try_send((id, 0, Request::ClearCache)).is_err() {
                shared.send(
                    id,
                    refusal(ErrorCode::Busy, "The inspection queue is full."),
                );
            }
        }
        Command::AnalysisRelease { document } => {
            if requests.try_send((id, document, Request::Release)).is_err() {
                busy(shared, id, document);
            }
        }
        Command::AnalysisClose { document } => {
            let ledger = shared.ledger();
            if requests.try_send((id, document, Request::Close)).is_ok() {
                // Let the active read yield before the scheduler handles the close.
                ledger.cancel(Pending::Open(document));
            } else {
                drop(ledger);
                busy(shared, id, document);
            }
        }
        Command::AnalysisOpen {
            document,
            source,
            expected,
        } => queue_open(shared, requests, id, document, (source, expected), false),
        Command::AnalysisOpenProgressive {
            document,
            source,
            expected,
        } => queue_open(shared, requests, id, document, (source, expected), true),
        Command::AnalysisValidate { document, settings } => {
            evidence(document, EvidenceRequest::Validate(settings));
        }
        Command::AnalysisIdentityScan {
            document,
            grain,
            selection,
        } => {
            evidence(document, EvidenceRequest::Identity { grain, selection });
        }
        Command::AnalysisBuffer { key } => evidence(key.document, EvidenceRequest::Buffer(key)),
        Command::AnalysisLayers {
            document,
            element,
            selection,
        } => {
            evidence(document, EvidenceRequest::Layers { element, selection });
        }
        Command::AnalysisStage { request } => {
            evidence(request.capture.document, EvidenceRequest::Stage(request));
        }
        Command::AnalysisBlocks { document, query } => {
            evidence(document, EvidenceRequest::Blocks(query));
        }
        Command::AnalysisExtraction { document, query } => {
            evidence(document, EvidenceRequest::Extraction(query));
        }
        Command::AnalysisReferences { document, query } => {
            evidence(document, EvidenceRequest::References(query));
        }
        Command::CompareDescribe { input } => {
            if requests.try_send((id, 0, Request::Compare(input))).is_err() {
                shared.send(
                    id,
                    refusal(ErrorCode::Busy, "The inspection queue is full."),
                );
            }
        }
        Command::TraceAssociate { job } => queue_trace(shared, requests, id, Request::Trace(job)),
        Command::TracePair { pair } => queue_trace(shared, requests, id, Request::TracePair(pair)),
        Command::TracePairRead { query } => {
            queue_trace(shared, requests, id, Request::TracePairRead(query));
        }
        Command::TraceRead { query } => {
            queue_trace(shared, requests, id, Request::TraceRead(query));
        }
        command => queue_query(shared, requests, id, command),
    }
}

/// Queues a decision trace request, or says that the queue is full.
fn queue_trace<W: Write>(
    shared: &Shared<W>,
    requests: &SyncSender<Queued>,
    id: u64,
    request: Request,
) {
    if requests.try_send((id, 0, request)).is_err() {
        shared.send(
            id,
            refusal(ErrorCode::Busy, "The inspection queue is full."),
        );
    }
}

/// Reports VMAF runtime and verified local model availability.
#[must_use]
pub fn vmaf_capability() -> studio_domain::compare::metrics::VmafCapability {
    metrics::vmaf::capability()
}

fn analysis_hello() -> Event {
    Event::Hello {
        engine: build_identity(),
        capabilities: studio_domain::protocol::Capabilities {
            analysis_evidence: Some(AnalysisEvidenceIdentity {
                syntax_schema: SYNTAX_SCHEMA,
                validation_schema: VALIDATION_SCHEMA,
                codec_revision: env!("SPLOT_CODEC_REVISION").into(),
            }),
            ..capabilities()
        },
    }
}

fn queue_comparison<W: Write>(
    shared: &Shared<W>,
    requests: &SyncSender<Queued>,
    id: u64,
    request: Request,
    operation: Option<Pending>,
) {
    let busy = || refusal(ErrorCode::Busy, "The inspect request queue is full.");
    let queued = (id, 0, request);
    if let Some(operation) = operation {
        let mut ledger = shared.ledger();
        if ledger.contains(operation) {
            drop(ledger);
            shared.send(
                id,
                refusal(
                    ErrorCode::WrongState,
                    "This comparison operation is already pending.",
                ),
            );
        } else if requests.try_send(queued).is_ok() {
            ledger.queue(operation);
        } else {
            drop(ledger);
            shared.send(id, busy());
        }
    } else if requests.try_send(queued).is_err() {
        shared.send(id, busy());
    }
}

fn queue_query<W: Write>(
    shared: &Shared<W>,
    requests: &SyncSender<Queued>,
    id: u64,
    command: Command,
) {
    if let Command::Statistics { query, resume } = command {
        queue_evidence(
            shared,
            requests,
            id,
            query.key.document,
            EvidenceRequest::Statistics { query, resume },
        );
    } else if let Command::ReadBenchmark { job } = command {
        queue_comparison(shared, requests, id, Request::Benchmark(job), None);
    } else if let Command::PreviewReduction { request } = command {
        queue_comparison(
            shared,
            requests,
            id,
            Request::Reduction(request),
            Some(Pending::Reduction(id)),
        );
    } else if let Command::CompareHeaders { query } = command {
        queue_comparison(
            shared,
            requests,
            id,
            Request::Headers(query),
            Some(Pending::Headers(id)),
        );
    } else if let Some(request) = batch::Request::from_command(&command) {
        batch::queue(shared, requests, id, request);
    } else if let Some(request) = metrics::Request::from_command(&command) {
        metrics::queue(shared, requests, id, request);
    } else if let Some((document, request)) = queued_request(&command) {
        if requests.try_send((id, document, request)).is_err() {
            busy(shared, id, document);
        }
    } else {
        shared.send(
            id,
            refusal(
                ErrorCode::WrongState,
                "Use an analysis command with the inspect process.",
            ),
        );
    }
}

fn queued_request(command: &Command) -> Option<(u64, Request)> {
    Some(match *command {
        Command::AnalysisBufferPage {
            document,
            pass,
            first,
        } => (document, Request::Inspect(Query::Buffer { pass, first })),
        Command::StatisticsPage {
            document,
            job,
            first,
            count,
        } => (
            document,
            Request::Inspect(Query::Hits { job, first, count }),
        ),
        Command::AnalysisPage {
            document,
            filter,
            first,
            count,
        } => (
            document,
            Request::Inspect(Query::Page {
                filter,
                first,
                count,
            }),
        ),
        Command::AnalysisLocate {
            document,
            filter,
            target,
        } => (document, Request::Inspect(Query::Locate { filter, target })),
        Command::AnalysisBytes {
            document,
            offset,
            len,
        } => (document, Request::Inspect(Query::Bytes { offset, len })),
        Command::AnalysisSyntax { document, element } => {
            (document, Request::Inspect(Query::Syntax { element }))
        }
        Command::AnalysisSyntaxPage {
            document,
            trace,
            first,
            count,
        } => (
            document,
            Request::Inspect(Query::SyntaxPage {
                trace,
                first,
                count,
            }),
        ),
        Command::AnalysisFindings {
            document,
            validation,
            first,
            count,
        } => (
            document,
            Request::Inspect(Query::Findings {
                validation,
                first,
                count,
            }),
        ),
        Command::AnalysisLayerPage {
            document,
            inspection,
            first,
            count,
        } => (
            document,
            Request::Inspect(Query::LayerPage {
                inspection,
                first,
                count,
            }),
        ),
        Command::AnalysisIdentityPage {
            document,
            scan,
            first,
            count,
            kind,
        } => (
            document,
            Request::Inspect(Query::IdentityPage {
                scan,
                first,
                count,
                kind,
            }),
        ),
        _ => return queued_timeline_request(command),
    })
}

fn queued_timeline_request(command: &Command) -> Option<(u64, Request)> {
    let (document, scan, query) = match *command {
        Command::AnalysisTimeline {
            document,
            scan,
            view,
            first,
            limit,
            buckets,
        } => (
            document,
            scan,
            TimelineQuery::Range {
                view,
                first,
                limit,
                buckets,
            },
        ),
        Command::AnalysisTimelineLocate {
            document,
            scan,
            target,
        } => (document, scan, TimelineQuery::Locate(target)),
        _ => return None,
    };
    Some((document, Request::Inspect(Query::Timeline { scan, query })))
}

/// Queues an open, or refuses it: its id must be new, and the queue must
/// take it.
fn queue_open<W: Write>(
    shared: &Shared<W>,
    requests: &SyncSender<Queued>,
    id: u64,
    document: u64,
    (source, expected): (WirePath, Option<ExpectedFile>),
    progressive: bool,
) {
    // The ledger is held until the open is recorded, so the work thread
    // cannot answer it first.
    let mut ledger = shared.ledger();
    if !ledger.admits(document) {
        let message = format!(
            "document ids must increase; {document} is not above {}",
            ledger.newest
        );
        drop(ledger);
        shared.send(
            id,
            failed(
                document,
                Refusal::new(AnalysisFailure::InvalidRequest, message),
                None,
            ),
        );
        return;
    }
    if requests
        .try_send((
            id,
            document,
            Request::Open {
                source,
                expected,
                progressive,
            },
        ))
        .is_ok()
    {
        ledger.queue_open(document);
    } else {
        drop(ledger);
        busy(shared, id, document);
    }
}

fn queue_evidence<W: Write>(
    shared: &Shared<W>,
    requests: &SyncSender<Queued>,
    id: u64,
    document: u64,
    request: EvidenceRequest,
) {
    let operation = request.pending(document, id);
    let mut ledger = shared.ledger();
    let statistics = matches!(operation, Pending::Statistics { .. });
    if ledger.contains(operation)
        || (statistics && ledger.newest_statistics.is_some_and(|last| id <= last))
    {
        drop(ledger);
        let message = if statistics {
            "Use a statistics request ID greater than the last one."
        } else {
            "This request ID is already pending."
        };
        shared.send(
            id,
            failed(
                document,
                Refusal::new(AnalysisFailure::InvalidRequest, message),
                None,
            ),
        );
    } else if requests
        .try_send((id, document, Request::Evidence(request)))
        .is_ok()
    {
        if statistics {
            ledger.newest_statistics = Some(id);
        }
        ledger.queue(operation);
    } else {
        drop(ledger);
        busy(shared, id, document);
    }
}

/// Refuses a request the queue did not take.
fn busy<W: Write>(shared: &Shared<W>, id: u64, document: u64) {
    let message = format!("more than {REQUEST_BACKLOG} requests are waiting");
    shared.send(
        id,
        failed(
            document,
            Refusal::new(AnalysisFailure::LimitReached, message),
            None,
        ),
    );
}

// A sustained stream of requests must still leave time for scanning.
const FOREGROUND_BURST: u8 = 8;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

struct Scan {
    request: u64,
    document: u64,
    reported: Instant,
    /// The path that the app asked to open.
    asked: WirePath,
    /// The canonical path of the file that the open reads.
    file: Option<WirePath>,
    /// The locate requests for what the scan has not indexed yet.
    waiting: Vec<(u64, Query)>,
}

fn work<'scope, W: Write + Send>(
    queue: &Receiver<Queued>,
    replies: &'scope SyncSender<Queued>,
    shared: &'scope Shared<W>,
    scope: &'scope thread::Scope<'scope, '_>,
) {
    let mut scheduler = Scheduler {
        shared,
        scope,
        replies,
        documents: Vec::new(),
        batch: batch::Archive::default(),
        trace: None,
        metrics: metrics::Archive::default(),
        scans: VecDeque::new(),
        waiting: VecDeque::new(),
        active: Vec::new(),
    };
    let mut burst = 0;
    let mut reader_stopped = false;
    loop {
        let ready = scheduler.next_waiting();
        let request = if ready.is_some() {
            ready
        } else if scheduler.scans.is_empty() {
            if reader_stopped && scheduler.active.is_empty() {
                break;
            }
            queue.recv().ok()
        } else if burst < FOREGROUND_BURST && !shared.stopped() {
            queue.try_recv().ok()
        } else {
            None
        };
        match request {
            Some((_, _, Request::ReaderStopped)) => reader_stopped = true,
            Some(request) => {
                if !scheduler.scans.is_empty() {
                    burst += 1;
                }
                scheduler.handle(request);
            }
            None => {
                let Some(scan) = scheduler.scans.pop_front() else {
                    break;
                };
                scheduler.advance_scan(scan);
                burst = 0;
            }
        }
    }
}

struct Scheduler<'scope, 'env, W> {
    shared: &'scope Shared<W>,
    scope: &'scope thread::Scope<'scope, 'env>,
    replies: &'scope SyncSender<Queued>,
    documents: Vec<(u64, OpeningDocument<'scope>)>,
    batch: batch::Archive,
    /// The decision trace that the last association attached.
    trace: Option<trace::Attachment>,
    metrics: metrics::Archive,
    scans: VecDeque<Scan>,
    waiting: VecDeque<Queued>,
    /// At most one statistics read of each document, and one other read.
    active: Vec<(u64, Pending, thread::ScopedJoinHandle<'scope, ()>)>,
}

impl<W: Write + Send> Scheduler<'_, '_, W> {
    fn document_index(&self, document: u64) -> Option<usize> {
        self.documents.iter().position(|(id, _)| *id == document)
    }

    /// Statistics can take minutes, so other evidence never waits for them.
    fn is_blocked(&self, operation: Pending) -> bool {
        self.active.iter().any(|(_, active, _)| {
            !active.is_statistics()
                || matches!(operation, Pending::Statistics { document, .. } if active.belongs_to(document))
        })
    }

    fn next_waiting(&mut self) -> Option<Queued> {
        let ready = self.waiting.iter().position(|(id, document, request)| {
            matches!(request, Request::Evidence(request) if !self.is_blocked(request.pending(*document, *id)))
        })?;
        self.waiting.remove(ready)
    }

    /// Pauses the statistics while other evidence is read or waits.
    fn update_foreground(&self) {
        let waits = |(id, document, request): &Queued| matches!(request, Request::Evidence(request) if !request.pending(*document, *id).is_statistics());
        self.shared.foreground.set(
            self.active
                .iter()
                .any(|(_, active, _)| !active.is_statistics())
                || self.waiting.iter().any(waits),
        );
    }

    fn handle(&mut self, (id, document, request): Queued) {
        let shared = self.shared;
        let answer = match request {
            Request::Batch(request) => {
                self.batch.work(shared, id, request);
                return;
            }
            Request::Headers(query) => {
                self.compare_headers(id, &query);
                return;
            }
            Request::Benchmark(job) => crate::export::benchmark::read(&job, &|| shared.stopped())
                .unwrap_or_else(|why| refusal(ErrorCode::Malformed, why)),
            Request::Reduction(request) => shared.reduction(id, &request),
            Request::Metrics(request) => {
                self.metrics.work(shared, id, request);
                return;
            }
            // Only the end of the input stops this read.
            Request::Compare(input) => {
                #[cfg(test)]
                if shared.reference_read_gate.is_some() {
                    crate::reference::REPORT_FIRST_PROGRESS.set(true);
                }
                compare::describe(&input, &|| shared.stopped(), &mut |read, total| {
                    shared.send(id, Event::CompareProgress { read, total });
                    #[cfg(test)]
                    if let Some(gate) = &shared.reference_read_gate {
                        gate.wait_for_eof(shared, read, total);
                    }
                })
            }
            Request::Trace(job) => trace::associate(&job, &mut self.trace, &|| shared.stopped()),
            Request::TracePair(pair) => trace::pair(&pair, &mut self.trace, &|| shared.stopped()),
            Request::TracePairRead(query) => {
                trace::read_pair(&mut self.trace, query, &|| shared.stopped())
            }
            Request::TraceRead(query) => trace::read(self.trace.as_ref(), &query),
            Request::Open {
                source,
                expected,
                progressive,
            } => {
                self.open_document(id, document, (&source, expected), progressive);
                return;
            }
            Request::Evidence(request) => {
                let operation = request.pending(document, id);
                if let Err(error) = self.begin_evidence(id, document, request) {
                    let answer = self.fail_document(document, error);
                    settle_evidence(shared, id, operation, answer, None);
                }
                self.update_foreground();
                return;
            }
            Request::EvidenceDone(result) => {
                self.finish_evidence(id, document, result);
                self.update_foreground();
                return;
            }
            Request::ReaderStopped => return,
            Request::ClearCache if !self.scans.is_empty() => {
                refusal(ErrorCode::Busy, "Wait for the document scans to finish.")
            }
            Request::ClearCache => match document::clear_cache() {
                Ok(()) => Event::AnalysisCacheCleared,
                Err(error) => refusal(ErrorCode::WrongState, error.message),
            },
            Request::Release => match self.document_index(document) {
                Some(at) => {
                    self.documents[at].1.document_mut().release_results();
                    Event::AnalysisReleased { document }
                }
                None => failed(document, unknown_document(document), None),
            },
            Request::Close => {
                if let Some(at) = self.document_index(document) {
                    self.remove_document(
                        at,
                        document,
                        &Refusal::new(
                            AnalysisFailure::Cancelled,
                            "The document closed during the scan.",
                        ),
                    );
                    Event::AnalysisClosed { document }
                } else {
                    failed(document, unknown_document(document), None)
                }
            }
            Request::Inspect(query) => {
                self.inspect(id, document, query);
                return;
            }
        };
        shared.send(id, answer);
    }

    /// Answers `query`. A locate waits while the scan of the document has not
    /// indexed its target.
    fn inspect(&mut self, id: u64, document: u64, query: Query) {
        let answer = match self.document_index(document) {
            None => Err(unknown_document(document)),
            Some(at) => {
                let doc = self.documents[at].1.document_mut();
                if let Query::Locate { target, .. } = query
                    && let Some(scan) = self.scans.iter_mut().find(|s| s.document == document)
                    && matches!(doc.reaches(target), Ok(false))
                {
                    if scan.waiting.len() < REQUEST_BACKLOG {
                        scan.waiting.push((id, query));
                    } else {
                        busy(self.shared, id, document);
                    }
                    return;
                }
                serve_document(doc, document, id, query)
            }
        };
        let answer = answer.unwrap_or_else(|error| self.fail_document(document, error));
        self.shared.send(id, answer);
    }

    fn take_scan(&mut self, document: u64) -> Option<Scan> {
        let at = self.scans.iter().position(|s| s.document == document)?;
        self.scans.remove(at)
    }

    /// Answers the open of an ended scan, and what still waited for the scan.
    fn settle_scan(&mut self, scan: Scan, answer: Event) {
        settle_open(self.shared, scan.request, scan.document, answer);
        for (id, query) in scan.waiting {
            self.inspect(id, scan.document, query);
        }
    }

    fn open_document(
        &mut self,
        id: u64,
        document: u64,
        (source, expected): (&WirePath, Option<ExpectedFile>),
        progressive: bool,
    ) {
        let shared = self.shared;
        let cancelled = move || shared.cancelled(Pending::Open(document));
        let asked = source.clone();
        let mut source = source.clone();
        let file = source::resolve(&mut source);
        let source = &source;
        let opened = if cancelled() {
            Err(cancelled_open())
        } else if progressive {
            Document::open_progressive(source, expected, cancelled)
        } else {
            Document::open_complete(source, expected, cancelled)
        };
        let (opened, file) = match opened {
            // A progressive open checks the path at the end of its scan.
            Ok(doc) if doc.summary().outcome == ScanOutcome::Scanning => (Ok(doc), file),
            Err(error) if error.code == AnalysisFailure::Cancelled => (Err(error), file),
            // A whole read or a failure ends here: the path must still name
            // its file.
            opened => match source::still_names(&asked, file.as_ref()) {
                Ok(()) => (opened, file),
                Err(now) => (Err(retargeted(now.as_ref())), now),
            },
        };
        let answer = match opened {
            Ok(doc) => {
                let summary = Box::new(doc.summary().clone());
                self.documents.push((document, doc));
                if summary.outcome == ScanOutcome::Scanning {
                    self.shared.send(
                        id,
                        Event::AnalysisOpenProgress {
                            document,
                            summary,
                            file: file.clone(),
                        },
                    );
                    self.scans.push_back(Scan {
                        request: id,
                        document,
                        reported: Instant::now(),
                        asked,
                        file,
                        waiting: Vec::new(),
                    });
                    return;
                }
                Event::AnalysisOpened {
                    document,
                    summary,
                    file,
                }
            }
            Err(error) => failed(document, error, file),
        };
        settle_open(self.shared, id, document, answer);
    }

    fn advance_scan(&mut self, mut scan: Scan) {
        let document = scan.document;
        let Some(at) = self.document_index(document) else {
            let answer = failed(document, unknown_document(document), scan.file.clone());
            self.settle_scan(scan, answer);
            return;
        };
        let doc = &mut self.documents[at].1;
        let ended = match doc.advance() {
            Ok(ended) => ended,
            Err(error) => {
                // A failure can be about a file that the path no longer names.
                let (error, file) = match source::still_names(&scan.asked, scan.file.as_ref()) {
                    Err(now) if error.code != AnalysisFailure::Cancelled => {
                        (retargeted(now.as_ref()), now)
                    }
                    _ => (error, scan.file.clone()),
                };
                self.remove_document(at, document, &error);
                self.settle_scan(scan, failed(document, error, file));
                return;
            }
        };
        // The read ends here: the path must still name its file.
        if ended && let Err(now) = source::still_names(&scan.asked, scan.file.as_ref()) {
            let refusal = retargeted(now.as_ref());
            self.remove_document(at, document, &refusal);
            self.settle_scan(scan, failed(document, refusal, now));
            return;
        }
        if !ended && scan.reported.elapsed() >= PROGRESS_INTERVAL {
            self.shared.send(
                scan.request,
                Event::AnalysisOpenProgress {
                    document,
                    summary: Box::new(doc.summary().clone()),
                    file: scan.file.clone(),
                },
            );
            scan.reported = Instant::now();
        }
        let waiting = std::mem::take(&mut scan.waiting);
        self.scans.push_back(scan);
        for (id, query) in waiting {
            self.inspect(id, document, query);
        }
        // The open is answered last, so a byte that the user chose during the
        // scan replaces the view that the app restores after it.
        if ended
            && let Some(at) = self.document_index(document)
            && let Some(scan) = self.take_scan(document)
        {
            let answer = Event::AnalysisOpened {
                document,
                summary: Box::new(self.documents[at].1.summary().clone()),
                file: scan.file.clone(),
            };
            self.settle_scan(scan, answer);
        }
    }

    fn begin_evidence(
        &mut self,
        id: u64,
        document: u64,
        request: EvidenceRequest,
    ) -> Result<(), Refusal> {
        let at = self
            .document_index(document)
            .ok_or_else(|| unknown_document(document))?;
        if matches!(request, EvidenceRequest::Validate(_))
            && self.scans.iter().any(|scan| scan.document == document)
        {
            return Err(scan_pending());
        }
        let operation = request.pending(document, id);
        if self.is_blocked(operation) {
            if self.waiting.len() >= REQUEST_BACKLOG {
                return Err(Refusal::new(
                    AnalysisFailure::LimitReached,
                    "The evidence queue is full.",
                ));
            }
            self.waiting
                .push_back((id, document, Request::Evidence(request)));
            return Ok(());
        }

        let task = request.prepare(self.documents[at].1.document_mut(), id)?;
        let requested = self
            .shared
            .ledger()
            .flag(operation)
            .cloned()
            .ok_or_else(|| {
                Refusal::new(
                    AnalysisFailure::InvalidRequest,
                    "The evidence request is no longer pending.",
                )
            })?;
        let cancellation = Cancellation {
            stopped: Arc::clone(&self.shared.stopped),
            requested,
            foreground: if operation.is_statistics() {
                Arc::clone(&self.shared.foreground)
            } else {
                Arc::default()
            },
        };
        let replies = self.replies;
        let shared = self.shared;
        let job = thread::Builder::new()
            .name("studio-inspect-evidence".to_owned())
            .stack_size(JOB_STACK_BYTES)
            .spawn_scoped(self.scope, move || {
                // Always wake the scheduler, even if the codec unwinds.
                let result = catch_unwind(AssertUnwindSafe(|| {
                    task.run(cancellation, |event| shared.send(id, event))
                }))
                .unwrap_or(EvidenceResult::Aborted(operation));
                let _ = replies.send((id, document, Request::EvidenceDone(result)));
            })
            .map_err(|error| {
                if matches!(operation, Pending::Identity { .. }) {
                    self.documents[at].1.document_mut().drop_identity(id);
                }
                Refusal::new(
                    AnalysisFailure::Io,
                    format!("Cannot start the evidence thread. {error}"),
                )
            })?;
        self.active.push((id, operation, job));
        Ok(())
    }

    fn finish_evidence(&mut self, id: u64, document: u64, result: EvidenceResult) {
        let Some(at) = self.active.iter().position(|(active, ..)| *active == id) else {
            return;
        };
        let (_, operation, job) = self.active.swap_remove(at);
        let _ = job.join();
        let result = self
            .document_index(document)
            .ok_or_else(|| unknown_document(document))
            .and_then(|at| {
                let doc = self.documents[at].1.document_mut();
                let (event, index) = result.finish(doc, document, id)?;
                Ok((event, index.map(|index| (doc, index))))
            });
        match result {
            Ok((answer, pending)) => settle_evidence(self.shared, id, operation, answer, pending),
            Err(error) => {
                let answer = self.fail_document(document, error);
                settle_evidence(self.shared, id, operation, answer, None);
            }
        }
    }

    fn fail_document(&mut self, document: u64, error: Refusal) -> Event {
        if error.code == AnalysisFailure::SourceChanged
            && let Some(at) = self.document_index(document)
        {
            self.remove_document(at, document, &error);
        }
        failed(document, error, None)
    }

    fn remove_document(&mut self, at: usize, document: u64, reason: &Refusal) {
        self.documents.remove(at);
        for (_, operation, _) in &self.active {
            if operation.belongs_to(document) {
                self.shared.ledger().cancel(*operation);
            }
        }
        self.shared.foreground.wake();
        if let Some(scan) = self.take_scan(document) {
            let answer = failed(document, reason.clone(), scan.file.clone());
            self.settle_scan(scan, answer);
        }
    }
}

fn unknown_document(document: u64) -> Refusal {
    Refusal::new(
        AnalysisFailure::UnknownDocument,
        format!("Document {document} is not open."),
    )
}

fn settle_evidence<W: Write>(
    shared: &Shared<W>,
    id: u64,
    operation: Pending,
    mut answer: Event,
    pending: Option<(&mut Document, EvidenceIndex)>,
) {
    let mut ledger = shared.ledger();
    // Publish the index and settle the job under the same lock as cancellation.
    // Only statistics keep what they read before a stop.
    if let Some((doc, index)) = pending {
        match index {
            EvidenceIndex::Buffer(_) if ledger.is_cancelled(operation) => {
                if let Pending::Buffer { document, .. } = operation {
                    answer = failed(document, buffer::cancelled(), None);
                }
            }
            EvidenceIndex::Buffer(buffer) => doc.keep_buffer(buffer),
            EvidenceIndex::Statistics(index) => doc.keep_statistics(index),
        }
    }
    ledger.settle(operation);
    shared.send(id, answer);
    drop(ledger);
}

fn serve_document(
    doc: &mut Document,
    document: u64,
    id: u64,
    query: Query,
) -> Result<Event, Refusal> {
    Ok(match query {
        Query::Buffer { pass, first } => doc.buffer_page(pass, first)?,
        Query::Hits { job, first, count } => Event::StatisticsPage {
            page: Box::new(doc.statistics(job, None)?.read(doc, first, count)?),
        },
        Query::Page {
            filter,
            first,
            count,
        } => {
            let (total, rows) = doc.page(filter, first, count)?;
            Event::AnalysisPage {
                document,
                first,
                total,
                rows,
            }
        }
        Query::Locate { filter, target } => {
            let (row, found) = doc.locate(filter, target)?;
            Event::AnalysisLocated {
                document,
                row,
                found: Box::new(found),
            }
        }
        Query::Bytes { offset, len } => {
            let bytes = doc.bytes(offset, len)?;
            Event::AnalysisBytes {
                document,
                offset,
                bytes,
            }
        }
        Query::Syntax { element } => {
            let (summary, total) = doc.syntax(id, element)?;
            Event::AnalysisSyntaxReady {
                document,
                element,
                summary: Box::new(summary),
                total,
            }
        }
        Query::SyntaxPage {
            trace,
            first,
            count,
        } => {
            let (element, page) = doc.syntax_page(trace, first, count)?;
            Event::AnalysisSyntaxPage {
                document,
                trace,
                element,
                first,
                total: page.total,
                events: page.entries,
            }
        }
        Query::Timeline { scan, query } => serve_timeline(doc, document, scan, query)?,
        Query::LayerPage {
            inspection,
            first,
            count,
        } => {
            let page = doc.layer_page(inspection, first, count)?;
            Event::AnalysisLayerPage {
                document,
                inspection,
                first,
                total: page.total,
                rows: page.entries,
            }
        }
        Query::IdentityPage {
            scan,
            first,
            count,
            kind,
        } => Event::AnalysisIdentityPage {
            document,
            scan,
            page: Box::new(doc.identity_page(scan, kind, first, count)?),
        },
        Query::Findings {
            validation,
            first,
            count,
        } => {
            let page = doc.findings(validation, first, count)?;
            Event::AnalysisFindings {
                document,
                validation,
                first,
                total: page.total,
                findings: page.entries,
            }
        }
    })
}

fn serve_timeline(
    doc: &Document,
    document: u64,
    scan: u64,
    query: TimelineQuery,
) -> Result<Event, Refusal> {
    Ok(match query {
        TimelineQuery::Range {
            view,
            first,
            limit,
            buckets,
        } => Event::AnalysisTimeline {
            document,
            scan,
            page: Box::new(doc.timeline(scan, view, first, limit, buckets)?),
        },
        TimelineQuery::Locate(target) => Event::AnalysisTimelineLocated {
            document,
            scan,
            selection: Box::new(doc.timeline_locate(scan, target)?),
        },
    })
}

fn scan_pending() -> Refusal {
    Refusal::new(
        AnalysisFailure::InvalidRequest,
        "Wait for the document scan to finish.",
    )
}

fn cancelled_open() -> Refusal {
    Refusal::new(AnalysisFailure::Cancelled, "The open was cancelled.")
}

fn settle_open<W: Write>(shared: &Shared<W>, id: u64, document: u64, answer: Event) {
    let mut ledger = shared.ledger();
    ledger.settle(Pending::Open(document));
    shared.send(id, answer);
    drop(ledger);
}

#[cfg(test)]
mod cancellation_tests;

#[cfg(test)]
mod tests {
    use super::{Command, Ledger, Pending, Query, REQUEST_BACKLOG, Request, Shared, route, work};
    use std::sync::mpsc;
    use studio_domain::analysis::{AnalysisFailure, LocateTarget, RowFilter};
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::protocol::{Event, read_event};

    /// #387: an open whose path names another file at its end answers that
    /// the file at the path is not the file that it read, and names that
    /// file. That is no change of the bytes of a file. A path that names no
    /// file is a change.
    #[test]
    fn an_open_of_a_moved_path_names_the_file_at_the_path() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("b.ivf");
        std::fs::write(&path, b"bytes")?;
        // The fingerprint is read through the key, not through the path.
        let now = Some(WirePath::from_path(&path));
        let answer = super::failed(1, super::retargeted(now.as_ref()), now.clone());
        assert_eq!(
            answer,
            Event::AnalysisChanged {
                document: 1,
                found: SourceFingerprint::of(&std::fs::metadata(&path)?),
                file: now,
            }
        );
        std::fs::remove_file(&path)?;
        let answer = super::failed(1, super::retargeted(None), None);
        assert!(
            matches!(
                answer,
                Event::AnalysisFailed {
                    code: AnalysisFailure::SourceChanged,
                    file: None,
                    ..
                }
            ),
            "{answer:?}"
        );
        Ok(())
    }

    /// Queues `document` as the reader does when the queue takes it.
    fn queued(ledger: &mut Ledger, document: u64) -> bool {
        let admitted = ledger.admits(document);
        if admitted {
            ledger.queue_open(document);
        }
        admitted
    }

    #[test]
    fn a_cancel_counts_only_while_its_open_is_pending() {
        let mut ledger = Ledger::default();
        // Cancelled before it starts, then answered.
        assert!(queued(&mut ledger, 1));
        assert!(ledger.cancel(Pending::Open(1)));
        assert!(ledger.is_cancelled(Pending::Open(1)));
        ledger.settle(Pending::Open(1));
        // After the answer, a cancel is refused.
        assert!(!ledger.cancel(Pending::Open(1)) && !ledger.is_cancelled(Pending::Open(1)));
        // Answered first: not cancelled, and a later cancel is refused.
        assert!(queued(&mut ledger, 2));
        assert!(!ledger.is_cancelled(Pending::Open(2)));
        ledger.settle(Pending::Open(2));
        assert!(!ledger.cancel(Pending::Open(2)));
        // Cancelling one pending open leaves the other alone.
        assert!(queued(&mut ledger, 3) && queued(&mut ledger, 4));
        assert!(ledger.cancel(Pending::Open(4)));
        assert!(!ledger.is_cancelled(Pending::Open(3)) && ledger.is_cancelled(Pending::Open(4)));
        // Ids only increase; an id never sent is not pending.
        assert!(!ledger.admits(4) && !ledger.admits(2));
        assert!(!ledger.cancel(Pending::Open(9)));
    }

    #[test]
    fn a_queued_close_cancels_only_its_inflight_read() {
        let shared = Shared::new(Vec::new());
        shared.ledger().queue_open(1);
        shared.ledger().queue_open(2);
        let (tx, rx) = mpsc::sync_channel(1);
        route(&shared, &tx, 3, Command::AnalysisClose { document: 1 });
        // The scheduler has not yet received the close.
        assert!(shared.cancelled(Pending::Open(1)));
        assert!(!shared.cancelled(Pending::Open(2)));
        route(&shared, &tx, 4, Command::AnalysisClose { document: 2 });
        assert!(!shared.cancelled(Pending::Open(2)));
        assert!(matches!(rx.try_recv(), Ok((3, 1, Request::Close))));
    }

    #[test]
    fn a_failed_cancel_reply_stops_block_capture() {
        use std::io::{self, Write};

        struct ClosedPipe;

        impl Write for ClosedPipe {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let shared = Shared::new(ClosedPipe);
        let operation = Pending::Blocks {
            document: 1,
            blocks: 2,
        };
        shared.ledger().queue(operation);
        let (tx, _) = mpsc::sync_channel(1);
        route(
            &shared,
            &tx,
            3,
            Command::AnalysisCancelBlocks {
                document: 1,
                blocks: 2,
            },
        );
        assert!(shared.cancelled(operation));
        assert!(shared.stopped());
        assert!(matches!(
            shared.out().error.as_ref(),
            Some(super::ProtocolError::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe
        ));
    }

    /// The events of the open of document 1 as request 1 and of `requests`
    /// after it. All of them wait before the first slice of the scan.
    fn during_a_scan(
        requests: impl IntoIterator<Item = Request>,
    ) -> Result<Vec<(u64, Event)>, Box<dyn std::error::Error>> {
        const STREAM: &[u8] =
            include_bytes!("../../tests/preview/fixtures/syn-mlayer2-derived-sef-8bit.obu");
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("stream.obu");
        std::fs::write(&path, STREAM)?;
        let shared = Shared::new(Vec::new());
        shared.ledger().queue_open(1);
        let (tx, rx) = mpsc::sync_channel(REQUEST_BACKLOG);
        let open = Request::Open {
            source: WirePath::from_path(&path),
            expected: None,
            progressive: true,
        };
        for (id, request) in (1..).zip(std::iter::once(open).chain(requests)) {
            tx.send((id, 1, request))?;
        }
        tx.send((0, 0, Request::ReaderStopped))?;
        std::thread::scope(|scope| work(&rx, &tx, &shared, scope));
        let written = std::mem::take(&mut shared.out().writer);
        let mut written = &written[..];
        let mut events = Vec::new();
        while let Some((event, _)) = read_event(&mut written)? {
            events.push((event.request_id, event.body));
        }
        Ok(events)
    }

    /// The scan did not reach the byte when the request came. The answer is
    /// not a refusal, and it comes before the end of the open.
    #[test]
    fn a_locate_waits_for_the_scan_to_reach_its_byte() -> Result<(), Box<dyn std::error::Error>> {
        let locate = |offset| {
            Request::Inspect(Query::Locate {
                filter: RowFilter::default(),
                target: LocateTarget::Offset { offset },
            })
        };
        let events = during_a_scan([locate(300), locate(0)])?;
        let [
            (1, Event::AnalysisOpenProgress { .. }),
            (3, Event::AnalysisLocated { found: first, .. }),
            (2, Event::AnalysisLocated { found: far, .. }),
            (1, Event::AnalysisOpened { .. }),
        ] = &events[..]
        else {
            return Err(format!("{events:?}").into());
        };
        assert!(first.index == 0 && far.index > 0, "{events:?}");

        let closed = during_a_scan([locate(300), Request::Close])?;
        assert!(
            matches!(
                closed[..],
                [
                    (1, Event::AnalysisOpenProgress { .. }),
                    (
                        1,
                        Event::AnalysisFailed {
                            code: AnalysisFailure::Cancelled,
                            ..
                        }
                    ),
                    (
                        2,
                        Event::AnalysisFailed {
                            code: AnalysisFailure::UnknownDocument,
                            ..
                        }
                    ),
                    (3, Event::AnalysisClosed { document: 1 }),
                ]
            ),
            "{closed:?}"
        );
        Ok(())
    }

    /// An open the full queue refused is not recorded: its id can be sent
    /// again and it cannot be cancelled.
    #[test]
    fn a_refused_open_keeps_its_id_free() {
        let mut ledger = Ledger::default();
        assert!(queued(&mut ledger, 1));
        // The queue refuses document 5: the reader checks and records nothing.
        assert!(ledger.admits(5));
        assert!(!ledger.cancel(Pending::Open(5)));
        assert!(queued(&mut ledger, 5));
        assert!(ledger.cancel(Pending::Open(5)));
    }
}
