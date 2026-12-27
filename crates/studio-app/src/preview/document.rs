// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Playback of an independently opened Analyze document.

use crate::present::number;
use studio_domain::layers::{LayerDecodeSelection, LayerDecodeStatus, LayerScope};
use studio_domain::preview::{
    OutputEvent, PictureFailure, PictureFrame, PictureHeader, PictureOrigin, PictureStage,
    PictureTarget,
};
use studio_domain::protocol::Command;

use super::{Effect, Preview, Sent, StageView, Subject, Want};

/// The picture is an output of the document of `len` bytes, inside the file.
pub(super) fn names_output(header: &PictureHeader, len: u64) -> bool {
    header.origin == PictureOrigin::Document
        && header.output.is_some_and(|event| {
            event.ordinal == header.frame
                && event.unit_len > 0
                && event
                    .unit_offset
                    .checked_add(event.unit_len)
                    .is_some_and(|end| end <= len)
                && [
                    event.coded_offset,
                    event.showing_offset,
                    event.sequence_offset,
                ]
                .into_iter()
                .flatten()
                .all(|offset| offset < len)
        })
}

/// The most pictures for which playback keeps showing the last time.
const HELD_TIME_PICTURES: u64 = 32;

impl Preview {
    pub(super) const fn document_id(&self) -> Option<u64> {
        match self.scene.stage {
            Some(Subject::Document { document, .. }) => Some(document),
            _ => None,
        }
    }

    pub(crate) fn take_layer_decode_feedback(
        &mut self,
    ) -> Option<(u64, LayerDecodeSelection, LayerDecodeStatus)> {
        self.layer_decode_feedback.take()
    }

    pub(super) fn accept_layer_decode(&mut self, shown: &super::Shown) {
        let Some((target, output)) = shown.target.as_ref().zip(shown.picture.header.output) else {
            return;
        };
        let PictureTarget::Document {
            document,
            selection,
            ..
        } = target
        else {
            return;
        };
        let asked = match selection {
            LayerDecodeSelection::Default => return,
            LayerDecodeSelection::OperatingPoint {
                scope: LayerScope::Extended { id },
                ..
            } => *id == output.extended_layer,
            LayerDecodeSelection::OperatingPoint { .. } => true,
            LayerDecodeSelection::EmbeddedLayer { id } => *id == output.embedded_layer,
        };
        if !self.on_side(target) || !asked {
            return;
        }
        self.layer_decode_feedback = Some((*document, *selection, LayerDecodeStatus::Active));
    }

    pub(super) fn reject_layer_decode(
        &mut self,
        target: &PictureTarget,
        code: PictureFailure,
        message: &str,
    ) {
        let PictureTarget::Document {
            document,
            selection:
                selection @ (LayerDecodeSelection::OperatingPoint { .. }
                | LayerDecodeSelection::EmbeddedLayer { .. }),
            ..
        } = target
        else {
            return;
        };
        if matches!(
            code,
            PictureFailure::Unreadable
                | PictureFailure::Unsupported
                | PictureFailure::SourceChanged
        ) || (code == PictureFailure::OutOfRange && self.current_frame() == Some(0))
        {
            self.layer_decode_feedback = Some((
                *document,
                *selection,
                LayerDecodeStatus::Rejected(message.to_owned()),
            ));
        }
    }

    pub(super) fn reset_layer_decode_feedback(&mut self) {
        if let Some(Subject::Document {
            document,
            selection:
                selection @ (LayerDecodeSelection::OperatingPoint { .. }
                | LayerDecodeSelection::EmbeddedLayer { .. }),
            ..
        }) = &self.scene.stage
        {
            self.layer_decode_feedback = Some((*document, *selection, LayerDecodeStatus::Pending));
        }
    }

    pub(super) fn release_document(&mut self, out: &mut Vec<Effect>) {
        if let Some(document) = self.document_id() {
            if self.document_request().is_some() {
                self.inflight = None;
            }
            out.push(Effect {
                request_id: self.take_generation(),
                command: Command::CloseDocumentPlayback { document },
            });
        }
    }

    fn document_request(&self) -> Option<(u64, &PictureTarget)> {
        let (generation, target) = match self.inflight.as_ref()? {
            Sent::Picture {
                generation, key, ..
            } => (*generation, &key.target),
            Sent::Play {
                generation, target, ..
            } => (*generation, target),
        };
        matches!(target, PictureTarget::Document { .. }).then_some((generation, target))
    }

    pub(super) fn document_request_generation(&self) -> Option<u64> {
        if matches!(
            self.inflight,
            Some(
                Sent::Play { stopping: true, .. }
                    | Sent::Picture {
                        purpose: super::Purpose::Reference
                            | super::Purpose::Filmstrip
                            | super::Purpose::Saved,
                        ..
                    }
            )
        ) {
            return None;
        }
        self.document_request().map(|(generation, _)| generation)
    }

    pub(super) fn valid_document_answer(&self, header: &PictureHeader) -> bool {
        let Some((generation, PictureTarget::Document { fingerprint, .. })) =
            self.document_request()
        else {
            return true;
        };
        if generation != header.generation {
            return true;
        }
        if let Some(Sent::Picture {
            key,
            purpose: super::Purpose::Stage,
            ..
        }) = &self.inflight
        {
            if let PictureFrame::Canvas { key: canvas } = key.frame {
                return header.origin == PictureOrigin::Canvas(canvas)
                    && header.output.is_none()
                    && header.frame == 0
                    && header.time.is_none()
                    && header.frame_count.is_none()
                    && key.options == header.options
                    && header.options.grain == studio_domain::preview::GrainPolicy::Skip
                    && super::viewer::valid_geometry(header, key.view, key.size);
            }
            if !self.matches_contributor(header) {
                return false;
            }
        }
        let frame_matches = match &self.inflight {
            Some(Sent::Picture { key, .. }) => {
                key.options == header.options
                    && super::viewer::valid_geometry(header, key.view, key.size)
                    && matches!(key.frame, PictureFrame::Index { index } | PictureFrame::Filmstrip { index } if index == header.frame)
            }
            Some(Sent::Play {
                options,
                view,
                size,
                ..
            }) => *options == header.options && super::viewer::valid_geometry(header, *view, *size),
            None => false,
        };
        frame_matches && names_output(header, fingerprint.len)
    }

    pub(super) fn start_document_request(&mut self) {
        self.viewer.drop_pending();
        match self.current_frame() {
            Some(ordinal) if !self.playing => self.viewer.retain_sample_for(
                ordinal,
                self.viewer.options.surface,
                self.viewer.options.grain,
            ),
            _ => self.viewer.clear_inspection(),
        }
        self.document_progress.clear();
        self.document_notice.clear();
        self.clear_stage_failure();
        let position = self.current_frame();
        if self
            .shown
            .as_ref()
            .is_some_and(|s| Some(s.picture.header.frame) != position)
        {
            self.hold_picture();
        }
        self.dirty.view = true;
    }

    /// Whether a foreground document picture or sample request is still in flight.
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.document_request_generation().is_some() || self.viewer.pending_sample().is_some()
    }

    /// What the user waits for on the stage.
    pub(crate) fn work(&self) -> Option<&str> {
        if self.playing {
            return None;
        }
        if self.scope_running() {
            return Some("Measuring samples");
        }
        if !self.document_progress.is_empty() {
            return Some(&self.document_progress);
        }
        match self.inflight {
            _ if self.viewer.pending_sample().is_some() => Some("Reading the pixel"),
            Some(Sent::Picture { purpose, .. }) => match purpose {
                super::Purpose::Stage => Some("Decoding the picture"),
                super::Purpose::Reference => Some("Decoding the reference picture"),
                super::Purpose::Thumbnail | super::Purpose::Filmstrip | super::Purpose::Saved => {
                    None
                }
            },
            _ => None,
        }
    }

    /// The decoder makes thumbnails. Nobody waits for them. To read a saved one
    /// is no work to show, and an animation would only slow the reads down.
    pub(crate) const fn making_thumbnails(&self) -> bool {
        matches!(
            self.inflight,
            Some(Sent::Picture {
                purpose: super::Purpose::Thumbnail | super::Purpose::Filmstrip,
                ..
            })
        )
    }

    pub(super) fn document_decoding(&self) -> bool {
        self.viewer.pending_sample().is_some()
            || self.document_request_generation().is_some()
                && (self.shown.is_none() || !self.document_progress.is_empty())
    }

    pub(super) fn cancel_document_work(&mut self) -> Vec<Effect> {
        if self.viewer.pending_sample().is_some() {
            let mut out = self.cancel_sample();
            out.extend(self.pump());
            return out;
        }
        self.cancel_document_decode()
    }

    pub(super) fn cancel_document_decode(&mut self) -> Vec<Effect> {
        let Some(request_id) = self.document_request_generation() else {
            return Vec::new();
        };
        if let Some(Sent::Picture { key, .. }) = self.inflight.take()
            && let Some(shown) = &self.shown
            && shown.same_frame(&key)
        {
            // A cancelled zoom must not restart on the next unrelated input.
            self.viewer.restore_transform(shown.picture.header.view);
        }
        self.playing = false;
        self.replay = false;
        self.document_progress.clear();
        self.dirty.view = true;
        if self.shown.is_none() {
            self.fail_document("Decode cancelled.".into());
        }
        vec![Effect {
            request_id,
            command: Command::StopPlayback,
        }]
    }

    pub(super) fn partial_coverage(&mut self, message: String) {
        self.playing = false;
        self.document_progress.clear();
        if self.shown.is_some() {
            self.document_notice = message;
        } else {
            self.held = None;
            self.next = None;
            self.dirty.thumbs = true;
            self.stage_failure = Some(message);
            self.dirty.picture = true;
        }
        if let Some(Want::Picture(key)) = self.want() {
            self.failed = Some(key);
        }
        self.dirty.view = true;
    }

    pub(super) fn fail_document(&mut self, message: String) {
        self.viewer.clear_inspection();
        self.playing = false;
        self.replay = false;
        self.before_next = None;
        self.shown = None;
        self.held = None;
        self.next = None;
        self.document_progress.clear();
        self.dirty.thumbs = true;
        self.stage_failure = Some(message);
        if let Some(Want::Picture(key)) = self.want() {
            self.failed = Some(key);
        }
        self.dirty.picture = true;
        self.dirty.view = true;
    }

    /// New work counts for a document seek. Older requests cannot change the status.
    pub fn progress(
        &mut self,
        generation: u64,
        stage: PictureStage,
        completed: u64,
        total: Option<u64>,
    ) {
        if self.document_request_generation() != Some(generation)
            && self.viewer.pending_sample() != Some(generation)
        {
            return;
        }
        let count = total.map_or_else(
            || completed.to_string(),
            |total| format!("{completed} / {total}"),
        );
        // The filmstrip marks a late picture.
        self.dirty.thumbs |= self.document_progress.is_empty();
        self.document_progress = match stage {
            PictureStage::Scan => format!("Reading file bytes ({count})"),
            PictureStage::Replay => {
                format!("Decoding pictures ({count})")
            }
        };
        self.dirty.view = true;
    }

    pub(super) fn seek_output(&mut self, output: u64) {
        if self.document_id().is_none() {
            return;
        }
        if let Some(index) = output
            .checked_sub(1)
            .filter(|index| self.frames.is_none_or(|count| *index < count))
        {
            self.playing = false;
            self.seek(index);
        } else {
            self.document_notice = self.frames.map_or_else(
                || "Enter a positive output number.".into(),
                |count| format!("Enter an output number from 1 to {count}."),
            );
            self.dirty.view = true;
        }
    }

    pub(super) fn document_view(&self, view: &mut StageView) {
        view.seek_error.clone_from(&self.document_notice);
        let decoding = self.document_decoding();
        if decoding {
            // Most requests end in milliseconds. A status for that time would
            // only flash, so it waits for the progress of the engine.
            view.decode_work.clone_from(&self.document_progress);
        }
        let started = if let Some(key) = self.viewer.canvas {
            view.frame_text = format!("Canvas · Atlas {}", key.id);
            view.time_text.clear();
            view.navigable = false;
            "Reading canvas…".into()
        } else {
            view.position = self.current_frame().unwrap_or(0);
            view.frames = self.frames.unwrap_or(0);
            let started = format!("Decoding to output {}…", number(view.position));
            let mut named = view.position;
            if self.held.is_some() {
                if view.decode_work.is_empty() {
                    named = self.committed_output_ordinal().unwrap_or(named);
                } else {
                    // The wanted picture is late, so the old one says it.
                    view.badge.clone_from(&started);
                    view.time_text.clear();
                }
            }
            view.frame_text = format!("Output {}", super::text::frame_of(named, self.frames));
            view.output_number = number(named).to_string();
            started
        };
        if decoding && self.on_screen().is_none() {
            view.message = if view.decode_work.is_empty() {
                started
            } else {
                view.decode_work.clone()
            };
        }
    }

    pub(super) fn document_play_note(&self) -> String {
        if self.viewer.canvas.is_some() {
            return "Select a sample to show its source. Use Back to return.".into();
        }
        if self.assumes_rate() {
            return "Studio assumes 30 fps where the stream gives no time.".into();
        }
        String::new()
    }

    /// The text for a picture without a time. A packet can hold many pictures
    /// and has one time, so a text for each picture would change many times
    /// each second. During playback the last time stays until the next one.
    pub(super) fn missing_time(&self, frame: u64) -> String {
        match self.last_time {
            Some((last, time))
                if self.playing
                    && frame
                        .checked_sub(last)
                        .is_some_and(|gap| gap <= HELD_TIME_PICTURES) =>
            {
                super::text::time(time)
            }
            Some(_) => super::text::NO_TIME.to_owned(),
            None => String::new(),
        }
    }

    /// The stream gave no time, and no interval for the shown output.
    pub(super) fn assumes_rate(&self) -> bool {
        self.viewer.canvas.is_none()
            && self.last_time.is_none()
            && self.on_screen().is_some_and(|shown| {
                let header = &shown.picture.header;
                header.time.is_none_or(|time| time.den == 0)
                    && header
                        .output
                        .and_then(|output| output.interval)
                        .is_none_or(|time| time.num == 0 || time.den == 0)
            })
    }

    /// Pauses Analyze playback while the user examines linked bytes.
    pub fn pause_document(&mut self) -> Vec<Effect> {
        if self.document_id().is_some() && self.playing {
            self.input(super::Input::PlayPause)
        } else {
            Vec::new()
        }
    }

    /// The selected Analyze document and the byte offset linked to its shown output.
    #[must_use]
    pub fn output_byte(&self, link: i32) -> Option<(u64, u64)> {
        let document = self.document_id()?;
        let OutputEvent {
            unit_offset,
            coded_offset,
            showing_offset,
            sequence_offset,
            ..
        } = self.shown.as_ref()?.picture.header.output.as_ref()?;
        let offset = match link {
            0 => Some(*unit_offset),
            1 => *coded_offset,
            2 => *showing_offset,
            3 => *sequence_offset,
            _ => None,
        }?;
        Some((document, offset))
    }
}
