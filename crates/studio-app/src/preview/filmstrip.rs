// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Lowest-priority decoded thumbnail filmstrip for Analyze documents.
//!
//! Thumbnails are decoded through the existing preview process using
//! [`PictureTarget::Document`] in [`PictureBox::FILMSTRIP`], strictly in
//! ascending output order within the visible viewport, so the engine's forward
//! decoder session is reused without random backward seeks. Foreground stage,
//! reference, playback, and sample work always take precedence. The other
//! thumbnails of the file come from the ones that the engine saved when it
//! indexed the file, without a decode.

use crate::present::number;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ops::Range;
use std::time::{Duration, Instant};

use studio_domain::preview::{
    PictureBox, PictureFrame, PictureOptions, PictureOrigin, PictureSurface, PictureTarget,
    PictureView, SAVED_THUMBNAILS,
};

use super::{Effect, Key, Preview, Purpose, Sent, Subject};
use crate::engine::Picture;
use crate::present::preview as text;

const MIN_VISIBLE: u32 = 3;
/// How long a page stays during playback. A new page changes every cell, and
/// at 120 pictures per second a page of 8 cells would last 67 ms.
const PAGE_TIME: Duration = Duration::from_millis(250);
const MAX_FILMSTRIP_FAILURES: usize = 2048;

/// User interaction with the Analyze thumbnail filmstrip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilmstripInput {
    /// The strip width or scroll offset changed.
    SetViewport {
        /// First visible output ordinal.
        first: u64,
        /// Number of visible cells that fit.
        visible: u32,
    },
    /// Scroll the filmstrip window by `delta` cells without changing selection.
    ScrollBy(i64),
    /// Re-center the filmstrip on the active output frame and resume following.
    CenterCurrent,
    /// Select and seek to output `ordinal`.
    Pick(u64),
    /// Step the active output by `delta` (`-1` or `+1`).
    Step(i64),
    /// Jump to the first (`false`) or last known (`true`) output.
    JumpEnd(bool),
}

/// Optional timeline provenance for one output ordinal in the filmstrip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilmstripMeta {
    /// Zero-based output ordinal.
    pub ordinal: u64,
    /// Random access point from native AV2 parsing.
    pub rap: bool,
    /// Displayed from a previously coded frame (`show_existing_frame` / redisplay).
    pub redisplay: bool,
    /// Exact formatted presentation timestamp when proven by the container/clock.
    pub time_text: Option<String>,
}

/// Visual state of one filmstrip cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilmstripCellState {
    /// Eligible for background decode once foreground work is idle.
    Queued,
    /// Currently decoding in the preview worker.
    Decoding,
    /// Decoded thumbnail pixels are cached and ready.
    Picture,
    /// The thumbnail failed or the selected view cannot start thumbnail decoding.
    Unavailable,
}

/// Display view of one visible filmstrip cell.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct FilmstripCellView<'a> {
    /// Zero-based output ordinal.
    pub ordinal: u64,
    /// Concise output index label (`#1`, `#2`, ...).
    pub label: String,
    /// Exact timestamp when proven, empty otherwise.
    pub time_text: String,
    /// Random access point marker.
    pub rap: bool,
    /// Redisplay marker.
    pub redisplay: bool,
    /// Matches the picture currently displayed on the main stage.
    pub committed: bool,
    /// Matches a pending seek target that has not finished decoding yet.
    pub pending: bool,
    /// Current decode/cache state of this cell.
    pub state: FilmstripCellState,
    /// Cached thumbnail picture when `state == Picture`.
    pub picture: Option<&'a Picture>,
    /// Accessible description for screen readers.
    pub accessible: String,
}

/// Display view of the entire filmstrip bar.
#[derive(Debug)]
pub struct FilmstripView<'a> {
    /// True when an Analyze document is attached to playback.
    pub available: bool,
    /// Total known output pictures (`0` while unknown/unplayable).
    pub total: u64,
    /// First visible zero-based ordinal.
    pub first_visible: u64,
    /// Whether the viewport follows active frame changes automatically.
    pub following: bool,
    /// The cell of the picture on the stage during playback. No cell is
    /// `committed` then: a change of two cells for each picture is slow to draw.
    pub playing: Option<usize>,
    /// Concise status line for the filmstrip header.
    pub status: String,
    /// Visible cells in ascending output order.
    pub items: Vec<FilmstripCellView<'a>>,
}

type FailureKey = (u64, PictureOptions);

#[derive(Debug, Default)]
pub(super) struct FilmstripFailures {
    set: HashSet<FailureKey>,
    order: VecDeque<FailureKey>,
}

impl FilmstripFailures {
    fn from_key(key: &Key) -> Option<FailureKey> {
        match key.frame {
            PictureFrame::Filmstrip { index } => Some((index, key.options)),
            _ => None,
        }
    }

    pub(super) fn record(&mut self, key: &Key) {
        let Some(entry) = Self::from_key(key) else {
            return;
        };
        if !self.set.insert(entry) {
            return;
        }
        self.order.push_back(entry);
        while self.order.len() > MAX_FILMSTRIP_FAILURES {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    pub(super) fn contains(&self, key: &Key) -> bool {
        Self::from_key(key).is_some_and(|entry| self.set.contains(&entry))
    }

    pub(super) fn clear(&mut self) {
        self.set.clear();
        self.order.clear();
    }
}

#[derive(Debug)]
pub(super) struct FilmstripState {
    pub(super) enabled: bool,
    pub(super) document: Option<u64>,
    pub(super) first_visible: u64,
    pub(super) visible_count: u32,
    pub(super) following: bool,
    /// Whether the window has the strip of a playback.
    pub(super) drawn_playing: bool,
    /// When playback turned the last page.
    pub(super) turned: Option<Instant>,
    pub(super) failures: FilmstripFailures,
    /// The thumbnails that the engine has not saved.
    pub(super) unsaved: FilmstripFailures,
    /// The engine indexed the whole file, so it has saved more thumbnails.
    pub(super) indexed: bool,
    pub(super) timeline_total: Option<u64>,
    pub(super) meta: BTreeMap<u64, FilmstripMeta>,
}

impl Default for FilmstripState {
    fn default() -> Self {
        Self {
            enabled: false,
            document: None,
            first_visible: 0,
            visible_count: 8,
            following: true,
            drawn_playing: false,
            turned: None,
            failures: FilmstripFailures::default(),
            unsaved: FilmstripFailures::default(),
            indexed: false,
            timeline_total: None,
            meta: BTreeMap::new(),
        }
    }
}

impl Preview {
    pub(super) fn reset_filmstrip(&mut self, document: Option<u64>) {
        self.filmstrip.document = document;
        self.filmstrip.first_visible = 0;
        self.filmstrip.following = true;
        self.filmstrip.failures.clear();
        self.filmstrip.unsaved.clear();
        self.filmstrip.indexed = false;
        self.filmstrip.timeline_total = None;
        self.filmstrip.meta.clear();
        self.dirty.thumbs = true;
    }

    pub(super) fn clear_filmstrip_failures(&mut self) {
        self.filmstrip.failures.clear();
        self.dirty.thumbs = true;
    }

    /// Updates timeline-derived metadata (total outputs, RAP/redisplay badges,
    /// proven timestamps) for the active Analyze document.
    pub fn sync_filmstrip_timeline(
        &mut self,
        document: u64,
        total_outputs: Option<u64>,
        complete: bool,
        meta: Vec<FilmstripMeta>,
    ) -> Vec<Effect> {
        if self.document_id() != Some(document) {
            return Vec::new();
        }
        let mut changed = !self.filmstrip.enabled;
        self.filmstrip.enabled = true;
        if self.filmstrip.timeline_total != total_outputs {
            self.filmstrip.timeline_total = total_outputs;
            changed = true;
        }
        if self.filmstrip.indexed != complete {
            self.filmstrip.indexed = complete;
            self.filmstrip.unsaved.clear();
            changed = true;
        }
        if complete
            && self.frames.is_none()
            && let Some(total) = total_outputs.filter(|&n| n > 0)
        {
            self.frames = Some(total);
            self.dirty.view = true;
            changed = true;
        }
        for item in meta {
            if self.filmstrip.meta.get(&item.ordinal) != Some(&item) {
                self.filmstrip.meta.insert(item.ordinal, item);
                changed = true;
            }
        }
        if changed {
            self.clamp_filmstrip_viewport();
            self.dirty.thumbs = true;
            return self.pump();
        }
        Vec::new()
    }

    /// Handles a user action on the filmstrip bar.
    pub fn filmstrip_input(&mut self, input: FilmstripInput) -> Vec<Effect> {
        self.filmstrip.enabled = true;
        match input {
            FilmstripInput::SetViewport { first, visible } => {
                let visible = visible.max(MIN_VISIBLE);
                let changed = self.filmstrip.visible_count != visible
                    || (!self.filmstrip.following && self.filmstrip.first_visible != first);
                self.filmstrip.visible_count = visible;
                if !self.filmstrip.following {
                    self.filmstrip.first_visible = first;
                }
                if self.filmstrip.following {
                    self.follow_filmstrip();
                } else {
                    self.clamp_filmstrip_viewport();
                }
                if changed {
                    self.dirty.thumbs = true;
                }
            }
            FilmstripInput::ScrollBy(delta) => {
                let next = self.filmstrip.first_visible.saturating_add_signed(delta);
                self.filmstrip.first_visible = next;
                self.clamp_filmstrip_viewport();
                self.filmstrip.following = self.active_cell_visible();
                self.dirty.thumbs = true;
            }
            FilmstripInput::CenterCurrent => {
                self.filmstrip.following = true;
                self.follow_filmstrip();
                self.dirty.thumbs = true;
            }
            FilmstripInput::Pick(ordinal) => {
                self.filmstrip.following = true;
                let mut out = self.pause_document();
                if let Some(one_based) = ordinal.checked_add(1) {
                    out.extend(self.input(super::Input::SeekOutput(one_based)));
                }
                self.follow_filmstrip();
                self.dirty.thumbs = true;
                return out;
            }
            FilmstripInput::Step(delta) => {
                self.filmstrip.following = true;
                let mut out = self.pause_document();
                out.extend(self.input(super::Input::Step(delta)));
                self.follow_filmstrip();
                self.dirty.thumbs = true;
                return out;
            }
            FilmstripInput::JumpEnd(to_end) => {
                self.filmstrip.following = true;
                let mut out = self.pause_document();
                if to_end {
                    if let Some(last) = self.filmstrip_total().checked_sub(1) {
                        out.extend(self.input(super::Input::Seek(last)));
                    }
                } else {
                    out.extend(self.input(super::Input::SeekOutput(1)));
                }
                self.follow_filmstrip();
                self.dirty.thumbs = true;
                return out;
            }
        }
        self.pump()
    }

    /// The strip follows the picture from now on, for a user who moves to a
    /// picture or starts playback.
    pub(super) fn attach_filmstrip(&mut self) {
        self.filmstrip.following = true;
        self.follow_filmstrip();
        self.dirty.thumbs |= self.document_id().is_some();
    }

    fn active_cell_visible(&self) -> bool {
        let first = self.filmstrip.first_visible;
        let end = first.saturating_add(u64::from(self.filmstrip.visible_count.max(1)));
        self.active_output_ordinal()
            .is_some_and(|active| (first..end).contains(&active))
    }

    /// Keeps the picture in view, unless the user scrolled away from it. A
    /// picture that comes back into view is followed again.
    pub(super) fn follow_filmstrip(&mut self) {
        self.filmstrip.following |= self.active_cell_visible();
        if !self.filmstrip.following {
            return;
        }
        let Some(active) = self.active_output_ordinal() else {
            return;
        };
        let visible = u64::from(self.filmstrip.visible_count.max(1));
        if self.playing && !self.active_cell_visible() {
            let turned = &mut self.filmstrip.turned;
            if turned.is_some_and(|at| at.elapsed() < PAGE_TIME) {
                return;
            }
            *turned = Some(Instant::now());
        }
        if active < self.filmstrip.first_visible {
            self.filmstrip.first_visible = active;
        } else if active >= self.filmstrip.first_visible.saturating_add(visible) {
            // Keep the visible page stable during playback. Sliding by one on
            // every frame invalidates every cell, even the cached thumbnails.
            self.filmstrip.first_visible = if self.playing {
                active
            } else {
                active.saturating_sub(visible.saturating_sub(1))
            };
        }
        self.clamp_filmstrip_viewport();
    }

    fn clamp_filmstrip_viewport(&mut self) {
        let total = self.filmstrip_total();
        let visible = u64::from(self.filmstrip.visible_count.max(1));
        let max_first = total.saturating_sub(visible);
        if self.filmstrip.first_visible > max_first {
            self.filmstrip.first_visible = max_first;
        }
    }

    pub(crate) fn active_output_ordinal(&self) -> Option<u64> {
        if self.viewer.canvas.is_some() {
            return None;
        }
        self.position.or_else(|| self.committed_output_ordinal())
    }

    pub(super) fn committed_output_ordinal(&self) -> Option<u64> {
        if self.viewer.canvas.is_some() {
            return None;
        }
        let shown = self.on_screen()?;
        if !matches!(shown.target, Some(PictureTarget::Document { .. }))
            || matches!(shown.picture.header.origin, PictureOrigin::Canvas(_))
        {
            return None;
        }
        Some(
            shown
                .picture
                .header
                .output
                .map_or(shown.picture.header.frame, |o| o.ordinal),
        )
    }

    pub(super) fn filmstrip_total(&self) -> u64 {
        if self.document_id().is_none() {
            return 0;
        }
        let from_frames = self.frames.unwrap_or(0);
        let from_timeline = self.filmstrip.timeline_total.unwrap_or(0);
        let from_committed = self
            .committed_output_ordinal()
            .and_then(|o| o.checked_add(1))
            .unwrap_or(0);
        from_frames.max(from_timeline).max(from_committed)
    }

    /// Keeps the thumbnails of the pictures that playback decoded.
    pub(crate) fn played_thumbnails(&mut self, pictures: Vec<Picture>) -> Vec<Effect> {
        let Some(Sent::Play {
            generation,
            target: target @ PictureTarget::Document { fingerprint, .. },
            options,
            ..
        }) = &self.inflight
        else {
            return Vec::new();
        };
        let in_view = self.filmstrip_range();
        let size = PictureBox::FILMSTRIP;
        for picture in pictures {
            let header = &picture.header;
            if header.generation != *generation {
                continue;
            }
            if header.options != *options
                || !super::document::names_output(header, fingerprint.len)
                || !super::viewer::valid_geometry(header, PictureView::Fit, size)
            {
                return self.refused("The engine sent an invalid thumbnail.");
            }
            let key = Key {
                target: target.clone(),
                frame: PictureFrame::Filmstrip {
                    index: header.frame,
                },
                view: PictureView::Fit,
                options: *options,
                size,
            };
            // The same thumbnail again would only draw its cell again.
            if self.cache.get(&key).is_some() {
                continue;
            }
            self.dirty.thumbs |= in_view.contains(&picture.header.frame);
            self.cache.put(key, picture, &in_view);
        }
        Vec::new()
    }

    pub(super) fn filmstrip_key(&self, ordinal: u64) -> Option<Key> {
        let subject = self.scene.stage.as_ref()?;
        if !matches!(subject, Subject::Document { .. }) {
            return None;
        }
        let target = subject.target()?;
        Some(Key {
            target,
            frame: PictureFrame::Filmstrip { index: ordinal },
            view: PictureView::Fit,
            options: self.viewer.options,
            size: PictureBox::FILMSTRIP,
        })
    }

    /// The cells in view.
    pub(super) fn filmstrip_range(&self) -> Range<u64> {
        let total = self.filmstrip_total();
        let visible = u64::from(self.filmstrip.visible_count.max(1));
        let first = self
            .filmstrip
            .first_visible
            .min(total.saturating_sub(visible));
        first..first.saturating_add(visible).min(total)
    }

    /// The next thumbnail to ask for, or `None` when foreground work is active.
    /// The cells in view go first, in ascending order. Then the saved
    /// thumbnails of the file come, so that a scroll shows them also while
    /// playback has the decoder.
    pub(super) fn next_filmstrip(&self) -> Option<(Key, Purpose)> {
        if !self.filmstrip.enabled || self.playing || self.viewer.pending_sample().is_some() {
            return None;
        }
        if self.document_id().is_none() || self.shown.is_none() {
            return None;
        }
        let total = self.filmstrip_total();
        if total == 0 {
            return None;
        }
        let view = self.filmstrip_range();
        let mut key = self.filmstrip_key(view.start)?;
        let cached = self.cache.cells(&key);
        let mut missing = |ordinals: &mut dyn Iterator<Item = u64>, purpose| {
            ordinals
                .filter(|ordinal| !cached.contains(ordinal))
                .map(|index| PictureFrame::Filmstrip { index })
                .find_map(|frame| {
                    key.frame = frame;
                    let settled = self.filmstrip.failures.contains(&key)
                        || purpose == Purpose::Saved && self.filmstrip.unsaved.contains(&key);
                    (!settled).then(|| (key.clone(), purpose))
                })
        };
        let next = missing(&mut view.clone(), Purpose::Filmstrip);
        // The engine saves the RGB thumbnails of the first outputs only.
        let saved = total <= SAVED_THUMBNAILS && self.viewer.options.surface == PictureSurface::Rgb;
        if next.is_some() || !saved {
            return next;
        }
        let mut others = (view.end..total).chain((0..view.start).rev());
        missing(&mut others, Purpose::Saved)
    }

    /// Current display state of the Analyze thumbnail filmstrip.
    #[must_use]
    pub fn filmstrip(&self) -> FilmstripView<'_> {
        let Some(_doc) = self.document_id() else {
            return FilmstripView {
                available: false,
                total: 0,
                first_visible: 0,
                following: true,
                playing: None,
                status: String::new(),
                items: Vec::new(),
            };
        };
        let total = self.filmstrip_total();
        let Range {
            start: first_visible,
            end,
        } = self.filmstrip_range();
        let committed = self.committed_output_ordinal();
        let pending = self
            .active_output_ordinal()
            .filter(|pos| Some(*pos) != committed)
            // The old picture stays selected until the new one is late.
            .filter(|_| self.held.is_none() || !self.document_progress.is_empty());
        let playing = committed
            .filter(|at| self.playing && (first_visible..end).contains(at))
            .and_then(|at| usize::try_from(at - first_visible).ok());
        let selected = committed.filter(|_| !self.playing);
        let decoding_ordinal = match &self.inflight {
            Some(Sent::Picture {
                key,
                purpose: Purpose::Filmstrip,
                ..
            }) => match key.frame {
                PictureFrame::Filmstrip { index } => Some(index),
                _ => None,
            },
            _ => None,
        };
        let mut cached_in_view = 0_u64;
        let mut items = Vec::with_capacity(usize::try_from(end - first_visible).unwrap_or(0));
        for ordinal in first_visible..end {
            if self
                .filmstrip_key(ordinal)
                .is_some_and(|key| self.cache.contains(&key))
            {
                cached_in_view += 1;
            }
            items.push(self.filmstrip_cell(ordinal, selected, pending, decoding_ordinal));
        }
        let status = filmstrip_status(
            total,
            first_visible,
            end,
            decoding_ordinal.is_some(),
            cached_in_view,
        );
        FilmstripView {
            available: true,
            total,
            first_visible,
            following: self.filmstrip.following,
            playing,
            status,
            items,
        }
    }

    fn filmstrip_cell(
        &self,
        ordinal: u64,
        committed: Option<u64>,
        pending: Option<u64>,
        decoding_ordinal: Option<u64>,
    ) -> FilmstripCellView<'_> {
        let key = self.filmstrip_key(ordinal);
        let failed = key
            .as_ref()
            .is_some_and(|k| self.filmstrip.failures.contains(k));
        // After a change of the plane or the grain, the old thumbnail stays
        // until the new one arrives.
        let cached = key.as_ref().and_then(|k| {
            let old = || self.cache.other_view(k).filter(|_| !failed);
            self.cache.peek(k).or_else(old)
        });
        let state = if cached.is_some() {
            FilmstripCellState::Picture
        } else if failed || (self.shown.is_none() && self.stage_failure.is_some()) {
            // next_filmstrip needs a displayed picture. A refused RGB view
            // cannot start the queue. Do not cache a failure for the plane.
            FilmstripCellState::Unavailable
        } else if decoding_ordinal == Some(ordinal) {
            FilmstripCellState::Decoding
        } else {
            FilmstripCellState::Queued
        };
        let meta = self.filmstrip.meta.get(&ordinal);
        let rap = meta.is_some_and(|m| m.rap);
        let redisplay = meta.is_some_and(|m| m.redisplay)
            || cached
                .and_then(|p| p.header.output)
                .is_some_and(|o| o.showing_offset.is_some() && o.showing_offset != o.coded_offset);
        let time_text = meta
            .and_then(|m| m.time_text.clone())
            .or_else(|| {
                cached
                    .and_then(|p| p.header.time)
                    .map(text::time)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let is_committed = committed == Some(ordinal);
        let is_pending = pending == Some(ordinal) && self.stage_failure.is_none();
        let one_based = number(ordinal);
        let label = format!("#{one_based}");
        let mut accessible = format!("Output {one_based}");
        if !time_text.is_empty() {
            accessible.push_str(", ");
            accessible.push_str(&time_text);
        }
        if rap {
            accessible.push_str(", random access point");
        }
        if redisplay {
            accessible.push_str(", redisplayed frame");
        }
        if is_committed {
            accessible.push_str(", showing");
        } else if is_pending {
            accessible.push_str(", loading");
        }
        if state == FilmstripCellState::Unavailable {
            accessible.push_str(", thumbnail unavailable");
        }
        FilmstripCellView {
            ordinal,
            label,
            time_text,
            rap,
            redisplay,
            committed: is_committed,
            pending: is_pending,
            state,
            picture: cached,
            accessible,
        }
    }
}

fn filmstrip_status(
    total: u64,
    first_visible: u64,
    end: u64,
    decoding: bool,
    cached_in_view: u64,
) -> String {
    if total == 0 {
        "Waiting for decoded outputs…".to_owned()
    } else if decoding {
        format!(
            "Outputs {}–{} of {} · decoding thumbnails ({}/{})",
            number(first_visible),
            end,
            total,
            cached_in_view,
            end.saturating_sub(first_visible)
        )
    } else {
        format!("Outputs {}–{} of {}", number(first_visible), end, total)
    }
}
