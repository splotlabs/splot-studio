// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The picture area as the window draws it.

use studio_domain::preview::{OutputEvent, PictureOrigin, PictureView};

use super::{Preview, Subject, ViewerView, text};
use crate::engine::Picture;

/// What the picture area is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageState {
    /// No file: the drop zone.
    None,
    /// Waiting for a picture; a quiet placeholder.
    Loading,
    /// A picture.
    Picture,
    /// No picture, with why.
    Unavailable,
}

/// The picture area as the window draws it: one flag per control.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct StageView {
    /// What it shows.
    pub state: StageState,
    /// The picture, in [`StageState::Picture`].
    pub picture: Option<Picture>,
    /// The picture is actual pixels, one per physical pixel.
    pub native: bool,
    /// Which side is visible, and what else is true of it.
    pub badge: String,
    /// What pressing does, or that the original is on its way.
    pub hint: String,
    /// The placeholder's or the failure's text.
    pub message: String,
    /// The transport row (stepping, scrubber, play, actual pixels) is shown.
    pub transport: bool,
    /// Its controls can be used now.
    pub navigable: bool,
    /// The frame count, `0` when it is not known.
    pub frames: u64,
    /// The frame shown, zero-based.
    pub position: u64,
    /// `12 / 300`.
    pub frame_text: String,
    /// `0:00.40`, or empty when the time is not known.
    pub time_text: String,
    /// The preview process failed, so asking again can bring the picture.
    pub can_retry: bool,
    /// Play is offered.
    pub can_play: bool,
    /// Playing now.
    pub playing: bool,
    /// The timing assumption or a playback problem.
    pub play_note: String,
    /// The shown output of a document has no time, so playback assumes one.
    pub assumes_rate: bool,
    /// Why Analyze could not use the entered output number.
    pub seek_error: String,
    /// The current file scan or decode work in Analyze.
    pub decode_work: String,
    /// Output identity for the current Analyze picture.
    pub output: Option<OutputEvent>,
    /// Precise controls for Analyze.
    pub viewer: ViewerView,
    /// Press and hold shows the original.
    pub can_compare: bool,
    /// Showing the original while held.
    pub comparing: bool,
    /// The actual-pixels toggle is offered.
    pub can_native: bool,
    /// The actual-pixels toggle is on.
    pub native_on: bool,
    /// The whole state in one sentence, for screen readers.
    pub accessible: String,
}

impl Preview {
    /// The picture area as it should be drawn now.
    #[must_use]
    pub fn view(&self) -> StageView {
        let mut view = StageView {
            state: StageState::None,
            picture: None,
            native: false,
            badge: String::new(),
            hint: String::new(),
            message: String::new(),
            transport: false,
            navigable: false,
            frames: 0,
            position: 0,
            frame_text: String::new(),
            time_text: String::new(),
            can_retry: false,
            can_play: false,
            playing: self.playing,
            play_note: String::new(),
            assumes_rate: false,
            seek_error: String::new(),
            decode_work: String::new(),
            output: None,
            viewer: ViewerView::default(),
            can_compare: false,
            comparing: self.comparing,
            can_native: false,
            native_on: self.native.is_some(),
            accessible: String::new(),
        };
        let Some(subject) = &self.scene.stage else {
            return view;
        };
        let live = matches!(subject, Subject::Live { .. });
        let document = matches!(subject, Subject::Document { .. });
        match (&self.shown, subject) {
            // The card under the area says the file is being read.
            (_, Subject::Loading { .. }) => view.state = StageState::Loading,
            // The card says why the file cannot be converted; there is no
            // picture to have, so there is no area.
            (_, Subject::Unavailable { .. }) => return view,
            (Some(shown), _) => {
                let header = &shown.picture.header;
                view.state = StageState::Picture;
                view.picture = Some(shown.picture.clone());
                view.native = matches!(header.view, PictureView::Native { .. });
                let waiting = live && header.origin == PictureOrigin::Source && !self.comparing;
                view.badge = text::badge(header, self.frames, waiting);
                view.time_text = header.time.map_or_else(String::new, text::time);
                view.position = self.current_frame().unwrap_or(header.frame);
                view.output = header.output;
                view.frames = self.frames.unwrap_or(0);
                view.frame_text = text::frame_of(view.position, self.frames);
            }
            (None, _) => match (&self.broken, &self.stage_failure) {
                (Some(why), _) if !live => {
                    view.state = StageState::Unavailable;
                    view.message.clone_from(why);
                }
                (_, Some(why)) => {
                    view.state = StageState::Unavailable;
                    view.message.clone_from(why);
                }
                _ => {
                    view.state = StageState::Loading;
                    let message = if live {
                        text::WAITING_LIVE
                    } else {
                        text::LOADING
                    };
                    message.clone_into(&mut view.message);
                }
            },
        }
        if let Some(note) = self.live_note.as_ref().filter(|_| live) {
            view.message.clone_from(note);
        }
        view.navigable = self.navigable() && (document || view.state == StageState::Picture);
        view.transport = document || self.can_native() && view.state != StageState::Unavailable;
        if document {
            self.document_view(&mut view);
            self.viewer_view(&mut view);
        }
        view.can_retry = self.process_failed && view.state == StageState::Unavailable;
        view.can_play = view.navigable && self.can_play();
        view.assumes_rate = document && self.assumes_rate();
        view.play_note = if document {
            self.document_play_note()
        } else if !view.navigable || view.can_play || self.playing {
            String::new()
        } else {
            self.play_note
                .clone()
                .unwrap_or_else(|| text::NO_TIMING.to_owned())
        };
        view.can_compare = self.can_compare() || self.comparing;
        let original = self
            .shown
            .as_ref()
            .is_some_and(|s| s.picture.header.origin == PictureOrigin::Source);
        view.hint = match (self.comparing, original) {
            (false, _) if view.can_compare => text::HOLD.to_owned(),
            (true, false) => text::LOADING_ORIGINAL.to_owned(),
            _ => String::new(),
        };
        view.can_native = self.can_native() && view.state == StageState::Picture;
        view.accessible = text::accessible(&view);
        view
    }
}
