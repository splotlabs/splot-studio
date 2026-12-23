// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Document view transforms and exact sample queries.

use crate::present::number;
use studio_domain::job::ChromaLayout;
use studio_domain::preview::{
    CanvasInputs, CanvasKey, CanvasSource, DocumentPictureInfo, GrainPolicy, PictureBox,
    PictureFailure, PictureHeader, PictureOptions, PictureOrigin, PictureSurface, PictureTarget,
    PictureView, SampleColor, SamplePlane, SamplePoint, SampleRect,
};
use studio_domain::protocol::Command;

use super::{Effect, Preview, Sent, StageView};

pub(crate) mod blocks;
mod scopes;

/// The magnifications in the Analyze viewer. Zero represents Fit.
pub const ZOOMS: [u8; 6] = [0, 1, 2, 4, 8, 16];

/// The active pointer interaction tool in a picture viewer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ViewerTool {
    /// Click selects a block or sample; middle-drag pans.
    #[default]
    Select,
    /// Left-drag and middle-drag pan the zoomed picture.
    Pan,
}

impl ViewerTool {
    /// Converts a Slint integer tool index into a [`ViewerTool`].
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::Pan,
            _ => Self::Select,
        }
    }

    /// The Slint integer tool index.
    #[must_use]
    pub const fn as_index(self) -> i32 {
        match self {
            Self::Select => 0,
            Self::Pan => 1,
        }
    }
}

/// The next of [`ZOOMS`] that shows the picture larger (`+1`) or smaller
/// (`-1`), or `current` when there is none. Fit has the scale at which `frame`
/// fills `stage`, which can be larger than 1:1.
#[must_use]
pub(crate) fn step_zoom(
    current: u8,
    delta: i32,
    frame: Option<(u32, u32)>,
    stage: PictureBox,
) -> u8 {
    let fit = frame.map_or(0.0, |(width, height)| {
        let axis = |pixels: u16, samples: u32| f64::from(pixels) / f64::from(samples.max(1));
        axis(stage.width, width).min(axis(stage.height, height))
    });
    let scale = |zoom: u8| if zoom == 0 { fit } else { f64::from(zoom) };
    let by_scale = |a: &u8, b: &u8| scale(*a).total_cmp(&scale(*b));
    let from = scale(current);
    let zooms = ZOOMS.into_iter();
    match delta.cmp(&0) {
        std::cmp::Ordering::Less => zooms.filter(|zoom| scale(*zoom) < from).max_by(by_scale),
        std::cmp::Ordering::Greater => zooms.filter(|zoom| scale(*zoom) > from).min_by(by_scale),
        std::cmp::Ordering::Equal => None,
    }
    .unwrap_or(current)
}

/// Computes the clamped top-left crop origin `(ox, oy)` for a zoomed view so
/// that `anchor_sample` stays at normalized viewport offset `anchor_fraction`
/// (`0.0..=1.0` across the visible crop).
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub(crate) fn anchored_origin(
    frame: (u32, u32),
    stage_box: PictureBox,
    new_factor: u8,
    anchor_sample: (u32, u32),
    anchor_fraction: (f64, f64),
) -> (u32, u32) {
    let stage_box = stage_box.for_zoom(new_factor);
    let factor = u32::from(new_factor.max(1));
    let visible_w = (u32::from(stage_box.width) / factor)
        .max(1)
        .min(frame.0.max(1));
    let visible_h = (u32::from(stage_box.height) / factor)
        .max(1)
        .min(frame.1.max(1));
    let max_x = frame.0.saturating_sub(visible_w);
    let max_y = frame.1.saturating_sub(visible_h);
    let clamp_axis = |sample: u32, visible: u32, max_origin: u32, fraction: f64| -> u32 {
        let f = fraction.clamp(0.0, 1.0);
        let max_offset = f64::from(visible.saturating_sub(1));
        let cursor_offset = (f * f64::from(visible)).floor().min(max_offset);
        let desired = f64::from(sample) - cursor_offset;
        if !desired.is_finite() || desired <= 0.0 {
            0
        } else {
            (desired as u32).min(max_origin)
        }
    };
    (
        clamp_axis(anchor_sample.0, visible_w, max_x, anchor_fraction.0),
        clamp_axis(anchor_sample.1, visible_h, max_y, anchor_fraction.1),
    )
}

/// Converts a pointer position relative to the old letterboxed painted picture
/// into the normalized fraction `[0, 1]` inside the new painted picture at
/// `new_factor`, keeping the anchored sample under the physical cursor pixel.
#[must_use]
pub(crate) fn zoom_anchor_fraction(
    stage_box: PictureBox,
    new_factor: u8,
    frame: (u32, u32),
    x: i32,
    y: i32,
    paint_width: i32,
    paint_height: i32,
) -> (f64, f64) {
    let factor = u32::from(new_factor.max(1));
    let request = stage_box.for_zoom(new_factor);
    let axis = |stage_px: u16, request_px: u16, frame_len: u32, pos: i32, old_paint: i32| -> f64 {
        let stage = f64::from(stage_px);
        let old_p = f64::from(old_paint.max(1));
        let old_offset = ((stage - old_p) * 0.5).floor();
        let cursor_in_stage = old_offset + f64::from(pos);
        let visible = (u32::from(request_px) / factor)
            .max(1)
            .min(frame_len.max(1));
        let new_p = f64::from(visible.saturating_mul(factor).max(1));
        let new_offset = ((stage - new_p) * 0.5).floor();
        ((cursor_in_stage - new_offset) / new_p).clamp(0.0, 1.0)
    };
    (
        axis(stage_box.width, request.width, frame.0, x, paint_width),
        axis(stage_box.height, request.height, frame.1, y, paint_height),
    )
}

/// Returns the source sample at the center of the current picture view.
#[must_use]
pub(crate) fn viewport_center_sample(
    view: PictureView,
    frame: (u32, u32),
    shown_size: Option<(u16, u16)>,
    stage_box: PictureBox,
) -> (u32, u32) {
    match view {
        PictureView::Fit => (frame.0 / 2, frame.1 / 2),
        PictureView::Native { x, y } => {
            let (w, h) = shown_size.map_or(
                (
                    u32::from(stage_box.width).min(frame.0),
                    u32::from(stage_box.height).min(frame.1),
                ),
                |(w, h)| (u32::from(w), u32::from(h)),
            );
            (
                x.saturating_add(w / 2).min(frame.0.saturating_sub(1)),
                y.saturating_add(h / 2).min(frame.1.saturating_sub(1)),
            )
        }
        PictureView::Zoom { x, y, factor } => {
            let factor = u32::from(factor.max(1));
            let (w, h) = shown_size.map_or(
                (
                    (u32::from(stage_box.width) / factor).max(1).min(frame.0),
                    (u32::from(stage_box.height) / factor).max(1).min(frame.1),
                ),
                |(w, h)| (u32::from(w), u32::from(h)),
            );
            (
                x.saturating_add(w / 2).min(frame.0.saturating_sub(1)),
                y.saturating_add(h / 2).min(frame.1.saturating_sub(1)),
            )
        }
    }
}

/// Computes the highest supported integer magnification and centered crop origin
/// that frames `coded_luma` (with context margin) inside `stage_box`.
#[must_use]
pub(crate) fn fit_rect_view(
    info: DocumentPictureInfo,
    surface: PictureSurface,
    coded_luma: SampleRect,
    stage_box: PictureBox,
) -> Option<(u8, Option<(u32, u32)>)> {
    let target_plane = plane(surface);
    let visible = plane_rect(info, target_plane)?;
    let (sx, sy) = if target_plane == SamplePlane::Y {
        (1, 1)
    } else {
        subsampling(info.chroma)
    };
    let left = coded_luma.x / sx;
    let top = coded_luma.y / sy;
    let right = coded_luma.x.checked_add(coded_luma.width)?.div_ceil(sx);
    let bottom = coded_luma.y.checked_add(coded_luma.height)?.div_ceil(sy);
    let vis_right = visible.x.checked_add(visible.width)?;
    let vis_bottom = visible.y.checked_add(visible.height)?;
    let clipped_left = left.max(visible.x).min(vis_right.saturating_sub(1));
    let clipped_top = top.max(visible.y).min(vis_bottom.saturating_sub(1));
    let clipped_right = right.min(vis_right).max(clipped_left + 1);
    let clipped_bottom = bottom.min(vis_bottom).max(clipped_top + 1);
    let rel_x = clipped_left.saturating_sub(visible.x);
    let rel_y = clipped_top.saturating_sub(visible.y);
    let rel_w = clipped_right.saturating_sub(clipped_left).max(1);
    let rel_h = clipped_bottom.saturating_sub(clipped_top).max(1);

    // Add ~50% surrounding context (minimum 8 samples) so neighbouring partitions stay visible.
    let padded_w = rel_w.saturating_add((rel_w / 2).max(8));
    let padded_h = rel_h.saturating_add((rel_h / 2).max(8));
    let factor = fitting_zoom(stage_box, padded_w, padded_h);
    let center = (rel_x + rel_w / 2, rel_y + rel_h / 2);
    let origin = (factor > 0).then(|| {
        anchored_origin(
            (visible.width, visible.height),
            stage_box,
            factor,
            center,
            (0.5, 0.5),
        )
    });
    Some((factor, origin))
}

fn fitting_zoom(viewport: PictureBox, width: u32, height: u32) -> u8 {
    ZOOMS
        .into_iter()
        .rev()
        .find(|&factor| {
            let request = viewport.for_zoom(factor);
            let f = u32::from(factor);
            width.saturating_mul(f) <= u32::from(viewport.width.min(request.width))
                && height.saturating_mul(f) <= u32::from(viewport.height.min(request.height))
        })
        .unwrap_or(0)
}

// Fit may show a reduced preview. Integer zoom paints a 1:1 sample buffer.
pub(crate) fn sample_grid(view: PictureView, frame: (u32, u32), shown: (u16, u16)) -> (u32, u32) {
    match view {
        PictureView::Fit => frame,
        _ => (u32::from(shown.0), u32::from(shown.1)),
    }
}

/// The first column and row of the picture that a view shows.
const fn crop_origin(view: PictureView) -> (u32, u32) {
    match view {
        PictureView::Fit => (0, 0),
        PictureView::Native { x, y } | PictureView::Zoom { x, y, .. } => (x, y),
    }
}

/// Map the drag relative to the pixels still on screen, even during a pending pan.
pub(crate) fn region_zoom(
    view: PictureView,
    frame: (u32, u32),
    shown: (u16, u16),
    [x, y, width, height]: [i32; 4],
    viewport: PictureBox,
) -> Option<(u8, (u32, u32))> {
    let (columns, rows) = sample_grid(view, frame, shown);
    let (left, top) = crop_origin(view);
    let axis = |origin: u32, size: u32, start: i32, span: i32| {
        let start = u32::try_from(start).ok()?;
        let span = u32::try_from(span).ok()?;
        if span == 0 || start.checked_add(span)? > size {
            return None;
        }
        Some((origin.checked_add(start + span / 2)?, span))
    };
    let (cx, w) = axis(left, columns, x, width)?;
    let (cy, h) = axis(top, rows, y, height)?;
    Some((fitting_zoom(viewport, w, h), (cx, cy)))
}

/// The view of a picture in the current source and decode policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HistoryView {
    canvas: Option<CanvasKey>,
    pick: Option<CanvasPick>,
    output: Option<u64>,
    options: PictureOptions,
    zoom: u8,
    origin: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CanvasPick {
    point: SamplePoint,
    color: SampleColor,
    inputs: CanvasInputs,
}

impl CanvasPick {
    fn single(self) -> Option<CanvasSource> {
        match self.inputs {
            CanvasInputs::Single { source } => Some(source),
            _ => None,
        }
    }

    fn valid(self, depth: u8) -> bool {
        let fits = |v: u16| u32::from(v) < 1_u32 << depth.min(16);
        let location = |s: CanvasSource, plane| s.point.plane == plane && s.output != u64::MAX;
        self.color.valid(self.point.plane, depth)
            && match self.inputs {
                CanvasInputs::Background => true,
                CanvasInputs::Single { source } => location(source, self.point.plane),
                CanvasInputs::Blend {
                    texture,
                    mask,
                    texture_value,
                    mask_value,
                    background,
                } => {
                    matches!(depth, 8 | 10)
                        && [texture_value, mask_value, background]
                            .into_iter()
                            .all(fits)
                        && location(texture, self.point.plane)
                        && location(mask, SamplePlane::Y)
                        && texture.output != mask.output
                        && texture.layers.extended != mask.layers.extended
                        && (mask.segment, texture.segment) == (0, 1)
                }
            }
    }
}

impl HistoryView {
    pub(crate) fn canvas(key: CanvasKey) -> Self {
        Self {
            canvas: Some(key),
            pick: None,
            output: None,
            options: PictureOptions {
                surface: PictureSurface::Rgb,
                grain: GrainPolicy::Skip,
            },
            zoom: 0,
            origin: None,
        }
    }

    pub(crate) fn valid_canvas_reading(
        reading: &studio_domain::compare::canvas::CanvasReading,
        point: SamplePoint,
    ) -> bool {
        CanvasPick {
            point,
            color: SampleColor::single(point.plane, reading.value),
            inputs: reading.inputs,
        }
        .valid(reading.domain.bit_depth)
    }

    pub(crate) fn compared(
        reading: &studio_domain::compare::canvas::CanvasReading,
        point: SamplePoint,
    ) -> Self {
        let mut view = Self::canvas(reading.key);
        view.options.surface = match point.plane {
            SamplePlane::Y => PictureSurface::Y,
            SamplePlane::U => PictureSurface::U,
            SamplePlane::V => PictureSurface::V,
        };
        view.pick = Some(CanvasPick {
            point,
            color: SampleColor::single(point.plane, reading.value),
            inputs: reading.inputs,
        });
        view
    }

    pub(crate) fn contributor(self, use_mask: bool) -> Option<Self> {
        let pick = self.pick?;
        let (source, value) = match pick.inputs {
            CanvasInputs::Single { source } if !use_mask => {
                (source, pick.color.code(pick.point.plane)?)
            }
            CanvasInputs::Blend {
                texture,
                mask,
                texture_value,
                mask_value,
                ..
            } => {
                if use_mask {
                    (mask, mask_value)
                } else {
                    (texture, texture_value)
                }
            }
            _ => return None,
        };
        let mut next = self;
        next.canvas = None;
        next.output = Some(source.output);
        next.zoom = 0;
        next.origin = None;
        if use_mask {
            next.options.surface = PictureSurface::Y;
        }
        next.pick = Some(CanvasPick {
            point: source.point,
            color: SampleColor::single(source.point.plane, value),
            inputs: CanvasInputs::Single { source },
        });
        Some(next)
    }

    pub(crate) const fn atlas_view(self) -> bool {
        self.canvas.is_some() || self.pick.is_some()
    }

    pub(crate) const fn output(self) -> Option<u64> {
        self.output
    }

    /// The film grain policy, the surface and the zoom.
    pub(crate) const fn picture(self) -> (GrainPolicy, PictureSurface, u8) {
        (self.options.grain, self.options.surface, self.zoom)
    }
}

#[derive(Debug, Default)]
pub(super) struct Viewer {
    pub(super) canvas: Option<CanvasKey>,
    pick: Option<CanvasPick>,
    pub(super) options: PictureOptions,
    pub(super) tool: ViewerTool,
    zoom: u8,
    pub(super) origin: Option<(u32, u32)>,
    pan_remainder: (i64, i64),
    info: Option<DocumentPictureInfo>,
    scope: Option<scopes::Scope>,
    /// The measurement of the previous picture. The panel draws it until the
    /// next one is complete.
    scope_before: Option<scopes::Scope>,
    /// The plane whose measurement the user cancelled. It waits for Measure.
    scope_cancelled: Option<studio_domain::preview::scopes::ScopeQuery>,
    /// The plane and the region of the last measurement. A resize ends a
    /// measurement, and the next one takes the same region.
    scope_region: Option<(studio_domain::preview::scopes::ScopeQuery, SampleRect)>,
    sample: Option<Sample>,
    sample_error: String,
}

/// A position and what the picture holds there.
type Reading = (SamplePoint, SampleColor);

/// An answer: the output it is from, the values, and the inputs of a canvas sample.
type Answer = (u64, Reading, Option<CanvasPick>);

#[derive(Debug)]
struct Sample {
    /// The read of this sample. `None` while it waits for its picture.
    request: Option<u64>,
    ordinal: u64,
    grain: GrainPolicy,
    point: SamplePoint,
    color: Option<SampleColor>,
    /// The previous answer. It stays in view until the next one arrives.
    before: Option<Answer>,
}

/// The precise viewer controls and status.
#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct ViewerView {
    /// The selected surface in the surface menu.
    pub surface: i32,
    /// Whether the menu can offer U and V.
    pub chroma: bool,
    /// The active pointer tool (`0` Select, `1` Pan).
    pub tool: i32,
    /// The selected entry in the zoom menu.
    pub zoom: i32,
    /// The actual picture's magnification in physical pixels. Zero is Fit.
    pub magnification: i32,
    /// Whether the viewer can zoom out further.
    pub can_zoom_out: bool,
    /// Whether the viewer can zoom in further.
    pub can_zoom_in: bool,
    /// Film grain is enabled for this view.
    pub grain: bool,
    /// A composed canvas has no grained variant.
    pub canvas: bool,
    /// The selected surface and stream geometry.
    pub geometry: String,
    /// Color metadata and display policy.
    pub policy: String,
    /// What the coordinates select: a pixel, or a sample of a chroma plane.
    pub sample_title: &'static str,
    /// The picture can accept a sample query.
    pub can_sample: bool,
    /// Why there is no value, or the inputs of a canvas sample.
    pub sample_text: String,
    /// The selected coordinate in the visible plane.
    pub sample_point: Option<SamplePoint>,
    /// The column and the row of the selected sample in the picture on
    /// screen. `None` when a zoomed view leaves it outside.
    pub sample_cell: Option<(u32, u32)>,
    /// The latest answer.
    pub reading: Option<(SamplePoint, SampleColor)>,
    /// The bits of one code.
    pub bit_depth: u8,
    /// One line with the position and all values.
    pub sample_copy: String,
    /// A blend has separate texture and mask destinations.
    pub can_choose_input: bool,
}

impl Viewer {
    pub(super) fn following_source(&self) -> bool {
        self.canvas.is_none() && self.pick.is_some_and(|pick| pick.single().is_some())
    }

    fn rect(&self) -> Option<SampleRect> {
        plane_rect(self.info?, plane(self.options.surface))
    }

    pub(super) fn view(&self, size: PictureBox) -> PictureView {
        if self.zoom == 0 || u16::from(self.zoom) > size.width.min(size.height) {
            return PictureView::Fit;
        }
        // The engine clamps a restored origin to the verified surface on first render.
        let max = if self.info.is_none() {
            self.origin.unwrap_or_default()
        } else {
            self.max_origin(size)
        };
        let (x, y) = self.origin.map_or((max.0 / 2, max.1 / 2), |(x, y)| {
            (x.min(max.0), y.min(max.1))
        });
        match self.zoom {
            0 => PictureView::Fit,
            1 => PictureView::Native { x, y },
            factor => PictureView::Zoom { x, y, factor },
        }
    }

    fn max_origin(&self, size: PictureBox) -> (u32, u32) {
        let visible = |pixels: u16| (u32::from(pixels) / u32::from(self.zoom.max(1))).max(1);
        self.rect().map_or((0, 0), |rect| {
            (
                rect.width.saturating_sub(visible(size.width)),
                rect.height.saturating_sub(visible(size.height)),
            )
        })
    }

    pub(super) fn restore_transform(&mut self, view: PictureView) {
        (self.zoom, self.origin) = match view {
            PictureView::Fit => (0, None),
            PictureView::Native { x, y } => (1, Some((x, y))),
            PictureView::Zoom { x, y, factor } => (factor, Some((x, y))),
        };
        self.pan_remainder = (0, 0);
    }

    pub(super) fn accept_picture(&mut self, shown: &super::Shown) {
        let header = &shown.picture.header;
        self.retain_sample_for(header.frame, header.options.surface, header.options.grain);
        if let Some(pick) = self.pick {
            let point = if self.canvas.is_some() {
                pick.point
            } else if let Some(source) = pick.single() {
                source.point
            } else {
                return;
            };
            let (ordinal, grain) = (header.frame, header.options.grain);
            // Another view of the same picture keeps the complete reading.
            if self.sample.as_ref().is_none_or(|sample| {
                (sample.ordinal, sample.grain, sample.point) != (ordinal, grain, point)
                    || sample.color.is_none()
            }) {
                self.sample = Some(Sample {
                    request: None,
                    ordinal,
                    grain,
                    point,
                    // The canvas gave one code. The picture has the rest.
                    color: self.canvas.map(|_| pick.color),
                    before: Some((ordinal, (point, pick.color), Some(pick))),
                });
            }
        }
        self.info = header.document_info.as_deref().copied();
        if self.scope.as_ref().is_some_and(|s| {
            Some(s.query.output) != header.output
                || Some(s.query.info) != self.info
                || !matches!(&shown.target, Some(PictureTarget::Document { digest, .. }) if digest == &s.digest)
        }) {
            self.retire_scope();
        }
        self.origin = match header.view {
            PictureView::Fit => None,
            PictureView::Native { x, y } | PictureView::Zoom { x, y, .. } => Some((x, y)),
        };
    }

    /// Prepares the sample for a picture. Another picture with the same plane
    /// keeps the position, and the value is read again.
    pub(super) fn retain_sample_for(
        &mut self,
        ordinal: u64,
        surface: PictureSurface,
        grain: GrainPolicy,
    ) {
        if self.scope.as_ref().is_some_and(|scope| {
            let query = &scope.query;
            query.output.ordinal != ordinal || query.plane != plane(surface) || query.grain != grain
        }) {
            self.retire_scope();
        }
        let keep = if let Some(pick) = self.pick {
            // History can restore a pick before the first matching picture arrives.
            grain == GrainPolicy::Skip
                && pick.point.plane == plane(surface)
                && if self.canvas.is_some() {
                    ordinal == 0
                } else {
                    pick.single().is_some_and(|source| source.output == ordinal)
                }
        } else {
            let before = self.reading();
            let canvas = self.canvas.is_some();
            self.sample
                .as_mut()
                .filter(|sample| sample.point.plane == plane(surface))
                .is_some_and(|sample| {
                    let same = (sample.ordinal, sample.grain) == (ordinal, grain);
                    if !same && !canvas {
                        *sample = Sample {
                            request: None,
                            ordinal,
                            grain,
                            point: sample.point,
                            color: None,
                            before,
                        };
                    }
                    same || !canvas
                })
        };
        if !keep {
            self.clear_sample();
        }
    }

    /// The latest answer.
    fn reading(&self) -> Option<Answer> {
        let sample = self.sample.as_ref()?;
        match sample.color {
            Some(color) => Some((sample.ordinal, (sample.point, color), self.pick)),
            None => sample.before,
        }
    }

    fn clear_sample(&mut self) {
        self.pick = None;
        self.sample = None;
        self.sample_error.clear();
    }

    /// Ends the sample and the measurement of the picture.
    pub(super) fn clear_inspection(&mut self) {
        self.scope = None;
        self.scope_before = None;
        self.clear_sample();
    }

    /// Drops the read in flight. A completed sample or measurement stays, and
    /// an unread sample waits for the next picture.
    pub(super) fn drop_pending(&mut self) {
        if self.scope.as_ref().is_some_and(|s| s.pending().is_some()) {
            self.scope = None;
        }
        if let Some(sample) = self.sample.as_mut().filter(|s| s.color.is_none()) {
            sample.request = None;
        }
    }

    /// The sample or the measurement that waits for the engine. There is at
    /// most one: both use the slot of the visible picture.
    pub(super) fn pending_sample(&self) -> Option<u64> {
        self.scope
            .as_ref()
            .and_then(scopes::Scope::pending)
            .or_else(|| {
                let sample = self.sample.as_ref()?;
                sample.request.filter(|_| sample.color.is_none())
            })
    }
}

impl Preview {
    pub(crate) fn stage_box(&self) -> PictureBox {
        if matches!(self.scene.stage, Some(super::Subject::Live { .. })) {
            return self.live_box();
        }
        let zoom = if self.document_id().is_some() {
            self.viewer.zoom
        } else {
            1
        };
        self.viewport.for_zoom(zoom)
    }

    pub(crate) fn history_view(&self, document: u64) -> Option<HistoryView> {
        (self.document_id() == Some(document)).then_some(HistoryView {
            output: self.position.filter(|_| self.viewer.canvas.is_none()),
            canvas: self.viewer.canvas,
            pick: self.viewer.pick,
            options: self.viewer.options,
            zoom: self.viewer.zoom,
            origin: self.viewer.origin,
        })
    }

    pub(crate) fn restore_history_view(&mut self, document: u64, view: HistoryView) -> Vec<Effect> {
        if self.document_id() == Some(document) && self.history_view(document) != Some(view) {
            self.playing = false;
            self.viewer.clear_inspection();
            self.viewer.canvas = view.canvas;
            if view.atlas_view() {
                self.position = view.output.or(Some(0));
            }
            self.viewer.options = view.options;
            self.viewer.zoom = view.zoom;
            self.viewer.origin = view.origin;
            self.viewer.info = None;
            self.replace_document_picture();
            self.viewer.pick = view.pick;
            return self.pump();
        }
        Vec::new()
    }

    pub(super) fn choose_surface(&mut self, surface: PictureSurface) {
        if self.document_id().is_some() && self.viewer.options.surface != surface {
            let plane_changed = plane(surface) != plane(self.viewer.options.surface);
            self.viewer.options.surface = surface;
            if plane_changed {
                self.viewer.origin = None;
            }
            self.replace_document_picture();
        }
    }

    pub(super) fn choose_grain(&mut self, grain: GrainPolicy) {
        if self.viewer.canvas.is_none()
            && self.document_id().is_some()
            && self.viewer.options.grain != grain
        {
            self.viewer.options.grain = grain;
            self.reset_layer_decode_feedback();
            self.replace_document_picture();
        }
    }

    pub(super) fn set_tool(&mut self, tool: ViewerTool) {
        if self.viewer.tool != tool {
            self.viewer.tool = tool;
            self.dirty.view = true;
        }
    }

    pub(super) fn choose_zoom(&mut self, factor: u8) {
        if self.document_id().is_some() && ZOOMS.contains(&factor) && self.viewer.zoom != factor {
            self.playing = false;
            let anchor = self.current_zoom_anchor();
            self.apply_zoom_with_anchor(factor, anchor, (0.5, 0.5));
        }
    }

    /// The zoom that one step in the direction of `delta` gives.
    fn next_zoom(&self, delta: i32) -> u8 {
        let frame = self.on_screen().map(|shown| {
            let header = &shown.picture.header;
            (header.frame_width, header.frame_height)
        });
        step_zoom(self.viewer.zoom, delta, frame, self.viewport)
    }

    pub(super) fn zoom_step(&mut self, delta: i32) {
        if self.document_id().is_none() {
            return;
        }
        let next = self.next_zoom(delta);
        if next != self.viewer.zoom {
            self.playing = false;
            let anchor = self.current_zoom_anchor();
            self.apply_zoom_with_anchor(next, anchor, (0.5, 0.5));
        }
    }

    pub(super) fn zoom_at(&mut self, step: i32, x: i32, y: i32, width: i32, height: i32) {
        if self.document_id().is_none() {
            return;
        }
        let next = self.next_zoom(step);
        if next == self.viewer.zoom {
            return;
        }
        self.playing = false;
        let Some(shown) = self.on_screen() else {
            self.apply_zoom_with_anchor(next, self.current_zoom_anchor(), (0.5, 0.5));
            return;
        };
        let header = &shown.picture.header;
        if let Some(sample) = position_from_paint(header, x, y, width, height) {
            let frame = (header.frame_width, header.frame_height);
            let frac = zoom_anchor_fraction(self.viewport, next, frame, x, y, width, height);
            self.apply_zoom_with_anchor(next, Some(sample), frac);
        } else {
            self.apply_zoom_with_anchor(next, self.current_zoom_anchor(), (0.5, 0.5));
        }
    }

    pub(super) fn zoom_region(&mut self, region: [i32; 4]) {
        let Some(shown) = self.on_screen() else {
            return;
        };
        let header = &shown.picture.header;
        if self.document_id().is_some()
            && let Some((factor, center)) = region_zoom(
                header.view,
                (header.frame_width, header.frame_height),
                (header.width, header.height),
                region,
                self.viewport,
            )
        {
            self.playing = false;
            self.apply_zoom_with_anchor(factor, Some(center), (0.5, 0.5));
        }
    }

    pub(super) fn zoom_to_rect(&mut self, coded_luma: SampleRect) {
        if self.document_id().is_none() {
            return;
        }
        let Some(info) = self.viewer.info else {
            return;
        };
        let Some((factor, origin)) =
            fit_rect_view(info, self.viewer.options.surface, coded_luma, self.viewport)
        else {
            return;
        };
        self.playing = false;
        self.viewer.zoom = factor;
        self.viewer.origin = origin;
        self.refresh_document_view();
    }

    pub(super) fn zoom_to_sample(&mut self) {
        if self.document_id().is_none() {
            return;
        }
        let Some(sample) = self.viewer.sample.as_ref() else {
            return;
        };
        let point = (sample.point.x, sample.point.y);
        self.playing = false;
        let target_zoom = self.viewer.zoom.max(8);
        self.apply_zoom_with_anchor(target_zoom, Some(point), (0.5, 0.5));
    }

    fn current_zoom_anchor(&self) -> Option<(u32, u32)> {
        if self.viewer.zoom == 0 {
            return self
                .viewer
                .sample
                .as_ref()
                .map(|sample| (sample.point.x, sample.point.y));
        }
        if let Some(shown) = self.on_screen() {
            let header = &shown.picture.header;
            return Some(viewport_center_sample(
                header.view,
                (header.frame_width, header.frame_height),
                Some((header.width, header.height)),
                self.stage_box(),
            ));
        }
        let rect = self.viewer.rect()?;
        Some(viewport_center_sample(
            self.viewer.view(self.stage_box()),
            (rect.width, rect.height),
            None,
            self.stage_box(),
        ))
    }

    fn apply_zoom_with_anchor(
        &mut self,
        factor: u8,
        anchor: Option<(u32, u32)>,
        fraction: (f64, f64),
    ) {
        self.viewer.zoom = factor;
        if factor == 0 {
            self.viewer.origin = None;
        } else if let (Some(sample), Some(rect)) = (anchor, self.viewer.rect()) {
            self.viewer.origin = Some(anchored_origin(
                (rect.width, rect.height),
                self.stage_box(),
                factor,
                sample,
                fraction,
            ));
        } else {
            self.viewer.origin = None;
        }
        self.refresh_document_view();
    }

    fn replace_document_picture(&mut self) {
        self.hold_picture();
        self.dirty.picture = true;
        self.refresh_document_view();
    }

    // Zoom keeps the current pixels and their transform until the new view arrives.
    fn refresh_document_view(&mut self) {
        if let Some(ordinal) = self.current_frame()
            && (self.viewer.canvas.is_none() || self.viewer.pick.is_some())
        {
            self.viewer.retain_sample_for(
                ordinal,
                self.viewer.options.surface,
                self.viewer.options.grain,
            );
        } else {
            self.viewer.clear_inspection();
        }
        self.viewer.pan_remainder = (0, 0);
        self.before_next = None;
        if self.broken.is_none() {
            self.clear_stage_failure();
        }
        self.dirty.view = true;
    }

    pub(super) fn pan_document(&mut self, dx: i64, dy: i64) {
        let (x, y, factor) = match self.viewer.view(self.stage_box()) {
            PictureView::Fit => return,
            PictureView::Native { x, y } => (x, y, 1),
            PictureView::Zoom { x, y, factor } => (x, y, factor),
        };
        let max = self.viewer.max_origin(self.stage_box());
        let shift = |origin: u32, delta: i64, remainder: &mut i64, max: u32| {
            let factor = i64::from(factor);
            let pixels = remainder.saturating_add(delta);
            let coordinate = i64::from(origin)
                .saturating_add(pixels / factor)
                .clamp(0, i64::from(max));
            *remainder = if (coordinate == 0 && pixels < 0)
                || (coordinate == i64::from(max) && pixels > 0)
            {
                0
            } else {
                pixels % factor
            };
            u32::try_from(coordinate).unwrap_or(0)
        };
        let (rx, ry) = &mut self.viewer.pan_remainder;
        let position = (shift(x, dx, rx, max.0), shift(y, dy, ry, max.1));
        if position != (x, y) {
            self.viewer.origin = Some(position);
            self.before_next = None;
            self.failed = None;
        }
    }

    /// A completed native read of the paused document picture only.
    pub(crate) fn report_sample(
        &self,
        doc: &crate::analysis::Document,
    ) -> Option<(u64, SamplePoint, GrainPolicy, u8, u16)> {
        let sample = self.viewer.sample.as_ref()?;
        let studio_domain::preview::PictureTarget::Document {
            digest, selection, ..
        } = self.shown.as_ref()?.target.as_ref()?
        else {
            return None;
        };
        if doc.digest()? != digest.as_ref()
            || doc.layer_decode_selection() != *selection
            || !self.shows_mismatch_sample(doc.id(), sample.ordinal, sample.point, sample.grain)
        {
            return None;
        }
        Some((
            sample.ordinal,
            sample.point,
            sample.grain,
            self.viewer.info?.bit_depth,
            sample.color?.code(sample.point.plane)?,
        ))
    }

    fn can_sample(&self) -> bool {
        self.can_inspect_stage()
            && !matches!(
                self.inflight,
                Some(Sent::Picture {
                    purpose: super::Purpose::Reference,
                    ..
                })
            )
    }

    /// The header of the document picture on screen while nothing plays.
    fn paused_header(&self) -> Option<&PictureHeader> {
        let paused =
            self.document_id().is_some() && self.visible && self.broken.is_none() && !self.playing;
        let shown = self.on_screen().filter(|_| paused)?;
        Some(&shown.picture.header)
    }

    /// The paused picture on screen has native samples. This stays true while
    /// the engine draws another picture with the same coordinates.
    fn has_samples(&self) -> bool {
        self.paused_header().is_some_and(|header| {
            header.document_info.is_some()
                && plane(header.options.surface) == plane(self.viewer.options.surface)
                && matches!(header.origin, PictureOrigin::Canvas(_)) == self.viewer.canvas.is_some()
        })
    }

    fn can_inspect_stage(&self) -> bool {
        self.shown.is_some()
            && self.has_samples()
            && matches!(
                self.inflight,
                None | Some(
                    Sent::Play { stopping: true, .. }
                        | Sent::Picture {
                            purpose: super::Purpose::Reference | super::Purpose::Filmstrip,
                            ..
                        }
                )
            )
    }

    pub(super) fn pick_sample(&mut self, x: i32, y: i32, width: i32, height: i32) -> Vec<Effect> {
        let coordinate = self
            .on_screen()
            .and_then(|shown| position_from_paint(&shown.picture.header, x, y, width, height));
        coordinate.map_or_else(Vec::new, |(x, y)| self.read_sample(Some(x), Some(y)))
    }

    fn begin_inspection(&mut self) -> Vec<Effect> {
        let mut out = Vec::new();
        if let Some(Sent::Picture {
            generation: film_gen,
            purpose: super::Purpose::Filmstrip,
            ..
        }) = self.inflight
        {
            self.inflight = None;
            self.dirty.thumbs = true;
            out.push(Effect {
                request_id: film_gen,
                command: Command::StopPlayback,
            });
        }
        self.viewer.drop_pending();
        self.document_progress.clear();
        self.dirty.view = true;
        out
    }

    pub(super) fn read_sample(&mut self, x: Option<u32>, y: Option<u32>) -> Vec<Effect> {
        let Some(rect) = self.viewer.rect().filter(|_| self.has_samples()) else {
            return Vec::new();
        };
        let (Some(x), Some(y)) = (
            x.filter(|x| *x < rect.width),
            y.filter(|y| *y < rect.height),
        ) else {
            let effects = self.cancel_sample();
            self.viewer.clear_sample();
            self.viewer.sample_error = format!(
                "Enter X from 0 to {} and Y from 0 to {}.",
                rect.width.saturating_sub(1),
                rect.height.saturating_sub(1)
            );
            self.dirty.view = true;
            return effects;
        };
        let (ordinal, options) = match &self.shown {
            Some(shown) => (shown.picture.header.frame, shown.picture.header.options),
            None => (self.current_frame().unwrap_or(0), self.viewer.options),
        };
        let point = SamplePoint {
            plane: plane(options.surface),
            x,
            y,
        };
        let target = self
            .shown
            .as_ref()
            .filter(|_| self.can_sample())
            .and_then(|shown| shown.target.clone());
        let before = self.viewer.reading();
        // The read of a followed canvas input keeps the link to its canvas.
        let followed = self
            .viewer
            .pick
            .filter(|pick| self.viewer.canvas.is_none() && pick.point == point);
        self.viewer.clear_sample();
        self.viewer.pick = followed;
        self.viewer.sample = Some(Sample {
            request: None,
            ordinal,
            grain: options.grain,
            point,
            color: None,
            before,
        });
        self.dirty.view = true;
        // Without the picture the read waits for it.
        let Some(target) = target else {
            return Vec::new();
        };
        let mut out = self.begin_inspection();
        let generation = self.take_generation();
        if let Some(sample) = &mut self.viewer.sample {
            sample.request = Some(generation);
        }
        out.push(Effect {
            request_id: generation,
            command: if let Some(key) = self.viewer.canvas {
                Command::CanvasSample {
                    generation,
                    target,
                    key,
                    point,
                }
            } else {
                Command::PictureSample {
                    generation,
                    target,
                    ordinal,
                    grain: options.grain,
                    point,
                }
            },
        });
        out
    }

    /// The read that waited for the picture on screen.
    pub(super) fn read_next_sample(&mut self) -> Vec<Effect> {
        match &self.viewer.sample {
            Some(sample)
                if sample.color.is_none()
                    && self.can_sample()
                    && self.viewer.pending_sample().is_none() =>
            {
                let SamplePoint { x, y, .. } = sample.point;
                self.read_sample(Some(x), Some(y))
            }
            _ => Vec::new(),
        }
    }

    /// Ends the read in flight for good.
    pub(super) fn cancel_sample(&mut self) -> Vec<Effect> {
        let out = self.stop_sample();
        if !out.is_empty() {
            self.viewer.sample.take_if(|sample| sample.color.is_none());
        }
        out
    }

    /// Gives the slot of the read in flight to another request.
    pub(super) fn stop_sample(&mut self) -> Vec<Effect> {
        let Some(request_id) = self.viewer.pending_sample() else {
            return Vec::new();
        };
        self.viewer.drop_pending();
        self.document_progress.clear();
        self.dirty.view = true;
        vec![Effect {
            request_id,
            command: Command::StopPlayback,
        }]
    }

    pub(crate) fn canvas_answer(
        &mut self,
        generation: u64,
        key: CanvasKey,
        point: SamplePoint,
        color: SampleColor,
        inputs: CanvasInputs,
        effects: &mut Vec<Effect>,
    ) -> Option<(u64, HistoryView, HistoryView)> {
        if self.viewer.canvas != Some(key)
            || self.viewer.pending_sample() != Some(generation)
            || self.viewer.sample.as_ref()?.point != point
            || self.shown.as_ref()?.picture.header.origin != PictureOrigin::Canvas(key)
        {
            return None;
        }
        let info = self.viewer.info?;
        self.document_progress.clear();
        self.dirty.view = true;
        let pick = CanvasPick {
            point,
            color,
            inputs,
        };
        if !pick.valid(info.bit_depth) {
            self.viewer.clear_sample();
            self.viewer.sample_error = "The engine returned an invalid canvas sample.".into();
            effects.extend(self.pump());
            return None;
        }
        self.viewer.sample.as_mut()?.color = Some(color);
        self.viewer.pick = Some(pick);
        if pick.single().is_none() {
            effects.extend(self.pump());
            return None;
        }
        self.choose_canvas_input(false)
    }

    pub(crate) fn current_canvas(&self, document: u64) -> Option<(CanvasKey, Option<SamplePoint>)> {
        let key = self.viewer.canvas?;
        (self.document_id() == Some(document)
            && self.can_sample()
            && self.shown.as_ref()?.picture.header.origin == PictureOrigin::Canvas(key))
        .then_some((key, self.viewer.pick.map(|pick| pick.point)))
    }

    pub(crate) fn choose_canvas_input(
        &self,
        use_mask: bool,
    ) -> Option<(u64, HistoryView, HistoryView)> {
        let key = self.viewer.canvas?;
        if !self.can_sample()
            || self.shown.as_ref()?.picture.header.origin != PictureOrigin::Canvas(key)
        {
            return None;
        }
        let document = self.document_id()?;
        let view = self.history_view(document)?;
        Some((document, view, view.contributor(use_mask)?))
    }

    pub(super) fn matches_contributor(&self, header: &PictureHeader) -> bool {
        let Some(source) = self.viewer.pick.and_then(CanvasPick::single) else {
            return true;
        };
        header.output.is_some_and(|event| {
            event.ordinal == source.output
                && event.coded_offset == Some(source.coded)
                && event.showing_offset == Some(source.display)
                && event.extended_layer == source.layers.extended
                && event.embedded_layer == source.layers.embedded
                && event.temporal_layer == source.layers.temporal
                && source.point.x < header.frame_width
                && source.point.y < header.frame_height
                && header.options.grain == GrainPolicy::Skip
                && plane(header.options.surface) == source.point.plane
        })
    }

    /// Accepts an exact sample only while its request is current.
    pub fn sample_answer(
        &mut self,
        generation: u64,
        ordinal: u64,
        grain: GrainPolicy,
        point: SamplePoint,
        color: SampleColor,
    ) -> Vec<Effect> {
        let Some(sample) = self.viewer.sample.as_mut() else {
            return Vec::new();
        };
        if self.viewer.canvas.is_some()
            || sample.request != Some(generation)
            || sample.ordinal != ordinal
            || sample.grain != grain
            || sample.point != point
            || sample.color.is_some()
        {
            return Vec::new();
        }
        if self
            .viewer
            .info
            .is_some_and(|info| color.valid(point.plane, info.bit_depth))
        {
            sample.color = Some(color);
        } else {
            self.viewer.clear_sample();
            self.viewer.sample_error = "The sample exceeds the decoded bit depth.".into();
        }
        self.document_progress.clear();
        self.dirty.view = true;
        self.pump()
    }

    pub(super) fn sample_unavailable(
        &mut self,
        generation: u64,
        code: PictureFailure,
        message: &str,
    ) -> bool {
        if self.viewer.pending_sample() != Some(generation) {
            return false;
        }
        self.document_progress.clear();
        if let Some(scope) = &mut self.viewer.scope
            && scope.pending().is_some()
            && code != PictureFailure::SourceChanged
        {
            scope.fail(message);
            self.dirty.view = true;
            return true;
        }
        self.viewer.clear_sample();
        if code == PictureFailure::SourceChanged {
            self.fail_document(super::text::DOCUMENT_CHANGED.into());
        } else {
            self.viewer.sample_error = format!("Cannot read the sample. {message}");
            self.dirty.view = true;
        }
        true
    }

    pub(super) fn viewer_view(&self, view: &mut StageView) {
        let surface = self.viewer.options.surface;
        let zoom_index = ZOOMS
            .iter()
            .position(|&factor| factor == self.viewer.zoom)
            .unwrap_or(0);
        let mut result = ViewerView {
            surface: match surface {
                PictureSurface::Rgb => 0,
                PictureSurface::Y => 1,
                PictureSurface::U => 2,
                PictureSurface::V => 3,
            },
            chroma: self
                .viewer
                .info
                .is_none_or(|info| info.u.is_some() && info.v.is_some()),
            tool: self.viewer.tool.as_index(),
            zoom: i32::try_from(zoom_index).unwrap_or(0),
            magnification: view
                .picture
                .as_ref()
                .map_or(0, |picture| match picture.header.view {
                    PictureView::Fit => 0,
                    PictureView::Native { .. } => 1,
                    PictureView::Zoom { factor, .. } => i32::from(factor),
                }),
            can_zoom_out: self.next_zoom(-1) != self.viewer.zoom,
            can_zoom_in: self.next_zoom(1) != self.viewer.zoom,
            canvas: self.viewer.canvas.is_some(),
            grain: self.viewer.options.grain == GrainPolicy::Apply,
            sample_title: match surface {
                PictureSurface::Rgb | PictureSurface::Y => "Pixel",
                PictureSurface::U => "Sample in the U plane",
                PictureSurface::V => "Sample in the V plane",
            },
            can_sample: self.has_samples(),
            bit_depth: self.viewer.info.map_or(0, |info| info.bit_depth),
            ..ViewerView::default()
        };
        result.sample_text.clone_from(&self.viewer.sample_error);
        if let Some(sample) = &self.viewer.sample {
            result.sample_point = Some(sample.point);
            result.sample_cell = view.picture.as_ref().and_then(|picture| {
                let header = &picture.header;
                let (left, top) = crop_origin(header.view);
                let (columns, rows) = sample_grid(
                    header.view,
                    (header.frame_width, header.frame_height),
                    (header.width, header.height),
                );
                let x = sample.point.x.checked_sub(left)?;
                let y = sample.point.y.checked_sub(top)?;
                (x < columns && y < rows).then_some((x, y))
            });
            if let Some((ordinal, reading, _)) = &self.viewer.reading() {
                result.reading = Some(*reading);
                let picture = if result.canvas {
                    "Canvas".to_owned()
                } else {
                    format!("Picture {}", number(*ordinal))
                };
                result.sample_copy = format!("{picture} · {}", reading_line(reading));
            }
        }
        if let Some((_, _, Some(pick))) = self.viewer.reading()
            && result.sample_text.is_empty()
        {
            result.sample_text = inputs_text(&pick.inputs, result.bit_depth);
            result.can_choose_input = result.can_sample
                && result.canvas
                && matches!(pick.inputs, CanvasInputs::Blend { .. });
        }
        super::text::viewer_policy(&mut result, view.picture.as_ref().map(|p| &p.header));
        view.viewer = result;
    }
}

/// The input samples of one canvas sample.
fn inputs_text(inputs: &CanvasInputs, bit_depth: u8) -> String {
    match inputs {
        CanvasInputs::Single { source } => format!(
            "Segment {} · Stream {} · Embedded {} · Temporal {} · Output {} · Coded byte {}",
            source.segment,
            source.layers.extended,
            source.layers.embedded,
            source.layers.temporal,
            number(source.output),
            source.coded
        ),
        CanvasInputs::Blend {
            texture,
            texture_value,
            mask,
            mask_value,
            background,
        } => {
            let whole = 1_u32 << bit_depth.min(16);
            format!(
                "Texture · Stream {} · {} ({}, {}) = {texture_value}\n\
                 Mask · Stream {} · Y ({}, {}) = {mask_value}\n\
                 Texture weight {mask_value}/{whole}\n\
                 Background {background} · Weight {}/{whole}",
                texture.layers.extended,
                plane_label(texture.point.plane),
                texture.point.x,
                texture.point.y,
                mask.layers.extended,
                mask.point.x,
                mask.point.y,
                whole.saturating_sub(u32::from(*mask_value))
            )
        }
        CanvasInputs::Background => "Canvas background. No input sample.".into(),
    }
}

const fn plane(surface: PictureSurface) -> SamplePlane {
    match surface {
        PictureSurface::Rgb | PictureSurface::Y => SamplePlane::Y,
        PictureSurface::U => SamplePlane::U,
        PictureSurface::V => SamplePlane::V,
    }
}

pub(crate) const fn plane_rect(
    info: DocumentPictureInfo,
    plane: SamplePlane,
) -> Option<SampleRect> {
    match plane {
        SamplePlane::Y => Some(info.y),
        SamplePlane::U => info.u,
        SamplePlane::V => info.v,
    }
}

/// The position and every known value, for the clipboard and screen readers.
fn reading_line((point, color): &Reading) -> String {
    use std::fmt::Write as _;
    let plane = match point.plane {
        SamplePlane::Y => "",
        SamplePlane::U => "U plane ",
        SamplePlane::V => "V plane ",
    };
    let mut line = format!("{plane}X {}, Y {}", point.x, point.y);
    if let Some([r, g, b]) = color.rgb {
        let _ = write!(line, " · RGB {r}, {g}, {b}");
    }
    for (name, code) in ["Y", "U", "V"].into_iter().zip(color.codes) {
        if let Some(code) = code {
            let _ = write!(line, " · {name} {code}");
        }
    }
    line
}

const fn plane_label(plane: SamplePlane) -> &'static str {
    match plane {
        SamplePlane::Y => "Y luma",
        SamplePlane::U => "U chroma",
        SamplePlane::V => "V chroma",
    }
}

pub(crate) fn valid_scope(query: &studio_domain::preview::scopes::ScopeQuery) -> bool {
    use studio_domain::preview::scopes::MAX_COLUMNS;
    let Some(bounds) = plane_rect(query.info, query.plane) else {
        return false;
    };
    let r = query.region;
    valid_info(&query.info)
        && (1..=MAX_COLUMNS).contains(&r.width)
        && r.height > 0
        && r.x.checked_add(r.width).is_some_and(|x| x <= bounds.width)
        && r.y
            .checked_add(r.height)
            .is_some_and(|y| y <= bounds.height)
}

fn valid_info(info: &DocumentPictureInfo) -> bool {
    let y = info.y;
    if !matches!(info.bit_depth, 8 | 10)
        || y.width == 0
        || y.height == 0
        || y.x
            .checked_add(y.width)
            .is_none_or(|end| end > info.coded_width)
        || y.y
            .checked_add(y.height)
            .is_none_or(|end| end > info.coded_height)
    {
        return false;
    }
    if info.chroma == ChromaLayout::Monochrome {
        return info.u.is_none() && info.v.is_none();
    }
    let (sx, sy) = subsampling(info.chroma);
    let chroma = SampleRect {
        x: y.x / sx,
        y: y.y / sy,
        width: y.width.div_ceil(sx),
        height: y.height.div_ceil(sy),
    };
    y.x.is_multiple_of(sx)
        && y.y.is_multiple_of(sy)
        && info.u == Some(chroma)
        && info.v == Some(chroma)
}

const fn subsampling(chroma: ChromaLayout) -> (u32, u32) {
    match chroma {
        ChromaLayout::Yuv420 => (2, 2),
        ChromaLayout::Yuv422 => (2, 1),
        ChromaLayout::Monochrome | ChromaLayout::Yuv444 => (1, 1),
    }
}

pub(super) fn valid_geometry(
    header: &PictureHeader,
    requested: PictureView,
    box_size: PictureBox,
) -> bool {
    let Some(info) = header
        .document_info
        .as_deref()
        .filter(|info| valid_info(info))
    else {
        return false;
    };
    let Some(rect) = plane_rect(*info, plane(header.options.surface)) else {
        return false;
    };
    let width = u32::from(header.width);
    let height = u32::from(header.height);
    let (x, y, factor) = match (requested, header.view) {
        (PictureView::Fit, PictureView::Fit) => (0, 0, 1),
        (PictureView::Native { .. }, PictureView::Native { x, y }) => (x, y, 1),
        (PictureView::Zoom { factor: wanted, .. }, PictureView::Zoom { x, y, factor })
            if wanted == factor =>
        {
            (x, y, u32::from(factor))
        }
        _ => return false,
    };
    (header.frame_width, header.frame_height) == (rect.width, rect.height)
        && width * factor <= u32::from(box_size.width)
        && height * factor <= u32::from(box_size.height)
        && x.checked_add(width).is_some_and(|end| end <= rect.width)
        && y.checked_add(height).is_some_and(|end| end <= rect.height)
}

// The pointer is relative to the exact physical rectangle Slint paints.
fn position_from_paint(
    header: &PictureHeader,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Option<(u32, u32)> {
    let frame = (header.frame_width, header.frame_height);
    position_in_view(header.view, frame, x, y, width, height)
}

/// The sample of a `frame` (width, height) that `view` paints at (`x`, `y`)
/// of a rectangle of `width` x `height` physical pixels.
pub(crate) fn position_in_view(
    view: PictureView,
    frame: (u32, u32),
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Option<(u32, u32)> {
    let x = u32::try_from(x).ok()?;
    let y = u32::try_from(y).ok()?;
    let width = u32::try_from(width).ok()?;
    let height = u32::try_from(height).ok()?;
    if x >= width || y >= height {
        return None;
    }
    let scale = |at: u32, from: u32, to: u32| {
        u32::try_from(u64::from(at) * u64::from(to) / u64::from(from)).ok()
    };
    let position = match view {
        PictureView::Fit => (scale(x, width, frame.0)?, scale(y, height, frame.1)?),
        PictureView::Native { x: left, y: top } => (left.checked_add(x)?, top.checked_add(y)?),
        PictureView::Zoom {
            x: left,
            y: top,
            factor,
        } => {
            let factor = u32::from(factor.max(1));
            (left.checked_add(x / factor)?, top.checked_add(y / factor)?)
        }
    };
    (position.0 < frame.0 && position.1 < frame.1).then_some(position)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info_420(width: u32, height: u32) -> DocumentPictureInfo {
        DocumentPictureInfo {
            coded_width: width,
            coded_height: height,
            bit_depth: 8,
            chroma: ChromaLayout::Yuv420,
            y: SampleRect {
                x: 0,
                y: 0,
                width,
                height,
            },
            u: Some(SampleRect {
                x: 0,
                y: 0,
                width: width.div_ceil(2),
                height: height.div_ceil(2),
            }),
            v: Some(SampleRect {
                x: 0,
                y: 0,
                width: width.div_ceil(2),
                height: height.div_ceil(2),
            }),
            color: None,
            chroma_position: None,
            film_grain: false,
        }
    }

    #[test]
    fn step_zoom_always_enlarges_or_reduces_the_painted_picture() {
        let stage = PictureBox::clamped(1280, 720);
        let step = |zoom, delta, frame| step_zoom(zoom, delta, Some(frame), stage);
        // Fit reduces a large picture, so 1:1 is the next larger scale.
        let large = (2560, 1440);
        assert_eq!(step(0, 1, large), 1);
        assert_eq!(step(1, -1, large), 0);
        assert_eq!(step(0, -1, large), 0);
        // Fit shows these pictures at 5 and at exactly 2 screen pixels per
        // sample. 1:1 is smaller than both.
        let small = (256, 144);
        assert_eq!(step(0, 1, small), 8);
        assert_eq!(step(8, -1, small), 0);
        assert_eq!(step(0, -1, small), 4);
        assert_eq!(step(4, 1, small), 0);
        let double = (640, 360);
        assert_eq!(step(0, 1, double), 4);
        assert_eq!(step(0, -1, double), 1);
        for frame in [large, small, double] {
            assert_eq!(step(16, 1, frame), 16);
            assert_eq!(step(4, 0, frame), 4);
        }
        // The size of the picture is not known yet.
        assert_eq!(step_zoom(0, 1, None, stage), 1);
    }

    #[test]
    fn anchored_zoom_keeps_pointer_sample_under_cursor_and_clamps_edges() {
        let stage = PictureBox::clamped(512, 256);
        let frame = (512, 256);
        // Sample (400, 200) sits at 75% across width and 50% down height.
        let origin = anchored_origin(frame, stage, 4, (400, 200), (0.75, 0.5));
        // Visible at 4x is 128x64 samples. 400 - 0.75 * 128 = 304; 200 - 0.5 * 64 = 168.
        assert_eq!(origin, (304, 168));
        // Mapping back at 75% x 50% of 512x256 paint rectangle hits (400, 200) exactly.
        let hit = position_in_view(
            PictureView::Zoom {
                x: origin.0,
                y: origin.1,
                factor: 4,
            },
            frame,
            384,
            128,
            512,
            256,
        );
        assert_eq!(hit, Some((400, 200)));
        // Edge clamping near top-left and bottom-right.
        assert_eq!(anchored_origin(frame, stage, 8, (2, 2), (0.5, 0.5)), (0, 0));
        assert_eq!(
            anchored_origin(frame, stage, 8, (511, 255), (0.5, 0.5)),
            (512 - 64, 256 - 32)
        );
    }

    #[test]
    fn position_in_view_rejects_outside_and_handles_half_open_bounds() {
        assert_eq!(
            position_in_view(PictureView::Fit, (512, 256), -1, 0, 512, 256),
            None
        );
        assert_eq!(
            position_in_view(PictureView::Fit, (512, 256), 512, 0, 512, 256),
            None
        );
        assert_eq!(
            position_in_view(PictureView::Fit, (512, 256), 511, 255, 512, 256),
            Some((511, 255))
        );
        assert_eq!(
            position_in_view(
                PictureView::Zoom {
                    x: 496,
                    y: 240,
                    factor: 8,
                },
                (512, 256),
                127,
                127,
                128,
                128,
            ),
            Some((511, 255))
        );
    }

    #[test]
    fn fit_rect_view_zooms_to_small_far_corner_block_and_respects_chroma_subsampling() {
        let info = info_420(512, 256);
        let stage = PictureBox::clamped(800, 480);
        // 8x8 luma block in bottom-right corner (496, 240).
        let (factor, origin) = fit_rect_view(
            info,
            PictureSurface::Rgb,
            SampleRect {
                x: 496,
                y: 240,
                width: 8,
                height: 8,
            },
            stage,
        )
        .unwrap_or_else(|| unreachable!("valid luma fit"));
        assert_eq!(factor, 16);
        let (ox, oy) = origin.unwrap_or_else(|| unreachable!("expected origin"));
        // 800/16 = 50 visible luma samples wide, 480/16 = 30 visible samples tall.
        assert!(ox <= 496 && ox + 50 >= 504, "ox={ox}");
        assert!(oy <= 240 && oy + 30 >= 248, "oy={oy}");

        // On U chroma plane (4:2:0 -> 256x128), luma (496, 240, 8x8) maps to (248, 120, 4x4).
        let (chroma_factor, chroma_origin) = fit_rect_view(
            info,
            PictureSurface::U,
            SampleRect {
                x: 496,
                y: 240,
                width: 8,
                height: 8,
            },
            stage,
        )
        .unwrap_or_else(|| unreachable!("valid chroma fit"));
        assert_eq!(chroma_factor, 16);
        let (cx, cy) = chroma_origin.unwrap_or_else(|| unreachable!("expected chroma origin"));
        assert!(cx <= 248 && cx + 50 >= 252, "cx={cx}");
        assert!(cy <= 120 && cy + 30 >= 124, "cy={cy}");
    }

    #[test]
    fn zoom_anchor_preserves_discrete_sample_under_cursor() {
        let frame = (1024_u32, 512_u32);
        let stage = PictureBox::clamped(512, 256);
        let sample = position_in_view(PictureView::Fit, frame, 256, 128, 512, 256)
            .unwrap_or_else(|| unreachable!("sample under cursor"));
        assert_eq!(sample, (512, 256));

        for factor in [1_u8, 2, 4, 8] {
            let fraction = zoom_anchor_fraction(stage, factor, frame, 256, 128, 512, 256);
            let (ox, oy) = anchored_origin(frame, stage, factor, sample, fraction);
            let view = PictureView::Zoom {
                x: ox,
                y: oy,
                factor,
            };
            let after = position_in_view(view, frame, 256, 128, 512, 256);
            assert_eq!(
                after,
                Some(sample),
                "factor={factor} origin=({ox},{oy}) fraction={fraction:?}"
            );
        }
    }
}
