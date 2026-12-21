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
