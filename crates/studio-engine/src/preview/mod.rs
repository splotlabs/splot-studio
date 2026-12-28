// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The preview process: pictures of sources and finished outputs, and
//! video-only playback, over the same framed protocol as the worker.
//!
//! Three transport threads and a lazy, bounded filmstrip worker. The caller's thread reads commands and never decodes: a
//! `Picture`, `Play` or `StopPlayback` replaces the one request slot (an
//! older request not yet started is dropped unanswered, as the protocol
//! allows) and bumps a serial number that every running piece of work
//! checks between frames; a media decode blocked inside `ffmpeg` is killed.
//! The work thread serves one request at a time. The writer thread owns
//! the output: control events are queued in order, and pictures go
//! through a one-picture slot that a newer picture replaces, so a slow
//! reader gets fewer pictures and never a backlog. Before an event is
//! queued, a picture waiting in the slot is queued ahead of it, so a
//! `PlaybackEnded` never overtakes the pictures it ends. While a document
//! plays, a fourth thread decodes ahead, because a decoder gives pictures in
//! bursts. Its queue has at most [`READ_AHEAD_PICTURES`] pictures and
//! [`READ_AHEAD_BYTES`] bytes, and the thread holds one more picture.
//!
//! The work thread keeps up to [`OPEN_TARGETS`] files open, the
//! [`ACTIVE_SESSIONS`] most recently used with their decoding session (an
//! `ffmpeg` child, or a Splot decoder with two thirds of the processors, at
//! most sixteen, for a document
//! and [`crate::stream::PREVIEW_DECODE_THREADS`] for an encoder result,
//! holding at most [`crate::stream::DECODE_STORE_BYTES`]), and a
//! [`cache::Cache`] of presentation pictures bounded by
//! [`cache::CACHE_BYTES`]. Another request's own memory is one decoded frame and
//! one picture of at most [`studio_domain::preview::MAX_PICTURE_BYTES`].
//! Idle, nothing runs: every thread waits on a condition variable or a
//! pipe. The process ends at the end of its input.
//!
//! A comparison row ([`compare`]) is one request that decodes one output of
//! each side. Its answer carries all its pictures, and the two decoded
//! outputs stay for sample queries until another row replaces them.
//! During paired playback the writer keeps the requested start row and
//! the latest subsequent pair. A newer request discards both pending rows.
//!
//! Document verification and replay check cancellation between bounded reads.
//! A media source runs `ffprobe` with a timeout.

mod cache;
mod canvas;
mod compare;
mod document;
pub(crate) mod filmstrip;
mod result;
mod source;

use std::cell::Cell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use studio_domain::number;

use studio_domain::compare::{
    ComparePlayRequest, PairContent, PairHeader, PairPlaybackEndReason, PairPlaybackState, Side,
    SideFiles,
};
use studio_domain::preview::{
    ColorBasis, ColorMatrix, GrainPolicy, MAX_PICTURE_ZOOM, MediaTime, PictureBox, PictureFailure,
    PictureFrame, PictureHeader, PictureOptions, PictureOrigin, PictureStage, PictureSurface,
    PictureTarget, PictureView, SamplePlane, SamplePoint,
};
use studio_domain::protocol::{
    Command, Envelope, ErrorCode, Event, ProtocolError, decode, read_command_lists, read_frame,
    write_compare_pictures, write_message, write_picture, write_thumbnail,
};

pub(crate) use self::document::picture_info;
use self::document::{DocumentPicture, Recent};
use crate::job::{JOB_STACK_BYTES, Stop};
use crate::media::process::Killer;
use crate::picture::{self, Frame};
use crate::reference;
use crate::worker::{SessionError, request_id_of};
use crate::{build_identity, capabilities};

/// Files kept open with their decoding sessions; the least recently used
/// one beyond this is closed.
pub const OPEN_TARGETS: usize = 4;

/// Open files that keep a decoding session (an `ffmpeg` child or a Splot
/// decoder) between requests; the others keep only their file and index.
pub const ACTIVE_SESSIONS: usize = 2;

/// During playback, a frame is shown at least this often even when every
/// frame is late, so slow decoding still shows pictures.
pub const MIN_PLAYBACK_INTERVAL: Duration = Duration::from_millis(250);

/// A picture that takes longer than this gets a status.
const STATUS_DELAY: Duration = Duration::from_secs(1);

/// Command replies queued for a peer that does not read before the reader
/// stops taking commands.
const REPLY_BACKLOG: usize = 64;

/// Most thumbnails of played pictures waiting for the writer.
const THUMBNAIL_BACKLOG: usize = 8;

/// The document playback interval when the stream provides no usable timing.
const ASSUMED_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);

/// The longest measured step between pictures that playback repeats for
/// pictures without a time. A longer one is a break in the stream.
const MAX_REPEATED_STEP: Duration = Duration::from_secs(1);

/// How late a document picture can be before the playback time moves.
const MAX_PLAYBACK_DELAY: Duration = Duration::from_millis(33);

/// The most pictures that playback decodes before their time: a period of 16
/// pictures between the slow ones of a stream.
const READ_AHEAD_PICTURES: usize = 16;

/// The most bytes of the pictures that wait for their time. The decode thread
/// holds one more. The decoder session keeps twice as many bytes, so that
/// a stop finds the shown picture without a new decode.
const READ_AHEAD_BYTES: usize = document::HISTORY_BYTES / 2;

/// Serves the preview protocol on `input` and `output` until the input
/// ends. Every frame gets one reply except `Picture` and `Play` (answered
/// by pictures) and `StopPlayback` (see [`Command::StopPlayback`]); job
/// commands are refused with [`ErrorCode::WrongState`].
///
/// # Errors
/// [`SessionError::Read`] on an unrecoverable input frame or failure,
/// [`SessionError::Write`] when the output fails.
pub fn run(input: &mut impl Read, output: impl Write + Send) -> Result<(), SessionError> {
    let shared = Shared::default();
    thread::scope(|scope| {
        let writer = scope.spawn(|| shared.write_all(output));
        let work = thread::Builder::new()
            .name("studio-preview".to_owned())
            .stack_size(JOB_STACK_BYTES)
            .spawn_scoped(scope, || crate::job::run_or_exit(|| work(&shared)));
        let read = match work {
            Ok(work) => {
                let read = serve(input, &shared);
                shared.close();
                // The work body returns on close. A panic ends the process.
                let _ = work.join();
                read
            }
            Err(error) => Err(ProtocolError::Io(error)),
        };
        shared.finish();
        let written = writer
            .join()
            .unwrap_or_else(|_| Err(ProtocolError::Io(std::io::Error::other("writer panicked"))));
        read.map_err(SessionError::Read)
            .and(written.map_err(SessionError::Write))
    })
}

fn serve(input: &mut impl Read, shared: &Shared) -> Result<(), ProtocolError> {
    while let Some(frame) = read_frame(input)? {
        let Some(mut envelope) = command(&frame, shared) else {
            continue;
        };
        read_command_lists(input, &mut envelope.body)?;
        let id = envelope.request_id;
        let request = match envelope.body {
            Command::Hello { .. } => {
                let hello = Event::Hello {
                    engine: build_identity(),
                    capabilities: capabilities(),
                };
                shared.reply(id, hello);
                continue;
            }
            Command::StopPlayback => Request::Stop,
            Command::CloseDocumentPlayback { document } => {
                shared.close_document(document);
                continue;
            }
            command => {
                if let Some(request) = picture_request(command) {
                    shared.submit(id, request);
                    continue;
                }
                shared.reply(
                    id,
                    refusal(
                        ErrorCode::WrongState,
                        "the preview process runs no jobs or analysis",
                    ),
                );
                continue;
            }
        };
        shared.submit(id, request);
    }
    Ok(())
}

fn picture_request(command: Command) -> Option<Request> {
    Some(match command {
        Command::Picture {
            generation,
            target,
            frame,
            view,
            options,
            size,
        } => Request::Picture {
            generation,
            target,
            frame,
            display: Display {
                planar: false,
                view,
                size,
                options,
            },
        },
        Command::Play {
            planar,
            generation,
            target,
            from,
            view,
            options,
            size,
            thumbnails,
        } => Request::Play {
            generation,
            target,
            from,
            thumbnails,
            display: Display {
                planar,
                view,
                size,
                options,
            },
        },
        Command::PictureScope {
            generation,
            target,
            query,
        } => Request::Scope {
            generation,
            target,
            query,
        },
        Command::PictureSample {
            generation,
            target,
            ordinal,
            grain,
            point,
        } => Request::Sample {
            generation,
            target,
            frame: PictureFrame::Index { index: ordinal },
            grain,
            point,
        },
        Command::CanvasSample {
            generation,
            target,
            key,
            point,
        } => Request::Sample {
            generation,
            target,
            frame: PictureFrame::Canvas { key },
            grain: GrainPolicy::Skip,
            point,
        },
        command => return compare::request(command),
    })
}

fn command(frame: &[u8], shared: &Shared) -> Option<Envelope<Command>> {
    match decode::<Command>(frame) {
        Ok(envelope) => Some(envelope),
        Err(error) => {
            let code = match error {
                ProtocolError::IncompatibleVersion { .. } => ErrorCode::IncompatibleVersion,
                _ => ErrorCode::Malformed,
            };
            shared.reply(request_id_of(frame), refusal(code, error.to_string()));
            None
        }
    }
}

fn refusal(code: ErrorCode, message: impl Into<String>) -> Event {
    Event::Error {
        code,
        message: message.into(),
    }
}

/// One request for the work thread.
#[derive(Debug)]
enum Request {
    Picture {
        generation: u64,
        target: PictureTarget,
        frame: PictureFrame,
        display: Display,
    },
    Play {
        generation: u64,
        target: PictureTarget,
        from: u64,
        display: Display,
        /// Send the filmstrip cells too.
        thumbnails: bool,
    },
    Scope {
        generation: u64,
        target: PictureTarget,
        query: Box<studio_domain::preview::scopes::ScopeQuery>,
    },
    Sample {
        generation: u64,
        target: PictureTarget,
        frame: PictureFrame,
        grain: GrainPolicy,
        point: SamplePoint,
    },
    Canvases {
        generation: u64,
        sides: Box<[studio_domain::compare::canvas::CanvasRequest; 2]>,
        point: SamplePoint,
    },
    /// The pictures of one comparison row, side A then side B.
    Pair {
        generation: u64,
        sides: Box<compare::Sides>,
        content: PairContent,
        display: Display,
    },
    /// Continuous paired playback over a verified mapping.
    PairPlay {
        request: Box<ComparePlayRequest>,
    },
    /// The exact samples of one comparison row.
    PairSample {
        generation: u64,
        sides: Box<compare::Sides>,
        grain: GrainPolicy,
        point: SamplePoint,
        difference: bool,
    },
    Stop,
}

impl Request {
    /// Rewrites the paths of this request to the files that they name now,
    /// as [`crate::source::resolve`] does, and returns those files, side A first.
    /// A single target is side A.
    fn resolve(&mut self) -> SideFiles {
        match self {
            Self::Picture { target, .. }
            | Self::Play { target, .. }
            | Self::Scope { target, .. }
            | Self::Sample { target, .. } => [crate::source::resolve(target.path_mut()), None],
            Self::Pair { sides, .. } | Self::PairSample { sides, .. } => {
                sides.each_mut().map(|side| {
                    side.as_mut()
                        .and_then(|side| crate::source::resolve(side.target.path_mut()))
                })
            }
            Self::Canvases { sides, .. } => sides.each_ref().map(|s| Some(s.file.clone())),
            Self::PairPlay { request } => [
                crate::source::resolve(request.a.path_mut()),
                crate::source::resolve(request.b.path_mut()),
            ],
            Self::Stop => [None, None],
        }
    }

    /// The document IDs that this request reads (up to two for paired requests).
    fn documents(&self) -> [Option<u64>; 2] {
        let single = |target: &PictureTarget| match target {
            PictureTarget::Document { document, .. } => Some(*document),
            _ => None,
        };
        match self {
            Self::Picture { target, .. }
            | Self::Play { target, .. }
            | Self::Scope { target, .. }
            | Self::Sample { target, .. } => [single(target), None],
            Self::Pair { sides, .. } | Self::PairSample { sides, .. } => sides
                .each_ref()
                .map(|side| side.as_ref().and_then(|s| single(&s.target))),
            Self::Canvases { sides, .. } => sides.each_ref().map(|s| single(&s.target)),
            Self::PairPlay { request } => [single(&request.a), single(&request.b)],
            Self::Stop => [None, None],
        }
    }

    fn uses_document(&self, document: u64) -> bool {
        self.documents().contains(&Some(document))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Display {
    planar: bool,
    view: PictureView,
    size: PictureBox,
    options: PictureOptions,
}

impl Display {
    fn check(self, target: &PictureTarget) -> Outcome<()> {
        match target {
            PictureTarget::Document { .. } => {}
            PictureTarget::Reference { reference, .. } => {
                // The default option leaves the imported samples as they are.
                if self.options.grain != GrainPolicy::default()
                    && self.options.grain != reference.grain
                {
                    return Err(Stopped::unavailable(
                        PictureFailure::InvalidRequest,
                        "A reference has one film grain variant. Use the imported variant.",
                    ));
                }
            }
            _ if self.options != PictureOptions::default() => {
                return Err(Stopped::unavailable(
                    PictureFailure::InvalidRequest,
                    "Plane and grain controls require a document or reference.",
                ));
            }
            _ => {}
        }
        self.check_view()
    }

    /// Whether the box and the zoom are in range.
    fn check_view(self) -> Outcome<()> {
        let mut samples = self.size;
        if let PictureView::Zoom { factor, .. } = self.view {
            if !(2..=MAX_PICTURE_ZOOM).contains(&factor)
                || u16::from(factor) > self.size.width.min(self.size.height)
            {
                return Err(Stopped::unavailable(
                    PictureFailure::InvalidRequest,
                    "The zoom factor is outside the allowed range for this picture box.",
                ));
            }
            samples.width = samples.width.div_ceil(u16::from(factor));
            samples.height = samples.height.div_ceil(u16::from(factor));
        }
        if !samples.is_valid() {
            return Err(Stopped::unavailable(
                PictureFailure::InvalidRequest,
                format!(
                    "The picture box requires an unsupported {}x{} sample grid.",
                    samples.width, samples.height
                ),
            ));
        }
        Ok(())
    }

    const fn plane(self) -> Option<SamplePlane> {
        match self.options.surface {
            PictureSurface::Rgb => None,
            PictureSurface::Y => Some(SamplePlane::Y),
            PictureSurface::U => Some(SamplePlane::U),
            PictureSurface::V => Some(SamplePlane::V),
        }
    }
}

enum Work {
    Request(u64, u64, Request),
    CloseDocument(u64),
}

#[derive(Debug, Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Bumped by every request and by the end of input; work started under
    /// an older value is superseded.
    serial: Arc<AtomicU64>,
}

/// One frame for the writer.
#[derive(Debug)]
enum Item {
    Event(Envelope<Event>),
    /// A picture with its `request_id`.
    Picture(u64, PictureHeader, Vec<u8>),
    /// A thumbnail of a played picture with its `request_id`.
    Thumbnail(u64, PictureHeader, Vec<u8>),
    /// The pictures of one comparison row with their `request_id`.
    Pair(u64, PairHeader, Vec<u8>),
}

/// The pictures of one comparison row with their `request_id`.
type PairAnswer = (u64, PairHeader, Vec<u8>);

#[derive(Debug, Default)]
struct State {
    /// Frames that are never dropped, in order.
    queue: VecDeque<Item>,
    /// The newest picture, not yet written. Replaced, never queued, unless
    /// an event must follow it.
    picture: Option<(u64, PictureHeader, Vec<u8>)>,
    /// The requested start row must reach the writer before later rows.
    first_pair: Option<PairAnswer>,
    /// The newest comparison row, not yet written. A newer request drops it.
    pair: Option<PairAnswer>,
    /// Generation and row of the last comparison pair actually queued or written.
    pair_sent: Option<(u64, Option<u64>)>,
    /// Generation and count of comparison pairs overwritten or discarded before writing.
    pair_overwritten: Option<(u64, u64)>,
    /// Thumbnails of played pictures, not yet written, oldest first.
    thumbnails: VecDeque<(u64, PictureHeader, Vec<u8>)>,
    /// The newest progress event. It never enters the control backlog.
    progress: Option<Envelope<Event>>,
    /// Release requests must run even when a newer picture replaces the request.
    close_documents: VecDeque<u64>,
    active_documents: [Option<u64>; 2],
    open_documents: Vec<u64>,
    /// The newest request not yet taken by the work thread.
    request: Option<(u64, u64, Request)>,
    /// Kills the media decode the work thread is waiting on.
    abort: Option<Killer>,
    /// The input ended.
    closed: bool,
    /// The work thread is done; the writer ends once the queue is empty.
    finished: bool,
    /// The output failed; everything is discarded.
    broken: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify(&self, state: MutexGuard<'_, State>) {
        drop(state);
        self.changed.notify_all();
    }

    /// Queues a reply, waiting while the peer is far behind.
    fn reply(&self, request_id: u64, event: Event) {
        let mut state = self.lock();
        while state.queue.len() >= REPLY_BACKLOG && !state.broken {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.push(Envelope::new(request_id, event));
        self.notify(state);
    }

    /// Replaces the request slot and supersedes running work.
    fn submit(&self, request_id: u64, request: Request) {
        let mut state = self.lock();
        let replaced_play = matches!(state.request, Some((_, _, Request::PairPlay { .. })));
        if replaced_play {
            while state.queue.len() >= REPLY_BACKLOG && !state.broken {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        let serial = self.serial.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some((_, old_id, Request::PairPlay { request: dropped })) =
            state.request.replace((serial, request_id, request))
        {
            state.push(Envelope::new(
                old_id,
                Event::ComparePlaybackEnded {
                    generation: dropped.generation,
                    row: None,
                    reason: PairPlaybackEndReason::Stopped,
                    displayed: 0,
                    dropped: 0,
                },
            ));
        }
        state.discard_pair();
        state.discard_document_update();
        if let Some(killer) = state.abort.take() {
            killer.kill();
        }
        self.notify(state);
    }

    fn close_document(&self, document: u64) {
        let mut state = self.lock();
        let drops_queued_play = matches!(
            &state.request,
            Some((_, _, req @ Request::PairPlay { .. })) if req.uses_document(document)
        );
        if drops_queued_play {
            while state.queue.len() >= REPLY_BACKLOG && !state.broken {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
        if state
            .request
            .as_ref()
            .is_some_and(|(_, _, request)| request.uses_document(document))
            && let Some((_, old_id, Request::PairPlay { request: dropped })) = state.request.take()
        {
            state.push(Envelope::new(
                old_id,
                Event::ComparePlaybackEnded {
                    generation: dropped.generation,
                    row: None,
                    reason: PairPlaybackEndReason::Stopped,
                    displayed: 0,
                    dropped: 0,
                },
            ));
        }
        let active_matches = state.active_documents.contains(&Some(document));
        if active_matches && state.request.is_none() {
            self.serial.fetch_add(1, Ordering::SeqCst);
            state.discard_pair();
            state.discard_document_update();
            if let Some(killer) = state.abort.take() {
                killer.kill();
            }
        }
        // At most the open targets and the active request can need closure.
        if (active_matches || state.open_documents.contains(&document))
            && !state.close_documents.contains(&document)
        {
            state.close_documents.push_back(document);
        }
        self.notify(state);
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        state.progress = None;
        self.serial.fetch_add(1, Ordering::SeqCst);
        if let Some(killer) = state.abort.take() {
            killer.kill();
        }
        self.notify(state);
    }

    fn finish(&self) {
        let mut state = self.lock();
        state.finished = true;
        self.notify(state);
    }

    #[allow(clippy::too_many_arguments)]
    fn compare_status(
        &self,
        serial: u64,
        request_id: u64,
        generation: u64,
        row: u64,
        state: PairPlaybackState,
        displayed: u64,
        dropped: u64,
    ) {
        let mut mailbox = self.lock();
        if !mailbox.broken && self.serial.load(Ordering::SeqCst) == serial {
            mailbox.progress = Some(Envelope::new(
                request_id,
                Event::ComparePlaybackStatus {
                    generation,
                    row,
                    state,
                    displayed,
                    dropped,
                },
            ));
        }
        self.notify(mailbox);
    }

    /// The next request, or `None` once the input ended.
    fn take(&self, targets: &[Entry]) -> Option<Work> {
        let mut state = self.lock();
        state.active_documents = [None, None];
        state.open_documents.clear();
        state
            .open_documents
            .extend(targets.iter().filter_map(|entry| match entry.key {
                PictureTarget::Document { document, .. } => Some(document),
                _ => None,
            }));
        loop {
            if state.closed {
                return None;
            }
            if let Some(document) = state.close_documents.pop_front() {
                self.notify(state);
                return Some(Work::CloseDocument(document));
            }
            if let Some((serial, id, request)) = state.request.take() {
                state.active_documents = request.documents();
                return Some(Work::Request(serial, id, request));
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The writer thread: writes until finished and empty.
    fn write_all(&self, mut output: impl Write) -> Result<(), ProtocolError> {
        let mut state = self.lock();
        loop {
            let written = if let Some(item) = state.queue.pop_front() {
                self.notify(state);
                match item {
                    Item::Event(envelope) => write_message(&mut output, &envelope),
                    Item::Picture(id, header, pixels) => {
                        write_picture(&mut output, id, header, &pixels)
                    }
                    Item::Thumbnail(id, header, pixels) => {
                        write_thumbnail(&mut output, id, header, &pixels)
                    }
                    Item::Pair(id, header, pixels) => {
                        write_compare_pictures(&mut output, id, header, &pixels)
                    }
                }
            } else if let Some((id, header, pixels)) = state.thumbnails.pop_front() {
                // Before the picture, so that the app shows both together.
                self.notify(state);
                write_thumbnail(&mut output, id, header, &pixels)
            } else if let Some((id, header, pixels)) = state.picture.take() {
                self.notify(state);
                write_picture(&mut output, id, header, &pixels)
            } else if let Some((id, header, pixels)) = state.take_pair() {
                self.notify(state);
                write_compare_pictures(&mut output, id, header, &pixels)
            } else if let Some(envelope) = state.progress.take() {
                self.notify(state);
                write_message(&mut output, &envelope)
            } else if state.finished {
                return Ok(());
            } else {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            if let Err(error) = written {
                let mut state = self.lock();
                state.broken = true;
                state.queue.clear();
                state.picture = None;
                state.first_pair = None;
                state.pair = None;
                state.thumbnails.clear();
                state.progress = None;
                self.notify(state);
                // Nobody can see pictures any more; stop working on them.
                self.close();
                return Err(error);
            }
            state = self.lock();
        }
    }
}

impl State {
    fn take_pair(&mut self) -> Option<PairAnswer> {
        let pair = self.first_pair.take().or_else(|| self.pair.take())?;
        self.pair_sent = Some((pair.1.generation, pair.1.row));
        Some(pair)
    }

    fn discard_pair(&mut self) {
        for (_, header, _) in [self.first_pair.take(), self.pair.take()]
            .into_iter()
            .flatten()
        {
            if header.row.is_some() {
                self.note_pair_overwritten(header.generation);
            }
        }
    }

    fn note_pair_overwritten(&mut self, generation: u64) {
        self.pair_overwritten = match self.pair_overwritten {
            Some((g, count)) if g == generation => Some((g, count.saturating_add(1))),
            _ => Some((generation, 1)),
        };
    }

    fn discard_document_update(&mut self) {
        self.progress = None;
        self.thumbnails.clear();
        if self.picture.as_ref().is_some_and(|(_, header, _)| {
            matches!(
                header.origin,
                PictureOrigin::Document | PictureOrigin::Canvas(_)
            )
        }) {
            self.picture = None;
        }
    }

    fn push(&mut self, envelope: Envelope<Event>) {
        if !self.broken {
            self.queue.push_back(Item::Event(envelope));
        }
    }

    /// Queues waiting pictures, so that what follows stays behind them.
    fn flush_pending(&mut self) {
        for (id, header, pixels) in self.thumbnails.drain(..) {
            self.queue.push_back(Item::Thumbnail(id, header, pixels));
        }
        if let Some((id, header, pixels)) = self.picture.take() {
            self.queue.push_back(Item::Picture(id, header, pixels));
        }
        while let Some((id, header, pixels)) = self.take_pair() {
            self.queue.push_back(Item::Pair(id, header, pixels));
        }
    }
}

/// What one request may do: its identity and the means to notice that it
/// was superseded.
struct Context<'a> {
    shared: &'a Shared,
    serial: u64,
    request_id: u64,
    generation: u64,
    /// When the next status can go out. The first call starts the clock.
    next_progress: Cell<Option<Instant>>,
}

/// Why a request produced no picture.
#[derive(Debug)]
enum Stopped {
    /// A newer request or the end of input; nothing is answered.
    Superseded,
    /// The answer is [`Event::PictureUnavailable`].
    Unavailable(PictureFailure, String),
}

impl Stopped {
    fn unavailable(code: PictureFailure, message: impl Into<String>) -> Self {
        Self::Unavailable(code, message.into())
    }

    fn from_reference(error: &reference::Error) -> Self {
        let code = match error {
            reference::Error::Cancelled => return Self::Superseded,
            reference::Error::Changed => PictureFailure::SourceChanged,
            reference::Error::Ordinal(_) => PictureFailure::OutOfRange,
            reference::Error::Path | reference::Error::MeasurementLayout => {
                PictureFailure::InvalidRequest
            }
            reference::Error::Layout(_)
            | reference::Error::Y4m(_)
            | reference::Error::Sample(_) => PictureFailure::Unsupported,
            reference::Error::Read(_) | reference::Error::FileType => PictureFailure::Unreadable,
        };
        Self::unavailable(code, error.to_string())
    }

    /// A source failure, as the picture failure it means.
    fn from_stop(stop: Stop) -> Self {
        use studio_domain::job::FailureCode;
        match stop {
            Stop::Cancelled => Self::Superseded,
            Stop::Failed(failure) => {
                let code = match failure.code {
                    FailureCode::SourceChanged => PictureFailure::SourceChanged,
                    FailureCode::UnsupportedSource | FailureCode::TooLarge => {
                        PictureFailure::Unsupported
                    }
                    FailureCode::MediaToolMissing => PictureFailure::MediaToolMissing,
                    _ => PictureFailure::Unreadable,
                };
                Self::Unavailable(code, failure.message)
            }
        }
    }
}

type Outcome<T> = Result<T, Stopped>;

impl Context<'_> {
    fn superseded(&self) -> bool {
        self.shared.serial.load(Ordering::SeqCst) != self.serial
    }

    /// `Err(Superseded)` once a newer request arrived.
    fn check(&self) -> Outcome<()> {
        if self.superseded() {
            Err(Stopped::Superseded)
        } else {
            Ok(())
        }
    }

    /// Runs `body` with `killer` registered, so a newer request kills the
    /// decode `body` waits on.
    fn guarded<T>(&self, killer: Option<Killer>, body: impl FnOnce() -> T) -> T {
        if let Some(killer) = killer {
            let mut state = self.shared.lock();
            if self.superseded() {
                killer.kill();
            } else {
                state.abort = Some(killer);
            }
        }
        let result = body();
        self.shared.lock().abort = None;
        result
    }

    /// Progress is advisory and at most one event is waiting to be sent. Work
    /// that ends before [`STATUS_DELAY`] reports nothing: its status would flash.
    fn progress(&self, stage: PictureStage, completed: u64, total: Option<u64>) {
        let now = Instant::now();
        let Some(next) = self.next_progress.get() else {
            self.next_progress.set(Some(now + STATUS_DELAY));
            return;
        };
        if now < next {
            return;
        }
        let mut mailbox = self.shared.lock();
        if !mailbox.broken && !self.superseded() {
            mailbox.progress = Some(Envelope::new(
                self.request_id,
                Event::PictureProgress {
                    generation: self.generation,
                    stage,
                    completed,
                    total,
                },
            ));
            self.next_progress.set(Some(now + MIN_PLAYBACK_INTERVAL));
        }
        self.shared.notify(mailbox);
    }

    /// Offers a picture; it replaces any picture not yet written.
    fn picture(&self, header: PictureHeader, pixels: Vec<u8>) {
        let mut state = self.shared.lock();
        if !state.broken && !self.superseded() {
            state.progress = None;
            state.picture = Some((self.request_id, header, pixels));
        }
        self.shared.notify(state);
    }

    /// Offers a thumbnail of a played picture. A slow writer can skip some.
    fn thumbnail(&self, header: PictureHeader, pixels: Vec<u8>) {
        let mut state = self.shared.lock();
        if !state.broken && !self.superseded() && state.thumbnails.len() < THUMBNAIL_BACKLOG {
            state
                .thumbnails
                .push_back((self.request_id, header, pixels));
        }
        self.shared.notify(state);
    }

    /// A slow writer can skip intermediate rows after the initial seek.
    fn pair(&self, header: PairHeader, pixels: Vec<u8>, first: bool) {
        let mut state = self.shared.lock();
        if !state.broken && !self.superseded() {
            state.progress = None;
            let slot = if first {
                &mut state.first_pair
            } else {
                &mut state.pair
            };
            if let Some((_, prev, _)) = slot.replace((self.request_id, header, pixels))
                && prev.row.is_some()
            {
                state.note_pair_overwritten(prev.generation);
            }
        }
        self.shared.notify(state);
    }

    /// Offers a coalesced paired-playback status update in the advisory progress slot.
    fn compare_status(&self, row: u64, state: PairPlaybackState, displayed: u64, dropped: u64) {
        self.shared.compare_status(
            self.serial,
            self.request_id,
            self.generation,
            row,
            state,
            displayed,
            dropped,
        );
    }

    /// Queues an event behind any picture already offered. `false` when a
    /// newer request, the end of input or a failed output dropped it.
    fn event(&self, mut event: Event) -> bool {
        let playback_end = matches!(
            event,
            Event::PlaybackEnded { .. } | Event::ComparePlaybackEnded { .. }
        );
        let current = || playback_end || !self.superseded();
        let mut state = self.shared.lock();
        loop {
            let needed = 1
                + usize::from(state.picture.is_some())
                + usize::from(state.first_pair.is_some())
                + usize::from(state.pair.is_some())
                + state.thumbnails.len();
            if state.queue.len() + needed <= REPLY_BACKLOG
                || state.closed
                || state.broken
                || !current()
            {
                break;
            }
            state = self
                .shared
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        let queued = !state.closed && !state.broken && current();
        if queued {
            state.progress = None;
            state.flush_pending();
            if let Event::ComparePlaybackEnded {
                generation,
                row,
                displayed,
                ..
            } = &mut event
            {
                *row = state
                    .pair_sent
                    .filter(|(g, _)| *g == *generation)
                    .and_then(|(_, sent_row)| sent_row);
                let overwritten = state
                    .pair_overwritten
                    .filter(|(g, _)| *g == *generation)
                    .map_or(0, |(_, count)| count);
                *displayed = displayed.saturating_sub(overwritten);
            }
            state.push(Envelope::new(self.request_id, event));
        }
        self.shared.notify(state);
        queued
    }

    /// Waits until `due`. `false` when superseded first.
    fn wait_until(&self, due: Instant) -> bool {
        let mut state = self.shared.lock();
        loop {
            if self.superseded() {
                return false;
            }
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            state = self
                .shared
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

fn work(shared: &Shared) {
    let mut previews = Previews::default();
    while let Some(work) = shared.take(&previews.targets) {
        let (serial, request_id, request) = match work {
            Work::CloseDocument(document) => {
                previews.close_document(document);
                continue;
            }
            Work::Request(serial, request_id, request) => (serial, request_id, request),
        };
        let generation = match &request {
            Request::Picture { generation, .. }
            | Request::Play { generation, .. }
            | Request::Scope { generation, .. }
            | Request::Sample { generation, .. }
            | Request::Pair { generation, .. }
            | Request::Canvases { generation, .. }
            | Request::PairSample { generation, .. } => *generation,
            Request::PairPlay { request } => request.generation,
            Request::Stop => continue,
        };
        let context = Context {
            shared,
            serial,
            request_id,
            generation,
            next_progress: Cell::new(None),
        };
        previews.serve(&context, request);
    }
}

/// A decoded frame, ready to convert.
enum Decoded {
    /// Source planes, as the encoder receives them.
    Planes {
        planes: [Vec<u16>; 3],
        sizes: [(usize, usize); 3],
        bit_depth: u8,
    },
    /// A Splot decoder picture.
    Picture(Box<splot_decode::Picture>),
    Document(Arc<DocumentPicture>),
}

impl Decoded {
    fn frame(&self) -> Option<Frame<'_>> {
        match self {
            Self::Planes {
                planes,
                sizes,
                bit_depth,
            } => Frame::packed(planes, *sizes, *bit_depth),
            Self::Picture(picture) => crate::stream::frame(picture),
            Self::Document(picture) => crate::stream::frame(&picture.picture),
        }
    }

    /// The bytes of a document picture, for the read-ahead limit.
    fn bytes(&self) -> usize {
        match self {
            Self::Document(picture) => picture.bytes(),
            Self::Planes { .. } | Self::Picture(_) => 0,
        }
    }
}

/// An open file pictures are taken from.
enum Target {
    Source(Box<source::SourcePictures>),
    Reference(Box<ReferencePictures>),
    Result(Box<result::ResultPictures>),
}

struct ReferencePictures {
    reader: reference::Reader,
    next: u64,
    /// The film grain variant of the imported samples.
    grain: GrainPolicy,
}

impl Target {
    fn open(target: &PictureTarget, context: &Context<'_>) -> Outcome<Self> {
        match target {
            PictureTarget::Source { source } => {
                source::SourcePictures::open(source).map(|s| Self::Source(Box::new(s)))
            }
            PictureTarget::Reference {
                reference,
                fingerprint,
                digest,
            } => {
                let reader = reference::Reader::open(
                    reference,
                    Some((*fingerprint, digest)),
                    &|| context.superseded(),
                    &mut |read, total| context.progress(PictureStage::Scan, read, Some(total)),
                )
                .map_err(|error| Stopped::from_reference(&error))?;
                Ok(Self::Reference(Box::new(ReferencePictures {
                    reader,
                    next: 0,
                    grain: reference.grain,
                })))
            }
            PictureTarget::Result { path, source } => {
                result::ResultPictures::open(path, source.as_ref(), None, context)
                    .map(|r| Self::Result(Box::new(r)))
            }
            PictureTarget::Document {
                path,
                fingerprint,
                digest,
                selection,
                ..
            } => result::ResultPictures::open(path, None, Some((*fingerprint, digest)), context)
                .map(|r| Self::Result(Box::new(r.with_layer_selection(*selection, digest)))),
        }
    }

    /// Reopens an idle reference or checks the current file.
    fn resume(&mut self, context: &Context<'_>) -> Outcome<()> {
        match self {
            Self::Reference(open) => open
                .reader
                .resume(&|| context.superseded())
                .map_err(|error| Stopped::from_reference(&error)),
            _ => self.check(),
        }
    }

    /// Checks reference bytes before using a cached frame from them.
    fn verify_cached_frame(&mut self, index: u64, context: &Context<'_>) -> Outcome<()> {
        if let Self::Reference(reference) = self {
            reference
                .reader
                .verify_record(index, &|| context.superseded())
                .map_err(|error| Stopped::from_reference(&error))?;
        }
        Ok(())
    }

    /// Releases the decoding session, keeping the file open.
    fn rest(&mut self) {
        match self {
            Self::Source(s) => s.rest(),
            Self::Reference(_) => {}
            Self::Result(r) => r.rest(),
        }
    }

    /// Whether the file is still the one opened; `Err` closes it.
    fn check(&self) -> Outcome<()> {
        match self {
            Self::Source(s) => s.check(),
            Self::Reference(r) => r
                .reader
                .unchanged()
                .map_err(|error| Stopped::from_reference(&error)),
            Self::Result(r) => r.check(),
        }
    }

    const fn origin(&self) -> PictureOrigin {
        match self {
            Self::Source(_) | Self::Reference(_) => PictureOrigin::Source,
            Self::Result(r) if r.is_document() => PictureOrigin::Document,
            Self::Result(_) => PictureOrigin::Result,
        }
    }

    fn check_document(&self) -> Outcome<()> {
        match self {
            Self::Reference(_) => self.check(),
            Self::Result(r) if r.is_document() => r.check(),
            _ => Ok(()),
        }
    }

    fn frame_count(&self) -> Option<u64> {
        match self {
            Self::Source(s) => s.frame_count(),
            Self::Reference(r) => Some(r.reader.frames()),
            Self::Result(r) => r.frame_count(),
        }
    }

    fn time(&self, index: u64) -> Option<MediaTime> {
        match self {
            Self::Source(s) => s.time(index),
            Self::Reference(r) => r.reader.time(index),
            Self::Result(r) => r.time(index),
        }
    }

    fn basis(&self, frame: &Frame<'_>) -> Outcome<ColorBasis> {
        let (w, h) = frame.size();
        let matrix = match self {
            Self::Source(s) => s.matrix(),
            Self::Reference(r) => {
                let domain = r.reader.domain();
                let full_range = domain.full_range.ok_or_else(|| {
                    Stopped::unavailable(
                        PictureFailure::Unsupported,
                        "RGB preview requires a declared color range. Select a native plane to inspect samples.",
                    )
                })?;
                document::display_matrix(
                    full_range,
                    domain.transfer.unwrap_or(2),
                    domain.matrix.unwrap_or(2),
                    frame.chroma.is_none(),
                )?
            }
            Self::Result(r) => r.matrix(),
        };
        Ok(picture::basis(
            matrix,
            frame.chroma.is_none(),
            u32::try_from(w).unwrap_or(u32::MAX),
            u32::try_from(h).unwrap_or(u32::MAX),
        ))
    }

    /// The frames in one second, for the poster rule.
    fn second(&self) -> u64 {
        match self {
            Self::Source(s) => s.second(),
            Self::Reference(r) => r.reader.second(),
            Self::Result(r) => r.second(),
        }
    }

    /// Makes `index` the next frame [`Self::next`] returns.
    fn prepare(&mut self, grain: GrainPolicy) {
        if let Self::Result(result) = self {
            result.choose_grain(grain);
        }
    }

    fn seek(&mut self, context: &Context<'_>, index: u64, grain: GrainPolicy) -> Outcome<()> {
        match self {
            Self::Source(s) => s.seek(context, index),
            Self::Reference(r) => {
                if index >= r.reader.frames() {
                    return Err(out_of_range(index, Some(r.reader.frames())));
                }
                r.next = index;
                Ok(())
            }
            Self::Result(r) => r.seek(context, index, grain),
        }
    }

    fn decode_at(
        &mut self,
        context: &Context<'_>,
        index: u64,
        grain: GrainPolicy,
    ) -> Outcome<Decoded> {
        self.seek(context, index, grain)?;
        match self.next(context)? {
            Some((at, decoded)) if at == index => Ok(decoded),
            Some((at, _)) => Err(Stopped::unavailable(
                PictureFailure::Unreadable,
                format!(
                    "The decoder returned output {}. Expected output {}.",
                    number(at),
                    number(index)
                ),
            )),
            None => Err(out_of_range(index, self.frame_count())),
        }
    }

    /// The next frame and its index; `None` after the last.
    fn next(&mut self, context: &Context<'_>) -> Outcome<Option<(u64, Decoded)>> {
        match self {
            Self::Source(s) => s.next(context),
            Self::Reference(r) => {
                let ordinal = r.next;
                if ordinal >= r.reader.frames() {
                    return Ok(None);
                }
                let planes = r
                    .reader
                    .read_at(ordinal, &|| context.superseded())
                    .map_err(|error| Stopped::from_reference(&error))?;
                r.next += 1;
                let format = r.reader.format();
                Ok(Some((
                    ordinal,
                    Decoded::Planes {
                        planes,
                        sizes: format
                            .plane_sizes()
                            .map(|(width, height)| (width as usize, height as usize)),
                        bit_depth: format.bit_depth,
                    },
                )))
            }
            Self::Result(r) => r.next(context),
        }
    }

    /// The representative frame: one second in, or the last of a shorter
    /// stream. Without a known count the frames up to it are read.
    fn poster(
        &mut self,
        context: &Context<'_>,
        grain: GrainPolicy,
    ) -> Outcome<(u64, Option<Decoded>)> {
        let wanted = self.second();
        if let Some(count) = self.frame_count() {
            return match count.checked_sub(1) {
                Some(last) => Ok((wanted.min(last), None)),
                None => Err(Stopped::unavailable(
                    PictureFailure::OutOfRange,
                    "the stream has no frames",
                )),
            };
        }
        self.seek(context, 0, grain)?;
        let mut last = None;
        while last.as_ref().is_none_or(|(index, _)| *index < wanted) {
            match self.next(context)? {
                Some(frame) => last = Some(frame),
                None => break,
            }
        }
        last.map(|(index, decoded)| (index, Some(decoded)))
            .ok_or_else(|| {
                Stopped::unavailable(PictureFailure::OutOfRange, "the stream has no frames")
            })
    }
}

/// An open target.
struct Entry {
    key: PictureTarget,
    target: Target,
    /// The poster's index, once chosen.
    poster: Option<u64>,
    /// Unique to this open. A frame decoded by an earlier open of the same
    /// path can come from another file.
    opening: u64,
}

#[derive(Default)]
struct Previews {
    /// Open files, the most recently used last.
    targets: Vec<Entry>,
    cache: cache::Cache<PictureTarget>,
    recent: Recent,
    filmstrip: filmstrip::Writer,
    canvas: Option<canvas::Retained>,
    /// The decoded outputs of the comparison row last asked for.
    pair: compare::Pair,
    /// The side of the current comparison row whose file changed.
    changed_side: Option<Side>,
}

/// The open entry for `target`, opened or checked now.
fn open<'a>(
    targets: &'a mut Vec<Entry>,
    cache: &mut cache::Cache<PictureTarget>,
    target: &PictureTarget,
    context: &Context<'_>,
) -> Outcome<&'a mut Entry> {
    open_for(targets, cache, target, context, false)
}

/// [`open`]. In a comparison `row`, an open output that changed is a change:
/// the row ends, and its other side does not answer alone.
fn open_for<'a>(
    targets: &'a mut Vec<Entry>,
    cache: &mut cache::Cache<PictureTarget>,
    target: &PictureTarget,
    context: &Context<'_>,
    row: bool,
) -> Outcome<&'a mut Entry> {
    if let Some(at) = targets.iter().position(|entry| entry.key == *target) {
        let mut entry = targets.remove(at);
        let resumed = match &entry.target {
            Target::Result(result) if row => result.check_row(),
            _ => entry.target.resume(context),
        };
        match resumed {
            Ok(()) => targets.push(entry),
            Err(stopped) => {
                // The next request verifies a reference again. Keep its index and pictures.
                // Another target answers a change as unreadable, so it opens again.
                if let Target::Reference(open) = &mut entry.target
                    && !matches!(
                        stopped,
                        Stopped::Unavailable(PictureFailure::SourceChanged, _)
                    )
                {
                    open.reader.release();
                    targets.insert(at, entry);
                } else {
                    cache.forget(target);
                }
                return Err(stopped);
            }
        }
    } else {
        static OPENINGS: AtomicU64 = AtomicU64::new(0);
        let opened = Target::open(target, context)?;
        cache.forget(target);
        targets.push(Entry {
            key: target.clone(),
            target: opened,
            poster: None,
            opening: OPENINGS.fetch_add(1, Ordering::Relaxed),
        });
        if targets.len() > OPEN_TARGETS {
            // Closing kills its `ffmpeg` and stops its decoder.
            cache.forget(&targets.remove(0).key);
        }
    }
    // Two files keep their sessions (a source and its result, compared);
    // the others keep only their index and file.
    let resting = targets.len().saturating_sub(ACTIVE_SESSIONS);
    for entry in &mut targets[..resting] {
        entry.target.rest();
    }
    targets
        .last_mut()
        .ok_or_else(|| Stopped::unavailable(PictureFailure::Unreadable, "no open file"))
}

impl Previews {
    /// Serves one request and sends its refusal, if it has one.
    #[allow(clippy::too_many_lines)]
    fn serve(&mut self, context: &Context<'_>, mut request: Request) {
        let mut files = request.resolve();
        self.changed_side = None;
        // A comparison row and a single picture do not keep decoded
        // pictures for each other.
        let target = match &request {
            Request::Picture { target, .. }
            | Request::Play { target, .. }
            | Request::Scope { target, .. }
            | Request::Sample { target, .. } => {
                self.pair = compare::Pair::default();
                Some(target.clone())
            }
            _ => {
                self.recent = Recent::default();
                None
            }
        };
        // The last frame shown, for a playback request.
        let mut played = None;
        let mut played_pair: Option<compare::PlaySummary> = None;
        let answer = match request {
            Request::Picture {
                target,
                frame,
                display,
                ..
            } => self.picture(context, &target, frame, display),
            Request::Play {
                target,
                from,
                display,
                thumbnails,
                ..
            } => {
                self.filmstrip.wanted = thumbnails.then_some(context.generation);
                let last = played.insert(None);
                self.play(context, &target, from, display, last)
            }
            Request::Scope { target, query, .. } => self.scope(context, &target, &query),
            Request::Sample {
                target,
                frame,
                grain,
                point,
                ..
            } => match frame {
                PictureFrame::Index { index } => self.sample(context, &target, index, grain, point),
                PictureFrame::Canvas { key } => self.canvas_sample(context, &target, key, point),
                PictureFrame::Poster
                | PictureFrame::Filmstrip { .. }
                | PictureFrame::SavedThumbnail { .. } => Err(Stopped::unavailable(
                    PictureFailure::InvalidRequest,
                    "Select a document picture.",
                )),
            },
            Request::Canvases { sides, point, .. } => {
                canvas::compare(context, &sides, point, &mut self.changed_side, &mut files)
            }
            Request::Pair {
                sides,
                content,
                display,
                ..
            } => self.pair_pictures(context, &sides, content, display),
            Request::PairPlay { request } => {
                let summary = played_pair.insert(compare::PlaySummary::default());
                self.pair_play(context, &request, summary)
            }
            Request::PairSample {
                sides,
                grain,
                point,
                difference,
                ..
            } => self.pair_sample(context, &sides, grain, point, difference),
            Request::Stop => return,
        };
        self.release_references();
        self.release_closed_canvas();
        let Err(Stopped::Unavailable(code, message)) = answer else {
            return;
        };
        match &target {
            Some(target) if code == PictureFailure::SourceChanged => {
                self.recent.forget_matching(|entry| entry == target);
            }
            // A row that failed keeps no decoded picture.
            None => self.pair = compare::Pair::default(),
            Some(_) => {}
        }
        // The answer names the file of a side. A single target has no side.
        let side = match &target {
            Some(_) => None,
            None => self.changed_side.or(match files {
                [Some(_), None] => Some(Side::A),
                [None, Some(_)] => Some(Side::B),
                _ => None,
            }),
        };
        let file = match side {
            Some(side) => files[side as usize].clone(),
            None if target.is_some() => files[0].clone(),
            None => None,
        };
        let generation = context.generation;
        let refused = context.event(Event::PictureUnavailable {
            generation,
            code,
            message,
            file,
            side,
        });
        // A newer request drops the refusal. The playback that it replaced
        // still ends, also when the refusal and the request arrive together.
        if !refused {
            if let Some(frame) = played {
                context.event(Event::PlaybackEnded { generation, frame });
            } else if let Some(summary) = played_pair {
                context.event(Event::ComparePlaybackEnded {
                    generation,
                    row: summary.last_row,
                    reason: PairPlaybackEndReason::Stopped,
                    displayed: summary.displayed,
                    dropped: summary.dropped,
                });
            }
        }
    }

    // Close reference handles before the caller can act on the reply.
    fn release_references(&mut self) {
        for entry in &mut self.targets {
            if let Target::Reference(reference) = &mut entry.target {
                reference.reader.release();
            }
        }
    }

    fn close_document(&mut self, document: u64) {
        let matches = |target: &PictureTarget| matches!(target, PictureTarget::Document { document: id, .. } if *id == document);
        self.targets.retain(|entry| !matches(&entry.key));
        self.cache.forget_matching(matches);
        self.recent.forget_matching(matches);
        self.pair.forget_matching(matches);
        self.release_closed_canvas();
    }

    fn release_closed_canvas(&mut self) {
        self.canvas.take_if(|canvas| {
            !self
                .targets
                .iter()
                .any(|entry| entry.opening == canvas.opening)
        });
    }

    fn picture(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        frame: PictureFrame,
        display: Display,
    ) -> Outcome<()> {
        let grain = display.options.grain;
        let saved_only = matches!(frame, PictureFrame::SavedThumbnail { .. });
        let foreground = !saved_only && !matches!(frame, PictureFrame::Filmstrip { .. });
        if foreground {
            self.recent.prepare(target, grain);
        }
        display.check(target)?;
        let entry = open(&mut self.targets, &mut self.cache, target, context)?;
        entry.target.prepare(grain);
        let (index, decoded) = match (frame, entry.poster) {
            (PictureFrame::Canvas { key }, _) => {
                return canvas::show(&mut self.canvas, context, entry, key, display);
            }
            (
                PictureFrame::Index { index }
                | PictureFrame::Filmstrip { index }
                | PictureFrame::SavedThumbnail { index },
                _,
            )
            | (PictureFrame::Poster, Some(index)) => (index, None),
            (PictureFrame::Poster, None) => {
                let (index, decoded) = entry.target.poster(context, grain)?;
                entry.poster = Some(index);
                (index, decoded)
            }
        };
        let open = &mut entry.target;
        let thumbnails = match &*open {
            Target::Result(result)
                if !foreground
                    && !display.planar
                    && display.view == PictureView::Fit
                    && display.size == PictureBox::FILMSTRIP
                    && display.options.surface == PictureSurface::Rgb =>
            {
                result.thumbnails.clone()
            }
            _ => None,
        };
        let cached = self
            .cache
            .get(target, index, display)
            .or_else(|| thumbnails.as_ref()?.get(index, grain));
        if let Some((mut header, pixels)) = cached {
            open.verify_cached_frame(index, context)?;
            header.generation = context.generation;
            header.frame_count = open.frame_count();
            open.check_document()?;
            self.release_references();
            context.picture(header, pixels);
            return Ok(());
        }
        if saved_only {
            return Err(Stopped::unavailable(
                PictureFailure::OutOfRange,
                "The thumbnail is not saved.",
            ));
        }
        let decoded = if let Some(decoded) = decoded {
            decoded
        } else if let Some(cached) = self.recent.get(target, index, grain) {
            open.verify_cached_frame(index, context)?;
            cached
        } else {
            open.decode_at(context, index, grain)?
        };
        context.check()?;
        open.check_document()?;
        let previous = self.cache.previous(target, index, display);
        let (header, pixels) =
            render(open, index, &decoded, display, context.generation, previous)?;
        open.check_document()?;
        if foreground {
            self.recent.keep(target, grain, &decoded);
        }
        if let Some(cache) = thumbnails {
            let _ = cache.put(&header, &pixels);
        }
        self.cache.put(target.clone(), display, &header, &pixels);
        self.release_references();
        context.picture(header, pixels);
        Ok(())
    }

    fn native_picture(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        ordinal: u64,
        grain: GrainPolicy,
    ) -> Outcome<Arc<DocumentPicture>> {
        self.recent.prepare(target, grain);
        if !matches!(target, PictureTarget::Document { .. }) {
            return Err(Stopped::unavailable(
                PictureFailure::InvalidRequest,
                "Select a document to inspect samples.",
            ));
        }
        let open = &mut open(&mut self.targets, &mut self.cache, target, context)?.target;
        open.prepare(grain);
        let decoded = match self.recent.get(target, ordinal, grain) {
            Some(decoded) => decoded,
            None => open.decode_at(context, ordinal, grain)?,
        };
        let Decoded::Document(picture) = &decoded else {
            return Err(Stopped::unavailable(
                PictureFailure::Unreadable,
                "The decoder did not return a document picture.",
            ));
        };
        context.check()?;
        open.check_document()?;
        self.recent.keep(target, grain, &decoded);
        Ok(Arc::clone(picture))
    }

    fn scope(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        query: &studio_domain::preview::scopes::ScopeQuery,
    ) -> Outcome<()> {
        use studio_domain::preview::scopes::{PAGE_COLUMNS, SignalScope};
        let picture = self.native_picture(context, target, query.output.ordinal, query.grain)?;
        if picture.output != query.output || picture.info() != Some(query.info) {
            return Err(Stopped::unavailable(
                PictureFailure::InvalidRequest,
                "The output or its color information differs. Select the picture again.",
            ));
        }
        let frame = crate::stream::frame(&picture.picture).ok_or_else(|| {
            Stopped::unavailable(PictureFailure::Unreadable, "Cannot read the native planes.")
        })?;
        let SignalScope {
            mut histogram,
            columns,
            ..
        } = crate::picture::scopes::measure(&frame, query.plane, query.region, &|| {
            context.superseded()
        })
        .map_err(|error| match error {
            studio_domain::analysis::AnalysisFailure::Cancelled => Stopped::Superseded,
            studio_domain::analysis::AnalysisFailure::InvalidRequest => Stopped::unavailable(
                PictureFailure::InvalidRequest,
                "Select a nonempty region in the visible plane.",
            ),
            _ => Stopped::unavailable(
                PictureFailure::Unsupported,
                "Cannot measure this plane or region.",
            ),
        })?;
        let open = &mut open(&mut self.targets, &mut self.cache, target, context)?.target;
        let mut hdr = match (target, &mut *open) {
            (PictureTarget::Document { selection, .. }, Target::Result(input)) => {
                input.replay_file().ok().and_then(|(file, len)| {
                    crate::inspect::layers::output_hdr(file, len, *selection, query.output, &|| {
                        context.superseded()
                    })
                })
            }
            _ => None,
        };
        for (index, chunk) in columns.chunks(PAGE_COLUMNS).enumerate() {
            context.check()?;
            open.check_document()?;
            if !context.event(Event::PictureScope {
                generation: context.generation,
                query: Box::new(*query),
                first: u32::try_from(index * PAGE_COLUMNS).map_err(|_| {
                    Stopped::unavailable(PictureFailure::Unsupported, "The plane is too wide.")
                })?,
                page: SignalScope {
                    hdr: hdr.take(),
                    histogram: std::mem::take(&mut histogram),
                    columns: chunk.to_vec(),
                },
            }) {
                return Err(Stopped::Superseded);
            }
        }
        Ok(())
    }

    fn sample(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        ordinal: u64,
        grain: GrainPolicy,
        point: SamplePoint,
    ) -> Outcome<()> {
        let picture = self.native_picture(context, target, ordinal, grain)?;
        let color = picture.sample(point)?;
        context.event(Event::PictureSample {
            generation: context.generation,
            ordinal,
            grain,
            point,
            color,
        });
        Ok(())
    }

    fn play(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        from: u64,
        display: Display,
        last: &mut Option<u64>,
    ) -> Outcome<()> {
        self.play_with(
            context,
            target,
            from,
            display,
            last,
            &mut |header, pixels| {
                context.picture(header, pixels);
            },
        )
    }

    /// Plays and reports the end. `last` gets the last frame shown.
    fn play_with(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        from: u64,
        display: Display,
        last: &mut Option<u64>,
        show: &mut dyn FnMut(PictureHeader, Vec<u8>),
    ) -> Outcome<()> {
        let played = self.playback(context, target, from, display, last, show);
        self.finish_playback(context, target, *last, played)
    }

    fn finish_playback(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        last: Option<u64>,
        played: Outcome<()>,
    ) -> Outcome<()> {
        self.release_references();
        match played {
            Err(error @ Stopped::Unavailable(..))
                if last.is_none()
                    || matches!(
                        target,
                        PictureTarget::Document { .. } | PictureTarget::Reference { .. }
                    ) =>
            {
                Err(error)
            }
            _ => {
                if !context.shared.lock().closed {
                    context.event(Event::PlaybackEnded {
                        generation: context.generation,
                        frame: last,
                    });
                }
                Ok(())
            }
        }
    }

    fn playback(
        &mut self,
        context: &Context<'_>,
        target: &PictureTarget,
        from: u64,
        display: Display,
        last: &mut Option<u64>,
        show: &mut dyn FnMut(PictureHeader, Vec<u8>),
    ) -> Outcome<()> {
        let grain = display.options.grain;
        self.recent.prepare(target, grain);
        display.check(target)?;
        let open = &mut open(&mut self.targets, &mut self.cache, target, context)?.target;
        open.prepare(grain);
        // A reference knows its frame count. A start outside it is not a timing problem.
        if matches!(open, Target::Reference(_))
            && open.frame_count().is_some_and(|count| from >= count)
        {
            return Err(out_of_range(from, open.frame_count()));
        }
        if let Target::Result(result) = open
            && result.is_document()
        {
            result.seek(context, from, grain)?;
            return play_document(
                (&mut self.recent, &mut self.filmstrip),
                context,
                (target, result),
                from,
                display,
                last,
                show,
            );
        }
        let Some(clock) = open.time(from) else {
            let message = match target {
                PictureTarget::Reference { .. } => {
                    "The reference has no declared playback timing. You can still inspect individual frames."
                }
                _ => "The stream has no playback timing. Provide the source for an Annex B result.",
            };
            return Err(Stopped::unavailable(PictureFailure::NoTiming, message));
        };
        open.seek(context, from, grain)?;
        let mut started = None;
        let mut shown = Instant::now();
        // The newest frame that was skipped as late. Playback must still end
        // on the stream's last frame, so it is sent if nothing follows it.
        let mut skipped = None;
        loop {
            context.check()?;
            let Some((index, decoded)) = open.next(context)? else {
                if let Some((index, decoded)) = skipped.take() {
                    let (header, pixels) =
                        render(open, index, &decoded, display, context.generation, None)?;
                    open.check_document()?;
                    show(header, pixels);
                    *last = Some(index);
                }
                open.check_document()?;
                if last.is_none() {
                    return Err(out_of_range(from, open.frame_count()));
                }
                return Ok(());
            };
            let offset = elapsed(clock, open.time(index));
            let next_offset = elapsed(clock, open.time(index + 1));
            let now = Instant::now();
            // Opening the decoder and obtaining the first output are startup time.
            let start = *started.get_or_insert(now);
            let due = start.checked_add(offset).unwrap_or(now);
            let next_due = start.checked_add(next_offset).unwrap_or(due);
            if last.is_some() && now >= next_due && now < shown + MIN_PLAYBACK_INTERVAL {
                skipped = Some((index, decoded));
                continue;
            }
            skipped = None;
            let (header, pixels) =
                render(open, index, &decoded, display, context.generation, None)?;
            if !context.wait_until(due) {
                return Err(Stopped::Superseded);
            }
            open.check_document()?;
            show(header, pixels);
            *last = Some(index);
            shown = Instant::now();
        }
    }
}

/// Plays `result`, which is at output `from`. A second thread decodes ahead,
/// because a decoder gives pictures in bursts.
fn play_document(
    (recent, filmstrip): (&mut Recent, &mut filmstrip::Writer),
    context: &Context<'_>,
    (target, result): (&PictureTarget, &mut result::ResultPictures),
    from: u64,
    display: Display,
    last: &mut Option<u64>,
    show: &mut dyn FnMut(PictureHeader, Vec<u8>),
) -> Outcome<()> {
    let grain = display.options.grain;
    let thumbnails = result.thumbnails.clone();
    let unchanged = result.document_check()?;
    let first = result.next(context)?;
    unchanged()?;
    let Some((index, decoded)) = first else {
        return Err(out_of_range(from, result.frame_count()));
    };
    let shown_bytes = decoded.bytes();
    let first = (index, decoded, result.frame_count());
    let (sender, pictures) = mpsc::sync_channel(READ_AHEAD_PICTURES);
    let (taken, freed) = mpsc::channel();
    let decoding = Context {
        next_progress: Cell::default(),
        ..*context
    };
    thread::scope(|scope| {
        // Each return drops these ends. A full queue would otherwise keep the
        // decode thread, and the scope would wait for it.
        let (pictures, taken) = (pictures, taken);
        thread::Builder::new()
            .name("studio-decode-ahead".to_owned())
            .stack_size(JOB_STACK_BYTES)
            .spawn_scoped(scope, move || {
                crate::job::run_or_exit(|| {
                    let mut queued = shown_bytes;
                    while let Some(next) = result.next(&decoding).transpose() {
                        let next =
                            next.map(|(index, picture)| (index, picture, result.frame_count()));
                        let failed = next.is_err();
                        let bytes = next.as_ref().map_or(0, |(_, picture, _)| picture.bytes());
                        if !wait_for_room(&mut queued, bytes, &freed) {
                            break;
                        }
                        if sender.send(next).is_err() || failed {
                            break;
                        }
                    }
                });
            })
            .map_err(|e| {
                Stopped::unavailable(
                    PictureFailure::Unreadable,
                    format!("Cannot start the playback thread. {e}"),
                )
            })?;
        let mut clock = DocumentClock::default();
        let mut start: Option<Instant> = None;
        let mut next = Some(Ok(first));
        while let Some(item) = next {
            context.check()?;
            let (index, decoded, count) = item?;
            let Decoded::Document(picture) = &decoded else {
                break;
            };
            unchanged()?;
            filmstrip.offer(thumbnails.as_ref(), display.options, picture);
            let offset = clock.advance(
                picture.output.unit_offset,
                picture.time,
                picture.output.interval,
            );
            let (header, pixels) = render_frame(
                FrameSource::Document(picture),
                count,
                display,
                context.generation,
                None,
            )?;
            // After a long delay the time continues near the late picture. To
            // catch up would send the next pictures faster than the window can
            // draw them. A short delay, such as a late timer, must not add up.
            let now = Instant::now();
            let begin = start.map_or(now, |start| {
                now.checked_sub(offset.saturating_add(MAX_PLAYBACK_DELAY))
                    .map_or(start, |earliest| earliest.max(start))
            });
            start = Some(begin);
            let due = begin.checked_add(offset).unwrap_or(now);
            if !context.wait_until(due) {
                return Err(Stopped::Superseded);
            }
            unchanged()?;
            recent.keep(target, grain, &decoded);
            // The wait gave the thumbnail of this picture time to finish.
            for (header, pixels) in filmstrip.ready(context.generation) {
                context.thumbnail(header, pixels);
            }
            show(header, pixels);
            *last = Some(index);
            // The decode thread can have ended.
            let _ = taken.send(decoded.bytes());
            next = pictures.recv().ok();
        }
        unchanged()
    })
}

/// Waits until `bytes` more fit in the read-ahead. A larger picture waits
/// until it is the only one. Returns false when the player stopped.
fn wait_for_room(queued: &mut usize, bytes: usize, freed: &mpsc::Receiver<usize>) -> bool {
    while *queued > 0 && *queued + bytes > READ_AHEAD_BYTES {
        let Ok(taken) = freed.recv() else {
            return false;
        };
        *queued -= taken;
    }
    *queued += bytes;
    true
}

#[derive(Default)]
struct DocumentClock {
    /// The unit and the signalled interval of the last picture.
    previous: Option<(u64, Option<MediaTime>)>,
    /// The first known time and the offset at which that picture was due.
    anchor: Option<(MediaTime, Duration)>,
    /// The last known time and the number of pictures from it to the next one.
    known: Option<(MediaTime, u32)>,
    /// The step of one picture between the last two known times.
    step: Option<Duration>,
    offset: Duration,
}

impl DocumentClock {
    fn advance(
        &mut self,
        unit: u64,
        time: Option<MediaTime>,
        interval: Option<MediaTime>,
    ) -> Duration {
        if let Some((previous_unit, previous_interval)) = self.previous {
            self.offset = if let Some(((first, due), time)) = self.anchor.zip(time) {
                // A picture with a known time ends the drift of the pictures
                // without one. A reversed time is already due.
                exact_elapsed(first, time)
                    .map_or(self.offset, |gap| due.saturating_add(gap).max(self.offset))
            } else {
                let gap = previous_interval
                    .and_then(|step| {
                        if previous_unit == unit {
                            Some(Duration::ZERO)
                        } else {
                            exact_elapsed(MediaTime { num: 0, den: 1 }, step)
                        }
                    })
                    .or(self.step)
                    .unwrap_or(ASSUMED_INTERVAL);
                self.offset.saturating_add(gap)
            };
        }
        if let (None, Some(time)) = (self.anchor, time) {
            self.anchor = Some((time, self.offset));
        }
        self.previous = Some((unit, interval));
        self.measure(time);
        self.offset
    }

    /// Measures the step that the pictures without a time repeat.
    fn measure(&mut self, time: Option<MediaTime>) {
        self.known = match (time, self.known) {
            (Some(time), known) => {
                self.step = known
                    .and_then(|(last, pictures)| Some(exact_elapsed(last, time)? / pictures))
                    .filter(|step| !step.is_zero() && *step <= MAX_REPEATED_STEP)
                    .or(self.step);
                Some((time, 1))
            }
            (None, known) => known.map(|(last, pictures)| (last, pictures.saturating_add(1))),
        };
    }
}

fn exact_elapsed(start: MediaTime, end: MediaTime) -> Option<Duration> {
    let a = u128::from(start.num) * u128::from(end.den);
    let b = u128::from(end.num) * u128::from(start.den);
    let den = u128::from(start.den) * u128::from(end.den);
    let delta = b.checked_sub(a)?;
    let secs = u64::try_from(delta.checked_div(den)?).ok()?;
    // Both inputs use u64, but their denominator product can exhaust u128.
    let nanos = (delta % den).checked_mul(1_000_000_000)?.checked_div(den)?;
    Some(Duration::new(secs, u32::try_from(nanos).ok()?))
}

/// The time from `start` to `time`; zero when unknown or earlier.
fn elapsed(start: MediaTime, time: Option<MediaTime>) -> Duration {
    let seconds = |t: MediaTime| {
        #[allow(clippy::cast_precision_loss)]
        let s = t.num as f64 / t.den.max(1) as f64;
        s
    };
    time.map_or(Duration::ZERO, |time| {
        Duration::try_from_secs_f64(seconds(time) - seconds(start)).unwrap_or(Duration::ZERO)
    })
}

fn render_surface(
    frame: &Frame<'_>,
    display: Display,
    previous: Option<(&PictureHeader, &[u8])>,
    rgb: impl FnOnce() -> Outcome<ColorBasis>,
) -> Outcome<(picture::Rendered, (usize, usize), ColorBasis)> {
    let Display { view, size, .. } = display;
    Ok(if let Some(channel) = display.plane() {
        let plane = frame.plane(channel).ok_or_else(|| {
            Stopped::unavailable(
                PictureFailure::Unsupported,
                "The picture has no selected plane.",
            )
        })?;
        let rendered = picture::render_plane(plane, frame.bit_depth, view, size);
        let basis = ColorBasis {
            matrix: ColorMatrix::Monochrome,
            assumed: false,
        };
        (rendered, plane.size(), basis)
    } else {
        let basis = rgb()?;
        (
            picture::render_rgb(frame, basis, view, size, previous),
            frame.size(),
            basis,
        )
    })
}

fn render(
    open: &Target,
    index: u64,
    decoded: &Decoded,
    display: Display,
    generation: u64,
    previous: Option<(&PictureHeader, &[u8])>,
) -> Outcome<(PictureHeader, Vec<u8>)> {
    let mut display = display;
    if let Target::Reference(reference) = open {
        display.options.grain = reference.grain;
    }
    let source = match decoded {
        Decoded::Document(picture) => FrameSource::Document(picture),
        _ => FrameSource::Other(open, decoded, index),
    };
    render_frame(source, open.frame_count(), display, generation, previous)
}

#[derive(Clone, Copy)]
enum FrameSource<'a> {
    Document(&'a DocumentPicture),
    Other(&'a Target, &'a Decoded, u64),
}

fn render_frame(
    source: FrameSource<'_>,
    frame_count: Option<u64>,
    display: Display,
    generation: u64,
    previous: Option<(&PictureHeader, &[u8])>,
) -> Outcome<(PictureHeader, Vec<u8>)> {
    let (frame, origin, index, time, output, document_info) = match source {
        FrameSource::Document(picture) => {
            let info = picture.info().ok_or_else(|| {
                Stopped::unavailable(
                    PictureFailure::Unreadable,
                    "The decoder returned invalid geometry.",
                )
            })?;
            (
                crate::stream::frame(&picture.picture),
                PictureOrigin::Document,
                picture.output.ordinal,
                picture.time,
                Some(picture.output),
                Some(Box::new(info)),
            )
        }
        FrameSource::Other(open, decoded, index) => (
            decoded.frame(),
            open.origin(),
            index,
            open.time(index),
            None,
            None,
        ),
    };
    let frame = frame.ok_or_else(|| {
        Stopped::unavailable(
            PictureFailure::Unreadable,
            "the frame's planes are inconsistent",
        )
    })?;
    let basis = || match source {
        FrameSource::Document(picture) => picture.basis(&frame),
        FrameSource::Other(open, ..) => open.basis(&frame),
    };
    let options = display.options;
    let planes = document_info.as_deref().and_then(|info| {
        if !display.planar || options.surface != PictureSurface::Rgb {
            return None;
        }
        let (w, h) = frame.size();
        let (ow, oh, view) = picture::layout(w, h, display.view, display.size);
        if (w, h) != (ow, oh)
            || !matches!(view, PictureView::Fit | PictureView::Native { x: 0, y: 0 })
        {
            return None;
        }
        let width = u16::try_from(w).ok()?;
        let height = u16::try_from(h).ok()?;
        let len = info.planar_len(u32::from(width), u32::from(height))?;
        let pixels = frame.packed_planes(len as usize)?;
        Some(picture::Rendered {
            pixels,
            width,
            height,
            view,
        })
    });
    let planar = planes.is_some();
    let (rendered, (w, h), basis) = if let Some(rendered) = planes {
        (rendered, frame.size(), basis()?)
    } else {
        render_surface(&frame, display, previous, basis)?
    };
    let header = PictureHeader {
        planar,
        generation,
        origin,
        frame: index,
        output,
        options,
        document_info,
        time,
        frame_count,
        width: rendered.width,
        height: rendered.height,
        frame_width: u32::try_from(w).unwrap_or(u32::MAX),
        frame_height: u32::try_from(h).unwrap_or(u32::MAX),
        view: rendered.view,
        basis,
    };
    Ok((header, rendered.pixels))
}

fn out_of_range(index: u64, count: Option<u64>) -> Stopped {
    let index = number(index);
    Stopped::unavailable(
        PictureFailure::OutOfRange,
        match count {
            Some(count) => format!("there is no frame {index}; the stream has {count}"),
            None => format!("there is no frame {index}; the stream ends before it"),
        },
    )
}

#[cfg(test)]
pub(crate) fn test_header(frame: u64) -> PictureHeader {
    use studio_domain::preview::{ColorBasis, ColorMatrix, PictureOrigin};
    PictureHeader {
        planar: false,
        generation: 0,
        origin: PictureOrigin::Result,
        output: None,
        options: PictureOptions::default(),
        document_info: None,
        frame,
        time: None,
        frame_count: None,
        width: 1,
        height: 1,
        frame_width: 1,
        frame_height: 1,
        view: PictureView::Fit,
        basis: ColorBasis {
            matrix: ColorMatrix::Bt709,
            assumed: true,
        },
    }
}

#[cfg(test)]
mod tests;
