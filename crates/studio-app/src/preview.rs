// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The picture area at the top of the card and the row thumbnails: which
//! picture is shown, and which requests the one preview engine process gets.
//!
//! [`Preview`] is a state machine without processes or windows. The
//! [`Scene`] says what the selected file can show ([`Subject`]); the user's
//! [`Input`] says which frame, side and view; engine answers arrive as
//! [`Picture`]s. Every change returns the [`Effect`]s (commands) to send.
//!
//! Transport rules:
//! - Generations increase with every `Picture` or `Play` sent. A picture is
//!   shown only when it answers the newest stage request and shows the side
//!   the user is looking at; anything else is dropped.
//! - At most one request is in flight. A new Analyze seek or playback
//!   request replaces older work at once. Encode stepping coalesces to the
//!   latest position while it waits for a still picture.
//! - Thumbnails go out only when no stage request waits and nothing plays.
//! - Answered pictures are kept in a [`CACHE_BYTES`] cache, least recently
//!   used first out, and dropped once their file leaves the list. Thumbnails
//!   have their own room beside it.
//! - Nothing is sent while the window is hidden; playback stops then.
//! - A process that dies is restarted for the next request, at most
//!   [`MAX_DEATHS`] times in a row without an answer in between.
//!
//! A source picture never stands in for a result: the side label is taken
//! from the shown picture's own origin.

use studio_domain::analysis::SourceDigest;
use studio_domain::job::WirePath;
use studio_domain::layers::{LayerDecodeSelection, LayerDecodeStatus};
use studio_domain::preview::{
    GrainPolicy, MediaTime, PictureBox, PictureFailure, PictureFrame, PictureOptions,
    PictureOrigin, PictureSurface, PictureTarget, PictureView, SourceRef,
};
use studio_domain::protocol::Command;

use crate::engine::Picture;
use crate::present::preview as text;
use crate::queue::ItemId;

mod cache;
mod document;
mod filmstrip;
mod live;
mod reference;
mod scene;
mod stage;
#[cfg(test)]
mod tests;
mod transport;
mod viewer;

use cache::Cache;
use filmstrip::FilmstripState;
pub use filmstrip::{
    FilmstripCellState, FilmstripCellView, FilmstripInput, FilmstripMeta, FilmstripView,
};
use live::LiveRequest;
use reference::ReferencePreview;
pub use scene::{Scene, Subject, scene};
pub use stage::{StageState, StageView};
use transport::{Purpose, Sent, Want};
use viewer::Viewer;
pub(crate) use viewer::blocks::{BlockPicture, BlockViewport, ShownPixel};
pub(crate) use viewer::{
    HistoryView, anchored_origin, plane_rect, position_in_view, region_zoom, sample_grid,
    step_zoom, subsampling, valid_scope, viewport_center_sample, zoom_anchor_fraction,
};
pub use viewer::{ViewerTool, ViewerView, ZOOMS};

/// The memory answered pictures may hold, in bytes (about five 1080p pictures).
pub const CACHE_BYTES: usize = 32 * 1024 * 1024;

/// How many times in a row the preview process may die before the preview
/// gives up for this session.
pub const MAX_DEATHS: u32 = 3;

/// A row thumbnail's size in logical pixels; the window draws it this size.
pub const THUMB_LOGICAL: (f32, f32) = (64.0, 36.0);

/// Something the user did to the picture area, or the window around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The picture area and a row thumbnail in physical pixels.
    Resized {
        /// The picture area.
        stage: PictureBox,
        /// A row thumbnail.
        thumb: PictureBox,
    },
    /// The window can be seen (`false`: minimized).
    Visible(bool),
    /// Press and hold (`true`) or release (`false`): show the original.
    Compare(bool),
    /// Move this many frames.
    Step(i64),
    /// Go to this frame.
    Seek(u64),
    /// Go to this one-based output number in Analyze.
    SeekOutput(u64),
    /// Cancel the current Analyze decode request.
    CancelDecode,
    /// Go to the last frame.
    End,
    /// Play, or pause.
    PlayPause,
    /// Start the preview process again and ask again for what it did not show.
    Retry,
    /// Select the RGB presentation or a decoded plane in Analyze.
    Surface(PictureSurface),
    /// Set the active pointer tool (`Select` or `Pan`) in Analyze.
    Tool(ViewerTool),
    /// Set the Analyze viewer scale. Zero fits the picture.
    Zoom(u8),
    /// Step the Analyze viewer zoom out (`-1`) or in (`+1`), anchored to viewport center.
    ZoomStep(i32),
    /// Pointer-anchored zoom step at physical pixel `(x, y)` inside `(width, height)`.
    ZoomAt {
        /// Signed zoom step (`-1` or `+1`).
        step: i32,
        /// Physical column in the painted picture.
        x: i32,
        /// Physical row in the painted picture.
        y: i32,
        /// Painted picture width in physical pixels.
        width: i32,
        /// Painted picture height in physical pixels.
        height: i32,
    },
    /// Left, top, width and height in samples relative to the displayed image.
    ZoomRegion([i32; 4]),
    /// Frame a coded-luma rectangle inside the Analyze viewer.
    ZoomToRect(studio_domain::preview::SampleRect),
    /// Center and zoom onto the active sample coordinate.
    ZoomToSample,
    /// Select the Analyze film grain policy.
    Grain(GrainPolicy),
    /// Read the sample at a point relative to the painted image.
    PickSample {
        /// Physical pixels from the left edge of the image.
        x: i32,
        /// Physical pixels from the top edge of the image.
        y: i32,
        /// The painted image width in physical pixels.
        width: i32,
        /// The painted image height in physical pixels.
        height: i32,
    },
    /// Measure the area in view again, after a cancel or a failure.
    MeasureScope,
    /// Measure the whole picture, or only the part in view.
    ScopeWhole(bool),
    /// Cancel the current measurement.
    CancelScope,
    /// Read a sample at typed coordinates in the selected visible plane.
    ReadSample {
        /// The column, when the text is a valid integer.
        x: Option<u32>,
        /// The row, when the text is a valid integer.
        y: Option<u32>,
    },
    /// Switch between fitting the frame and actual pixels.
    ToggleNative,
    /// Move the actual-pixels view by this many physical pixels.
    Pan {
        /// To the right.
        dx: i64,
        /// Down.
        dy: i64,
    },
}

/// A command for the preview process. Its request id is its generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    /// The envelope's request id.
    pub request_id: u64,
    /// The command.
    pub command: Command,
}

/// A move on the same grid can wait for the in-flight picture. Changing
/// magnification must still supersede it.
pub(crate) fn same_grid(a: PictureView, b: PictureView) -> bool {
    match (a, b) {
        (PictureView::Native { .. }, PictureView::Native { .. }) => true,
        (PictureView::Zoom { factor: a, .. }, PictureView::Zoom { factor: b, .. }) => a == b,
        _ => false,
    }
}

/// What the window must redraw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dirty {
    /// The picture area's picture.
    pub picture: bool,
    /// Its labels, state and controls.
    pub view: bool,
    /// The row thumbnails and document filmstrip.
    pub thumbs: bool,
}

impl Dirty {
    /// Anything at all.
    #[must_use]
    pub const fn any(self) -> bool {
        self.picture || self.view || self.thumbs
    }
}

/// Which request a picture answers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    target: PictureTarget,
    frame: PictureFrame,
    view: PictureView,
    options: PictureOptions,
    size: PictureBox,
}

impl Key {
    fn same_pan(&self, other: &Self) -> bool {
        matches!(self.target, PictureTarget::Document { .. })
            && self.target == other.target
            && self.frame == other.frame
            && self.options == other.options
            && self.size == other.size
            && same_grid(self.view, other.view)
    }
}

/// The picture on the stage and what it is.
#[derive(Debug, Clone)]
struct Shown {
    picture: Picture,
    /// `None` for a live picture.
    target: Option<PictureTarget>,
    size: PictureBox,
    /// It answered a poster request.
    poster: bool,
}

impl Shown {
    fn shows(&self, key: &Key) -> bool {
        self.size == key.size && self.picture.header.view == key.view && self.same_frame(key)
    }

    fn same_frame(&self, key: &Key) -> bool {
        self.target.as_ref() == Some(&key.target)
            && self.picture.header.options == key.options
            && match key.frame {
                PictureFrame::Poster => self.poster,
                PictureFrame::Filmstrip { .. } | PictureFrame::SavedThumbnail { .. } => false,
                PictureFrame::Canvas { key } => {
                    self.picture.header.origin == PictureOrigin::Canvas(key)
                }
                PictureFrame::Index { index } => {
                    !matches!(self.picture.header.origin, PictureOrigin::Canvas(_))
                        && self.picture.header.frame == index
                }
            }
    }
}

/// The picture area's state and the preview process's request queue. The
/// flags are independent (sized, visible, comparing, playing).
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct Preview {
    pub(crate) planar: bool,
    scene: Scene,
    viewport: PictureBox,
    thumb_box: PictureBox,
    /// A size has been reported; nothing is requested before.
    sized: bool,
    visible: bool,
    /// The frame asked for; `None` for the poster.
    position: Option<u64>,
    /// The frame count as last learned.
    frames: Option<u64>,
    /// Actual pixels, with the view's top-left corner.
    native: Option<(u32, u32)>,
    comparing: bool,
    /// The frame compared, fixed when the press started.
    compare_frame: Option<u64>,
    /// What was shown when the press started, to come back to.
    saved: Option<Shown>,
    playing: bool,
    /// Whether the window has the filmstrip of a playback.
    drawn_playing: bool,
    /// The scrubber moved while playing: play on from there.
    replay: bool,
    play_note: Option<String>,
    /// The last document picture with a time, and that time.
    last_time: Option<(u64, MediaTime)>,
    shown: Option<Shown>,
    stage_failure: Option<String>,
    document_progress: String,
    document_notice: String,
    layer_decode_feedback: Option<(u64, LayerDecodeSelection, LayerDecodeStatus)>,
    /// A newer prefix available for the next seek or playback request.
    document_digest: Option<Box<SourceDigest>>,
    /// The last output while Next checks for the end of a stream with an unknown count.
    before_next: Option<Shown>,
    /// The previous document picture. It stays on screen until the wanted one
    /// arrives. Only the drawing uses it: samples, links and exports come from
    /// `shown`.
    held: Option<Shown>,
    /// The next picture waits for its block outlines, so that both change at
    /// once.
    with_blocks: bool,
    /// The wanted picture, complete, while its block outlines are read. `held`
    /// is on screen meanwhile.
    next: Option<Shown>,
    viewer: Viewer,
    /// The stage request that failed, not asked again.
    failed: Option<Key>,
    /// The newest live picture of the subject's job.
    live: Option<Picture>,
    live_note: Option<String>,
    /// The live pictures last asked of the newest job that was asked.
    live_request: Option<LiveRequest>,
    next_generation: u64,
    /// The newest stage request sent (`Picture` or `Play`).
    stage_generation: u64,
    inflight: Option<Sent>,
    /// Deaths of the process without an answer in between.
    deaths: u32,
    /// The preview gave up on this subject, with why. Another subject or
    /// [`Input::Retry`] tries again.
    broken: Option<String>,
    /// The process, not the file, is why the stage has no picture.
    process_failed: bool,
    cache: Cache,
    thumb_failures: Vec<Key>,
    filmstrip: FilmstripState,
    reference: Option<ReferencePreview>,
    /// The Analyze file that the engine found changed after its read, for
    /// the record of changed files: the document, the path that Studio
    /// asked for and the canonical path of the file that the engine opened.
    changed_file: Option<(u64, WirePath, Option<WirePath>)>,
    dirty: Dirty,
}

impl Default for Preview {
    fn default() -> Self {
        Self::new()
    }
}

impl Preview {
    pub(crate) fn update_busy(&self) -> bool {
        self.playing
            || self.inflight.is_some()
            || self.reference_preview_pending()
            || self.viewer.pending_sample().is_some()
    }

    /// Nothing selected, nothing requested.
    #[must_use]
    pub fn new() -> Self {
        Self {
            planar: false,
            scene: Scene::default(),
            viewport: PictureBox::clamped(1, 1),
            thumb_box: PictureBox::clamped(1, 1),
            sized: false,
            visible: true,
            position: None,
            frames: None,
            native: None,
            comparing: false,
            compare_frame: None,
            saved: None,
            playing: false,
            drawn_playing: false,
            replay: false,
            play_note: None,
            last_time: None,
            shown: None,
            stage_failure: None,
            document_progress: String::new(),
            document_notice: String::new(),
            layer_decode_feedback: None,
            document_digest: None,
            before_next: None,
            held: None,
            with_blocks: false,
            next: None,
            viewer: Viewer::default(),
            failed: None,
            live: None,
            live_note: None,
            live_request: None,
            next_generation: 1,
            stage_generation: 0,
            inflight: None,
            deaths: 0,
            broken: None,
            process_failed: false,
            cache: Cache::default(),
            thumb_failures: Vec::new(),
            filmstrip: FilmstripState::default(),
            reference: None,
            changed_file: None,
            dirty: Dirty::default(),
        }
    }

    /// The Analyze file that a picture answer found changed after the read
    /// of its document, once.
    pub(crate) const fn take_changed_file(&mut self) -> Option<(u64, WirePath, Option<WirePath>)> {
        self.changed_file.take()
    }

    /// The bytes the cache holds.
    #[must_use]
    pub const fn cached_bytes(&self) -> usize {
        self.cache.bytes()
    }

    /// What changed since the last call.
    pub fn take_dirty(&mut self) -> Dirty {
        // The filmstrip marks the picture in another way during playback.
        if std::mem::replace(&mut self.drawn_playing, self.playing) != self.playing {
            self.dirty.thumbs |= self.document_id().is_some();
        }
        std::mem::take(&mut self.dirty)
    }

    /// The app state changed: follow the selected file and the list.
    pub fn sync(&mut self, mut scene: Scene) -> Vec<Effect> {
        let mut out = Vec::new();
        if scene.thumbs != self.scene.thumbs {
            self.dirty.thumbs = true;
        }
        if let (
            Some(Subject::Document {
                document,
                path,
                fingerprint,
                digest,
                selection,
            }),
            Some(Subject::Document {
                document: new_document,
                path: new_path,
                fingerprint: new_fingerprint,
                digest: new_digest,
                selection: new_selection,
            }),
        ) = (&mut self.scene.stage, &mut scene.stage)
            && document == new_document
            && path == new_path
            && fingerprint == new_fingerprint
            && selection == new_selection
            && new_digest.bytes > digest.bytes
        {
            if new_digest.bytes == new_fingerprint.len {
                // A frame export needs a picture verified against the complete source.
                // Keep the selected output and view while the worker verifies it.
                digest.clone_from(new_digest);
                self.document_digest = None;
            } else {
                self.document_digest = Some(std::mem::replace(new_digest, digest.clone()));
            }
        }
        if scene.stage != self.scene.stage {
            let same_document = matches!(
                (&self.scene.stage, &scene.stage),
                (Some(Subject::Document {
                    document: old, path: old_path, fingerprint: old_stamp, ..
                }), Some(Subject::Document {
                    document: new, path: new_path, fingerprint: new_stamp, ..
                })) if old == new && old_path == new_path && old_stamp == new_stamp
            );
            let previous_grain = self.viewer.options.grain;
            self.release_document(&mut out);
            self.layer_decode_feedback = None;
            let keep = matches!(
                (&self.scene.stage, &scene.stage),
                (Some(Subject::Source { item: a, .. }), Some(Subject::Live { item: b, .. })) if a == b
            );
            self.position = matches!(scene.stage, Some(Subject::Document { .. })).then_some(0);
            self.frames = scene.stage.as_ref().and_then(Subject::frames);
            self.comparing = false;
            self.compare_frame = None;
            self.saved = None;
            self.playing = false;
            self.replay = false;
            self.play_note = None;
            self.last_time = None;
            self.document_progress.clear();
            self.document_notice.clear();
            self.document_digest = None;
            self.before_next = None;
            self.viewer = Viewer::default();
            if same_document {
                self.viewer.options.grain = previous_grain;
            }
            self.clear_stage_failure();
            self.revive();
            self.live = None;
            self.live_note = None;
            self.held = None;
            self.next = None;
            if !keep {
                self.shown = None;
            }
            self.scene.stage = scene.stage;
            self.reset_filmstrip(self.document_id());
            if self.native.is_some() {
                self.native = Some(self.centre());
            }
            self.dirty.picture = true;
            self.dirty.view = true;
            self.dirty.thumbs = true;
        }
        self.scene.thumbs = scene.thumbs;
        let scene = &self.scene;
        self.cache.retain(|k| referenced(scene, &k.target));
        self.thumb_failures.retain(|k| referenced(scene, &k.target));
        if self.document_id().is_none() {
            self.filmstrip.failures.clear();
        }
        out.extend(self.pump());
        out
    }

    /// The user did something to the picture area or the window.
    #[allow(clippy::too_many_lines)]
    pub fn input(&mut self, input: Input) -> Vec<Effect> {
        match input {
            Input::Resized { stage, thumb } => {
                if (stage, thumb) != (self.viewport, self.thumb_box) || !self.sized {
                    self.dirty.thumbs |= thumb != self.thumb_box;
                    self.viewport = stage;
                    self.thumb_box = thumb;
                    self.sized = true;
                    if let Some(origin) = self.native {
                        self.native = Some(self.clamp_origin(origin));
                    }
                }
            }
            Input::Visible(visible) => {
                self.visible = visible;
                if !visible && self.playing {
                    self.playing = false;
                    self.dirty.view = true;
                }
                if !visible && self.document_id().is_some() {
                    return self.cancel_document_work();
                }
            }
            Input::Compare(on) => self.compare(on),
            Input::Step(_) | Input::End if self.viewer.canvas.is_some() => return Vec::new(),
            Input::Step(delta) => {
                // Stepping is frame by frame: it pauses.
                self.playing = false;
                if let Some(frame) = self.current_frame() {
                    let to = if delta < 0 {
                        frame.saturating_sub(delta.unsigned_abs())
                    } else {
                        frame.saturating_add(delta.unsigned_abs())
                    };
                    let before_next =
                        if delta == 1 && self.document_id().is_some() && self.frames.is_none() {
                            self.shown.clone()
                        } else {
                            None
                        };
                    self.seek(to);
                    self.before_next = before_next;
                }
            }
            Input::Seek(frame) => self.seek(frame),
            Input::SeekOutput(output) => self.seek_output(output),
            Input::CancelScope if !self.scope_running() => return Vec::new(),
            Input::CancelDecode | Input::CancelScope => {
                if self.scope_running() {
                    self.viewer.cancel_scope(self.scope_query());
                }
                return self.cancel_document_work();
            }
            Input::Retry => self.retry(),
            Input::Surface(surface) => {
                self.choose_surface(surface);
                self.clear_filmstrip_failures();
            }
            Input::Tool(tool) => self.set_tool(tool),
            Input::Zoom(factor) => self.choose_zoom(factor),
            Input::ZoomStep(delta) => self.zoom_step(delta),
            Input::ZoomAt {
                step,
                x,
                y,
                width,
                height,
            } => self.zoom_at(step, x, y, width, height),
            Input::ZoomRegion(region) => self.zoom_region(region),
            Input::ZoomToRect(rect) => self.zoom_to_rect(rect),
            Input::ZoomToSample => self.zoom_to_sample(),
            Input::Grain(grain) => {
                self.choose_grain(grain);
                self.clear_filmstrip_failures();
            }
            Input::PickSample {
                x,
                y,
                width,
                height,
            } => {
                let mut out = Vec::new();
                if self.playing {
                    self.playing = false;
                    self.dirty.view = true;
                    self.stop_playback(&mut out);
                }
                out.extend(self.pick_sample(x, y, width, height));
                if self.inflight.is_none() && self.viewer.pending_sample().is_none() {
                    out.extend(self.pump());
                }
                return out;
            }
            Input::MeasureScope => return self.measure_scope(),
            Input::ScopeWhole(whole) => return self.choose_scope_area(whole),
            Input::ReadSample { x, y } => {
                let mut out = Vec::new();
                if self.playing {
                    self.playing = false;
                    self.dirty.view = true;
                    self.stop_playback(&mut out);
                }
                out.extend(self.read_sample(x, y));
                if self.inflight.is_none() && self.viewer.pending_sample().is_none() {
                    out.extend(self.pump());
                }
                return out;
            }
            Input::End => {
                let count = self.frames.or_else(|| {
                    self.document_id()
                        .and_then(|_| Some(self.filmstrip_total()).filter(|&n| n > 0))
                });
                if let Some(count) = count {
                    self.seek(count.saturating_sub(1));
                }
            }
            Input::PlayPause => {
                if self.playing {
                    if self.document_id().is_some() && self.document_decoding() {
                        return self.cancel_document_decode();
                    }
                    self.playing = false;
                } else if self.can_play() {
                    self.promote_document_digest();
                    self.before_next = None;
                    if let (Some(frame), Some(count)) = (self.current_frame(), self.frames)
                        && frame.saturating_add(1) >= count
                    {
                        self.position = Some(0);
                    }
                    self.playing = true;
                    self.attach_filmstrip();
                }
                self.dirty.view = true;
            }
            Input::ToggleNative => {
                if self.can_native() {
                    self.native = match self.native {
                        Some(_) => None,
                        None => Some(self.centre()),
                    };
                    self.dirty.view = true;
                }
            }
            Input::Pan { dx, dy } => {
                if self.document_id().is_some() {
                    self.pan_document(dx, dy);
                } else if let Some((x, y)) = self.native {
                    let moved = |at: u32, by: i64| {
                        let at = i64::from(at).saturating_add(by).max(0);
                        u32::try_from(at).unwrap_or(u32::MAX)
                    };
                    self.native = Some(self.clamp_origin((moved(x, dx), moved(y, dy))));
                }
            }
        }
        self.pump()
    }

    /// The row thumbnail of `item`, when one has arrived.
    #[must_use]
    pub fn thumbnail(&self, item: ItemId) -> Option<&Picture> {
        let (_, source) = self.scene.thumbs.iter().find(|(i, _)| *i == item)?;
        self.cache.peek(&self.thumb_key(source))
    }

    fn thumb_key(&self, source: &SourceRef) -> Key {
        Key {
            target: PictureTarget::Source {
                source: source.clone(),
            },
            frame: PictureFrame::Poster,
            view: PictureView::Fit,
            options: PictureOptions::default(),
            size: self.thumb_box,
        }
    }

    fn compare(&mut self, on: bool) {
        if on == self.comparing {
            return;
        }
        if on {
            let Some(frame) = self.shown.as_ref().map(|s| s.picture.header.frame) else {
                return;
            };
            if !self.can_compare() {
                return;
            }
            self.comparing = true;
            self.compare_frame = Some(frame);
            self.saved = self.shown.clone();
        } else {
            self.comparing = false;
            self.compare_frame = None;
            let saved = self.saved.take();
            if matches!(self.scene.stage, Some(Subject::Live { .. })) {
                if let Some(live) = self.live.clone() {
                    self.shown = Some(Shown {
                        picture: live,
                        target: None,
                        size: self.live_box(),
                        poster: false,
                    });
                } else {
                    self.shown = saved;
                }
                self.dirty.picture = true;
            } else if let (Some(saved), Some(Want::Picture(key))) = (saved, self.want())
                && saved.target.as_ref() == Some(&key.target)
                && saved.picture.header.frame == self.current_frame().unwrap_or(u64::MAX)
                && saved.picture.header.view == key.view
            {
                self.shown = Some(saved);
                self.dirty.picture = true;
            }
        }
        self.dirty.view = true;
    }

    fn promote_document_digest(&mut self) {
        if let Some(Subject::Document { digest, .. }) = &mut self.scene.stage
            && let Some(next) = self.document_digest.take()
        {
            *digest = next;
        }
    }

    fn clear_stage_failure(&mut self) {
        self.dirty.thumbs |= self.stage_failure.take().is_some() && self.document_id().is_some();
        self.failed = None;
    }

    fn seek(&mut self, frame: u64) {
        if !self.navigable() {
            return;
        }
        let frame = self
            .frames
            .map_or(frame, |count| frame.min(count.saturating_sub(1)));
        if self.document_id().is_some() {
            self.promote_document_digest();
            if self.viewer.canvas.take().is_some() {
                self.viewer.clear_inspection();
                self.hold_picture();
            }
            self.before_next = None;
            let options = self.viewer.options;
            self.viewer
                .retain_sample_for(frame, options.surface, options.grain);
            self.clear_stage_failure();
            self.document_notice.clear();
            // Keep only a picture that still represents the requested output.
            if self
                .shown
                .as_ref()
                .is_some_and(|s| s.picture.header.frame != frame)
            {
                self.hold_picture();
            }
        }
        self.position = Some(frame);
        self.attach_filmstrip();
        if self.comparing {
            self.compare_frame = Some(frame);
        }
        self.replay = self.playing;
        self.dirty.view = true;
    }

    pub(crate) const fn is_playing(&self) -> bool {
        self.playing
    }

    pub(crate) fn playing_document(&self) -> bool {
        self.playing && self.document_id().is_some()
    }

    fn show(&mut self, shown: Shown) {
        self.before_next = None;
        if matches!(
            shown.picture.header.origin,
            PictureOrigin::Document | PictureOrigin::Canvas(_)
        ) {
            let header = &shown.picture.header;
            if let Some(time) = header.time.filter(|time| time.den != 0) {
                self.last_time = Some((header.frame, time));
            }
            self.viewer.accept_picture(&shown);
            self.accept_layer_decode(&shown);
        }
        // Encode row posters are independent of the frame on stage.
        self.dirty.thumbs |= self.document_id().is_some()
            && self.shown.as_ref().is_none_or(|old| {
                old.target != shown.target
                    || old.picture.header.frame != shown.picture.header.frame
                    || old.picture.header.origin != shown.picture.header.origin
                    || old.picture.header.frame_count != shown.picture.header.frame_count
                    || old.picture.header.options != shown.picture.header.options
            });
        self.shown = Some(shown);
        self.held = None;
        self.next = None;
        self.follow_filmstrip();
        self.clear_stage_failure();
        self.process_failed = false;
        self.document_progress.clear();
        self.dirty.picture = true;
        self.dirty.view = true;
    }

    /// Shows the wanted picture, or keeps it until its block outlines are
    /// ready. Without an old picture there is nothing to look at meanwhile.
    fn receive(&mut self, shown: Shown) {
        if self.with_blocks && self.held.is_some() && self.document_id().is_some() {
            self.next = Some(shown);
            self.dirty.view = true;
        } else {
            self.show(shown);
        }
    }

    /// Whether the block outlines are on, and with them [`Self::next`].
    pub(crate) const fn wait_for_blocks(&mut self, on: bool) {
        self.with_blocks = on;
    }

    /// The block outlines are ready, or there are none to wait for.
    pub(crate) fn show_next(&mut self) -> Vec<Effect> {
        let Some(next) = self.next.take() else {
            return Vec::new();
        };
        self.show(next);
        self.pump()
    }

    /// The previous picture is on screen until the wanted one is ready.
    pub(crate) const fn changing_picture(&self) -> bool {
        self.held.is_some()
    }

    /// Asks for another document picture. The old one stays on screen.
    fn hold_picture(&mut self) {
        if let Some(shown) = self.shown.take() {
            self.held = Some(shown);
            self.dirty.picture = true;
        }
    }

    /// The wanted picture, or the previous one until it arrives.
    fn on_screen(&self) -> Option<&Shown> {
        self.shown.as_ref().or(self.held.as_ref())
    }

    /// The frame the user is at: the one asked for, or the one shown.
    fn current_frame(&self) -> Option<u64> {
        self.position
            .or_else(|| self.shown.as_ref().map(|s| s.picture.header.frame))
    }

    fn navigable(&self) -> bool {
        self.broken.is_none()
            && matches!(
                self.scene.stage,
                Some(Subject::Source { .. } | Subject::Result { .. } | Subject::Document { .. })
            )
            && self.current_frame().is_some()
    }

    fn can_play(&self) -> bool {
        self.viewer.canvas.is_none()
            && self.navigable()
            && self.play_note.is_none()
            && (self.document_id().is_some() || self.timing_known())
    }

    /// The shown picture has a time, so the stream has frame timing.
    fn timing_known(&self) -> bool {
        self.shown
            .as_ref()
            .is_some_and(|s| s.picture.header.time.is_some())
    }

    fn can_compare(&self) -> bool {
        self.broken.is_none()
            && match self.scene.stage {
                Some(Subject::Live { .. } | Subject::Result { .. }) => self
                    .shown
                    .as_ref()
                    .is_some_and(|s| s.picture.header.origin != PictureOrigin::Source),
                _ => false,
            }
    }

    fn can_native(&self) -> bool {
        self.broken.is_none()
            && matches!(
                self.scene.stage,
                Some(Subject::Source { .. } | Subject::Result { .. })
            )
    }

    /// The actual-pixels view centred on the frame.
    fn centre(&self) -> (u32, u32) {
        let (width, height) = self
            .scene
            .stage
            .as_ref()
            .map_or((0, 0), Subject::frame_size);
        (
            width.saturating_sub(u32::from(self.stage_box().width)) / 2,
            height.saturating_sub(u32::from(self.stage_box().height)) / 2,
        )
    }

    fn clamp_origin(&self, (x, y): (u32, u32)) -> (u32, u32) {
        let (width, height) = self
            .scene
            .stage
            .as_ref()
            .map_or((0, 0), Subject::frame_size);
        (
            x.min(width.saturating_sub(u32::from(self.stage_box().width))),
            y.min(height.saturating_sub(u32::from(self.stage_box().height))),
        )
    }

    pub(crate) fn export_frame_source(
        &self,
        source: crate::export_jobs::ExportSource,
    ) -> Option<crate::export_jobs::ExportFrameSource> {
        use studio_domain::export::{ExportLayer, ExportSampleFormat};

        let shown = self.shown.as_ref()?;
        let header = &shown.picture.header;
        if header.generation != self.stage_generation {
            return None;
        }
        let PictureTarget::Document {
            document,
            path,
            fingerprint,
            digest,
            selection,
        } = shown.target.as_ref()?
        else {
            return None;
        };
        if *document != source.document
            || *path != source.source.path
            || *fingerprint != source.source.fingerprint
            || **digest != source.source.digest
        {
            return None;
        }
        let output = header.output?;
        let info = header.document_info.as_deref()?;
        Some(crate::export_jobs::ExportFrameSource {
            source,
            generation: header.generation,
            ordinal: output.ordinal,
            layer: ExportLayer {
                extended: output.extended_layer,
                embedded: output.embedded_layer,
                temporal: output.temporal_layer,
            },
            expected: ExportSampleFormat {
                bit_depth: info.bit_depth,
                chroma: info.chroma,
            },
            grain: header.options.grain,
            selection: *selection,
        })
    }
}

/// Whether `target` reads a file the scene still shows.
fn referenced(scene: &Scene, target: &PictureTarget) -> bool {
    match target {
        PictureTarget::Reference { .. } => false,
        PictureTarget::Source { source } => {
            scene.thumbs.iter().any(|(_, s)| s == source)
                || scene
                    .stage
                    .as_ref()
                    .and_then(Subject::source)
                    .is_some_and(|s| s == source)
        }
        PictureTarget::Document {
            document,
            path,
            fingerprint,
            digest,
            selection,
        } => matches!(
            &scene.stage,
            Some(Subject::Document {
                document: active_doc,
                path: active_path,
                fingerprint: active_fp,
                digest: active_digest,
                selection: active_sel,
            }) if active_doc == document
                && active_path == path
                && active_fp == fingerprint
                && active_digest == digest
                && active_sel == selection
        ),
        PictureTarget::Result { path, .. } => {
            matches!(&scene.stage, Some(Subject::Result { path: p, .. }) if p == path)
        }
    }
}
