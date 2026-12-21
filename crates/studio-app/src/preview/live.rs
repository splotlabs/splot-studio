// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The live pictures of the selected Encode job.

use studio_domain::preview::PictureBox;
use studio_domain::protocol::Command;

use super::{Effect, Preview, Shown, Subject, text};
use crate::engine::Picture;

/// The live pictures asked of a job, by `Start` (generation 0) or by
/// `LivePictures`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LiveRequest {
    job: u64,
    generation: u64,
    size: Option<PictureBox>,
}

impl Preview {
    /// The box live pictures are asked for at a job's start.
    #[must_use]
    pub fn live_box(&self) -> PictureBox {
        self.viewport.for_zoom(1)
    }

    /// The live pictures job `job` makes from its start, as generation 0.
    pub fn start_live(&mut self, job: u64) -> Option<PictureBox> {
        let size = self.live_wanted(job);
        self.live_request = Some(LiveRequest {
            job,
            generation: 0,
            size,
        });
        size
    }

    /// The command that changes the live pictures of the job that was last
    /// asked, when they no longer match what the picture area shows: the
    /// window was minimized or restored, the stage changed size, or the
    /// stage stopped or started showing the job.
    pub fn live_change(&mut self) -> Option<Effect> {
        let size = self.live_wanted(self.live_request?.job);
        let request = self.live_request.as_mut()?;
        if request.size == size {
            return None;
        }
        request.generation += 1;
        request.size = size;
        Some(Effect {
            request_id: request.job,
            command: Command::LivePictures {
                generation: request.generation,
                size,
            },
        })
    }

    /// Pictures no larger than the stage while the visible window shows the
    /// live picture of `job`; none otherwise.
    fn live_wanted(&self, job: u64) -> Option<PictureBox> {
        let shown = matches!(self.scene.stage, Some(Subject::Live { job: j, .. }) if j == job);
        (shown && self.visible && self.sized).then_some(self.live_box())
    }

    /// A live picture from job `job`. Kept only while the selected file is
    /// that job's.
    pub fn live(&mut self, job: u64, picture: Picture) {
        if !matches!(self.scene.stage, Some(Subject::Live { job: j, .. }) if j == job) {
            return;
        }
        // A picture made before the last request does not fit it.
        let generation = self
            .live_request
            .filter(|request| request.job == job)
            .map_or(0, |request| request.generation);
        if picture.header.generation != generation {
            return;
        }
        if let Some(count) = picture.header.frame_count {
            self.frames = Some(count);
        }
        self.live_note = None;
        if !self.comparing {
            self.shown = Some(Shown {
                picture: picture.clone(),
                target: None,
                size: self.live_box(),
                poster: false,
            });
            self.dirty.picture = true;
        }
        self.live = Some(picture);
        self.dirty.view = true;
    }

    /// Job `job` cannot send live pictures.
    pub fn live_unavailable(&mut self, job: u64, message: &str) {
        if matches!(self.scene.stage, Some(Subject::Live { job: j, .. }) if j == job) {
            self.live_note = Some(text::live_failure(message));
            self.dirty.view = true;
        }
    }
}
