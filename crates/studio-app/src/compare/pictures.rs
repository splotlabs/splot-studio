// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The picture area of the Compare workspace: one selected row of the
//! alignment, shown as side A or side B, side by side, as a wipe, or as
//! exact sample differences.
//!
//! [`Pictures`] is a state machine without I/O. It decides what to ask a
//! dedicated preview process for and what is on screen. The rules:
//!
//! - The selected [`Position`] is one row of the alignment mapping. A row
//!   names the output of each side. Studio never pairs two outputs that the
//!   mapping does not pair. No mapping means no picture.
//! - One request asks for all pictures of a row and one answer carries
//!   them. An answer is used only when its generation is the generation of
//!   the newest request and each picture is the output that the request
//!   named. A request is made for one session epoch. The epoch changes
//!   when an input, the codec or the policy changes.
//! - The views share one zoom and one pan only when both sides have one
//!   picture size and one chroma layout. Otherwise each picture is scaled
//!   to fit and the workspace says so. Wipe, zoom and sample values are
//!   then unavailable.
//! - A difference exists only for a matched row of a pair whose sample
//!   values are comparable. The engine computes it from the decoded planes.
//! - The area keeps the pictures of one answer: at most two. It keeps none
//!   while Compare is not shown, and the process is let go then.

use studio_domain::compare::{
    ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, ComparisonSession,
    Compatibility, DifferenceDisplay, EvidenceIdentity, MAX_DIFFERENCE_GAIN, Mapping,
    PairClockSource, PairContent, PairPlaybackEndReason, PairPlaybackPolicy, PairPlaybackState,
    PairSchedule, PairedOutput, Position, Reference, SampleDomain, Side, SideFiles, SideRefusal,
    StreamInput,
};
use studio_domain::job::{ChromaLayout, WirePath};
use studio_domain::preview::{
    GrainPolicy, PictureBox, PictureFailure, PictureHeader, PictureOrigin, PictureStage,
    PictureSurface, PictureTarget, PictureView, SamplePlane, SamplePoint,
};
use studio_domain::protocol::Command;

use super::{Found, SavedComparison};
use crate::changed_files::ChangedFiles;
use crate::engine::PairPictures;
use crate::preview::{
    MAX_DEATHS, ViewerTool, ZOOMS, anchored_origin, position_in_view, step_zoom,
    viewport_center_sample, zoom_anchor_fraction,
};

#[cfg(test)]
mod tests;
mod view;

pub use view::{Arrangement, Pane, PicturesView, Stage, view};

/// The display amplifications of a difference picture.
pub const GAINS: [u8; 7] = [1, 2, 4, 8, 16, 32, MAX_DIFFERENCE_GAIN];

/// The steps of the wipe position, from all of side B to all of side A.
pub const WIPE_STEPS: u16 = 1000;

/// How the pictures of the selected row are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// One side at a time.
    Single,
    /// Both sides next to each other.
    SideBySide,
    /// Side A left of a movable line and side B right of it.
    Wipe,
    /// The exact sample differences of one plane.
    Difference,
}

/// The picture view that the journal and an investigation file keep with
/// the comparison. It is display only: it changes no alignment, sample
/// value or measurement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SavedView {
    /// How the pictures are shown.
    pub mode: Mode,
    /// The side that the single view shows.
    pub side: Side,
    /// The surface of the pictures.
    pub surface: PictureSurface,
    /// The zoom, one of [`ZOOMS`].
    pub zoom: u8,
    /// The first sample of the zoomed view. `None` centres the view. The
    /// view keeps it inside the picture.
    pub origin: Option<(u32, u32)>,
    /// The wipe position, `0..=`[`WIPE_STEPS`].
    pub wipe: u16,
    /// How a difference is shown. The gain is one of [`GAINS`].
    pub display: DifferenceDisplay,
}

impl Default for SavedView {
    fn default() -> Self {
        Self {
            mode: Mode::Single,
            side: Side::B,
            surface: PictureSurface::Rgb,
            zoom: 0,
            origin: None,
            wipe: WIPE_STEPS / 2,
            display: DifferenceDisplay {
                signed: true,
                gain: 1,
            },
        }
    }
}

impl SavedView {
    /// Whether the zoom, the wipe position and the gain are values that the
    /// area offers.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        ZOOMS.contains(&self.zoom) && self.wipe <= WIPE_STEPS && GAINS.contains(&self.display.gain)
    }
}

/// Something the user did in the picture area.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// A mode, by its index in the list the area shows.
    Mode(usize),
    /// The side that the single view shows.
    Show(Side),
    /// Show the other side while this is true.
    Hold(bool),
    /// A surface, by its index in the list the area shows.
    Surface(usize),
    /// A zoom, by its index in [`ZOOMS`].
    Zoom(usize),
    /// Step zoom out (`-1`) or in (`+1`), anchored to the active view center.
    ZoomStep(i32),
    /// Pointer-anchored zoom step at physical pixel `(x, y)` inside `(width, height)`.
    ZoomAt {
        /// Signed zoom step (`-1` or `+1`).
        step: i32,
        /// The column in the painted picture.
        x: i32,
        /// The row in the painted picture.
        y: i32,
        /// The painted width.
        width: i32,
        /// The painted height.
        height: i32,
    },
    /// Left, top, width and height in samples relative to the displayed image.
    ZoomRegion([i32; 4]),
    /// Center the selected sample in both pictures.
    ZoomToSample,
    /// Set the pointer interaction tool (`Select` or `Pan`).
    Tool(ViewerTool),
    /// Move the view by this many physical pixels.
    Pan(i64, i64),
    /// The wipe position, `0..=`[`WIPE_STEPS`].
    Wipe(u16),
    /// Show signed differences, or absolute differences.
    Signed(bool),
    /// A display amplification, by its index in [`GAINS`].
    Gain(usize),
    /// Move the selected row by this many rows. Pauses paired playback.
    Step(i64),
    /// Select the row with this index. Coalesces seeks while playing.
    Seek(u64),
    /// Start or pause continuous paired playback.
    PlayPause,
    /// Pause continuous paired playback if active.
    Pause,
    /// Whether the host window is visible (not minimized).
    Visible(bool),
    /// The size of the picture area and of the gap between two pictures,
    /// in physical pixels.
    Resized {
        /// The width of the area.
        width: u32,
        /// The height of the area.
        height: u32,
        /// The gap between the two pictures of the side-by-side view.
        gap: u32,
    },
    /// A click at (`x`, `y`) of a painted picture of `width` x `height`
    /// physical pixels.
    Pick {
        /// The column in the painted picture.
        x: i32,
        /// The row in the painted picture.
        y: i32,
        /// The painted width.
        width: i32,
        /// The painted height.
        height: i32,
    },
    /// The sample coordinate the user typed. `None` is not a number.
    Sample(Option<u32>, Option<u32>),
    /// Move the sample coordinate by this many samples.
    MoveSample(i64, i64),
    /// Forget the sample coordinate.
    ClearSample,
    /// Read the pictures of the row again, after the engine could not
    /// read one side.
    Retry,
}

/// What the session must do for the model.
// An effect lives for one call. A box would only add an allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Send this to the preview process of the comparison. Start it first
    /// when none runs.
    Send(u64, Command),
    /// Let the preview process go.
    Release,
}

/// What a request asks for. Two equal keys give equal pictures.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Key {
    epoch: u64,
    position: Position,
    surface: PictureSurface,
    content: PairContent,
    view: PictureView,
    size: PictureBox,
}

impl Key {
    fn same_frame(&self, other: &Self) -> bool {
        self.epoch == other.epoch
            && self.position == other.position
            && self.surface == other.surface
            && self.content == other.content
    }

    fn same_pan(&self, other: &Self) -> bool {
        self.same_frame(other)
            && self.size == other.size
            && crate::preview::same_grid(self.view, other.view)
    }

    /// Whether a picture of `width` x `height` in `view` of a `frame` fits
    /// the view and the box of this request.
    fn fits(&self, view: PictureView, width: u16, height: u16, frame: (u32, u32)) -> bool {
        let (x, y, factor) = match (self.view, view) {
            (PictureView::Fit, PictureView::Fit) => (0, 0, 1),
            (PictureView::Native { .. }, PictureView::Native { x, y }) => (x, y, 1),
            (PictureView::Zoom { factor: asked, .. }, PictureView::Zoom { x, y, factor })
                if asked == factor =>
            {
                (x, y, u32::from(factor))
            }
            _ => return false,
        };
        let (width, height) = (u32::from(width), u32::from(height));
        width * factor <= u32::from(self.size.width)
            && height * factor <= u32::from(self.size.height)
            && (view == PictureView::Fit
                || (x.checked_add(width).is_some_and(|end| end <= frame.0)
                    && y.checked_add(height).is_some_and(|end| end <= frame.1)))
    }
}

/// Parameters of one continuous paired-playback generation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlayKey {
    epoch: u64,
    surface: PictureSurface,
    content: PairContent,
    view: PictureView,
    size: PictureBox,
    policy: PairPlaybackPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PlayInflight {
    generation: u64,
    key: PlayKey,
    /// `StopPlayback` was sent; `ComparePlaybackEnded` is due.
    stopping: bool,
}

#[derive(Debug, Clone)]
struct Shown {
    key: Key,
    pictures: PairPictures,
}

#[derive(Debug, Clone, Copy)]
struct PlaneGeometry {
    view: PictureView,
    frame: (u32, u32),
    shown_size: (u16, u16),
}

/// The exact values at the sample coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Values {
    position: Position,
    a: Option<u16>,
    b: Option<u16>,
    difference: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SampleState {
    /// Not asked for yet.
    Wanted,
    /// Not asked for yet, and only for the sides with a picture on screen:
    /// the engine could not read the values of all sides of the row.
    WantedVisible,
    /// Asked for with this generation, for side A and side B when true.
    Sent(u64, [bool; 2]),
    Read(Values),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Sample {
    point: SamplePoint,
    state: SampleState,
}

/// What the area needs from one comparison session.
#[derive(Debug, Clone)]
struct Plan {
    identity: EvidenceIdentity,
    /// The canonical paths of the files of the identity.
    files: SideFiles,
    /// The rows, or why there are none.
    mapping: Result<Mapping, String>,
    /// The presentation clocks of side A and side B.
    clocks: [Clock; 2],
    /// The alignment basis that produced `mapping`.
    basis: AlignmentBasis,
    /// The clock of paired playback. `None` when no row can play.
    clock_source: Option<PairClockSource>,
    /// The targets of side A and side B, or why a side cannot be read.
    targets: Result<[PictureTarget; 2], String>,
    domains: [Option<SampleDomain>; 2],
    grain: GrainPolicy,
    /// Sample values of the two sides are comparable as they are.
    exact: bool,
    /// The record of changed files has a report about a file of the
    /// pair. No picture is valid.
    changed: bool,
}

impl Plan {
    fn new(session: &ComparisonSession) -> Option<Self> {
        let stream = |side: Side, input: &StreamInput, document| {
            let facts = session.facts(side);
            let digest = facts
                .digest
                .clone()
                .ok_or_else(|| format!("Studio has no digest of side {side}."))?;
            Ok(PictureTarget::Document {
                document,
                path: input.path.clone(),
                fingerprint: facts.fingerprint,
                digest: Box::new(digest),
                selection: input.selection,
            })
        };
        let a = match &session.setup.a {
            Reference::Stream(input) => stream(Side::A, input, 1),
            Reference::External(reference) => session
                .a
                .digest
                .clone()
                .map(|digest| PictureTarget::Reference {
                    reference: Box::new(reference.clone()),
                    fingerprint: session.a.fingerprint,
                    digest: Box::new(digest),
                })
                .ok_or_else(|| "Studio has no digest of side A.".to_owned()),
            Reference::EncodeSource => session
                .setup
                .b
                .encode
                .as_ref()
                .map(|encode| PictureTarget::Source {
                    source: encode.source.clone(),
                })
                .ok_or_else(|| "Side B has no recorded encode job.".to_owned()),
        };
        Some(Self {
            identity: session.identity()?,
            files: session.files(),
            clock_source: session.alignment().ok().and_then(|mapping| {
                let (a, b) = (&session.a.clock, &session.b.clock);
                PairClockSource::of(mapping, a, b, session.setup.basis, ASSUMED_PLAYBACK_RATE).ok()
            }),
            mapping: session
                .alignment()
                .cloned()
                .map_err(|refusal| refusal.to_string()),
            clocks: [session.a.clock.clone(), session.b.clock.clone()],
            basis: session.setup.basis,
            targets: a.and_then(|a| Ok([a, stream(Side::B, &session.setup.b, 2)?])),
            domains: [session.a.domain, session.b.domain],
            grain: session.setup.grain,
            exact: matches!(session.compatibility(), Compatibility::Exact { .. }),
            changed: false,
        })
    }

    /// The domain both sides share for one zoom, pan and sample coordinate:
    /// one picture size and one chroma layout.
    fn common(&self) -> Option<SampleDomain> {
        let [Some(a), Some(b)] = self.domains else {
            return None;
        };
        ((a.width, a.height, a.chroma) == (b.width, b.height, b.chroma)).then_some(a)
    }

    fn rows(&self) -> u64 {
        self.mapping.as_ref().map_or(0, Mapping::rows)
    }

    /// Whether at least one side has chroma planes.
    fn has_chroma(&self) -> bool {
        self.domains
            .iter()
            .flatten()
            .any(|domain| domain.chroma != ChromaLayout::Monochrome)
    }
}

/// The plane that sample coordinates of `surface` refer to.
const fn plane(surface: PictureSurface) -> SamplePlane {
    match surface {
        PictureSurface::Rgb | PictureSurface::Y => SamplePlane::Y,
        PictureSurface::U => SamplePlane::U,
        PictureSurface::V => SamplePlane::V,
    }
}

/// The visible size of `surface` in samples.
pub(crate) fn sample_scale(domain: SampleDomain, plane: SamplePlane) -> Option<(u32, u32)> {
    Some(match (plane, domain.chroma) {
        (SamplePlane::Y, _) | (_, ChromaLayout::Yuv444) => (1, 1),
        (_, ChromaLayout::Yuv420) => (2, 2),
        (_, ChromaLayout::Yuv422) => (2, 1),
        (_, ChromaLayout::Monochrome) => return None,
    })
}

fn surface_size(domain: SampleDomain, surface: PictureSurface) -> Option<(u32, u32)> {
    let (sx, sy) = sample_scale(domain, plane(surface))?;
    Some((domain.width.div_ceil(sx), domain.height.div_ceil(sy)))
}

/// The picture area of the Compare workspace.
// Each flag is one independent state.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug)]
pub struct Pictures {
    plan: Option<Plan>,
    /// Counts the sessions the area has seen. A request belongs to one.
    epoch: u64,
    visible: bool,
    window_visible: bool,
    /// The area and the gap between two pictures, in physical pixels.
    area: Option<(u32, u32, u32)>,
    mode: Mode,
    side: Side,
    held: bool,
    surface: PictureSurface,
    tool: ViewerTool,
    zoom: u8,
    origin: Option<(u32, u32)>,
    pan_remainder: (i64, i64),
    wipe: u16,
    display: DifferenceDisplay,
    row: u64,
    playing: bool,
    play_restart: bool,
    playback_state: Option<PairPlaybackState>,
    playback_counts: (u64, u64),
    playback_note: Option<String>,
    /// A saved position, selected when the pair of this identity is read.
    restore: Option<(EvidenceIdentity, Position)>,
    /// A saved view, used when the next pair is read.
    restore_view: Option<SavedView>,
    /// Why the restored view is not the saved one.
    view_note: Option<String>,
    sample: Option<Sample>,
    next_generation: u64,
    inflight: Option<(u64, Key)>,
    play_inflight: Option<PlayInflight>,
    shown: Option<Shown>,
    failed: Option<(Key, String)>,
    progress: String,
    /// A process may run.
    running: bool,
    deaths: u32,
    broken: Option<String>,
    /// The files of the request in which the engine found a changed file.
    /// The session gives the report to the record of changed files.
    report: Option<Vec<Found>>,
    dirty: bool,
}

impl Default for Pictures {
    fn default() -> Self {
        let view = SavedView::default();
        Self {
            plan: None,
            epoch: 0,
            visible: false,
            window_visible: true,
            area: None,
            mode: view.mode,
            side: view.side,
            held: false,
            surface: view.surface,
            tool: ViewerTool::Select,
            zoom: view.zoom,
            origin: view.origin,
            pan_remainder: (0, 0),
            wipe: view.wipe,
            display: view.display,
            row: 0,
            playing: false,
            play_restart: false,
            playback_state: None,
            playback_counts: (0, 0),
            playback_note: None,
            restore: None,
            restore_view: None,
            view_note: None,
            sample: None,
            next_generation: 1,
            inflight: None,
            play_inflight: None,
            shown: None,
            failed: None,
            progress: String::new(),
            running: false,
            deaths: 0,
            broken: None,
            report: None,
            dirty: false,
        }
    }
}

impl Pictures {
    pub(crate) fn update_busy(&self) -> bool {
        self.playing
            || self.inflight.is_some()
            || self.play_inflight.is_some()
            || self
                .sample
                .as_ref()
                .is_some_and(|sample| matches!(sample.state, SampleState::Sent(..)))
    }

    /// Whether continuous paired playback is currently active.
    #[must_use]
    pub const fn is_playing(&self) -> bool {
        self.playing
    }

    /// Whether continuous paired playback can start from the current state.
    #[must_use]
    pub fn can_play(&self) -> bool {
        let Some(plan) = &self.plan else {
            return false;
        };
        if self.broken.is_some()
            || plan.changed
            || plan.targets.is_err()
            || plan.rows() < 2
            || self.row_gap().is_some()
        {
            return false;
        }
        self.clock_source().is_some()
    }

    /// Observable scheduling state during active paired playback.
    #[must_use]
    pub const fn playback_state(&self) -> Option<PairPlaybackState> {
        self.playback_state
    }

    /// `(displayed, dropped)` counts reported by the most recent playback run.
    #[must_use]
    pub const fn playback_counts(&self) -> (u64, u64) {
        self.playback_counts
    }

    /// Actionable playback status or stop note, if any.
    #[must_use]
    pub fn playback_note(&self) -> Option<&str> {
        self.playback_note.as_deref()
    }

    /// Presentation clock ownership for the current pair.
    #[must_use]
    pub fn clock_source(&self) -> Option<PairClockSource> {
        self.plan.as_ref()?.clock_source
    }

    const fn is_visible(&self) -> bool {
        self.visible && self.window_visible
    }

    const fn current_content(&self) -> PairContent {
        match self.mode {
            Mode::Difference => PairContent::Difference {
                display: self.display,
            },
            Mode::Single | Mode::SideBySide | Mode::Wipe => PairContent::Sides,
        }
    }

    fn schedule_for(&self, content: PairContent) -> Result<PairSchedule, &'static str> {
        let plan = self
            .plan
            .as_ref()
            .ok_or("No comparison session is ready.")?;
        let mapping = plan
            .mapping
            .as_ref()
            .map_err(|_| "Studio has no alignment mapping.")?;
        PairSchedule::new(
            mapping.clone(),
            plan.clocks[0].clone(),
            plan.clocks[1].clone(),
            plan.basis,
            ASSUMED_PLAYBACK_RATE,
            PairPlaybackPolicy::for_content(content),
        )
    }

    fn stop_playing_state(&mut self) {
        if self.playing {
            self.playing = false;
            self.dirty = true;
        }
        self.play_restart = false;
        if self.playback_state.take().is_some() {
            self.dirty = true;
        }
    }

    pub(crate) fn released_for_update(&mut self) {
        self.running = false;
    }

    /// Whether the area changed since the last call.
    pub const fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    /// The selected row. `None` when the comparison has no rows.
    #[must_use]
    pub fn position(&self) -> Option<Position> {
        self.mapping()?.row(self.row)
    }

    /// Whether the record of changed files has a report about a file of
    /// the pair. No picture of the pair is valid then.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.plan.as_ref().is_some_and(|plan| plan.changed)
    }

    /// The files that the engine found changed since the last call: the
    /// file of the side that the engine names, or of the one side of the
    /// request. Without them, every side of the request, with no canonical
    /// path.
    pub(crate) const fn take_change_report(&mut self) -> Option<Vec<Found>> {
        self.report.take()
    }

    /// The number of picture and sample requests that the area made, for
    /// tests of what an input asks the engine for.
    #[must_use]
    pub const fn requests(&self) -> u64 {
        self.next_generation - 1
    }

    /// Whether the window reported the size of the area.
    #[must_use]
    pub const fn sized(&self) -> bool {
        self.area.is_some()
    }

    /// The position to save: the selected row, or a restored position whose
    /// pair is not read yet.
    #[must_use]
    pub fn saved_position(&self) -> Option<Position> {
        self.position()
            .or_else(|| self.restore.as_ref().map(|(_, position)| *position))
    }

    /// The view to save: the view on screen, or a restored view whose pair
    /// is not read yet.
    #[must_use]
    pub fn saved_view(&self) -> SavedView {
        self.restore_view.unwrap_or(SavedView {
            mode: self.mode,
            side: self.side,
            surface: self.surface,
            zoom: self.zoom,
            origin: self.origin,
            wipe: self.wipe,
            display: self.display,
        })
    }

    /// Selects the position of `saved` once its pair is read again with the
    /// identity that `saved` recorded. A saved position without an identity
    /// is not used. The view of `saved` is used for the next pair that is
    /// read, as far as that pair allows it.
    pub(crate) fn restore(&mut self, saved: Option<&SavedComparison>) {
        self.restore = saved.and_then(|saved| Some((saved.identity.clone()?, saved.position?)));
        self.restore_view = saved.map(|saved| saved.view);
        self.view_note = None;
    }

    /// Shows `saved` on the pair of the new plan. A value outside its limits
    /// gives the default view. A mode that the pair does not offer gives the
    /// single view. The note says so in each case.
    fn apply_view(&mut self, saved: SavedView) {
        let mut saved = saved;
        if !saved.is_valid() {
            self.view_note = Some(
                "The saved picture view has a value outside its limits. Studio shows the \
                 default view."
                    .into(),
            );
            saved = SavedView::default();
        }
        if !self.modes().contains(&saved.mode) {
            self.view_note = Some(format!(
                "The saved view showed {}. This comparison does not allow it now. Studio shows \
                 side A or B.",
                view::mode_label(saved.mode)
            ));
            saved.mode = Mode::Single;
        }
        self.mode = saved.mode;
        self.side = saved.side;
        self.surface = saved.surface;
        self.wipe = saved.wipe;
        self.display = saved.display;
        // The view checks the surface. Zoom and pan need one shared size.
        self.fit_surface();
        let shared = self.shared_size().is_some();
        self.zoom = if shared { saved.zoom } else { 0 };
        self.origin = saved.origin.filter(|_| shared);
    }

    /// The number of rows of the alignment.
    #[must_use]
    pub fn rows(&self) -> u64 {
        self.plan.as_ref().map_or(0, Plan::rows)
    }

    /// The memory the pictures on screen take.
    #[must_use]
    pub fn picture_bytes(&self) -> usize {
        self.shown
            .as_ref()
            .map_or(0, |shown| shown.pictures.bytes())
    }

    fn mapping(&self) -> Option<&Mapping> {
        self.plan.as_ref()?.mapping.as_ref().ok()
    }

    /// The modes the area offers for the pair.
    fn modes(&self) -> Vec<Mode> {
        let mut modes = vec![Mode::Single, Mode::SideBySide];
        if let Some(plan) = &self.plan
            && plan.common().is_some()
        {
            modes.push(Mode::Wipe);
            if plan.exact {
                modes.push(Mode::Difference);
            }
        }
        modes
    }

    /// The surfaces the area offers. A difference is of one plane.
    fn surfaces(&self) -> Vec<PictureSurface> {
        let mut surfaces = Vec::with_capacity(4);
        if self.mode != Mode::Difference {
            surfaces.push(PictureSurface::Rgb);
        }
        surfaces.push(PictureSurface::Y);
        if self.plan.as_ref().is_some_and(Plan::has_chroma) {
            surfaces.extend([PictureSurface::U, PictureSurface::V]);
        }
        surfaces
    }

    /// Selects a surface that the mode offers when the selected one is not
    /// offered. A difference has no RGB surface: it starts at luma.
    fn fit_surface(&mut self) {
        if !self.surfaces().contains(&self.surface) {
            self.surface = if self.mode == Mode::Difference {
                PictureSurface::Y
            } else {
                PictureSurface::Rgb
            };
        }
    }

    /// The side the single view shows now.
    const fn single_side(&self) -> Side {
        match (self.side, self.held) {
            (Side::A, false) | (Side::B, true) => Side::A,
            _ => Side::B,
        }
    }

    fn pane_pixels(&self) -> Option<PictureBox> {
        let (width, height, gap) = self.area?;
        let width = if self.mode == Mode::SideBySide {
            width.saturating_sub(gap) / 2
        } else {
            width
        };
        (width > 0 && height > 0).then(|| PictureBox::viewport(width, height))
    }

    fn pane(&self) -> Option<PictureBox> {
        let zoom = if self.shared_size().is_some() {
            self.zoom
        } else {
            0
        };
        Some(self.pane_pixels()?.for_zoom(zoom))
    }

    /// The zoom that one step in the direction of `delta` gives. Sides
    /// without one shared size have no zoom.
    fn next_zoom(&self, delta: i32) -> u8 {
        match (self.shared_size(), self.pane_pixels()) {
            (Some(frame), Some(pane)) => step_zoom(self.zoom, delta, Some(frame), pane),
            _ => self.zoom,
        }
    }

    /// The size of the shared surface, when the sides share one.
    fn shared_size(&self) -> Option<(u32, u32)> {
        surface_size(self.plan.as_ref()?.common()?, self.surface)
    }

    fn max_origin(&self, size: PictureBox) -> (u32, u32) {
        let visible = |pixels: u16| (u32::from(pixels) / u32::from(self.zoom.max(1))).max(1);
        self.shared_size().map_or((0, 0), |(width, height)| {
            (
                width.saturating_sub(visible(size.width)),
                height.saturating_sub(visible(size.height)),
            )
        })
    }

    /// The view of each picture. Sides without one shared size are fitted.
    fn picture_view(&self, size: PictureBox) -> PictureView {
        // The engine refuses a zoom larger than the box.
        let fits = u16::from(self.zoom) <= size.width.min(size.height);
        if self.zoom == 0 || self.shared_size().is_none() || !fits {
            return PictureView::Fit;
        }
        let max = self.max_origin(size);
        let (x, y) = self.origin.map_or((max.0 / 2, max.1 / 2), |(x, y)| {
            (x.min(max.0), y.min(max.1))
        });
        match self.zoom {
            1 => PictureView::Native { x, y },
            factor => PictureView::Zoom { x, y, factor },
        }
    }

    /// Why the selected row has no picture in the current mode.
    fn row_gap(&self) -> Option<&'static str> {
        let position = self.position()?;
        (self.mode == Mode::Difference && !position.is_matched())
            .then_some("One side has no picture in this row. Studio computes no difference for it.")
    }

    fn want(&self) -> Option<Key> {
        let plan = self.plan.as_ref()?;
        if !self.is_visible() || self.broken.is_some() || plan.changed || plan.targets.is_err() {
            return None;
        }
        let position = self.position()?;
        if self.row_gap().is_some() {
            return None;
        }
        let size = self.pane()?;
        Some(Key {
            epoch: self.epoch,
            position,
            surface: self.surface,
            content: self.current_content(),
            view: self.picture_view(size),
            size,
        })
    }

    fn want_play(&self) -> Option<PlayKey> {
        if !self.can_play() || !self.is_visible() {
            return None;
        }
        let size = self.pane()?;
        let content = self.current_content();
        Some(PlayKey {
            epoch: self.epoch,
            surface: self.surface,
            content,
            view: self.picture_view(size),
            size,
            policy: PairPlaybackPolicy::for_content(content),
        })
    }

    const fn take_generation(&mut self) -> u64 {
        let generation = self.next_generation;
        self.next_generation += 1;
        generation
    }

    fn outputs(&self, position: Position) -> Option<[Option<PairedOutput>; 2]> {
        let [a, b] = self.plan.as_ref()?.targets.as_ref().ok()?;
        let output = |target: &PictureTarget, ordinal: Option<u64>| {
            ordinal.map(|ordinal| PairedOutput {
                target: target.clone(),
                ordinal,
            })
        };
        Some([output(a, position.a), output(b, position.b)])
    }

    /// Stops any active paired-playback request in the preview process.
    fn stop_play_inflight(&mut self, out: &mut Vec<Effect>) {
        if let Some(active) = &mut self.play_inflight
            && !active.stopping
        {
            active.stopping = true;
            out.push(Effect::Send(active.generation, Command::StopPlayback));
        }
    }

    /// Stops the request in flight. Its answer is not used.
    fn cancel(&mut self, out: &mut Vec<Effect>) {
        let picture = self.inflight.take().map(|(generation, _)| generation);
        let sample = self.unsend_sample();
        let play = self
            .play_inflight
            .as_mut()
            .filter(|active| !active.stopping)
            .map(|active| {
                active.stopping = true;
                active.generation
            });
        if let Some(generation) = picture.or(play).or(sample) {
            out.push(Effect::Send(generation, Command::StopPlayback));
        }
        if !self.progress.is_empty() {
            self.progress.clear();
            self.dirty = true;
        }
    }

    /// Marks a sample request in flight as not sent. Returns its generation.
    fn unsend_sample(&mut self) -> Option<u64> {
        let sample = self.sample.as_mut()?;
        let SampleState::Sent(generation, _) = sample.state else {
            return None;
        };
        sample.state = SampleState::Wanted;
        Some(generation)
    }

    fn send_compare_play(&mut self, play_key: PlayKey, out: &mut Vec<Effect>) {
        let generation = self.next_generation;
        let Some(plan) = &self.plan else {
            return;
        };
        let (Ok(mapping), Ok([a, b])) = (&plan.mapping, &plan.targets) else {
            return;
        };
        let request = ComparePlayRequest {
            generation,
            a: a.clone(),
            b: b.clone(),
            mapping: mapping.clone(),
            clock_a: plan.clocks[0].clone(),
            clock_b: plan.clocks[1].clone(),
            basis: plan.basis,
            assumed_rate: ASSUMED_PLAYBACK_RATE,
            policy: play_key.policy,
            from: self.row,
            grain: plan.grain,
            surface: play_key.surface,
            content: play_key.content,
            view: play_key.view,
            size: play_key.size,
        };
        let _ = self.take_generation();
        out.push(Effect::Send(
            generation,
            Command::ComparePlay {
                request: Box::new(request),
            },
        ));
        self.inflight = None;
        self.unsend_sample();
        self.playback_state = Some(PairPlaybackState::Playing);
        self.playback_counts = (0, 0);
        self.play_inflight = Some(PlayInflight {
            generation,
            key: play_key,
            stopping: false,
        });
        self.progress.clear();
        self.running = true;
        self.dirty = true;
    }

    /// Sends what the area wants next.
    fn pump(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        if self.plan.is_none() || !self.is_visible() {
            self.stop_playing_state();
            self.inflight = None;
            self.play_inflight = None;
            self.progress.clear();
            self.unsend_sample();
            if std::mem::take(&mut self.running) {
                out.push(Effect::Release);
            }
            return out;
        }
        if self.playing {
            let Some(play_key) = self.want_play() else {
                self.stop_playing_state();
                self.stop_play_inflight(&mut out);
                return self.pump_paused(out);
            };
            let same = self.play_inflight.as_ref().is_some_and(|active| {
                !active.stopping && active.key == play_key && !self.play_restart
            });
            if !same {
                self.play_restart = false;
                self.send_compare_play(play_key, &mut out);
            }
            return out;
        }
        self.pump_paused(out)
    }

    fn pump_paused(&mut self, mut out: Vec<Effect>) -> Vec<Effect> {
        let Some(key) = self.want() else {
            self.cancel(&mut out);
            return out;
        };
        let settled = self.shown.as_ref().is_some_and(|shown| shown.key == key)
            || self
                .failed
                .as_ref()
                .is_some_and(|(failed, _)| *failed == key);
        if settled {
            if self.inflight.is_some() {
                self.cancel(&mut out);
                // Settling back on the displayed pair can restore Retry.
                self.dirty = true;
            } else {
                self.stop_play_inflight(&mut out);
            }
        } else if self
            .inflight
            .as_ref()
            .is_none_or(|(_, pending)| *pending != key && !pending.same_pan(&key))
            && let Some([a, b]) = self.outputs(key.position)
        {
            let grain = self
                .plan
                .as_ref()
                .map_or_else(GrainPolicy::default, |p| p.grain);
            let generation = self.take_generation();
            out.push(Effect::Send(
                generation,
                Command::ComparePictures {
                    generation,
                    a,
                    b,
                    grain,
                    surface: key.surface,
                    content: key.content,
                    view: key.view,
                    size: key.size,
                },
            ));
            // The newer request replaces any sample or playback request in the engine.
            self.play_inflight = None;
            self.unsend_sample();
            self.inflight = Some((generation, key));
            self.progress.clear();
            self.running = true;
            self.dirty = true;
        }
        if self.inflight.is_none() && self.play_inflight.is_none() {
            self.pump_sample(&mut out);
        }
        out
    }

    /// Reads the sample once the pictures of its row are on screen.
    fn pump_sample(&mut self, out: &mut Vec<Effect>) {
        let Some(key) = self.want() else {
            return;
        };
        if self.shown.as_ref().is_none_or(|shown| shown.key != key) {
            return;
        }
        let (Some(plan), Some(sample), Some(shown)) = (&self.plan, &self.sample, &self.shown)
        else {
            return;
        };
        let visible = match sample.state {
            SampleState::Wanted => [true, true],
            SampleState::WantedVisible => [shown.pictures.a.is_some(), shown.pictures.b.is_some()],
            _ => return,
        };
        let (point, grain, exact) = (sample.point, plan.grain, plan.exact);
        let Some([a, b]) = self.outputs(key.position) else {
            return;
        };
        let (a, b) = (a.filter(|_| visible[0]), b.filter(|_| visible[1]));
        let sides = [a.is_some(), b.is_some()];
        if sides == [false, false] {
            return;
        }
        let generation = self.take_generation();
        out.push(Effect::Send(
            generation,
            Command::CompareSample {
                generation,
                a,
                b,
                grain,
                point,
                difference: exact && sides == [true, true],
            },
        ));
        if let Some(sample) = &mut self.sample {
            sample.state = SampleState::Sent(generation, sides);
        }
        self.running = true;
        self.dirty = true;
    }

    /// Follows the comparison and the workspace. `session` is the pair when
    /// both sides are read. `visible` says whether Compare is shown.
    pub(crate) fn sync(
        &mut self,
        session: Option<&ComparisonSession>,
        visible: bool,
        files: &ChangedFiles,
    ) -> Vec<Effect> {
        let identity = session.and_then(|session| Some((session.identity()?, session.files())));
        if identity.as_ref().map(|(identity, files)| (identity, files))
            != self.plan.as_ref().map(|plan| (&plan.identity, &plan.files))
        {
            let position = self.position();
            self.plan = session.and_then(Plan::new);
            self.epoch += 1;
            // A restored position applies only to the facts it was saved for.
            let restored = match (&self.plan, self.restore.take()) {
                (Some(plan), Some((identity, saved))) => {
                    (plan.identity == identity).then_some(saved)
                }
                (None, pending) => {
                    self.restore = pending;
                    None
                }
                (Some(_), None) => None,
            };
            self.row = self
                .mapping()
                .and_then(|mapping| match restored {
                    Some(saved) => mapping.index_of(saved),
                    None => mapping.index_near(position?),
                })
                .unwrap_or(0);
            self.stop_playing_state();
            self.play_inflight = None;
            self.playback_note = None;
            self.playback_counts = (0, 0);
            self.shown = None;
            self.failed = None;
            self.broken = None;
            self.deaths = 0;
            self.origin = None;
            self.pan_remainder = (0, 0);
            if self.plan.is_some() {
                self.view_note = None;
                if let Some(saved) = self.restore_view.take() {
                    self.apply_view(saved);
                }
            }
            if !self.modes().contains(&self.mode) {
                self.mode = Mode::Single;
            }
            self.fit_surface();
            self.sample = self
                .sample
                .take()
                .filter(|sample| self.point_is_valid(sample.point))
                .map(|sample| Sample {
                    point: sample.point,
                    state: SampleState::Wanted,
                });
            self.dirty = true;
        }
        if let Some(plan) = &mut self.plan {
            let changed = files.changed(&plan.identity, &plan.files, 0);
            if plan.changed != changed {
                plan.changed = changed;
                // No picture of a changed file stays on screen.
                self.stop_playing_state();
                self.shown = None;
                self.failed = None;
                if changed {
                    self.sample = None;
                }
                self.dirty = true;
            }
        }
        if self.visible != visible {
            self.visible = visible;
            if !visible {
                self.stop_playing_state();
            }
            // A hidden area keeps no picture.
            self.shown = None;
            self.failed = None;
            self.dirty = true;
        }
        self.pump()
    }

    /// Selects the row that is exactly `position`. `false` when the
    /// alignment has no such row.
    pub(crate) fn seek(&mut self, position: Position) -> (bool, Vec<Effect>) {
        match self
            .mapping()
            .and_then(|mapping| mapping.index_of(position))
        {
            Some(row) => {
                self.stop_playing_state();
                (true, self.select(row))
            }
            None => (false, Vec::new()),
        }
    }

    pub(crate) fn inspection_point(&self) -> SamplePoint {
        self.sample.as_ref().map_or(
            SamplePoint {
                plane: plane(self.surface),
                x: 0,
                y: 0,
            },
            |s| s.point,
        )
    }

    /// Select one row and native sample before requesting a new picture.
    pub(crate) fn select_mismatch_sample(
        &mut self,
        position: Position,
        point: SamplePoint,
        center: bool,
    ) -> Vec<Effect> {
        let Some(row) = self
            .mapping()
            .and_then(|mapping| mapping.index_of(position))
        else {
            return Vec::new();
        };
        let surface = match point.plane {
            SamplePlane::Y => PictureSurface::Y,
            SamplePlane::U => PictureSurface::U,
            SamplePlane::V => PictureSurface::V,
        };
        if !self.point_is_valid(point) || (!center && (self.row != row || self.surface != surface))
        {
            return Vec::new();
        }
        self.stop_playing_state();
        self.row = row;
        self.surface = surface;
        self.sample = Some(Sample {
            point,
            state: SampleState::Wanted,
        });
        if center {
            self.apply_zoom_with_anchor(self.zoom, Some((point.x, point.y)), (0.5, 0.5));
        }
        self.dirty = true;
        self.pump()
    }

    fn select(&mut self, row: u64) -> Vec<Effect> {
        let row = row.min(self.rows().saturating_sub(1));
        if row != self.row {
            self.row = row;
            self.failed = None;
            if let Some(sample) = &mut self.sample {
                sample.state = SampleState::Wanted;
            }
            self.dirty = true;
        }
        self.pump()
    }

    fn point_is_valid(&self, point: SamplePoint) -> bool {
        self.plan
            .as_ref()
            .and_then(Plan::common)
            .and_then(|domain| {
                surface_size(
                    domain,
                    match point.plane {
                        SamplePlane::Y => PictureSurface::Y,
                        SamplePlane::U => PictureSurface::U,
                        SamplePlane::V => PictureSurface::V,
                    },
                )
            })
            .is_some_and(|(width, height)| point.x < width && point.y < height)
    }

    /// Sets the sample coordinate, or says why it is not a sample.
    fn set_sample(&mut self, x: Option<u32>, y: Option<u32>) {
        let Some((width, height)) = self.shared_size() else {
            return;
        };
        let point = plane(self.surface);
        let state = match (x.filter(|x| *x < width), y.filter(|y| *y < height)) {
            (Some(x), Some(y)) => Ok(SamplePoint { plane: point, x, y }),
            _ => Err(format!(
                "Enter X from 0 to {} and Y from 0 to {}.",
                width - 1,
                height - 1
            )),
        };
        let previous = self.sample.as_ref().map(|sample| sample.point);
        self.sample = Some(match state {
            Ok(point) => Sample {
                point,
                state: SampleState::Wanted,
            },
            Err(message) => Sample {
                point: previous.unwrap_or(SamplePoint {
                    plane: point,
                    x: 0,
                    y: 0,
                }),
                state: SampleState::Failed(message),
            },
        });
        self.dirty = true;
    }

    pub(crate) fn sample_grid(&self) -> (u32, u32) {
        self.shown_plane_geometry().map_or((0, 0), |g| {
            crate::preview::sample_grid(g.view, g.frame, g.shown_size)
        })
    }

    fn shown_plane_geometry(&self) -> Option<PlaneGeometry> {
        self.shown
            .as_ref()
            .filter(|shown| plane(shown.key.surface) == plane(self.surface))
            .and_then(Shown::geometry)
            .map(|(view, frame, shown_size)| PlaneGeometry {
                view,
                frame,
                shown_size,
            })
    }

    fn current_zoom_anchor(&self) -> Option<(u32, u32)> {
        if self.zoom == 0 {
            return self
                .sample
                .as_ref()
                .map(|sample| (sample.point.x, sample.point.y));
        }
        let pane = self.pane()?;
        if let Some(geom) = self.shown_plane_geometry() {
            return Some(viewport_center_sample(
                geom.view,
                geom.frame,
                Some(geom.shown_size),
                pane,
            ));
        }
        let frame = self.shared_size()?;
        Some(viewport_center_sample(
            self.picture_view(pane),
            frame,
            None,
            pane,
        ))
    }

    fn apply_zoom_with_anchor(
        &mut self,
        factor: u8,
        anchor: Option<(u32, u32)>,
        fraction: (f64, f64),
    ) {
        self.zoom = factor;
        if factor == 0 {
            self.origin = None;
        } else if let (Some(sample), Some(frame), Some(pane)) =
            (anchor, self.shared_size(), self.pane())
        {
            self.origin = Some(anchored_origin(frame, pane, factor, sample, fraction));
        } else {
            self.origin = None;
        }
        self.pan_remainder = (0, 0);
        self.failed = None;
        self.dirty = true;
    }

    fn pan(&mut self, dx: i64, dy: i64) {
        let Some(size) = self.pane() else {
            return;
        };
        let (x, y, factor) = match self.picture_view(size) {
            PictureView::Fit => return,
            PictureView::Native { x, y } => (x, y, 1),
            PictureView::Zoom { x, y, factor } => (x, y, i64::from(factor)),
        };
        let max = self.max_origin(size);
        // Pixels that do not make a whole sample stay for the next move.
        let shift = |origin: u32, delta: i64, remainder: &mut i64, max: u32| {
            let pixels = remainder.saturating_add(delta);
            let moved = i64::from(origin)
                .saturating_add(pixels / factor)
                .clamp(0, i64::from(max));
            let at_edge = (moved == 0 && pixels < 0) || (moved == i64::from(max) && pixels > 0);
            *remainder = if at_edge { 0 } else { pixels % factor };
            u32::try_from(moved).unwrap_or(0)
        };
        let (rx, ry) = &mut self.pan_remainder;
        let moved = (shift(x, dx, rx, max.0), shift(y, dy, ry, max.1));
        if moved != (x, y) {
            self.origin = Some(moved);
            self.failed = None;
        }
    }

    /// The user did something in the picture area.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn input(&mut self, input: Input) -> Vec<Effect> {
        match input {
            Input::Mode(index) => {
                if let Some(mode) = self.modes().get(index).copied()
                    && mode != self.mode
                {
                    self.mode = mode;
                    self.view_note = None;
                    self.held = false;
                    self.fit_surface();
                    self.failed = None;
                    self.dirty = true;
                }
            }
            Input::Show(side) => {
                if self.side != side {
                    self.side = side;
                    self.dirty = true;
                }
            }
            Input::Hold(held) => {
                let held = held && self.mode == Mode::Single;
                if self.held != held {
                    self.held = held;
                    self.dirty = true;
                }
            }
            Input::Surface(index) => {
                if let Some(surface) = self.surfaces().get(index).copied()
                    && surface != self.surface
                {
                    if plane(surface) != plane(self.surface) {
                        // The coordinates of another plane are not these.
                        self.sample = None;
                        self.origin = None;
                        self.pan_remainder = (0, 0);
                    }
                    self.surface = surface;
                    self.failed = None;
                    self.dirty = true;
                }
            }
            Input::Zoom(index) => {
                if let Some(zoom) = ZOOMS.get(index).copied()
                    && zoom != self.zoom
                    && self.shared_size().is_some()
                {
                    let anchor = self.current_zoom_anchor();
                    self.apply_zoom_with_anchor(zoom, anchor, (0.5, 0.5));
                }
            }
            Input::ZoomStep(delta) => {
                if self.shared_size().is_some() {
                    let next = self.next_zoom(delta);
                    if next != self.zoom {
                        let anchor = self.current_zoom_anchor();
                        self.apply_zoom_with_anchor(next, anchor, (0.5, 0.5));
                    }
                }
            }
            Input::ZoomAt {
                step,
                x,
                y,
                width,
                height,
            } => {
                if self.shared_size().is_some() {
                    let next = self.next_zoom(step);
                    if next != self.zoom {
                        let hit = self.shown_plane_geometry().and_then(|geom| {
                            position_in_view(geom.view, geom.frame, x, y, width, height)
                                .map(|sample| (sample, geom.frame))
                        });
                        if let (Some((sample, frame)), Some(pane)) = (hit, self.pane_pixels()) {
                            let frac = zoom_anchor_fraction(pane, next, frame, x, y, width, height);
                            self.apply_zoom_with_anchor(next, Some(sample), frac);
                        } else {
                            let anchor = self.current_zoom_anchor();
                            self.apply_zoom_with_anchor(next, anchor, (0.5, 0.5));
                        }
                    }
                }
            }
            Input::ZoomRegion(region) => {
                if let (Some(g), Some(pane)) = (self.shown_plane_geometry(), self.pane_pixels())
                    && self.shared_size() == Some(g.frame)
                    && let Some((factor, center)) =
                        crate::preview::region_zoom(g.view, g.frame, g.shown_size, region, pane)
                {
                    self.apply_zoom_with_anchor(factor, Some(center), (0.5, 0.5));
                }
            }
            Input::ZoomToSample => {
                if let Some(sample) = &self.sample
                    && self.point_is_valid(sample.point)
                {
                    let center = (sample.point.x, sample.point.y);
                    self.apply_zoom_with_anchor(self.zoom.max(8), Some(center), (0.5, 0.5));
                }
            }
            Input::Tool(tool) => {
                if self.tool != tool {
                    self.tool = tool;
                    self.dirty = true;
                }
            }
            Input::Pan(dx, dy) => self.pan(dx, dy),
            Input::Wipe(position) => {
                let position = position.min(WIPE_STEPS);
                if self.wipe != position {
                    self.wipe = position;
                    self.dirty = true;
                }
            }
            Input::Signed(signed) => {
                if self.display.signed != signed {
                    self.display.signed = signed;
                    self.failed = None;
                    self.dirty = true;
                }
            }
            Input::Gain(index) => {
                if let Some(gain) = GAINS.get(index).copied()
                    && gain != self.display.gain
                {
                    self.display.gain = gain;
                    self.failed = None;
                    self.dirty = true;
                }
            }
            Input::Step(rows) => {
                self.stop_playing_state();
                self.playback_note = None;
                let row = i128::from(self.row) + i128::from(rows);
                let last = i128::from(self.rows().saturating_sub(1));
                return self.select(u64::try_from(row.clamp(0, last)).unwrap_or(0));
            }
            Input::Seek(row) => {
                if self.playing {
                    let target = row.min(self.rows().saturating_sub(1));
                    self.row = target;
                    self.failed = None;
                    self.playback_note = None;
                    if let Some(sample) = &mut self.sample {
                        sample.state = SampleState::Wanted;
                    }
                    if self.row_gap().is_some() {
                        self.stop_playing_state();
                    } else {
                        self.play_restart = true;
                    }
                    self.dirty = true;
                    return self.pump();
                }
                self.playback_note = None;
                return self.select(row);
            }
            Input::PlayPause => {
                if self.playing {
                    self.stop_playing_state();
                    if let Some(sample) = &mut self.sample
                        && !matches!(sample.state, SampleState::Failed(_))
                    {
                        sample.state = SampleState::Wanted;
                    }
                } else if self.can_play() {
                    if let Ok(schedule) = self.schedule_for(self.current_content())
                        && schedule.next_playable_row(self.row).is_none()
                        && schedule.is_playable(0)
                    {
                        if self.row != 0
                            && let Some(sample) = &mut self.sample
                        {
                            sample.state = SampleState::Wanted;
                        }
                        self.row = 0;
                    }
                    self.playing = true;
                    self.play_restart = true;
                    self.failed = None;
                    self.playback_note = None;
                    self.dirty = true;
                }
            }
            Input::Pause => {
                if self.playing {
                    self.stop_playing_state();
                    if let Some(sample) = &mut self.sample
                        && !matches!(sample.state, SampleState::Failed(_))
                    {
                        sample.state = SampleState::Wanted;
                    }
                }
            }
            Input::Visible(visible) => {
                if self.window_visible != visible {
                    self.window_visible = visible;
                    if !visible {
                        self.stop_playing_state();
                        self.shown = None;
                        self.failed = None;
                    }
                    self.dirty = true;
                }
            }
            Input::Resized { width, height, gap } => {
                if self.area != Some((width, height, gap)) {
                    self.area = Some((width, height, gap));
                    self.failed = None;
                    self.dirty = true;
                }
            }
            Input::Pick {
                x,
                y,
                width,
                height,
            } => {
                self.stop_playing_state();
                let at = self
                    .shown_plane_geometry()
                    .and_then(|geom| position_in_view(geom.view, geom.frame, x, y, width, height));
                if let Some((x, y)) = at {
                    self.set_sample(Some(x), Some(y));
                }
            }
            Input::Sample(x, y) => {
                self.stop_playing_state();
                self.set_sample(x, y);
            }
            Input::MoveSample(dx, dy) => {
                self.stop_playing_state();
                if let (Some(sample), Some((width, height))) = (&self.sample, self.shared_size()) {
                    let step = |at: u32, delta: i64, size: u32| {
                        let moved = i64::from(at)
                            .saturating_add(delta)
                            .clamp(0, i64::from(size) - 1);
                        u32::try_from(moved).ok()
                    };
                    let (x, y) = (
                        step(sample.point.x, dx, width),
                        step(sample.point.y, dy, height),
                    );
                    self.set_sample(x, y);
                } else {
                    // The first key press puts the sample in the centre of the view.
                    let centre = self
                        .shown_plane_geometry()
                        .and_then(|geom| position_in_view(geom.view, geom.frame, 1, 1, 2, 2));
                    if let Some((x, y)) = centre {
                        self.set_sample(Some(x), Some(y));
                    }
                }
            }
            Input::Retry => {
                self.stop_playing_state();
                if self.can_retry() {
                    self.shown = None;
                    if let Some(sample) = &mut self.sample {
                        sample.state = SampleState::Wanted;
                    }
                    self.dirty = true;
                }
            }
            Input::ClearSample => {
                let stop = self.unsend_sample();
                if self.sample.take().is_some() {
                    self.dirty = true;
                }
                let mut out: Vec<Effect> = stop
                    .map(|generation| Effect::Send(generation, Command::StopPlayback))
                    .into_iter()
                    .collect();
                out.extend(self.pump());
                return out;
            }
        }
        self.pump()
    }

    /// Whether the row on screen is the selected row and the engine could
    /// not read one of its sides. Only the user asks for it again: the
    /// same request can fail the same way.
    fn can_retry(&self) -> bool {
        let want = self.want();
        self.shown.as_ref().is_some_and(|shown| {
            Some(&shown.key) == want.as_ref()
                && shown
                    .pictures
                    .refused
                    .iter()
                    .flatten()
                    .any(|refusal| refusal.code == PictureFailure::Unreadable)
        })
    }

    /// The pictures of one row arrived.
    pub(crate) fn pictures(&mut self, pictures: PairPictures) -> Vec<Effect> {
        if let Some((generation, key)) = self
            .inflight
            .take_if(|(generation, _)| *generation == pictures.generation)
        {
            debug_assert_eq!(generation, pictures.generation);
            self.progress.clear();
            self.dirty = true;
            if self
                .want()
                .is_none_or(|wanted| wanted != key && !key.same_pan(&wanted))
            {
                return self.pump();
            }
            match self.check(&key, &pictures) {
                Ok(()) => {
                    self.deaths = 0;
                    self.failed = None;
                    self.shown = Some(Shown { key, pictures });
                }
                Err(message) => {
                    self.shown = None;
                    self.failed = Some((key, message.to_owned()));
                }
            }
            return self.pump();
        }
        let Some(active) = self.play_inflight.as_ref() else {
            // An answer to a request that a newer one replaced.
            return Vec::new();
        };
        if active.generation != pictures.generation || active.stopping || !self.playing {
            return Vec::new();
        }
        let play_key = active.key.clone();
        if self.want_play().as_ref() != Some(&play_key) {
            return self.pump();
        }
        let Some(row) = pictures.row else {
            self.stop_playing_state();
            self.shown = None;
            if let Some(key) = self.want() {
                self.failed = Some((
                    key,
                    "The engine sent a playback picture without a row index.".to_owned(),
                ));
            }
            return self.pump();
        };
        let Some(position) = self.mapping().and_then(|mapping| mapping.row(row)) else {
            self.stop_playing_state();
            self.shown = None;
            if let Some(key) = self.want() {
                self.failed = Some((
                    key,
                    "The engine sent a playback row outside the alignment mapping.".to_owned(),
                ));
            }
            return self.pump();
        };
        let key = Key {
            epoch: play_key.epoch,
            position,
            surface: play_key.surface,
            content: play_key.content,
            view: play_key.view,
            size: play_key.size,
        };
        self.progress.clear();
        self.dirty = true;
        match self.check(&key, &pictures) {
            Ok(()) => {
                self.deaths = 0;
                self.failed = None;
                self.row = row;
                if let Some(sample) = &mut self.sample
                    && matches!(sample.state, SampleState::Read(_))
                {
                    sample.state = SampleState::Wanted;
                }
                self.shown = Some(Shown { key, pictures });
                Vec::new()
            }
            Err(message) => {
                // Never show a misaligned pair or wrong geometry.
                self.stop_playing_state();
                self.shown = None;
                let failed_key = self.want().unwrap_or(key);
                self.failed = Some((failed_key, message.to_owned()));
                self.pump()
            }
        }
    }

    /// Buffering or drop-policy status during paired playback.
    pub(crate) fn playback_status(
        &mut self,
        generation: u64,
        _row: u64,
        state: PairPlaybackState,
        displayed: u64,
        dropped: u64,
    ) {
        if self
            .play_inflight
            .as_ref()
            .is_none_or(|active| active.generation != generation || active.stopping)
        {
            return;
        }
        if self.playback_state != Some(state) || self.playback_counts != (displayed, dropped) {
            self.playback_state = Some(state);
            self.playback_counts = (displayed, dropped);
            self.dirty = true;
        }
    }

    /// Paired playback stopped at EOF, an unmatched tail, a side refusal, or on request.
    pub(crate) fn playback_ended(
        &mut self,
        generation: u64,
        row: Option<u64>,
        reason: PairPlaybackEndReason,
        displayed: u64,
        dropped: u64,
    ) -> Vec<Effect> {
        let Some(active) = self
            .play_inflight
            .take_if(|active| active.generation == generation)
        else {
            return Vec::new();
        };
        self.playback_state = None;
        self.playback_counts = (displayed, dropped);
        self.progress.clear();
        if !active.stopping {
            self.playing = false;
            self.play_restart = false;
            if let Some(row) = row
                && row < self.rows()
            {
                if row != self.row
                    && let Some(sample) = &mut self.sample
                {
                    sample.state = SampleState::Wanted;
                }
                self.row = row;
            }
            self.playback_note = match reason {
                PairPlaybackEndReason::UnmatchedTail => Some(
                    "Playback stopped before an unmatched row. Difference view requires both sides."
                        .to_owned(),
                ),
                PairPlaybackEndReason::SideRefused => {
                    Some("Playback stopped because one side could not be decoded.".to_owned())
                }
                PairPlaybackEndReason::EndOfMapping | PairPlaybackEndReason::Stopped => None,
            };
        }
        self.dirty = true;
        self.pump()
    }

    /// Whether `pictures` are what the request of `key` named. A side that
    /// the row names has a picture or a refusal of that side only, not both.
    fn check(&self, key: &Key, pictures: &PairPictures) -> Result<(), &'static str> {
        const WRONG: &str = "The engine sent pictures that the request did not name.";
        let plan = self.plan.as_ref().ok_or(WRONG)?;
        let side = |picture: &Option<crate::engine::Picture>,
                    refused: &Option<SideRefusal>,
                    ordinal: Option<u64>,
                    target: &PictureTarget| {
            let (Some(picture), Some(ordinal)) = (picture, ordinal) else {
                let refusal = refused.as_ref().map(SideRefusal::is_side_only);
                return picture.is_none() && refusal == ordinal.map(|_| true);
            };
            let header: &PictureHeader = &picture.header;
            let origin = match target {
                PictureTarget::Source { .. } | PictureTarget::Reference { .. } => {
                    PictureOrigin::Source
                }
                PictureTarget::Document { .. } => PictureOrigin::Document,
                PictureTarget::Result { .. } => PictureOrigin::Result,
            };
            // A reference has one grain variant, and the engine reports it.
            let grain = match target {
                PictureTarget::Reference { reference, .. } => reference.grain,
                _ => plan.grain,
            };
            refused.is_none()
                && header.generation == pictures.generation
                && header.frame == ordinal
                && header.origin == origin
                && header.output.is_none_or(|output| output.ordinal == ordinal)
                && (header.options.surface, header.options.grain) == (key.surface, grain)
                && key.fits(
                    header.view,
                    header.width,
                    header.height,
                    (header.frame_width, header.frame_height),
                )
        };
        let [a, b] = plan.targets.as_ref().map_err(|_| WRONG)?;
        match key.content {
            PairContent::Sides => {
                if pictures.difference.is_some()
                    || !side(&pictures.a, &pictures.refused[0], key.position.a, a)
                    || !side(&pictures.b, &pictures.refused[1], key.position.b, b)
                {
                    return Err(WRONG);
                }
                // One zoom and one pan need one geometry on both sides. The
                // one picture of a row with one side has the shared size too.
                if let Some(shared) = self.shared_size() {
                    let geometry = |header: &PictureHeader| {
                        (
                            header.view,
                            (header.width, header.height),
                            (header.frame_width, header.frame_height),
                        )
                    };
                    let mut sides = [&pictures.a, &pictures.b]
                        .into_iter()
                        .flatten()
                        .map(|picture| geometry(&picture.header));
                    let first = sides.next();
                    if first.is_some_and(|first| first.2 != shared)
                        || sides.next().is_some_and(|second| Some(second) != first)
                    {
                        return Err("The pictures of the two sides do not have one geometry.");
                    }
                }
            }
            PairContent::Difference { display } => {
                let Some(difference) = &pictures.difference else {
                    return Err(WRONG);
                };
                let header = difference.header;
                let frame = (header.frame_width, header.frame_height);
                if pictures.a.is_some()
                    || pictures.b.is_some()
                    || pictures.refused.iter().any(Option::is_some)
                    || !plan.exact
                    || !key.position.is_matched()
                    || header.plane != plane(key.surface)
                    || header.display != display
                    || Some(frame) != self.shared_size()
                    || plan
                        .common()
                        .is_none_or(|d| d.bit_depth != header.bit_depth)
                    || !key.fits(header.view, header.width, header.height, frame)
                {
                    return Err(WRONG);
                }
            }
        }
        Ok(())
    }

    /// Exact sample values arrived.
    pub(crate) fn sample_answer(
        &mut self,
        generation: u64,
        point: SamplePoint,
        a: Option<u16>,
        b: Option<u16>,
        difference: Option<i32>,
    ) -> Vec<Effect> {
        let (Some(position), Some(plan)) = (self.position(), &self.plan) else {
            return Vec::new();
        };
        let Some((sample, sides)) = self.sample.as_mut().and_then(|sample| match sample.state {
            SampleState::Sent(sent, sides) if sent == generation && sample.point == point => {
                Some((sample, sides))
            }
            _ => None,
        }) else {
            return Vec::new();
        };
        let in_depth = |value: Option<u16>, side: usize| match (value, plan.domains[side]) {
            (Some(value), Some(domain)) => u32::from(value) < 1 << domain.bit_depth.min(16),
            (None, _) => true,
            (Some(_), None) => false,
        };
        let wanted = plan.exact && sides == [true, true];
        let subtracted = match (a, b) {
            (Some(a), Some(b)) if wanted => Some(i32::from(b) - i32::from(a)),
            _ => None,
        };
        // The values are for the sides that the request named, and the
        // difference is theirs.
        sample.state = if [a.is_some(), b.is_some()] == sides
            && in_depth(a, 0)
            && in_depth(b, 1)
            && difference == subtracted
        {
            SampleState::Read(Values {
                position,
                a,
                b,
                difference,
            })
        } else {
            SampleState::Failed("The engine sent values that the request did not name.".into())
        };
        self.dirty = true;
        Vec::new()
    }

    /// Progress of the request in flight.
    pub(crate) fn progress(
        &mut self,
        generation: u64,
        stage: PictureStage,
        completed: u64,
        total: Option<u64>,
    ) {
        let matches_single =
            self.inflight.as_ref().map(|(current, _)| *current) == Some(generation);
        let matches_play = self
            .play_inflight
            .as_ref()
            .is_some_and(|active| active.generation == generation && !active.stopping);
        if !matches_single && !matches_play {
            return;
        }
        let count = total.map_or_else(
            || completed.to_string(),
            |total| format!("{completed} of {total}"),
        );
        self.progress = match stage {
            PictureStage::Scan => format!("Studio reads the file ({count} bytes)."),
            PictureStage::Replay => format!("Studio decodes the pictures before it ({count})."),
        };
        self.dirty = true;
    }

    /// The engine cannot answer a request.
    /// `changed` is the canonical path of the file that changed, and the
    /// side of that file when the engine names it.
    pub(crate) fn unavailable(
        &mut self,
        generation: u64,
        code: PictureFailure,
        message: &str,
        (file, side): (Option<WirePath>, Option<Side>),
    ) -> Vec<Effect> {
        let changed = code == PictureFailure::SourceChanged;
        // The sides that the failed request named.
        let sides;
        if let Some((_, key)) = self.inflight.take_if(|(current, _)| *current == generation) {
            sides = [key.position.a.is_some(), key.position.b.is_some()];
            self.shown = None;
            self.failed = Some((key, message.to_owned()));
        } else if let Some(active) = self
            .play_inflight
            .take_if(|active| active.generation == generation)
        {
            self.stop_playing_state();
            sides = [true, true];
            self.shown = None;
            if let Some(position) = self.position() {
                self.failed = Some((
                    Key {
                        epoch: active.key.epoch,
                        position,
                        surface: active.key.surface,
                        content: active.key.content,
                        view: active.key.view,
                        size: active.key.size,
                    },
                    message.to_owned(),
                ));
            }
            self.playback_note = Some(message.to_owned());
        } else if let Some((sample, sent)) =
            self.sample.as_mut().and_then(|sample| match sample.state {
                SampleState::Sent(sent, sides) if sent == generation => Some((sample, sides)),
                _ => None,
            })
        {
            sides = sent;
            // The engine cannot read a side that has no picture on screen.
            // The side with a picture can still have values.
            let visible = self.shown.as_ref().map_or([false, false], |shown| {
                [shown.pictures.a.is_some(), shown.pictures.b.is_some()]
            });
            sample.state = if !changed && sent != visible && visible != [false, false] {
                SampleState::WantedVisible
            } else {
                SampleState::Failed(format!("Studio cannot read the sample. {message}"))
            };
        } else {
            return Vec::new();
        }
        if changed && let Some(plan) = &mut self.plan {
            // No picture of a changed file stays on screen.
            plan.changed = true;
            let named = [Side::A, Side::B]
                .into_iter()
                .zip(sides)
                .filter(|(_, named)| *named);
            let named: Vec<Side> = named.map(|(side, _)| side).collect();
            let known = side.or(match named[..] {
                [only] => Some(only),
                _ => None,
            });
            let found = |side: Side, file: Option<WirePath>| {
                let at = usize::from(side == Side::B);
                let input = [&plan.identity.a, &plan.identity.b][at];
                Found {
                    asked: input.input.path().clone(),
                    file,
                    expected: plan.files[at].clone(),
                }
            };
            self.report = Some(match known {
                Some(side) => vec![found(side, file)],
                None => named.into_iter().map(|side| found(side, None)).collect(),
            });
            self.stop_playing_state();
            self.shown = None;
            self.sample = None;
        }
        self.progress.clear();
        self.dirty = true;
        self.pump()
    }

    /// The preview process refused a request it cannot serve.
    pub(crate) fn refused(&mut self, message: &str) -> Vec<Effect> {
        self.give_up(format!("The engine refused the request. {message}"))
    }

    /// The preview process could not start.
    pub(crate) fn spawn_failed(&mut self, why: &str) -> Vec<Effect> {
        self.running = false;
        self.give_up(format!("Studio cannot start the engine. {why}"))
    }

    /// The preview process ended. It is started again for the next request,
    /// at most [`MAX_DEATHS`] times in a row without an answer.
    pub(crate) fn process_ended(&mut self, why: &str, incompatible: bool) -> Vec<Effect> {
        if !std::mem::take(&mut self.running) {
            // The area let the process go.
            return Vec::new();
        }
        let was_playing = self.playing || self.play_inflight.is_some();
        self.inflight = None;
        self.play_inflight = None;
        self.stop_playing_state();
        self.unsend_sample();
        self.deaths += 1;
        if incompatible || self.deaths > MAX_DEATHS {
            return self.give_up(format!("The engine stopped. {why}"));
        }
        if was_playing {
            self.playback_note = Some(format!(
                "Playback stopped because the preview worker exited ({why}). Press Play to resume."
            ));
        }
        self.dirty = true;
        self.pump()
    }

    fn give_up(&mut self, why: String) -> Vec<Effect> {
        self.stop_playing_state();
        self.inflight = None;
        self.play_inflight = None;
        self.unsend_sample();
        self.shown = None;
        self.progress.clear();
        self.broken = Some(why);
        self.dirty = true;
        if std::mem::take(&mut self.running) {
            vec![Effect::Release]
        } else {
            Vec::new()
        }
    }
}

/// A view, the surface size in samples and the picture size in pixels.
type Geometry = (PictureView, (u32, u32), (u16, u16));

impl Shown {
    /// The view, the surface size in samples and the picture size in pixels
    /// of the pictures on screen.
    fn geometry(&self) -> Option<Geometry> {
        if let Some(difference) = &self.pictures.difference {
            let header = difference.header;
            return Some((
                header.view,
                (header.frame_width, header.frame_height),
                (header.width, header.height),
            ));
        }
        let header = &self
            .pictures
            .a
            .as_ref()
            .or(self.pictures.b.as_ref())?
            .header;
        Some((
            header.view,
            (header.frame_width, header.frame_height),
            (header.width, header.height),
        ))
    }
}
