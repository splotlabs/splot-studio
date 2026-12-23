// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! What the picture area of Compare shows, as plain values and strings.

use slint::{Rgb8Pixel, SharedPixelBuffer};
use studio_domain::blocks::BlockRect;
use studio_domain::compare::{
    AlignmentBasis, PairClockSource, PairContent, PairPlaybackState, Position, Side, WaitingSide,
};
use studio_domain::job::Rational;
use studio_domain::preview::{PictureSurface, PictureView, SamplePlane};

use super::{GAINS, Mode, Pictures, SampleState, WIPE_STEPS};
use crate::present::number;
use crate::preview::ZOOMS;

/// How the pictures are arranged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Arrangement {
    /// One picture.
    #[default]
    One,
    /// Two pictures next to each other.
    Two,
    /// Two pictures on one place, divided by the wipe line.
    Wipe,
}

/// What the picture area is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    /// The comparison has no picture to show, and `message` says why.
    #[default]
    Unavailable,
    /// The engine makes the pictures of the row.
    Loading,
    /// The pictures of the row are on screen.
    Picture,
}

/// One picture and its label.
#[derive(Debug, Clone, Default)]
pub struct Pane {
    /// The pixels. `None` when the side has no picture in the row.
    pub pixels: Option<SharedPixelBuffer<Rgb8Pixel>>,
    /// What the picture is, for the badge and for screen readers.
    pub label: String,
}

/// The picture area of the Compare workspace as display values.
// Each flag is one independent fact for the window.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Default)]
pub struct PicturesView {
    /// The comparison is read. The area is hidden otherwise.
    pub available: bool,
    /// What the area is doing.
    pub stage: Stage,
    /// The displayed pair matches the requested row, content and scale.
    pub current: bool,
    /// Why there is no picture, or what the engine is doing.
    pub message: String,
    /// How the pictures are arranged.
    pub arrangement: Arrangement,
    /// The first picture, and the second one of an arrangement of two.
    pub panes: [Pane; 2],
    /// Physical pixels per sample of the pictures on screen. Zero is Fit.
    pub magnification: i32,
    /// The modes the pair allows, and the selected one.
    pub modes: Vec<&'static str>,
    /// The index of the selected mode.
    pub mode: usize,
    /// The selected mode shows one side at a time.
    pub single: bool,
    /// The single view shows side B.
    pub showing_b: bool,
    /// The selected mode shows differences.
    pub difference: bool,
    /// The surfaces the mode allows, and the selected one.
    pub surfaces: Vec<&'static str>,
    /// The index of the selected surface.
    pub surface: usize,
    /// The zoom levels.
    pub zooms: Vec<String>,
    /// The index of the selected zoom.
    pub zoom: usize,
    /// The active pointer tool (`0` Select, `1` Pan).
    pub tool: i32,
    /// Whether the viewer can zoom out further.
    pub can_zoom_out: bool,
    /// Whether the viewer can zoom in further.
    pub can_zoom_in: bool,
    /// Both sides have one geometry, so zoom, pan and samples are available.
    pub shared: bool,
    /// The differences are shown signed.
    pub signed: bool,
    /// The display amplifications.
    pub gains: Vec<String>,
    /// The index of the selected amplification.
    pub gain: usize,
    /// The wipe position, from 0 (all of side B) to 1 (all of side A).
    pub wipe: f32,
    /// The index of the selected row.
    pub row: u64,
    /// The generation and mapped outputs of the visible pixels. The selected row
    /// can change before its pictures arrive.
    pub presented: Option<(u64, Position)>,
    /// The number of rows.
    pub rows: u64,
    /// Whether continuous paired playback can start from the current state.
    pub can_play: bool,
    /// Whether continuous paired playback is currently active.
    pub playing: bool,
    /// Whether paired playback is buffering past a presentation deadline.
    pub buffering: bool,
    /// Playback status, buffering state, assumed timing note, or stop reason.
    pub playback_status: String,
    /// Whether `playback_status` highlights buffering or a stop/error condition.
    pub playback_problem: bool,
    /// "Row 3 of 10".
    pub row_text: String,
    /// Which outputs the row holds and whether they match.
    pub row_status: String,
    /// The row has a picture of one side only.
    pub row_unmatched: bool,
    /// What the user must know about framing, comparability and the display.
    pub notes: Vec<String>,
    /// The typed sample coordinate.
    pub sample_x: String,
    /// The typed sample coordinate.
    pub sample_y: String,
    /// The exact values, one statement per line.
    pub sample_lines: Vec<String>,
    /// The sample lines report a problem.
    pub sample_problem: bool,
    /// The exact values as text to copy. Empty until they are read.
    pub sample_copy: String,
    /// The centre of the sample in the painted picture, each from 0 to 1.
    pub marker: Option<(f32, f32)>,
    /// One sentence for screen readers: what is on screen.
    pub spoken: String,
    /// The engine could not read one side of the row. The user can ask
    /// for the row again.
    pub can_retry: bool,
    /// The timestamps cannot pair the pictures. The user can choose their
    /// order as an assumed alignment.
    pub can_assume: bool,
}

pub(super) const fn mode_label(mode: Mode) -> &'static str {
    match mode {
        Mode::Single => "A or B",
        Mode::SideBySide => "Side by Side",
        Mode::Wipe => "Wipe",
        Mode::Difference => "Difference",
    }
}

const fn surface_label(surface: PictureSurface) -> &'static str {
    match surface {
        PictureSurface::Rgb => "Picture (RGB)",
        PictureSurface::Y => "Y plane",
        PictureSurface::U => "U plane",
        PictureSurface::V => "V plane",
    }
}

const fn plane_label(plane: SamplePlane) -> &'static str {
    match plane {
        SamplePlane::Y => "Y luma",
        SamplePlane::U => "U chroma",
        SamplePlane::V => "V chroma",
    }
}

fn side_label(side: Side, ordinal: Option<u64>, hdr: Option<&str>) -> String {
    match (ordinal, hdr) {
        (Some(index), Some(name)) => {
            format!("Side {side} · {name} diagnostic · output {}", number(index))
        }
        (Some(index), None) => format!("Side {side} · output {}", number(index)),
        (None, _) => format!("Side {side} has no picture in this row"),
    }
}

fn row_status(position: Position) -> String {
    match (position.a.map(number), position.b.map(number)) {
        (Some(a), Some(b)) => format!("Output {a} of side A matches output {b} of side B."),
        (Some(a), None) => {
            format!("Only side A has a picture in this row: output {a}. Side B has no match.")
        }
        (None, Some(b)) => {
            format!("Only side B has a picture in this row: output {b}. Side A has no match.")
        }
        (None, None) => String::new(),
    }
}

/// The fraction of the painted picture where sample `at` has its centre.
fn fraction(at: u32, origin: u32, visible: u32) -> Option<f32> {
    let offset = at.checked_sub(origin).filter(|offset| *offset < visible)?;
    // Picture sizes are far below 2^24, so the values are exact as `f32`.
    #[allow(clippy::cast_precision_loss)]
    Some((offset as f32 + 0.5) / visible as f32)
}

fn format_rate(rate: Rational) -> String {
    if rate.den == 1 {
        format!("{} fps", rate.num)
    } else {
        format!("{}/{} fps", rate.num, rate.den)
    }
}

fn skipped_phrase(dropped: u64) -> String {
    match dropped {
        0 => String::new(),
        1 => " 1 late pair skipped to stay aligned.".to_owned(),
        n => format!(" {n} late pairs skipped to stay aligned."),
    }
}

impl Pictures {
    fn playback_status_line(&self) -> (bool, String, bool) {
        let (_, dropped) = self.playback_counts();
        let clock = self.clock_source();
        let timing = match clock {
            Some(PairClockSource::SideClock {
                side,
                fallback_rate: Some(rate),
            }) => format!(
                " Side {side} sets the timing. Only rows without {side} use an assumed {}.",
                format_rate(rate)
            ),
            Some(PairClockSource::AssumedRate { rate }) => format!(
                " Studio uses an assumed {} because stream timing is unavailable.",
                format_rate(rate)
            ),
            _ => String::new(),
        };
        if self.is_playing() {
            let skipped = skipped_phrase(dropped);
            if let Some(PairPlaybackState::Buffering { waiting_for }) = self.playback_state() {
                let side = match waiting_for {
                    WaitingSide::SideA => "side A",
                    WaitingSide::SideB => "side B",
                    WaitingSide::Both => "both sides",
                };
                return (true, format!("Buffering {side}.{timing}{skipped}"), true);
            }
            return (
                false,
                format!("Playing paired outputs.{timing}{skipped}"),
                false,
            );
        }
        if let Some(note) = self.playback_note() {
            return (false, note.to_owned(), true);
        }
        if self.can_play() {
            return (false, timing.trim_start().to_owned(), false);
        }
        (false, String::new(), false)
    }

    fn hdr_transfer(&self, side: Side) -> Option<&'static str> {
        // Use the displayed output when a stream changes its color declaration.
        // References and difference images have no document picture header.
        let picture = self.shown.as_ref().and_then(|shown| match side {
            Side::A => shown.pictures.a.as_ref(),
            Side::B => shown.pictures.b.as_ref(),
        });
        if let Some(picture) = picture
            && picture.header.document_info.is_some()
        {
            return crate::present::preview::hdr_transfer(&picture.header);
        }
        let domain = self.plan.as_ref()?.domains[side as usize]?;
        studio_domain::preview::hdr_transfer_name(domain.transfer?)
    }

    fn notes(&self) -> Vec<String> {
        let mut notes: Vec<String> = self.view_note.iter().cloned().collect();
        let Some(plan) = &self.plan else {
            return notes;
        };
        if [Side::A, Side::B]
            .into_iter()
            .any(|side| self.hdr_transfer(side).is_some())
        {
            notes.push("The diagnostic picture uses 8 bits. HDR output and tone mapping are off. Sample values keep their native depth.".into());
        }
        if plan.common().is_none() {
            notes.push(
                "The sides do not have one picture size and one chroma layout. Studio scales \
                 each picture to fit. A place on one picture is not the same place on the other \
                 picture. Wipe, zoom, sample values and differences are not available."
                    .into(),
            );
        } else if !plan.exact {
            notes.push(
                "The sample values of the two sides cannot be compared. Sample comparison gives \
                 the reason. The pictures show each side as it is. Studio computes no difference."
                    .into(),
            );
        }
        if self.mode == Mode::Difference {
            let gain = self.display.gain;
            notes.push(format!(
                "{} The display multiplies the differences by {gain}. Sample values are not \
                 multiplied.",
                if self.display.signed {
                    "Grey is zero. A lighter pixel means side B is larger. A darker pixel means \
                     side A is larger."
                } else {
                    "Black is zero. A lighter pixel means a larger absolute difference."
                }
            ));
        }
        if self.zoom == 0 || self.shared_size().is_none() {
            notes
                .push("Fit scales the picture for display. Zoom 1:1 or more shows samples.".into());
        }
        notes
    }

    fn sample_lines(&self) -> (Vec<String>, bool) {
        let Some(plan) = &self.plan else {
            return (Vec::new(), false);
        };
        let Some(sample) = &self.sample else {
            return (Vec::new(), false);
        };
        let point = sample.point;
        let heading = format!("{} ({}, {})", plane_label(point.plane), point.x, point.y);
        match &sample.state {
            SampleState::Failed(message) => (vec![message.clone()], true),
            // A sample is read after the pictures of its row. None comes.
            SampleState::Wanted if self.inflight.is_none() => (
                vec![
                    heading,
                    "No values: the row has no picture in this view.".into(),
                ],
                false,
            ),
            SampleState::Wanted | SampleState::WantedVisible | SampleState::Sent(..) => {
                (vec![heading, "Studio reads the values.".into()], false)
            }
            SampleState::Read(values) => {
                let mut lines = vec![heading];
                let depth = |side: usize| {
                    plan.domains[side].map_or_else(String::new, |domain| {
                        format!(" ({} bits)", domain.bit_depth)
                    })
                };
                for (side, value, ordinal, index) in [
                    (Side::A, values.a, values.position.a.map(number), 0),
                    (Side::B, values.b, values.position.b.map(number), 1),
                ] {
                    lines.push(match (value, ordinal) {
                        (Some(value), Some(ordinal)) => {
                            format!("{side} = {value}{}, output {ordinal}", depth(index))
                        }
                        (None, Some(ordinal)) => {
                            format!("{side}: no value. Studio cannot read output {ordinal}.")
                        }
                        _ => format!("{side}: no picture in this row"),
                    });
                }
                lines.push(match values.difference {
                    Some(difference) => format!("B − A = {difference:+}"),
                    None if !values.position.is_matched() => {
                        "No difference: the row has one side.".into()
                    }
                    None if values.a.is_none() || values.b.is_none() => {
                        "No difference: one side has no value.".into()
                    }
                    None => "No difference: the sample values cannot be compared.".into(),
                });
                (lines, false)
            }
        }
    }

    // Keep both markers off the previous row while the new pictures decode.
    fn viewport(&self, plane: SamplePlane) -> Option<BlockRect> {
        let shown = self.shown.as_ref()?;
        let (view, frame, size) = shown.geometry()?;
        if plane != super::plane(shown.key.surface) || Some(shown.key.position) != self.position() {
            return None;
        }
        let ((x, y), (width, height)) = match view {
            PictureView::Fit => ((0, 0), frame),
            PictureView::Native { x, y } | PictureView::Zoom { x, y, .. } => {
                ((x, y), (u32::from(size.0), u32::from(size.1)))
            }
        };
        Some(BlockRect {
            x,
            y,
            width,
            height,
        })
    }

    fn marker(&self) -> Option<(f32, f32)> {
        let point = self.sample.as_ref()?.point;
        let v = self.viewport(point.plane)?;
        Some((
            fraction(point.x, v.x, v.width)?,
            fraction(point.y, v.y, v.height)?,
        ))
    }

    /// The selected luma rectangle in units of the displayed plane. Leave
    /// offscreen edges outside the pane so clipping cannot invent an edge.
    pub(crate) fn outline(&self, plane: SamplePlane, rect: BlockRect) -> Option<[f32; 4]> {
        let v = self.viewport(plane)?;
        let (sx, sy) = super::sample_scale(self.plan.as_ref()?.domains[0]?, plane)?;
        let x = rect.x / sx;
        let y = rect.y / sy;
        let right = (rect.x + rect.width).div_ceil(sx);
        let bottom = (rect.y + rect.height).div_ceil(sy);
        if right <= v.x || bottom <= v.y || x >= v.x + v.width || y >= v.y + v.height {
            return None;
        }
        // Display coordinates only. The report retains the integer edges.
        #[allow(clippy::cast_precision_loss)]
        Some([
            (x as f32 - v.x as f32) / v.width as f32,
            (y as f32 - v.y as f32) / v.height as f32,
            (right - x) as f32 / v.width as f32,
            (bottom - y) as f32 / v.height as f32,
        ])
    }

    /// The pictures on screen in their arrangement. The labels name the
    /// outputs of these pictures, also while the next row is decoded.
    fn panes(&self) -> (Arrangement, [Pane; 2]) {
        let Some(shown) = &self.shown else {
            return (Arrangement::One, Default::default());
        };
        let pictures = &shown.pictures;
        let position = shown.key.position;
        let side = |side: Side| {
            let (picture, ordinal) = match side {
                Side::A => (&pictures.a, shown.key.position.a),
                Side::B => (&pictures.b, shown.key.position.b),
            };
            // The pane shows the label as text when it has no picture.
            let label = match &pictures.refused[side as usize] {
                Some(refusal) => refusal.message.clone(),
                None => side_label(side, ordinal, self.hdr_transfer(side)),
            };
            Pane {
                pixels: picture.as_ref().map(crate::engine::Picture::rgb),
                label,
            }
        };
        if let (PairContent::Difference { display }, Some(difference)) =
            (shown.key.content, &pictures.difference)
        {
            let hdr = match (self.hdr_transfer(Side::A), self.hdr_transfer(Side::B)) {
                (Some(a), Some(b)) if a == b => format!("{a} diagnostic · "),
                (None, None) => String::new(),
                _ => "Diagnostic · ".to_owned(),
            };
            let label = format!(
                "B − A · {hdr}{} · {} · ×{}",
                plane_label(difference.header.plane),
                if display.signed { "signed" } else { "absolute" },
                display.gain
            );
            let pane = Pane {
                pixels: Some(difference.pixels.clone()),
                label,
            };
            return (Arrangement::One, [pane, Pane::default()]);
        }
        match self.mode {
            Mode::SideBySide => (Arrangement::Two, [side(Side::A), side(Side::B)]),
            // A wipe needs two pictures. A row with one picture shows that
            // picture, with its own label and the reason of a refused side.
            Mode::Wipe if position.is_matched() && pictures.refused.iter().all(Option::is_none) => {
                (Arrangement::Wipe, [side(Side::A), side(Side::B)])
            }
            Mode::Wipe => {
                // Without a picture: a side that the row holds, a refused one first.
                let a = match (&pictures.a, &pictures.b) {
                    (Some(_), _) => true,
                    (None, Some(_)) => false,
                    (None, None) => {
                        position.a.is_some()
                            && (pictures.refused[0].is_some() || position.b.is_none())
                    }
                };
                let (present, other) = if a {
                    (Side::A, Side::B)
                } else {
                    (Side::B, Side::A)
                };
                let mut pane = side(present);
                if let (Some(_), Some(refusal)) = (&pane.pixels, &pictures.refused[other as usize])
                {
                    pane.label = format!("{}. {}", pane.label, refusal.message);
                }
                (Arrangement::One, [pane, Pane::default()])
            }
            Mode::Single | Mode::Difference => (
                Arrangement::One,
                [side(self.single_side()), Pane::default()],
            ),
        }
    }
}

impl Pictures {
    /// The controls and the selected row, without the pictures.
    fn controls(&self, rows: u64) -> PicturesView {
        let modes = self.modes();
        let surfaces = self.surfaces();
        let (sample_lines, sample_problem) = self.sample_lines();
        let (buffering, playback_status, playback_problem) = self.playback_status_line();
        let mut view = PicturesView {
            available: true,
            mode: modes
                .iter()
                .position(|mode| *mode == self.mode)
                .unwrap_or(0),
            modes: modes.into_iter().map(mode_label).collect(),
            single: self.mode == Mode::Single,
            showing_b: self.single_side() == Side::B,
            difference: self.mode == Mode::Difference,
            surface: surfaces
                .iter()
                .position(|surface| *surface == self.surface)
                .unwrap_or(0),
            surfaces: surfaces.into_iter().map(surface_label).collect(),
            zooms: ZOOMS
                .iter()
                .map(|zoom| match zoom {
                    0 => "Fit".to_owned(),
                    1 => "1:1".to_owned(),
                    factor => format!("{factor}:1"),
                })
                .collect(),
            zoom: ZOOMS
                .iter()
                .position(|zoom| *zoom == self.zoom)
                .unwrap_or(0),
            tool: self.tool.as_index(),
            can_zoom_out: self.next_zoom(-1) != self.zoom,
            can_zoom_in: self.next_zoom(1) != self.zoom,
            shared: self.shared_size().is_some(),
            signed: self.display.signed,
            gains: GAINS.iter().map(|gain| format!("×{gain}")).collect(),
            gain: GAINS
                .iter()
                .position(|gain| *gain == self.display.gain)
                .unwrap_or(0),
            wipe: f32::from(self.wipe) / f32::from(WIPE_STEPS),
            row: self.row,
            rows,
            can_play: self.can_play(),
            playing: self.is_playing(),
            buffering,
            playback_status,
            playback_problem,
            notes: self.notes(),
            sample_lines,
            sample_problem,
            marker: self.marker(),
            can_retry: self.can_retry(),
            can_assume: self.plan.as_ref().is_some_and(|plan| {
                plan.mapping.is_err()
                    && plan.targets.is_ok()
                    && plan.basis == AlignmentBasis::Timestamps
                    && !plan.changed
                    && self.broken.is_none()
            }),
            ..PicturesView::default()
        };
        if let Some(sample) = &self.sample {
            view.sample_x = sample.point.x.to_string();
            view.sample_y = sample.point.y.to_string();
            if matches!(sample.state, SampleState::Read(_)) {
                view.sample_copy = view.sample_lines.join("\n");
            }
        }
        if let Some(position) = self.position() {
            view.row_text = format!("Row {} of {}", self.row + 1, view.rows);
            view.row_status = row_status(position);
            view.row_unmatched = !position.is_matched();
        }
        view
    }

    /// Why the area shows no picture, when it cannot show one.
    fn blocked(&self, plan: &super::Plan, want: Option<&super::Key>) -> Option<String> {
        let failure = want
            .and_then(|key| self.failed.as_ref().filter(|(failed, _)| failed == key))
            .map(|(_, message)| message.as_str());
        [
            self.broken.clone(),
            plan.changed.then(|| {
                "A file changed after Studio read it. Close this comparison and pair the files \
                 again."
                    .to_owned()
            }),
            plan.targets.as_ref().err().cloned(),
            plan.mapping
                .as_ref()
                .err()
                .map(|refusal| format!("{refusal} Studio shows no picture without an alignment.")),
            (plan.rows() == 0 && plan.mapping.is_ok())
                .then(|| "The two sides have no pictures.".to_owned()),
            self.row_gap().map(str::to_owned),
            failure.map(|message| format!("Studio cannot show this row. {message}")),
        ]
        .into_iter()
        .flatten()
        .next()
    }
}

/// What the picture area shows.
#[must_use]
pub fn view(pictures: &Pictures) -> PicturesView {
    let Some(plan) = &pictures.plan else {
        return PicturesView::default();
    };
    let mut view = pictures.controls(plan.rows());
    let want = pictures.want();
    let blocked = pictures.blocked(plan, want.as_ref());
    // The pictures of the row before stay while the engine decodes the
    // selected row, so stepping does not flicker. They keep their own labels.
    let waiting = || {
        if pictures.progress.is_empty() {
            "Studio decodes the pictures of this row.".to_owned()
        } else {
            pictures.progress.clone()
        }
    };
    if let Some(message) = blocked {
        view.message = message;
    } else if let (Some(key), Some(shown)) = (&want, &pictures.shown)
        && shown.key.epoch == key.epoch
        && shown.key.surface == key.surface
        && std::mem::discriminant(&shown.key.content) == std::mem::discriminant(&key.content)
    {
        view.stage = Stage::Picture;
        view.presented = Some((shown.pictures.generation, shown.key.position));
        view.current = shown.key == *key || shown.key.same_pan(key);
        // A change of scale still displays the selected pair. Only indicate
        // decoding when the user is waiting for different picture content.
        if !shown.key.same_frame(key) {
            view.message = waiting();
        }
        (view.arrangement, view.panes) = pictures.panes();
        view.magnification = shown.geometry().map_or(0, |(view, ..)| match view {
            PictureView::Fit => 0,
            PictureView::Native { .. } => 1,
            PictureView::Zoom { factor, .. } => i32::from(factor),
        });
    } else {
        view.stage = Stage::Loading;
        view.message = waiting();
    }
    view.spoken = match view.stage {
        Stage::Picture => {
            let labels: Vec<&str> = view
                .panes
                .iter()
                // A refusal message ends with its own period; the join adds one.
                .map(|pane| pane.label.trim_end_matches('.'))
                .filter(|label| !label.is_empty())
                .collect();
            let playback = if view.playing || view.buffering {
                view.playback_status.as_str()
            } else {
                ""
            };
            format!(
                "{}. {}. {} {} {}",
                view.row_text,
                labels.join(". "),
                view.row_status,
                playback,
                view.message
            )
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
        }
        _ => view.message.clone(),
    };
    view
}
