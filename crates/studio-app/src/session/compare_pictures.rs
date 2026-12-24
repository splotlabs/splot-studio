// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Owns the preview process that makes the pictures of a comparison. It
//! runs only while Compare shows a pair that is read. Letting it go ends
//! it and releases its decoders and pictures.

use studio_domain::compare::Position;
use studio_domain::preview::SamplePoint;
use studio_domain::protocol::{Event, ProtocolError};

use super::{Delivery, Outcome, Role, Route, Session, Workspace, ending_text};
use crate::compare::Status;
use crate::compare::pictures::{Effect, Input, Pictures};

impl Session {
    /// The picture area of the Compare workspace.
    #[must_use]
    pub const fn compare_pictures(&self) -> &Pictures {
        &self.compare_pictures
    }

    /// Whether a preview process serves the comparison, for tests of its lifecycle.
    #[must_use]
    pub const fn comparing_pictures(&self) -> bool {
        self.compare_previewer.is_some()
    }

    /// The selected position of the comparison: one row of its alignment.
    /// `None` when no pair is read or the alignment has no rows.
    #[must_use]
    pub fn compare_position(&self) -> Option<Position> {
        self.compare_pictures.position()
    }

    /// Selects the row of the alignment that is exactly `position`. All
    /// views of the comparison follow it. A position that is not a row of
    /// the current alignment changes nothing: `Outcome::pictures` is false.
    pub fn seek_comparison(&mut self, position: Position) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        let (_, effects) = self.compare_pictures.seek(position);
        self.run_compare_pictures(effects)
    }

    /// Selects one aligned output pair and its native sample together.
    pub(super) fn select_mismatch_sample(
        &mut self,
        position: Position,
        point: SamplePoint,
        center: bool,
    ) -> Outcome {
        let effects = self
            .compare_pictures
            .select_mismatch_sample(position, point, center);
        let mut outcome = self.run_compare_pictures(effects);
        self.metrics.follow(self.compare_pictures.position());
        outcome.compare |= self.metrics.take_dirty();
        outcome
    }

    /// The user did something in the picture area of Compare.
    pub fn compare_pictures_input(&mut self, input: Input) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        let before = self.compare_pictures.position();
        let was_playing = self.compare_pictures.is_playing();
        let effects = self.compare_pictures.input(input);
        let mut outcome = self.run_compare_pictures(effects);
        let position = self.compare_pictures.position();
        let playing = self.compare_pictures.is_playing();
        if !playing && (position != before || was_playing) {
            // A step or pause in the picture views selects the metric row of the pair.
            self.metrics.follow(position);
            outcome.compare |= self.metrics.take_dirty();
        }
        outcome
    }

    /// Brings the picture area up to date with the pair and the workspace.
    pub(super) fn sync_compare_pictures(&mut self) -> Outcome {
        let session = match self.compare.status() {
            Status::Ready(session) => Some(session),
            _ => None,
        };
        let visible = self.state.workspace() == Workspace::Compare;
        let effects = self
            .compare_pictures
            .sync(session, visible, &self.changed_files);
        let mut outcome = self.run_compare_pictures(effects);
        outcome.merge(self.sync_first_difference());
        outcome
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn deliver_compare_pictures(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        let current = self
            .compare_previewer
            .as_ref()
            .is_some_and(|(n, _)| *n == spawn);
        let before = self.compare_pictures.position();
        let was_playing = self.compare_pictures.is_playing();
        let effects = match delivery {
            // The slot is emptied also for a process that was let go.
            Delivery::Pairs(slot) => match slot.take() {
                Some(pictures) if current => self.compare_pictures.pictures(pictures),
                _ => Vec::new(),
            },
            delivery @ (Delivery::Pictures(_) | Delivery::Thumbnails(_)) => {
                // A comparison asks for no single picture.
                delivery.discard();
                Vec::new()
            }
            _ if !current => Vec::new(),
            Delivery::Event(envelope) => match envelope.body {
                Event::CompareSample {
                    generation,
                    point,
                    a,
                    b,
                    difference,
                } => self
                    .compare_pictures
                    .sample_answer(generation, point, a, b, difference),
                Event::ComparePlaybackStatus {
                    generation,
                    row,
                    state,
                    displayed,
                    dropped,
                } => {
                    self.compare_pictures
                        .playback_status(generation, row, state, displayed, dropped);
                    Vec::new()
                }
                Event::ComparePlaybackEnded {
                    generation,
                    row,
                    reason,
                    displayed,
                    dropped,
                } => self
                    .compare_pictures
                    .playback_ended(generation, row, reason, displayed, dropped),
                Event::PictureProgress {
                    generation,
                    stage,
                    completed,
                    total,
                } => {
                    self.compare_pictures
                        .progress(generation, stage, completed, total);
                    Vec::new()
                }
                Event::PictureUnavailable {
                    generation,
                    code,
                    message,
                    file,
                    side,
                } => self
                    .compare_pictures
                    .unavailable(generation, code, &message, (file, side)),
                Event::Error { message, .. } => self.compare_pictures.refused(&message),
                _ => Vec::new(),
            },
            Delivery::Ended(ending) => {
                let intentional = self
                    .compare_previewer
                    .take()
                    .is_some_and(|(_, worker)| worker.stopped_cleanly_for_update());
                if intentional {
                    self.compare_pictures.released_for_update();
                    return Outcome::nothing();
                }
                let incompatible = matches!(
                    ending.error,
                    Some(ProtocolError::IncompatibleVersion { .. })
                );
                self.compare_pictures
                    .process_ended(&ending_text(&ending), incompatible)
            }
            Delivery::Advanced(_)
            | Delivery::JournalSaved(_)
            | Delivery::Related(_)
            | Delivery::Fingerprint(..)
            | Delivery::FreeSpace(_)
            | Delivery::Destinations(_)
            | Delivery::PartialCleaned { .. }
            | Delivery::ExportDestinations(_)
            | Delivery::Blocks { .. }
            | Delivery::ExportCleaned(_) => Vec::new(),
        };
        let mut outcome = self.picture_answer(effects);
        let position = self.compare_pictures.position();
        let playing = self.compare_pictures.is_playing();
        if !playing && (position != before || was_playing) {
            self.metrics.follow(position);
            outcome.compare |= self.metrics.take_dirty();
        }
        outcome
    }

    /// Carries out what the picture area asked for after an answer of the
    /// engine. A changed file that the answer found goes to the record.
    pub(super) fn picture_answer(&mut self, effects: Vec<Effect>) -> Outcome {
        let mut outcome = self.run_compare_pictures(effects);
        if let Some(files) = self.compare_pictures.take_change_report() {
            for found in &files {
                self.changed_files.observe(
                    &found.asked,
                    found.file.as_ref(),
                    found.expected.as_ref(),
                    0,
                );
            }
            outcome.merge(self.sync_evidence());
        }
        outcome
    }

    /// Sends the requests of the picture area. Starts the process when
    /// none runs. A process that cannot be written to ends by itself, and
    /// the end of its output reports that.
    fn run_compare_pictures(&mut self, effects: Vec<Effect>) -> Outcome {
        for effect in effects {
            let (request_id, command) = match effect {
                Effect::Release => {
                    // Dropping the worker closes its input. It exits.
                    self.compare_previewer = None;
                    continue;
                }
                Effect::Send(request_id, command) => (request_id, command),
            };
            if self.compare_previewer.is_none() {
                let spawn = self.compare_previewers_started;
                self.compare_previewers_started += 1;
                match self.spawn_as(Role::Preview, Route::ComparePictures(spawn)) {
                    Ok(worker) => self.compare_previewer = Some((spawn, worker)),
                    Err(why) => {
                        // No process runs: the area gives up and the rest is not sent.
                        let _ = self.compare_pictures.spawn_failed(&why);
                        break;
                    }
                }
            }
            if let Some((_, worker)) = &mut self.compare_previewer
                && worker.send(request_id, command).is_err()
            {
                worker.close_input();
            }
        }
        Outcome {
            compare: self.sync_semantic(),
            pictures: self.compare_pictures.take_dirty(),
            ..Outcome::nothing()
        }
    }
}
