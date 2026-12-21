// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Live pictures of a running job: the packets it has just written,
//! decoded by the Splot decoder on a thread of their own.
//!
//! The job never waits for this. It hands each written packet to a
//! [`Feed`], which copies it into a queue of [`QUEUE_UNITS`] units with a
//! non-blocking send. When the decoder falls that far behind, the unit is
//! dropped and so is every later one up to the next random access point
//! (see [`crate::stream`]), where the decoder is flushed and starts afresh:
//! a decoder cannot skip a unit, and the Splot decoder has no way to
//! resynchronise other than a new session at a key frame. The packets are
//! only read, so the output is the same with or without live pictures.
//!
//! The decoder runs on [`DECODE_THREADS`] worker. Of its pictures, the
//! newest is converted and offered at most once per [`INTERVAL`]; the
//! offer replaces any picture not yet written, so a slow reader only ever
//! gets fewer pictures.
//!
//! The app can change its [`Request`] while the job runs. The feed and the
//! decoder read it at each unit, and the decoder reads it again for each
//! picture, which carries its generation and fits its box. While no
//! pictures are wanted, the feed copies no unit and the decoder is
//! released; when they are wanted again, decoding starts at the next random
//! access point.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use splot_decode::{DataProps, Decoder, Picture, SendStatus};
use studio_domain::preview::{
    ColorBasis, MediaTime, PictureBox, PictureHeader, PictureOrigin, PictureView,
};

use crate::{picture, stream};

/// The shortest gap between two live pictures: about four a second.
pub const INTERVAL: Duration = Duration::from_millis(250);

/// Temporal units waiting for the live decoder before units are dropped.
pub const QUEUE_UNITS: usize = 32;

/// Decoder threads for live pictures, beside the encoder's own.
pub const DECODE_THREADS: usize = 1;

/// What live pictures need to know of the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stream {
    /// The source color basis. An assumed matrix uses the decoded picture size.
    pub basis: ColorBasis,
    /// Frames per second as `(num, den)`.
    pub frame_rate: (u32, u32),
    /// The frames the job will encode, when known.
    pub frame_count: Option<u64>,
}

/// The live pictures the app wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    /// Echoed on each picture made for this request.
    pub generation: u64,
    /// The largest picture; `None` means no pictures and no decoding.
    pub size: Option<PictureBox>,
}

/// One message to the live decoder.
#[derive(Debug)]
pub enum Message {
    /// The stream starts; sent before any unit.
    Stream(Stream),
    /// One temporal unit, as written to the output.
    Unit {
        /// The unit's bytes.
        data: Vec<u8>,
        /// Its index, which is its frame's display index.
        index: u64,
        /// Whether a decoder can start here.
        random_access: bool,
        /// Units before this one were dropped: start a new decoder.
        restart: bool,
    },
    /// The request changed.
    Changed,
}

/// The job's end of the queue. Never blocks.
#[derive(Debug)]
pub struct Feed {
    tx: SyncSender<Message>,
    request: Arc<Mutex<Request>>,
    next: u64,
    lost: bool,
}

/// The decoder's end of the queue, for [`run`].
#[derive(Debug)]
pub struct Units {
    rx: Receiver<Message>,
    request: Arc<Mutex<Request>>,
}

fn read(request: &Mutex<Request>) -> Request {
    *request.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Feed {
    /// A feed that starts with `request`, and the units for [`run`].
    #[must_use]
    pub fn new(request: Request) -> (Self, Units) {
        let (tx, rx) = mpsc::sync_channel(QUEUE_UNITS);
        let request = Arc::new(Mutex::new(request));
        (
            Self {
                tx,
                request: Arc::clone(&request),
                next: 0,
                lost: false,
            },
            Units { rx, request },
        )
    }

    /// The request in effect.
    #[must_use]
    pub fn request(&self) -> Request {
        read(&self.request)
    }

    /// Replaces the request from the next unit and the next picture on.
    pub fn change(&mut self, request: Request) {
        *self.request.lock().unwrap_or_else(PoisonError::into_inner) = request;
        // Lets an idle decoder release itself. A full queue needs no
        // message: its next unit has the same effect.
        let _ = self.tx.try_send(Message::Changed);
    }

    /// The stream is starting.
    pub fn stream(&mut self, stream: Stream) {
        if self.tx.try_send(Message::Stream(stream)).is_err() {
            self.lost = true;
        }
    }

    /// A packet's temporal unit was written to the output. `random_access` is
    /// [`splot_encode::Packet::random_access`].
    pub fn packet(&mut self, data: &[u8], random_access: bool) {
        let index = self.next;
        self.next += 1;
        if self.request().size.is_none() {
            // The decoder starts again at a random access point.
            self.lost = true;
            return;
        }
        if self.lost && !random_access {
            return;
        }
        let unit = Message::Unit {
            data: data.to_vec(),
            index,
            random_access,
            restart: self.lost,
        };
        self.lost = match self.tx.try_send(unit) {
            Ok(()) => false,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => true,
        };
    }
}

/// Decodes the units until the feed is dropped, and hands the newest
/// picture, at most once per [`INTERVAL`] and as the request in effect
/// asks, to `offer`. Decodes nothing while the request wants no pictures.
pub fn run(units: &Units, offer: &dyn Fn(PictureHeader, Vec<u8>)) {
    let Units { rx, request } = units;
    let mut live = Live {
        stream: None,
        decoder: None,
        waiting: true,
        held: None,
        next_offer: Instant::now(),
    };
    loop {
        let message = if live.held.is_some() {
            let wait = live.next_offer.saturating_duration_since(Instant::now());
            match rx.recv_timeout(wait) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => {
                    live.offer(read(request), offer);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(message) => message,
                Err(_) => return,
            }
        };
        match message {
            Message::Stream(stream) => live.stream = Some(stream),
            Message::Unit { .. } | Message::Changed if read(request).size.is_none() => {
                live.release();
            }
            Message::Unit {
                data,
                index,
                random_access,
                restart,
            } => {
                live.unit(&data, index, random_access, restart);
                if Instant::now() >= live.next_offer {
                    live.offer(read(request), offer);
                }
            }
            Message::Changed => {}
        }
    }
}

struct Live {
    stream: Option<Stream>,
    decoder: Option<Decoder>,
    /// The decoder needs a new session, at the next random access point.
    waiting: bool,
    /// The newest picture not yet offered.
    held: Option<Picture>,
    next_offer: Instant,
}

impl Live {
    /// No pictures are wanted: drops the decoder and its pictures.
    fn release(&mut self) {
        self.decoder = None;
        self.held = None;
        self.waiting = true;
    }

    fn unit(&mut self, data: &[u8], index: u64, random_access: bool, restart: bool) {
        if restart || self.waiting {
            self.waiting = true;
            if !random_access {
                return;
            }
            match self.decoder.as_mut() {
                Some(decoder) => decoder.flush(),
                None => self.decoder = stream::decoder(DECODE_THREADS).ok(),
            }
            self.waiting = self.decoder.is_none();
        }
        // A failed session stays failed until the next key frame.
        self.waiting |= self.feed(data, index).is_err();
    }

    fn feed(&mut self, data: &[u8], index: u64) -> splot_decode::Result<()> {
        let Some(decoder) = self.decoder.as_mut() else {
            return Ok(());
        };
        let props = DataProps::default().with_user_data(index);
        while decoder.send_data(data, props)? == SendStatus::Full {
            if let Some(picture) = decoder.get_picture()? {
                self.held = Some(picture);
            }
        }
        // Without this wait the unit's picture would only be collected when
        // the next packet arrives. Only this thread waits: the job never does.
        while let Some(picture) = decoder.wait_picture()? {
            self.held = Some(picture);
        }
        Ok(())
    }

    fn offer(&mut self, request: Request, offer: &dyn Fn(PictureHeader, Vec<u8>)) {
        let (Some(held), Some(stream), Some(size)) = (self.held.take(), self.stream, request.size)
        else {
            return;
        };
        let Some(frame) = stream::frame(&held) else {
            return;
        };
        let frame_width = u32::try_from(held.width()).unwrap_or(u32::MAX);
        let frame_height = u32::try_from(held.height()).unwrap_or(u32::MAX);
        let basis = if stream.basis.assumed {
            picture::basis(None, frame.chroma.is_none(), frame_width, frame_height)
        } else {
            stream.basis
        };
        let rendered = picture::render(&frame, basis, PictureView::Fit, size);
        let index = held.props().user_data;
        let (num, den) = stream.frame_rate;
        let header = PictureHeader {
            planar: false,
            generation: request.generation,
            origin: PictureOrigin::Live,
            output: None,
            options: studio_domain::preview::PictureOptions::default(),
            document_info: None,
            frame: index,
            time: (num > 0).then(|| MediaTime {
                num: index.saturating_mul(u64::from(den)),
                den: u64::from(num),
            }),
            frame_count: stream.frame_count,
            width: rendered.width,
            height: rendered.height,
            frame_width,
            frame_height,
            view: rendered.view,
            basis,
        };
        drop(held);
        offer(header, rendered.pixels);
        self.next_offer = Instant::now() + INTERVAL;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOX: PictureBox = PictureBox {
        width: 40,
        height: 30,
    };

    fn units(units: &Units) -> Vec<Message> {
        units.rx.try_iter().collect()
    }

    /// While no pictures are wanted the decoder gets no unit to decode; it
    /// is woken to release itself, and starts again at a random access
    /// point (these test units are none, so none follows).
    #[test]
    fn no_unit_reaches_the_decoder_while_pictures_are_off() {
        let (mut feed, rx) = Feed::new(Request {
            generation: 0,
            size: None,
        });
        for _ in 0..5 {
            feed.packet(b"not a key frame", false);
        }
        assert!(units(&rx).is_empty());
        feed.change(Request {
            generation: 1,
            size: Some(BOX),
        });
        feed.packet(b"not a key frame", false);
        assert!(matches!(units(&rx).as_slice(), [Message::Changed]));
        assert_eq!(
            feed.request(),
            Request {
                generation: 1,
                size: Some(BOX)
            }
        );

        let (mut feed, rx) = Feed::new(Request {
            generation: 0,
            size: Some(BOX),
        });
        feed.packet(b"unit", false);
        feed.change(Request {
            generation: 1,
            size: None,
        });
        feed.packet(b"unit", false);
        assert!(matches!(
            units(&rx).as_slice(),
            [
                Message::Unit {
                    index: 0,
                    restart: false,
                    ..
                },
                Message::Changed
            ]
        ));
    }
}
