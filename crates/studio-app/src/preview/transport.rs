// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The request queue of the preview process: what is sent next, and which
//! answers are kept.

use studio_domain::job::WirePath;
use studio_domain::preview::{
    PictureBox, PictureFailure, PictureFrame, PictureOptions, PictureTarget, PictureView,
};
use studio_domain::protocol::Command;

use super::{Effect, Key, MAX_DEATHS, Preview, Shown, Subject, referenced, text};
use crate::engine::Picture;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Stage,
    Thumbnail,
    Reference,
    Filmstrip,
    /// A cell out of view, from the thumbnails that the engine saved.
    Saved,
}

/// The request in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Sent {
    Picture {
        generation: u64,
        key: Key,
        purpose: Purpose,
    },
    Play {
        generation: u64,
        target: PictureTarget,
        view: PictureView,
        options: PictureOptions,
        size: PictureBox,
        /// `StopPlayback` was sent; `PlaybackEnded` is due.
        stopping: bool,
    },
}

/// What the user wants the picture area to show next.
pub(super) enum Want {
    Picture(Key),
    Play {
        target: PictureTarget,
        from: u64,
        view: PictureView,
        options: PictureOptions,
    },
}

impl Preview {
    /// Zoom and pan keep the same output selected while its pixels change.
    pub(crate) fn moving_view(&self) -> bool {
        matches!(&self.inflight, Some(Sent::Picture { key, purpose: Purpose::Stage, .. })
            if matches!(key.target, PictureTarget::Document { .. })
                && self.shown.as_ref().is_some_and(|shown| shown.same_frame(key)))
    }

    /// A picture from the preview process.
    pub fn picture(&mut self, picture: Picture) -> Vec<Effect> {
        let generation = picture.header.generation;
        if !self.valid_document_answer(&picture.header) {
            return self.refused("The engine sent invalid picture geometry or output identity.");
        }
        match self.inflight.clone() {
            Some(Sent::Picture {
                generation: sent,
                key,
                purpose,
            }) if sent == generation => {
                self.deaths = 0;
                self.inflight = None;
                let queued_pan = purpose == Purpose::Stage
                    && matches!(key.target, PictureTarget::Document { .. })
                    && self.viewer.view(self.stage_box()) != key.view;
                // Cached under the view actually produced: the engine may
                // have moved an origin back inside the frame.
                let key = Key {
                    view: picture.header.view,
                    ..key
                };
                if purpose == Purpose::Reference {
                    self.show_reference(&key, picture);
                    return self.pump();
                }
                // Transient drag positions must not evict the filmstrip and force
                // another decode of its thumbnails.
                let panning = matches!(key.target, PictureTarget::Document { .. })
                    && self.shown.as_ref().is_some_and(|shown| {
                        shown.same_frame(&key)
                            && super::same_grid(shown.picture.header.view, key.view)
                    });
                if !panning
                    && referenced(&self.scene, &key.target)
                    && !matches!(key.frame, PictureFrame::Canvas { .. })
                {
                    let in_view = self.filmstrip_range();
                    self.cache.put(key.clone(), picture.clone(), &in_view);
                }
                if purpose == Purpose::Saved {
                    self.dirty.thumbs |= self.filmstrip_range().contains(&picture.header.frame);
                } else if purpose == Purpose::Thumbnail || purpose == Purpose::Filmstrip {
                    self.dirty.thumbs = true;
                } else if sent == self.stage_generation && self.on_side(&key.target) {
                    if let Some(count) = picture.header.frame_count {
                        self.frames = Some(count);
                    }
                    if let (PictureView::Native { x, y }, Some(_)) = (key.view, self.native) {
                        self.native = Some((x, y));
                    }
                    let origin = self.viewer.origin;
                    self.receive(Shown {
                        poster: key.frame == PictureFrame::Poster,
                        target: Some(key.target),
                        size: key.size,
                        picture,
                    });
                    if queued_pan {
                        self.viewer.origin = origin;
                    }
                }
            }
            Some(Sent::Play {
                generation: sent,
                target,
                size,
                ..
            }) if sent == generation => {
                self.deaths = 0;
                if self.on_side(&target)
                    && (!matches!(target, PictureTarget::Document { .. }) || self.playing)
                {
                    if let Some(count) = picture.header.frame_count {
                        self.frames = Some(count);
                    }
                    self.position = Some(picture.header.frame);
                    if matches!(target, PictureTarget::Document { .. })
                        && let Some(Sent::Play { view, .. }) = &mut self.inflight
                    {
                        // Frame geometry can change while the same playback request runs.
                        *view = picture.header.view;
                    }
                    self.show(Shown {
                        picture,
                        target: Some(target),
                        size,
                        poster: false,
                    });
                }
            }
            // Stale: an older request, or one that was replaced.
            _ => {}
        }
        self.pump()
    }

    /// The target of the request `generation` that waits for its answer.
    fn target_of(&self, generation: u64) -> Option<PictureTarget> {
        if self.viewer.pending_sample() == Some(generation) {
            return self.shown.as_ref().and_then(|shown| shown.target.clone());
        }
        match self.inflight.as_ref()? {
            Sent::Picture {
                generation: sent,
                key,
                ..
            } if *sent == generation => Some(key.target.clone()),
            Sent::Play {
                generation: sent,
                target,
                ..
            } if *sent == generation => Some(target.clone()),
            Sent::Picture { .. } | Sent::Play { .. } => None,
        }
    }

    /// The preview process could not produce a requested picture. `file`
    /// is the canonical path of the file that changed, when the engine
    /// resolved it.
    pub fn unavailable(
        &mut self,
        generation: u64,
        code: PictureFailure,
        message: &str,
        file: Option<WirePath>,
    ) -> Vec<Effect> {
        if code == PictureFailure::SourceChanged {
            self.changed_file = self.target_of(generation).and_then(|target| match target {
                PictureTarget::Document { document, path, .. } => Some((document, path, file)),
                _ => None,
            });
        }
        if self.sample_unavailable(generation, code, message) {
            return self.pump();
        }
        match self.inflight.clone() {
            Some(Sent::Picture {
                generation: sent,
                key,
                purpose,
            }) if sent == generation => {
                self.deaths = 0;
                self.inflight = None;
                if purpose == Purpose::Reference {
                    self.reference_failed(code, message);
                } else if purpose == Purpose::Thumbnail {
                    self.thumb_failures.push(key);
                } else if purpose == Purpose::Filmstrip {
                    self.filmstrip.failures.record(&key);
                    self.dirty.thumbs = true;
                } else if purpose == Purpose::Saved {
                    self.filmstrip.unsaved.record(&key);
                } else if sent == self.stage_generation && self.on_side(&key.target) {
                    self.reject_layer_decode(&key.target, code, message);
                    self.stage_failed(key, code, message);
                }
            }
            Some(Sent::Play {
                generation: sent,
                target,
                ..
            }) if sent == generation => {
                self.deaths = 0;
                self.inflight = None;
                self.playing = false;
                if self.on_side(&target) {
                    self.reject_layer_decode(&target, code, message);
                }
                if matches!(target, PictureTarget::Document { .. }) {
                    let detail = if code == PictureFailure::SourceChanged {
                        text::DOCUMENT_CHANGED.to_owned()
                    } else {
                        text::playback_failure(code, message)
                    };
                    if code == PictureFailure::PartialCoverage {
                        self.partial_coverage(detail);
                    } else {
                        self.fail_document(detail);
                    }
                } else {
                    self.play_note = Some(text::playback_failure(code, message));
                    self.dirty.view = true;
                }
            }
            _ => {}
        }
        self.pump()
    }

    fn stage_failed(&mut self, key: Key, code: PictureFailure, message: &str) {
        if code == PictureFailure::PartialCoverage {
            if let Some(mut previous) = self.before_next.take() {
                let generation = self.take_generation();
                self.stage_generation = generation;
                previous.picture.header.generation = generation;
                self.position = Some(previous.picture.header.frame);
                self.show(previous);
            }
            self.partial_coverage(message.to_owned());
            return;
        }
        if let (PictureFailure::OutOfRange, PictureFrame::Index { index }) = (code, key.frame)
            && let Some(mut previous) = self.before_next.take()
            && previous.picture.header.frame.checked_add(1) == Some(index)
        {
            let generation = self.take_generation();
            self.stage_generation = generation;
            previous.picture.header.generation = generation;
            self.position = Some(previous.picture.header.frame);
            self.frames = Some(index);
            self.show(previous);
            return;
        }
        self.before_next = None;
        // Encode keeps its existing fallback to the preceding index.
        if let (PictureFailure::OutOfRange, PictureFrame::Index { index }) = (code, key.frame)
            && index > 0
            && !matches!(key.target, PictureTarget::Document { .. })
        {
            self.frames = Some(self.frames.map_or(index, |n| n.min(index)));
            self.position = Some(index - 1);
            self.dirty.view = true;
            return;
        }
        let result = matches!(key.target, PictureTarget::Result { .. });
        self.stage_failure = Some(match (&key.target, code) {
            (PictureTarget::Document { .. }, PictureFailure::SourceChanged) => {
                text::DOCUMENT_CHANGED.into()
            }
            // An unsupported view can still have usable native planes.
            (PictureTarget::Document { .. }, PictureFailure::Unsupported) => message.to_owned(),
            _ => text::picture_failure(code, message, result),
        });
        self.document_progress.clear();
        self.failed = Some(key);
        self.dirty.thumbs = true;
        self.shown = None;
        self.held = None;
        self.next = None;
        self.playing = false;
        self.dirty.picture = true;
        self.dirty.view = true;
    }

    /// Playback stopped.
    pub fn playback_ended(&mut self, generation: u64, frame: Option<u64>) -> Vec<Effect> {
        if let Some(Sent::Play {
            generation: sent,
            stopping,
            target,
            ..
        }) = &self.inflight
            && *sent == generation
        {
            // After a stop the app already knows where the user is; only
            // the natural end says where playback got to.
            if let (Some(frame), false) = (frame, *stopping) {
                self.position = Some(frame);
                if matches!(target, PictureTarget::Document { .. }) {
                    self.frames = frame.checked_add(1);
                }
            }
            self.document_progress.clear();
            self.inflight = None;
            self.playing = false;
            self.dirty.view = true;
        }
        self.pump()
    }

    /// The preview process refused a command: the two ends disagree, so
    /// nothing more is asked of it.
    pub fn refused(&mut self, message: &str) -> Vec<Effect> {
        self.give_up(text::refused(message))
    }

    /// The preview process could not be started.
    pub fn spawn_failed(&mut self, why: &str) -> Vec<Effect> {
        self.give_up(text::not_started(why))
    }

    /// The preview process is gone. Unless it speaks another protocol or
    /// died too often, the next request starts a new one.
    pub fn process_ended(&mut self, why: &str, incompatible: bool) -> Vec<Effect> {
        let inflight = self.inflight.take();
        let reference = matches!(
            inflight,
            Some(Sent::Picture {
                purpose: Purpose::Reference,
                ..
            })
        );
        let filmstrip_key = match &inflight {
            Some(Sent::Picture {
                key,
                purpose: Purpose::Filmstrip,
                ..
            }) => Some(key.clone()),
            _ => None,
        };
        let thumb_key = match &inflight {
            Some(Sent::Picture {
                key,
                purpose: Purpose::Thumbnail,
                ..
            }) => Some(key.clone()),
            _ => None,
        };
        if let Some(key) = &filmstrip_key {
            self.filmstrip.failures.record(key);
            self.dirty.thumbs = true;
        }
        let reading_ahead = matches!(
            inflight,
            Some(Sent::Picture {
                purpose: Purpose::Saved,
                ..
            })
        );
        if reading_ahead {
            // Hundreds of cells are left, and each could end a new process.
            for ordinal in 0..self.filmstrip_total() {
                if let Some(key) = self.filmstrip_key(ordinal) {
                    self.filmstrip.unsaved.record(&key);
                }
            }
        }
        if let Some(key) = thumb_key {
            self.thumb_failures.push(key);
            self.dirty.thumbs = true;
        }
        if self.playing {
            self.playing = false;
            self.dirty.view = true;
        }
        if incompatible {
            return self.give_up(text::incompatible(why));
        }
        // Background filmstrip crashes must not exhaust the shared death counter
        // or tear down foreground document viewing.
        if filmstrip_key.is_some() || reading_ahead {
            return self.pump();
        }
        self.deaths += 1;
        if self.deaths > MAX_DEATHS {
            return self.give_up(text::stopped(why));
        }
        if reference {
            self.set_reference_error(text::stopped(why));
            return self.pump();
        }
        if self.document_id().is_some() {
            self.fail_document(text::stopped(why));
            self.process_failed = true;
            return Vec::new();
        }
        self.pump()
    }

    fn give_up(&mut self, why: String) -> Vec<Effect> {
        self.inflight = None;
        self.playing = false;
        if self.document_id().is_some() {
            self.fail_document(why.clone());
        }
        self.set_reference_error(why.clone());
        self.broken = Some(why);
        self.process_failed = true;
        self.dirty.view = true;
        Vec::new()
    }

    /// Lets the next request start a process again.
    pub(super) fn revive(&mut self) {
        self.broken = None;
        self.deaths = 0;
        self.process_failed = false;
    }

    /// The user asks again for everything that a dead process left out.
    pub(super) fn retry(&mut self) {
        if !self.process_failed {
            return;
        }
        self.revive();
        self.clear_stage_failure();
        self.thumb_failures.clear();
        self.clear_filmstrip_failures();
        self.retry_reference();
        self.dirty.picture = true;
        self.dirty.view = true;
    }

    /// The shown picture shows the side the user is looking at.
    pub(super) fn on_side(&self, target: &PictureTarget) -> bool {
        match self.want() {
            Some(Want::Picture(key)) => key.target == *target,
            Some(Want::Play { target: t, .. }) => t == *target,
            None => false,
        }
    }

    fn view_for(&self, subject: &Subject) -> PictureView {
        match (subject, self.native) {
            (Subject::Document { .. }, _) => self.viewer.view(self.stage_box()),
            (Subject::Source { .. } | Subject::Result { .. }, Some((x, y))) => {
                PictureView::Native { x, y }
            }
            _ => PictureView::Fit,
        }
    }

    pub(super) fn want(&self) -> Option<Want> {
        let subject = self.scene.stage.as_ref()?;
        let view = self.view_for(subject);
        let (target, frame) = if self.comparing {
            let source = PictureTarget::Source {
                source: subject.source()?.clone(),
            };
            (
                source,
                PictureFrame::Index {
                    index: self.compare_frame?,
                },
            )
        } else if let Some(key) = self.viewer.canvas {
            (subject.target()?, PictureFrame::Canvas { key })
        } else {
            let frame = self
                .position
                .map_or(PictureFrame::Poster, |index| PictureFrame::Index { index });
            (subject.target()?, frame)
        };
        let options = if matches!(target, PictureTarget::Document { .. }) {
            self.viewer.options
        } else {
            PictureOptions::default()
        };
        if self.playing {
            let from = self.current_frame().unwrap_or(0);
            return Some(Want::Play {
                target,
                from,
                view,
                options,
            });
        }
        Some(Want::Picture(Key {
            target,
            frame,
            view,
            options,
            size: self.stage_box(),
        }))
    }

    /// Sends what is wanted next, if the process is free for it.
    #[allow(clippy::too_many_lines)]
    pub(super) fn pump(&mut self) -> Vec<Effect> {
        // Playback can stop on a picture whose page did not come yet.
        if !self.playing && self.filmstrip.turned.take().is_some() {
            self.follow_filmstrip();
        }
        let mut out = Vec::new();
        if self.broken.is_some() || !self.sized {
            return out;
        }
        if !self.visible {
            self.stop_playback(&mut out);
            return out;
        }
        if self.playing {
            self.next = None;
        }
        match self.want() {
            Some(Want::Play {
                target,
                from,
                view,
                options,
            }) => match &self.inflight {
                Some(Sent::Play {
                    target: t,
                    view: v,
                    options: current_options,
                    size,
                    stopping: false,
                    ..
                }) if *t == target
                    && *v == view
                    && *current_options == options
                    && *size == self.stage_box()
                    && !self.replay => {}
                None | Some(Sent::Play { .. }) => {
                    self.replay = false;
                    self.send_play(target, from, view, options, &mut out);
                }
                Some(Sent::Picture { .. }) if matches!(target, PictureTarget::Document { .. }) => {
                    self.replay = false;
                    self.send_play(target, from, view, options, &mut out);
                }
                Some(Sent::Picture { .. }) => {}
            },
            Some(Want::Picture(key)) => {
                self.next.take_if(|next| !next.shows(&key));
                let shown = self.next.as_ref().or(self.shown.as_ref());
                let shown = shown.is_some_and(|s| s.shows(&key));
                if shown
                    && matches!(key.target, PictureTarget::Document { .. })
                    && let Some(Sent::Picture {
                        generation,
                        key: pending,
                        purpose: Purpose::Stage,
                    }) = &self.inflight
                    && *pending != key
                {
                    // Panning can return to the picture on screen while the engine renders a new crop.
                    out.push(Effect {
                        request_id: *generation,
                        command: Command::StopPlayback,
                    });
                    self.inflight = None;
                    self.document_progress.clear();
                    self.dirty.view = true;
                }
                if !shown && self.failed.as_ref() != Some(&key) {
                    if !self.viewer.following_source()
                        && let Some(mut picture) = self.cache.get(&key)
                    {
                        if matches!(key.target, PictureTarget::Document { .. })
                            && let Some(Sent::Picture {
                                generation,
                                purpose: Purpose::Stage,
                                ..
                            }) = &self.inflight
                        {
                            out.push(Effect {
                                request_id: *generation,
                                command: Command::StopPlayback,
                            });
                            self.inflight = None;
                            self.document_progress.clear();
                        }
                        let generation = self.take_generation();
                        self.stage_generation = generation;
                        picture.header.generation = generation;
                        self.receive(Shown {
                            poster: key.frame == PictureFrame::Poster,
                            size: key.size,
                            target: Some(key.target),
                            picture,
                        });
                    } else {
                        match &self.inflight {
                            Some(Sent::Picture {
                                key: k,
                                purpose: Purpose::Stage,
                                ..
                            }) if *k == key || k.same_pan(&key) => {}
                            None | Some(Sent::Play { .. }) => {
                                self.send_picture(key, Purpose::Stage, &mut out);
                            }
                            Some(Sent::Picture { .. })
                                if matches!(key.target, PictureTarget::Document { .. }) =>
                            {
                                self.send_picture(key, Purpose::Stage, &mut out);
                            }
                            Some(Sent::Picture { .. }) => {}
                        }
                    }
                }
            }
            None => {}
        }
        if !self.playing {
            self.stop_playback(&mut out);
        }
        if self.inflight.is_none() {
            if let Some(key) = self.next_reference() {
                out.extend(self.stop_sample());
                self.send_picture(key, Purpose::Reference, &mut out);
            } else {
                out.extend(self.read_next_sample());
                if let Some(key) = self.next_thumb() {
                    self.send_picture(key, Purpose::Thumbnail, &mut out);
                } else if let Some((key, purpose)) = self.next_filmstrip() {
                    self.send_picture(key, purpose, &mut out);
                }
            }
        } else if matches!(
            self.inflight,
            Some(Sent::Picture {
                purpose: Purpose::Filmstrip | Purpose::Saved,
                ..
            })
        ) && let Some(key) = self.next_reference()
        {
            out.extend(self.stop_sample());
            self.send_picture(key, Purpose::Reference, &mut out);
        }
        out
    }

    pub(super) fn stop_playback(&mut self, out: &mut Vec<Effect>) {
        if let Some(Sent::Play {
            generation,
            stopping,
            ..
        }) = &mut self.inflight
            && !*stopping
        {
            *stopping = true;
            out.push(Effect {
                request_id: *generation,
                command: Command::StopPlayback,
            });
        }
    }

    fn next_thumb(&self) -> Option<Key> {
        // Foreground sample reads and scopes own the same worker slot.
        if self.viewer.pending_sample().is_some() {
            return None;
        }
        self.scene
            .thumbs
            .iter()
            .map(|(_, source)| self.thumb_key(source))
            .find(|k| !self.cache.contains(k) && !self.thumb_failures.contains(k))
    }

    pub(super) const fn take_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation += 1;
        generation
    }

    fn send_picture(&mut self, key: Key, purpose: Purpose, out: &mut Vec<Effect>) {
        let generation = self.take_generation();
        if matches!(
            self.inflight,
            Some(Sent::Picture {
                purpose: Purpose::Filmstrip,
                ..
            })
        ) {
            self.dirty.thumbs = true;
        }
        if purpose == Purpose::Stage {
            self.stage_generation = generation;
            if matches!(key.target, PictureTarget::Document { .. }) {
                self.start_document_request();
            }
        } else if purpose == Purpose::Filmstrip {
            self.dirty.thumbs = true;
        }
        let frame = match key.frame {
            PictureFrame::Filmstrip { index } if purpose == Purpose::Saved => {
                PictureFrame::SavedThumbnail { index }
            }
            frame => frame,
        };
        out.push(Effect {
            request_id: generation,
            command: Command::Picture {
                generation,
                target: key.target.clone(),
                frame,
                view: key.view,
                options: key.options,
                size: key.size,
            },
        });
        self.inflight = Some(Sent::Picture {
            generation,
            key,
            purpose,
        });
    }

    fn send_play(
        &mut self,
        target: PictureTarget,
        from: u64,
        view: PictureView,
        options: PictureOptions,
        out: &mut Vec<Effect>,
    ) {
        let generation = self.take_generation();
        self.stage_generation = generation;
        if matches!(target, PictureTarget::Document { .. }) {
            self.start_document_request();
        }
        let document = matches!(target, PictureTarget::Document { .. });
        out.push(Effect {
            request_id: generation,
            command: Command::Play {
                planar: self.planar && document,
                generation,
                target: target.clone(),
                from,
                view,
                options,
                size: self.stage_box(),
                thumbnails: self.filmstrip.enabled && document,
            },
        });
        self.inflight = Some(Sent::Play {
            generation,
            target,
            view,
            options,
            size: self.stage_box(),
            stopping: false,
        });
    }
}
