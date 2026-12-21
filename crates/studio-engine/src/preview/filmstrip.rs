// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Derive filmstrip cells from native outputs without delaying presentation.

use std::sync::Arc;
use std::sync::mpsc::{self, SyncSender};
use std::thread;

use super::{Display, DocumentPicture, FrameSource, render_frame};
use crate::inspect::document::Thumbnails;
use studio_domain::preview::{
    GrainPolicy, PictureBox, PictureHeader, PictureOptions, PictureSurface, PictureView,
};

fn thumbnail(picture: &DocumentPicture, grain: GrainPolicy) -> Option<(PictureHeader, Vec<u8>)> {
    let display = Display {
        planar: false,
        size: PictureBox::FILMSTRIP,
        view: PictureView::Fit,
        options: PictureOptions {
            surface: PictureSurface::Rgb,
            grain,
        },
    };
    render_frame(FrameSource::Document(picture), None, display, 0, None).ok()
}

struct Cell {
    cache: Arc<Thumbnails>,
    grain: GrainPolicy,
    picture: Arc<DocumentPicture>,
}

#[derive(Default)]
pub(super) struct Writer {
    worker: Option<(SyncSender<Cell>, thread::JoinHandle<()>)>,
}

impl Writer {
    pub(super) fn offer(
        &mut self,
        cache: &Arc<Thumbnails>,
        grain: GrainPolicy,
        picture: &Arc<DocumentPicture>,
    ) {
        if self.worker.is_none() {
            let (sender, receiver) = mpsc::sync_channel::<Cell>(2);
            let Ok(worker) = thread::Builder::new()
                .name("filmstrip".into())
                .spawn(move || {
                    for Cell {
                        cache,
                        grain,
                        picture,
                    } in receiver
                    {
                        if cache.get(picture.output.ordinal, grain).is_none()
                            && let Some((header, pixels)) = thumbnail(&picture, grain)
                        {
                            let _ = cache.put(&header, &pixels);
                        }
                    }
                })
            else {
                return;
            };
            self.worker = Some((sender, worker));
        }
        // A slow cache can miss a cell. It must never stall the playback clock.
        if let Some((sender, _)) = &self.worker {
            let _ = sender.try_send(Cell {
                cache: Arc::clone(cache),
                grain,
                picture: Arc::clone(picture),
            });
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some((sender, worker)) = self.worker.take() {
            drop(sender);
            let _ = worker.join();
        }
    }
}

/// The identity scan cannot publish any pixels before verifying the full
/// digest. Keep at most 32 MiB of reduced RGB, never a queue of native frames.
pub(crate) struct Scan {
    pub(crate) time_base: Option<(u32, u32)>,
    bytes: u64,
    sender: SyncSender<DocumentPicture>,
    worker: thread::JoinHandle<Pending>,
}

struct Pending {
    cache: Thumbnails,
    cells: Vec<(PictureHeader, Vec<u8>)>,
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
                        && let Some(cell) = thumbnail(&picture, grain)
                    {
                        cells.push(cell);
                        if cells.len() == 512 {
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
