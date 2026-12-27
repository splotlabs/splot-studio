// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The engine process client: one short-lived `splot-studio-engine worker`
//! process per request (the startup `Hello`, each probe, each job), one
//! long-lived `splot-studio-engine preview` process for pictures, and
//! `splot-studio-engine inspect` processes for read-only analysis documents.
//!
//! Commands are written from the caller's thread; events are read on a
//! dedicated thread and handed to a callback, so nothing here blocks the Slint
//! event loop except [`Worker::shutdown`], which is meant for after it. The
//! child is always reaped: by the reader thread once the event stream ends,
//! and, if the process keeps its output open, by killing it after a grace
//! period when the [`Worker`] is dropped or shut down.
//!
//! The reader hands off RGB buffers or owned decoder planes. Each process keeps
//! only its newest unclaimed picture in a [`PictureSlot`], and its newest
//! unclaimed comparison row in a [`PairSlot`].

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use slint::{Rgb8Pixel, SharedPixelBuffer};
use studio_domain::compare::{DifferenceHeader, PairHeader, SideRefusal};
use studio_domain::options::{EffectiveOption, FieldError, OptionDescriptor};
use studio_domain::preview::PictureHeader;
use studio_domain::protocol::{
    BuildIdentity, Capabilities, Command, Envelope, Event, PROTOCOL_VERSION, ProtocolError,
    read_event, write_command,
};
use studio_domain::settings::OutputKind;

use crate::analysis::BlockList;

/// The engine executable's file name stem.
pub const ENGINE_NAME: &str = "splot-studio-engine";

/// How long a worker whose input was closed may take to exit before it is
/// killed. Closing the input cancels a running job, which then removes its
/// temporary file; this leaves room for that.
pub const EXIT_GRACE: Duration = Duration::from_secs(5);

/// How long a process that closed its output may take to exit before it is
/// killed.
const STREAM_END_GRACE: Duration = Duration::from_secs(2);

/// How often an exiting process is checked while waiting for it.
const EXIT_POLL: Duration = Duration::from_millis(10);

/// Which kind of engine process to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `worker`: one handshake, probe or job, then it exits.
    Worker,
    /// `preview`: serves picture requests until its input closes.
    Preview,
    /// `inspect`: serves analysis documents until its input closes.
    Inspect,
}

impl Role {
    const fn arg(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Preview => "preview",
            Self::Inspect => "inspect",
        }
    }
}

#[derive(Clone)]
enum Pixels {
    Rgb(SharedPixelBuffer<Rgb8Pixel>),
    Planar(Arc<Planes>),
}

/// A validated full-resolution 4:2:0 payload, with no stride padding.
pub(crate) struct Planes {
    pub width: u32,
    pub height: u32,
    pub depth: u8,
    pub matrix: studio_domain::preview::ColorMatrix,
    pub data: Vec<u8>,
}

impl Planes {
    #[cfg(test)]
    pub(crate) fn chart(depth: u8, matrix: studio_domain::preview::ColorMatrix, seed: u16) -> Self {
        // Odd dimensions exercise both chroma edges and non-aligned uploads.
        let samples = (0..27).map(|i| (89 * i + seed) % (1 << depth));
        let data = if depth == 8 {
            samples.map(|s: u16| s.to_le_bytes()[0]).collect()
        } else {
            samples.flat_map(u16::to_le_bytes).collect()
        };
        Self {
            width: 5,
            height: 3,
            depth,
            matrix,
            data,
        }
    }

    fn slices(&self) -> [&[u8]; 3] {
        let n = (self.width * self.height) as usize * if self.depth == 8 { 1 } else { 2 };
        let (y, chroma) = self.data.split_at(n);
        let (u, v) = chroma.split_at(chroma.len() / 2);
        [y, u, v]
    }

    // Only for consumers that explicitly need CPU pixels, such as a report crop.
    pub fn rgb(&self) -> SharedPixelBuffer<Rgb8Pixel> {
        let [luma, cb, cr] = self.slices();
        let sample = |plane: &[u8], i: usize| {
            if self.depth == 8 {
                f32::from(plane[i])
            } else {
                f32::from(u16::from_le_bytes([plane[i * 2], plane[i * 2 + 1]]))
            }
        };
        let convert = studio_domain::preview::rgb_transform(self.depth, self.matrix);
        let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(self.width, self.height);
        let width = self.width as usize;
        for (i, dst) in pixels.make_mut_slice().iter_mut().enumerate() {
            let chroma = (i / width / 2) * width.div_ceil(2) + (i % width / 2);
            let [r, g, b] = convert(
                sample(luma, i),
                Some((sample(cb, chroma), sample(cr, chroma))),
            );
            *dst = Rgb8Pixel { r, g, b };
        }
        pixels
    }
}

/// One picture from the engine.
#[derive(Clone)]
pub struct Picture {
    /// The request it was sent under.
    pub request_id: u64,
    /// What the pixels are.
    pub header: PictureHeader,
    pixels: Pixels,
}

impl Picture {
    /// Wraps `bytes` (rows of R, G, B, no padding); `None` unless they are
    /// exactly what `header` promises.
    #[must_use]
    pub fn new(request_id: u64, header: PictureHeader, bytes: &[u8]) -> Option<Self> {
        let len = header.payload_len()? as usize;
        if header.planar || bytes.len() != len {
            return None;
        }
        let pixels = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
            bytes,
            u32::from(header.width),
            u32::from(header.height),
        );
        Some(Self {
            request_id,
            header,
            pixels: Pixels::Rgb(pixels),
        })
    }

    fn from_payload(request_id: u64, header: PictureHeader, data: Vec<u8>) -> Option<Self> {
        if !header.planar {
            return Self::new(request_id, header, &data);
        }
        if header.payload_len()? as usize != data.len() {
            return None;
        }
        let planes = Planes {
            width: u32::from(header.width),
            height: u32::from(header.height),
            depth: header.document_info.as_ref()?.bit_depth,
            matrix: header.basis.matrix,
            data,
        };
        Some(Self {
            request_id,
            header,
            pixels: Pixels::Planar(Arc::new(planes)),
        })
    }

    pub(crate) fn planes(&self) -> Option<&Arc<Planes>> {
        match &self.pixels {
            Pixels::Planar(planes) => Some(planes),
            Pixels::Rgb(_) => None,
        }
    }

    /// Obtain display RGB for snapshots and reports, converting planar playback on demand.
    #[must_use]
    pub fn rgb(&self) -> SharedPixelBuffer<Rgb8Pixel> {
        match &self.pixels {
            Pixels::Rgb(pixels) => pixels.clone(),
            Pixels::Planar(planes) => planes.rgb(),
        }
    }

    /// The memory its pixels take.
    #[must_use]
    pub fn bytes(&self) -> usize {
        match &self.pixels {
            Pixels::Rgb(pixels) => pixels.as_bytes().len(),
            Pixels::Planar(planes) => planes.data.len(),
        }
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picture")
            .field("request_id", &self.request_id)
            .field("header", &self.header)
            .finish_non_exhaustive()
    }
}

/// The pictures of one comparison row from the engine, their pixels
/// already in the window's format.
#[derive(Debug, Clone)]
pub struct PairPictures {
    /// The generation of the request they answer.
    pub generation: u64,
    /// For paired playback, the row index in the verified mapping.
    pub row: Option<u64>,
    /// The picture of side A.
    pub a: Option<Picture>,
    /// The picture of side B.
    pub b: Option<Picture>,
    /// The difference picture.
    pub difference: Option<DifferencePicture>,
    /// Why side A, then side B, has no picture.
    pub refused: [Option<SideRefusal>; 2],
}

/// A picture of exact sample differences.
#[derive(Clone)]
pub struct DifferencePicture {
    /// What the pixels are.
    pub header: DifferenceHeader,
    /// `header.width` x `header.height` RGB pixels.
    pub pixels: SharedPixelBuffer<Rgb8Pixel>,
}

impl std::fmt::Debug for DifferencePicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DifferencePicture")
            .field("header", &self.header)
            .finish_non_exhaustive()
    }
}

impl PairPictures {
    /// Splits `bytes` into the pictures `header` names; `None` unless they
    /// are exactly what it promises.
    #[must_use]
    pub fn new(request_id: u64, header: PairHeader, bytes: &[u8]) -> Option<Self> {
        let [a, b, difference] = header.payload_lens()?.map(|len| len as usize);
        if bytes.len() != a + b + difference {
            return None;
        }
        let (first, rest) = bytes.split_at(a);
        let (second, third) = rest.split_at(b);
        let side = |header: Option<Box<PictureHeader>>, bytes| match header {
            Some(header) => Picture::new(request_id, *header, bytes).map(Some),
            None => Some(None),
        };
        Some(Self {
            generation: header.generation,
            row: header.row,
            a: side(header.a, first)?,
            b: side(header.b, second)?,
            difference: header.difference.map(|header| DifferencePicture {
                header,
                pixels: SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                    third,
                    u32::from(header.width),
                    u32::from(header.height),
                ),
            }),
            refused: header.refused,
        })
    }

    /// The memory the pixels take.
    #[must_use]
    pub fn bytes(&self) -> usize {
        [&self.a, &self.b]
            .into_iter()
            .flatten()
            .map(Picture::bytes)
            .chain(
                self.difference
                    .iter()
                    .map(|picture| picture.pixels.as_bytes().len()),
            )
            .sum()
    }
}

/// The newest value a process sent that nobody has taken yet. A newer
/// value replaces an untaken one: pictures are never queued.
#[derive(Debug)]
pub struct Slot<T>(Arc<Mutex<Option<T>>>);

/// The newest picture of a process.
pub type PictureSlot = Slot<Picture>;
/// The newest comparison row of a process.
pub type PairSlot = Slot<PairPictures>;
/// The untaken thumbnails of the pictures that a playback decoded.
pub type ThumbnailSlot = Slot<Vec<Picture>>;

/// Most thumbnails waiting for the consumer.
const THUMBNAIL_BACKLOG: usize = 64;

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self(Arc::default())
    }
}

impl<T> Clone for Slot<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Slot<T> {
    /// Takes the newest value, if one is waiting.
    #[must_use]
    pub fn take(&self) -> Option<T> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    /// Stores `value`; `true` when the slot was empty, so the consumer
    /// needs telling.
    pub(crate) fn put(&self, value: T) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(value)
            .is_none()
    }
}

impl ThumbnailSlot {
    /// Adds a thumbnail unless too many wait; `true` when the slot was empty,
    /// so the consumer needs telling.
    fn add(&self, picture: Picture) -> bool {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let empty = slot.is_none();
        let waiting = slot.get_or_insert_default();
        if waiting.len() < THUMBNAIL_BACKLOG {
            waiting.push(picture);
        }
        empty
    }
}

/// What a worker or the journal writer hands to the session callback.
#[derive(Debug)]
pub enum Delivery {
    /// One event from the engine, other than a picture.
    Event(Envelope<Event>),
    /// The block records or the entropy symbols of a request, ready to show.
    Blocks {
        /// The request that the list answers.
        request_id: u64,
        /// The document of the frame.
        document: u64,
        /// The records or the symbols.
        list: BlockList,
    },
    /// A picture arrived: take the newest from this slot. Sent once for
    /// each run of pictures nobody took, so the consumer must always take
    /// it, or no further `Pictures` is delivered.
    Pictures(PictureSlot),
    /// A comparison row arrived: take the newest from this slot. The same
    /// rule as for [`Self::Pictures`] applies.
    Pairs(PairSlot),
    /// Thumbnails of played pictures arrived: take them all from this slot.
    /// The same rule as for [`Self::Pictures`] applies.
    Thumbnails(ThumbnailSlot),
    /// The event stream is over and the process has been reaped. Always the
    /// last delivery.
    Ended(Ending),
    /// The journal writer finished saving a submitted batch.
    JournalSaved(Result<(), String>),
    /// The background Advanced client finished fetching options.
    Advanced(AdvancedReply),
    /// A related job source and settings preflight finished.
    Related(crate::state::RelatedResolution),
    /// What a check of a file found, and the canonical path of the file
    /// that it checked when the check resolved the path first.
    Fingerprint(
        crate::recovery::FileState,
        Option<studio_domain::job::WirePath>,
    ),
    /// The bytes that the user can write in a folder, or why Studio could
    /// not read them.
    FreeSpace(Result<u64, String>),
    /// What a destination check found.
    Destinations(Vec<crate::state::Checked>),
    /// What the cleanup of a temporary file did with it.
    PartialCleaned {
        /// The temporary file.
        partial: std::path::PathBuf,
        /// What became of it.
        fate: crate::queue::PartialFate,
    },
    /// Why the output paths of an export cannot be used, or `Ok`.
    ExportDestinations(Result<(), String>),
    /// What the cleanup of an ended export did on the disk.
    ExportCleaned(crate::export_jobs::ExportCleanup),
}

impl Delivery {
    pub(crate) fn discard(self) {
        match self {
            Self::Pictures(slot) => drop(slot.take()),
            Self::Pairs(slot) => drop(slot.take()),
            Self::Thumbnails(slot) => drop(slot.take()),
            _ => {}
        }
    }
}

/// The catalog and validation result for one Advanced generation.
#[derive(Debug)]
pub struct AdvancedReply {
    /// Whether this result is for proposed settings.
    pub preview: bool,
    /// Descriptors when the app requested a new catalog.
    pub catalog: Option<Vec<OptionDescriptor>>,
    /// The complete policy, empty when there is no source, or its error.
    pub policy: Result<Vec<EffectiveOption>, FieldError>,
}

/// How a worker's event stream ended.
#[derive(Debug)]
pub struct Ending {
    /// `None` for a clean end of stream; otherwise why reading stopped. The
    /// process is killed before it is reaped in that case.
    pub error: Option<ProtocolError>,
    /// How the process exited, for example `exit status: 0`.
    pub exit: String,
}

/// Why a worker could not be started.
#[derive(Debug)]
pub enum SpawnError {
    /// There is no engine executable at this path.
    NotFound(PathBuf),
    /// The process or its reader thread could not be started.
    Io(io::Error),
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(path) => write!(f, "engine not found: {}", path.display()),
            Self::Io(e) => write!(f, "could not start the engine: {e}"),
        }
    }
}

impl std::error::Error for SpawnError {}

impl From<io::Error> for SpawnError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

// Detached workers still count until their reader has confirmed process exit.
static ACTIVE_WORKERS: AtomicUsize = AtomicUsize::new(0);
static REAP_UNCONFIRMED: AtomicBool = AtomicBool::new(false);

struct ActiveWorker;

impl ActiveWorker {
    fn start() -> Self {
        ACTIVE_WORKERS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for ActiveWorker {
    fn drop(&mut self) {
        ACTIVE_WORKERS.fetch_sub(1, Ordering::Release);
    }
}

/// A running engine process.
#[derive(Debug)]
pub struct Worker {
    stdin: Option<ChildStdin>,
    child: Arc<Mutex<Child>>,
    /// Disconnects when the reader thread has reaped the child.
    reaped: Option<Receiver<()>>,
    exit: Arc<AtomicBool>,
    update_stop_requested: bool,
}

impl Worker {
    /// Starts `engine worker` (or `engine preview`) and its reader thread.
    /// `deliver` receives every event and finally [`Delivery::Ended`], on the
    /// reader thread.
    ///
    /// # Errors
    /// Returns [`SpawnError`] when the process or its reader thread cannot be
    /// started; nothing is left running in that case.
    pub fn spawn(
        engine: &Path,
        role: Role,
        deliver: impl FnMut(Delivery) + Send + 'static,
    ) -> Result<Self, SpawnError> {
        Self::spawn_with_data_dir(engine, role, None, None, deliver)
    }

    pub(crate) fn spawn_with_data_dir(
        engine: &Path,
        role: Role,
        data_dir: Option<&Path>,
        filmstrip_dir: Option<&Path>,
        deliver: impl FnMut(Delivery) + Send + 'static,
    ) -> Result<Self, SpawnError> {
        use studio_domain::analysis::{FILMSTRIP_DIR_VAR, INSPECT_DATA_DIR_VAR};

        let mut command = Process::new(engine);
        command.env_remove(INSPECT_DATA_DIR_VAR);
        command.env_remove(FILMSTRIP_DIR_VAR);
        if matches!(role, Role::Inspect | Role::Preview)
            && let Some(dir) = filmstrip_dir
        {
            command.env(FILMSTRIP_DIR_VAR, dir);
        }
        if role == Role::Inspect
            && let Some(dir) = data_dir
        {
            command.env(INSPECT_DATA_DIR_VAR, dir);
        }
        command
            .arg(role.arg())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Engine diagnostics stay visible to whoever launched the app.
            .stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            /// `CREATE_NO_WINDOW`: the engine is a console program and the
            /// release app has no console, so without this Windows would
            /// open a console window for every engine process.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let child = {
            // macOS makes a pipe first and marks it close-on-exec after that.
            // A process that starts between the two steps keeps the input of
            // this worker open, so the worker never sees its end.
            static STARTING: Mutex<()> = Mutex::new(());
            let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
            command.spawn()
        };
        let mut child = match child {
            Ok(child) => child,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(SpawnError::NotFound(engine.to_path_buf()));
            }
            Err(e) => return Err(e.into()),
        };
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let child = Arc::new(Mutex::new(child));
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            kill_and_reap(&child);
            return Err(io::Error::other("no pipes to the engine").into());
        };
        let (reaped_tx, reaped) = mpsc::channel::<()>();
        let reader_child = Arc::clone(&child);
        let exit = Arc::new(AtomicBool::new(false));
        let reader_exit = Arc::clone(&exit);
        let active = ActiveWorker::start();
        let reader = thread::Builder::new()
            .name("engine-events".to_owned())
            .spawn(move || {
                read_worker(stdout, &reader_child, &reader_exit, deliver);
                drop(reaped_tx);
                drop(active);
            });
        if let Err(e) = reader {
            kill_and_reap(&child);
            return Err(e.into());
        }
        Ok(Self {
            stdin: Some(stdin),
            child,
            reaped: Some(reaped),
            exit,
            update_stop_requested: false,
        })
    }

    /// Sends one command under `request_id`.
    ///
    /// # Errors
    /// Returns [`ProtocolError`] when the input is closed or the pipe fails,
    /// for example because the worker already exited.
    pub fn send(&mut self, request_id: u64, command: Command) -> Result<(), ProtocolError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "worker input is closed"))?;
        write_command(stdin, request_id, command)
    }

    /// Ends the worker's input. An idle worker then exits; a running job is
    /// cancelled.
    pub fn close_input(&mut self) {
        self.stdin = None;
    }

    pub(crate) fn close_for_update(&mut self, grace: Duration) -> Arc<AtomicBool> {
        self.update_stop_requested |= self.stdin.is_some() && !self.exit.load(Ordering::Acquire);
        self.close_input();
        self.start_shutdown_watchdog(grace);
        self.clean_exit()
    }

    pub(crate) fn stopped_cleanly_for_update(&self) -> bool {
        self.update_stop_requested && self.exit.load(Ordering::Acquire)
    }

    pub(crate) fn clean_exit(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.exit)
    }

    /// Kills the process now. The reader thread still reaps it and delivers
    /// [`Delivery::Ended`].
    pub fn kill(&self) {
        // Fails only when the process has already exited.
        let _ = lock(&self.child).kill();
    }

    /// Closes the input, waits up to `grace` for the process to exit, then
    /// kills it. Blocks for at most `grace` plus the time a kill takes.
    pub fn shutdown(mut self, grace: Duration) {
        self.close_input();
        if let Some(reaped) = self.reaped.take() {
            settle(&self.child, &reaped, grace);
        }
    }

    fn start_shutdown_watchdog(&mut self, grace: Duration) {
        let Some(reaped) = self.reaped.take() else {
            return;
        };
        let child = Arc::clone(&self.child);
        let watchdog = thread::Builder::new()
            .name("engine-reaper".to_owned())
            .spawn(move || settle(&child, &reaped, grace));
        if watchdog.is_err() {
            // No thread to wait with: do not leave the process behind.
            let _ = lock(&self.child).kill();
        }
    }
}

impl Drop for Worker {
    /// Never blocks: a worker that does not exit within [`EXIT_GRACE`] of
    /// losing its input is killed from a short-lived thread.
    fn drop(&mut self) {
        self.close_input();
        self.start_shutdown_watchdog(EXIT_GRACE);
    }
}

fn read_worker(
    mut stdout: ChildStdout,
    child: &Mutex<Child>,
    clean_exit: &AtomicBool,
    mut deliver: impl FnMut(Delivery),
) {
    let slot = PictureSlot::default();
    let pairs = PairSlot::default();
    let thumbnails = ThumbnailSlot::default();
    let error = loop {
        match read_event(&mut stdout) {
            Ok(Some((envelope, None))) => deliver(Delivery::Event(envelope)),
            Ok(Some((envelope, Some(bytes)))) => {
                let (header, played_thumbnail) = match envelope.body {
                    Event::Picture { picture } => (picture, false),
                    Event::PlaybackThumbnail { picture } => (picture, true),
                    Event::ComparePictures { pictures } => {
                        // `read_event` checked the length; this cannot fail.
                        let Some(pair) = PairPictures::new(envelope.request_id, pictures, &bytes)
                        else {
                            break Some(ProtocolError::InvalidPicture {
                                width: 0,
                                height: 0,
                                bytes: bytes.len(),
                            });
                        };
                        drop(bytes);
                        if pairs.put(pair) {
                            deliver(Delivery::Pairs(pairs.clone()));
                        }
                        continue;
                    }
                    _ => continue,
                };
                let (width, height) = (header.width, header.height);
                // `read_event` checked the length; this cannot fail.
                let len = bytes.len();
                if !played_thumbnail {
                    studio_domain::zz("read", header.frame);
                }
                let Some(picture) = Picture::from_payload(envelope.request_id, header, bytes)
                else {
                    break Some(ProtocolError::InvalidPicture {
                        width,
                        height,
                        bytes: len,
                    });
                };
                if played_thumbnail {
                    if thumbnails.add(picture) {
                        deliver(Delivery::Thumbnails(thumbnails.clone()));
                    }
                } else if slot.put(picture) {
                    deliver(Delivery::Pictures(slot.clone()));
                }
            }
            Ok(None) => break None,
            Err(e) => break Some(e),
        }
    };
    drop(stdout);
    let exit = if error.is_some() {
        // A peer that breaks the protocol is not trusted to stop.
        kill_and_reap(child)
    } else {
        reap(child, STREAM_END_GRACE)
    };
    let status = lock(child).try_wait().ok().flatten();
    if status.is_none() {
        REAP_UNCONFIRMED.store(true, Ordering::Release);
    }
    clean_exit.store(
        error.is_none() && status.is_some_and(|status| status.success()),
        Ordering::Release,
    );
    deliver(Delivery::Ended(Ending { error, exit }));
}

/// Runs off the event loop after admission freezes and idle workers receive EOF.
pub(crate) fn wait_for_update(workers: &[Arc<AtomicBool>]) -> Result<(), String> {
    let deadline = Instant::now() + EXIT_GRACE + STREAM_END_GRACE;
    loop {
        if ACTIVE_WORKERS.load(Ordering::Acquire) == 0 {
            return check_update_exits(workers, REAP_UNCONFIRMED.load(Ordering::Acquire));
        }
        if Instant::now() >= deadline {
            return Err("An engine worker did not stop in time. Try the update again.".into());
        }
        thread::sleep(EXIT_POLL);
    }
}

fn check_update_exits(workers: &[Arc<AtomicBool>], reap_unconfirmed: bool) -> Result<(), String> {
    if reap_unconfirmed {
        return Err(
            "Studio cannot confirm that an engine worker stopped. Quit Studio before trying again."
                .into(),
        );
    }
    if workers.iter().any(|worker| !worker.load(Ordering::Acquire)) {
        return Err("An engine worker stopped with an error. Try the update again.".into());
    }
    Ok(())
}

/// Waits for the reader thread to reap the child, killing it after `grace`.
fn settle(child: &Mutex<Child>, reaped: &Receiver<()>, grace: Duration) {
    if reaped.recv_timeout(grace) == Err(RecvTimeoutError::Timeout) {
        let _ = lock(child).kill();
        // Killing closes the output, so the reader thread finishes promptly.
        let _ = reaped.recv_timeout(STREAM_END_GRACE);
    }
}

/// Waits up to `grace` for an exiting process, then kills it, and reaps it.
fn reap(child: &Mutex<Child>, grace: Duration) -> String {
    let deadline = Instant::now() + grace;
    loop {
        match lock(child).try_wait() {
            Ok(Some(status)) => return describe(status),
            Ok(None) if Instant::now() < deadline => {}
            Ok(None) => return kill_and_reap(child),
            Err(e) => return format!("could not be waited for: {e}"),
        }
        thread::sleep(EXIT_POLL);
    }
}

fn kill_and_reap(child: &Mutex<Child>) -> String {
    let mut child = lock(child);
    let _ = child.kill();
    match child.wait() {
        Ok(status) => describe(status),
        Err(e) => format!("could not be waited for: {e}"),
    }
}

fn describe(status: ExitStatus) -> String {
    status.to_string()
}

fn lock(child: &Mutex<Child>) -> MutexGuard<'_, Child> {
    // A panic while holding the lock cannot leave a `Child` inconsistent.
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The engine executable next to the running app.
///
/// # Errors
/// Returns the error from [`std::env::current_exe`].
pub fn sibling_path() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(exe.with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX)))
}

/// What the startup `Hello` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineStatus {
    /// The engine answered and speaks this app's protocol.
    Ready {
        /// Who built the engine.
        engine: BuildIdentity,
        /// What it says it can do.
        capabilities: Capabilities,
    },
    /// No engine executable at the expected place.
    NotFound(PathBuf),
    /// The engine speaks another protocol version.
    Incompatible(String),
    /// The engine could not be started or did not answer sensibly.
    Failed(String),
}

impl Delivery {
    /// Makes the map of a whole frame of block records, or the capture of the
    /// entropy symbols, on the thread that calls this. Other deliveries stay
    /// as they are.
    pub(crate) fn with_block_map(self) -> Self {
        match self {
            Self::Event(Envelope {
                request_id,
                body: Event::AnalysisBlocksReady { document, evidence },
                ..
            }) if evidence.query.kind.has_list() => Self::Blocks {
                request_id,
                document,
                list: BlockList::new(evidence),
            },
            other => other,
        }
    }
}

impl EngineStatus {
    /// Interprets the first delivery after a `Hello`.
    #[must_use]
    pub fn from_hello(delivery: Delivery) -> Self {
        match delivery {
            Delivery::Event(envelope) => match envelope.body {
                Event::Hello {
                    engine,
                    capabilities,
                } => Self::Ready {
                    engine,
                    capabilities,
                },
                Event::Error { message, .. } => Self::Failed(message),
                other => Self::Failed(format!("answered Hello with {other:?}")),
            },
            Delivery::Advanced(_)
            | Delivery::JournalSaved(_)
            | Delivery::Related(_)
            | Delivery::Fingerprint(..)
            | Delivery::FreeSpace(_)
            | Delivery::Destinations(_)
            | Delivery::PartialCleaned { .. }
            | Delivery::ExportDestinations(_)
            | Delivery::ExportCleaned(_) => Self::Failed("The engine did not answer Hello.".into()),
            Delivery::Pictures(_) | Delivery::Pairs(_) | Delivery::Thumbnails(_) => {
                Self::Failed("answered Hello with a picture".to_owned())
            }
            Delivery::Blocks { .. } => Self::Failed("answered Hello with block records".to_owned()),
            Delivery::Ended(Ending {
                error: Some(ProtocolError::IncompatibleVersion { theirs }),
                ..
            }) => Self::Incompatible(format!(
                "it speaks protocol {theirs}, this app speaks {PROTOCOL_VERSION}"
            )),
            Delivery::Ended(Ending {
                error: Some(error), ..
            }) => Self::Failed(error.to_string()),
            Delivery::Ended(Ending { error: None, exit }) => {
                Self::Failed(format!("exited without answering ({exit})"))
            }
        }
    }

    /// The output kinds the engine can encode; empty unless it is ready.
    #[must_use]
    pub fn encode_outputs(&self) -> &[OutputKind] {
        match self {
            Self::Ready { capabilities, .. } => &capabilities.encode_outputs,
            _ => &[],
        }
    }

    /// A one-line, user-facing description.
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Ready {
                engine,
                capabilities,
            } => {
                let encode_outputs = &capabilities.encode_outputs;
                let encoding = if encode_outputs.is_empty() {
                    "encoding not available".to_owned()
                } else {
                    let labels: Vec<_> = encode_outputs.iter().map(|kind| kind.label()).collect();
                    format!("encodes {}", labels.join(", "))
                };
                format!(
                    "Engine {} {} · protocol {PROTOCOL_VERSION} · {encoding}",
                    engine.name, engine.version
                )
            }
            Self::NotFound(path) => format!("Engine not found: {}", path.display()),
            Self::Incompatible(why) => format!("Engine incompatible: {why}"),
            Self::Failed(why) => format!("Engine failed: {why}"),
        }
    }
}

/// Prefer the per-user runtime filesystem (usually RAM on Linux). Never adopt
/// an existing directory, even if an earlier session did not shut down cleanly.
pub(crate) fn filmstrip_dir() -> Option<std::path::PathBuf> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut nonce = [0; 16];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let parent = directories::BaseDirs::new()
        .and_then(|dirs| dirs.runtime_dir().map(Path::to_owned))
        .unwrap_or_else(std::env::temp_dir);
    let path = parent.join(format!(
        "splot-filmstrip-{:032x}",
        u128::from_le_bytes(nonce)
    ));
    crate::update_install::create_private_dir(&path).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_engine_is_reported_as_not_found() {
        let path = Path::new("/nonexistent/splot-studio-engine");
        let got = Worker::spawn(path, Role::Worker, |_| {});
        assert!(
            matches!(got, Err(SpawnError::NotFound(ref p)) if p == path),
            "{got:?}"
        );
    }

    #[test]
    fn the_engine_sits_next_to_the_app() {
        let path = sibling_path().unwrap_or_else(|e| unreachable!("{e}"));
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
        assert_eq!(
            name.as_deref(),
            Some(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX).as_str())
        );
    }

    #[test]
    fn summary_never_claims_encoding_without_capabilities() {
        let ready = EngineStatus::Ready {
            engine: BuildIdentity {
                name: ENGINE_NAME.into(),
                version: "0.0.0".into(),
            },
            capabilities: Capabilities::default(),
        };
        assert_eq!(
            ready.summary(),
            format!(
                "Engine {ENGINE_NAME} 0.0.0 · protocol {PROTOCOL_VERSION} · encoding not available"
            )
        );
        let capable = EngineStatus::Ready {
            engine: BuildIdentity {
                name: ENGINE_NAME.into(),
                version: "9".into(),
            },
            capabilities: Capabilities {
                encode_outputs: vec![OutputKind::Ivf],
                media_tool: None,
                analysis_framings: Vec::new(),
                analysis_evidence: None,
                options: None,
                vmaf: None,
            },
        };
        assert!(capable.summary().ends_with("encodes AV2 IVF"));
        assert_eq!(capable.encode_outputs(), [OutputKind::Ivf]);
    }

    #[test]
    fn an_incompatible_engine_is_named_as_such() {
        let status = EngineStatus::from_hello(Delivery::Ended(Ending {
            error: Some(ProtocolError::IncompatibleVersion { theirs: 1 }),
            exit: "signal: 9 (SIGKILL)".into(),
        }));
        assert!(
            matches!(status, EngineStatus::Incompatible(_)),
            "{status:?}"
        );
    }

    /// A real child that exits without answering: the client must deliver
    /// `Ended` (not hang) after reaping it. `sh worker` fails to open a script
    /// named "worker" and exits, standing in for a broken engine.
    #[cfg(unix)]
    #[test]
    fn a_silent_exit_ends_the_stream() {
        let (tx, rx) = mpsc::channel();
        let worker = Worker::spawn(Path::new("/bin/sh"), Role::Worker, move |d| {
            let _ = tx.send(d);
        });
        assert!(worker.is_ok(), "{worker:?}");
        let got = rx.recv_timeout(Duration::from_secs(10));
        assert!(
            matches!(got, Ok(Delivery::Ended(Ending { error: None, ref exit })) if !exit.is_empty()),
            "{got:?}"
        );
        let status = got.map(EngineStatus::from_hello);
        assert!(matches!(status, Ok(EngineStatus::Failed(_))), "{status:?}");
    }

    #[cfg(unix)]
    fn script_worker(
        name: &str,
        body: &str,
    ) -> (Worker, Receiver<Delivery>, crate::testing::Scratch) {
        use std::os::unix::fs::PermissionsExt;

        let scratch = crate::testing::Scratch::new(name);
        let script = scratch.path("worker");
        let written = std::fs::write(&script, body).and_then(|()| {
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        });
        assert!(written.is_ok(), "{written:?}");
        let (tx, rx) = mpsc::channel();
        // Another test forking at this moment can still hold the script open
        // for writing, and running it then fails as "text file busy".
        let mut tries = 0;
        let worker = loop {
            let tx = tx.clone();
            let worker = Worker::spawn(&script, Role::Worker, move |d| {
                let _ = tx.send(d);
            });
            match worker {
                Err(error) if error.to_string().contains("busy") && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Ok(worker) => break worker,
                Err(error) => unreachable!("{error}"),
            }
        };
        (worker, rx, scratch)
    }

    /// A process that ignores its input and keeps its output open is killed
    /// once the grace period runs out; shutdown returns and `Ended` follows.
    #[cfg(unix)]
    #[test]
    fn shutdown_kills_a_worker_that_does_not_exit() {
        let (worker, rx, _scratch) = script_worker("shutdown-hang", "#!/bin/sh\nexec sleep 30\n");
        let started = Instant::now();
        worker.shutdown(Duration::from_millis(200));
        let got = rx.recv_timeout(Duration::from_secs(10));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(got, Ok(Delivery::Ended(Ending { error: None, ref exit })) if exit.contains("signal")),
            "{got:?}"
        );
    }

    #[test]
    fn discarded_comparison_pictures_leave_the_slot_ready_to_notify_again() {
        let slot = PairSlot::default();
        let row = || PairPictures {
            generation: 1,
            row: None,
            a: None,
            b: None,
            difference: None,
            refused: [None, None],
        };
        assert!(slot.put(row()));
        Delivery::Pairs(slot.clone()).discard();
        assert!(slot.put(row()));
    }

    #[cfg(unix)]
    #[test]
    fn update_marks_only_a_successful_requested_worker_exit_as_intentional() {
        let (mut worker, rx, _scratch) =
            script_worker("update-eof", "#!/bin/sh\nwhile read -r line; do :; done\n");
        assert!(!worker.stopped_cleanly_for_update());
        let exit = worker.close_for_update(Duration::from_secs(2));
        let got = rx.recv_timeout(Duration::from_secs(5));
        assert!(matches!(got, Ok(Delivery::Ended(_))), "{got:?}");
        assert!(exit.load(Ordering::Acquire), "{got:?}");
        assert!(worker.stopped_cleanly_for_update());
    }

    /// Workers that start together do not keep each other's input open.
    #[cfg(unix)]
    #[test]
    fn a_worker_ends_with_its_input_while_others_run() {
        const THREADS: usize = 16;
        for _ in 0..8 {
            let barrier = std::sync::Barrier::new(THREADS);
            let start = || {
                barrier.wait();
                (0..4)
                    .map(|_| script_worker("shared-input", "#!/bin/sh\nexec cat\n"))
                    .collect()
            };
            let workers: Vec<_> = thread::scope(|scope| {
                let starts: Vec<_> = (0..THREADS).map(|_| scope.spawn(start)).collect();
                starts
                    .into_iter()
                    .flat_map(|start| start.join().unwrap_or_else(|_| Vec::new()))
                    .collect()
            });
            assert_eq!(workers.len(), THREADS * 4);
            for (mut worker, rx, _scratch) in workers {
                worker.close_input();
                let got = rx.recv_timeout(Duration::from_secs(5));
                assert!(
                    matches!(got, Ok(Delivery::Ended(Ending { error: None, ref exit })) if exit.contains("status: 0")),
                    "{got:?}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn update_reaps_a_hung_worker_and_rejects_an_unclean_exit() {
        let (mut worker, rx, _scratch) = script_worker("update-hang", "#!/bin/sh\nexec sleep 30\n");
        // The session keeps the worker until its Ended delivery even if
        // the application must cancel the updater handoff.
        let exit = worker.close_for_update(Duration::from_millis(200));
        let got = rx.recv_timeout(Duration::from_secs(5));
        assert!(
            matches!(got, Ok(Delivery::Ended(Ending { error: None, ref exit })) if exit.contains("signal")),
            "{got:?}"
        );
        assert!(!worker.stopped_cleanly_for_update());
        assert_eq!(
            check_update_exits(&[exit], false),
            Err("An engine worker stopped with an error. Try the update again.".into())
        );
    }
}
