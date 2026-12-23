// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Derive filmstrip cells from native outputs without delaying presentation.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;

use super::{Display, DocumentPicture, FrameSource, THUMBNAIL_BACKLOG, render_frame};
use crate::inspect::document::Thumbnails;
use crate::stream::Enclosing;
use studio_domain::preview::{
    GrainPolicy, PictureBox, PictureHeader, PictureOptions, PictureSurface, PictureView,
    SAVED_THUMBNAILS,
};

type Thumbnail = (PictureHeader, Vec<u8>);

pub(super) const fn display(size: PictureBox, options: PictureOptions) -> Display {
    Display {
        planar: false,
        size,
        view: PictureView::Fit,
        options,
    }
}

const fn cached(grain: GrainPolicy) -> Display {
    let options = PictureOptions {
        surface: PictureSurface::Rgb,
        grain,
    };
    display(PictureBox::FILMSTRIP, options)
}

fn thumbnail(picture: &DocumentPicture, display: Display) -> Option<Thumbnail> {
    render_frame(FrameSource::Document(picture), None, display, 0, None).ok()
}

struct Cell {
    cache: Option<Arc<Thumbnails>>,
    options: PictureOptions,
    picture: Arc<DocumentPicture>,
    wanted: Option<(u64, PictureBox)>,
}

impl Cell {
    /// Fills the cache and returns the thumbnail that the app asked for.
    fn make(self) -> Option<Thumbnail> {
        let shared = cached(self.options.grain);
        let kept = self.cache.and_then(|cache| {
            cache
                .get(self.picture.output.ordinal, self.options.grain)
                .or_else(|| {
                    let (header, pixels) = thumbnail(&self.picture, shared)?;
                    let _ = cache.put(&header, &pixels);
                    Some((header, pixels))
                })
        });
        let (generation, size) = self.wanted?;
        let wanted = display(size, self.options);
        let (mut header, pixels) = kept
            .filter(|_| wanted == shared)
            .or_else(|| thumbnail(&self.picture, wanted))?;
        header.generation = generation;
        Some((header, pixels))
    }
}

struct Worker {
    cells: SyncSender<Cell>,
    ready: Receiver<Thumbnail>,
    thread: thread::JoinHandle<()>,
}

#[derive(Default)]
pub(super) struct Writer {
    worker: Option<Worker>,
    /// The generation and the box of the thumbnails that the app asked for.
    pub(super) wanted: Option<(u64, PictureBox)>,
}

impl Writer {
    pub(super) fn offer(
        &mut self,
        cache: Option<&Arc<Thumbnails>>,
        options: PictureOptions,
        picture: &Arc<DocumentPicture>,
    ) {
        if cache.is_none() && self.wanted.is_none() {
            return;
        }
        if self.worker.is_none() {
            let (cells, receiver) = mpsc::sync_channel::<Cell>(2);
            let (sender, ready) = mpsc::sync_channel(THUMBNAIL_BACKLOG);
            let Ok(thread) = thread::Builder::new()
                .name("filmstrip".into())
                .spawn(move || {
                    for cell in receiver {
                        if let Some(thumbnail) = cell.make() {
                            // Never wait: a playback that ended takes no more.
                            let _ = sender.try_send(thumbnail);
                        }
                    }
                })
            else {
                return;
            };
            self.worker = Some(Worker {
                cells,
                ready,
                thread,
            });
        }
        // A slow cache can miss a cell. It must never stall the playback clock.
        if let Some(worker) = &self.worker {
            let sent = worker.cells.try_send(Cell {
                cache: cache.cloned(),
                options,
                picture: Arc::clone(picture),
                wanted: self.wanted,
            });
            if matches!(sent, Err(TrySendError::Disconnected(_))) {
                // The thread panicked. The next picture starts a new one.
                self.worker = None;
            }
        }
    }

    /// The finished thumbnails of the playback `generation`.
    pub(super) fn ready(&self, generation: u64) -> impl Iterator<Item = Thumbnail> {
        self.worker
            .iter()
            .flat_map(|worker| worker.ready.try_iter())
            .filter(move |(header, _)| header.generation == generation)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            drop(worker.cells);
            let _ = worker.thread.join();
        }
    }
}

/// The identity scan cannot publish any pixels before verifying the full
/// digest. Keep at most 64 MiB of reduced RGB, never a queue of native frames.
pub(crate) struct Scan {
    time_base: Option<(u32, u32)>,
    bytes: u64,
    sender: SyncSender<DocumentPicture>,
    worker: thread::JoinHandle<Pending>,
}

struct Pending {
    cache: Thumbnails,
    cells: Vec<Thumbnail>,
}

impl Scan {
    pub(crate) fn start(
        digest: &studio_domain::analysis::SourceDigest,
        selection: studio_domain::layers::LayerDecodeSelection,
        grain: GrainPolicy,
    ) -> Option<Self> {
        let cache = Thumbnails::open(digest, selection)?;
        let (sender, receiver) = mpsc::sync_channel::<DocumentPicture>(2);
        let worker = thread::Builder::new()
            .name("index-filmstrip".into())
            .spawn(move || {
                let mut cells = Vec::new();
                for picture in receiver {
                    if cache.get(picture.output.ordinal, grain).is_none()
                        && let Some(cell) = thumbnail(&picture, cached(grain))
                    {
                        cells.push(cell);
                        if cells.len() as u64 == SAVED_THUMBNAILS {
                            break;
                        }
                    }
                }
                Pending { cache, cells }
            })
            .ok()?;
        Some(Self {
            time_base: None,
            bytes: digest.bytes,
            sender,
            worker,
        })
    }

    pub(crate) fn submission(
        &mut self,
        unit: &splot_parser::Unit<'_>,
    ) -> Result<splot_decode::DataProps, String> {
        self.time_base = unit
            .record
            .map(|r| (r.header.timebase_numerator, r.header.timebase_denominator))
            .filter(|(num, den)| *num != 0 && *den != 0);
        // Inspect splits IVF packets into temporal units. Keep the true submission
        // offset for OBU evidence and carry the enclosing span for Preview.
        let offset = unit.offset.get();
        let (start, len, pts) = unit.record.map_or((offset, unit.bytes.len(), 0), |r| {
            (r.offset.get(), r.len, r.pts)
        });
        let span = offset
            .checked_sub(start)
            .and_then(|before| {
                Enclosing {
                    before,
                    len: len as u64,
                    shared: len != unit.bytes.len(),
                }
                .to_duration()
            })
            .ok_or("Invalid packet span for the document output.")?;
        Ok(splot_decode::DataProps::default()
            .with_user_data(offset)
            .with_pts(i64::from_ne_bytes(pts.to_ne_bytes()))
            .with_duration(span))
    }

    pub(crate) fn capture(&self, ordinal: u64, picture: splot_decode::Picture) {
        if let Ok(picture) =
            DocumentPicture::from_output(self.bytes, self.time_base, ordinal, picture)
        {
            let _ = self.sender.send(picture);
        }
    }

    pub(crate) fn publish(self, cancelled: &dyn Fn() -> bool) {
        drop(self.sender);
        if let Ok(Pending { cache, cells }) = self.worker.join() {
            for (header, pixels) in cells {
                if cancelled() {
                    break;
                }
                let _ = cache.put(&header, &pixels);
            }
        }
    }
}
