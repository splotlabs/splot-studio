// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The selected pixel, and the one of the main picture that it follows.

use studio_domain::blocks::{CcsoBranch, PredictionOperation, SampleOperation};
use studio_domain::job::ChromaLayout;
use studio_domain::preview::{SamplePlane, SampleRect};
use studio_domain::stages::{DecodeStage, STAGE_SIDE};

use super::super::{AnalyzeTask, InspectDetail};
use super::{Analysis, Document, Explanation, StageInput, Stages};
use crate::preview::{ShownPixel, plane_rect, subsampling};

/// What the panel took from the main picture, so only a change there moves it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Followed {
    pixel: Option<(SamplePlane, (u32, u32))>,
    grain: Option<bool>,
    /// The panel chose a pixel that the main picture does not mark yet.
    mark: bool,
}

const PLANES: [SamplePlane; 3] = [SamplePlane::Y, SamplePlane::U, SamplePlane::V];

pub(crate) const fn plane_index(plane: SamplePlane) -> i32 {
    match plane {
        SamplePlane::Y => 0,
        SamplePlane::U => 1,
        SamplePlane::V => 2,
    }
}

impl Stages {
    /// Luma samples for one sample of `plane`.
    fn scale(&self, plane: SamplePlane) -> (u32, u32) {
        // shortcut: 4:2:0 until a picture is on screen, when the file index
        // keeps the chroma layout.
        let chroma = self.info.map_or(ChromaLayout::Yuv420, |info| info.chroma);
        if plane == SamplePlane::Y {
            (1, 1)
        } else {
            subsampling(chroma)
        }
    }

    /// The sample of the plane at a coded luma position.
    fn at_luma(&self, (x, y): (u32, u32)) -> (u32, u32) {
        let (sx, sy) = self.scale(self.plane);
        (x / sx, y / sy)
    }

    fn set_plane(&mut self, plane: SamplePlane) {
        let (sx, sy) = self.scale(self.plane);
        let luma = (
            self.pixel.0.saturating_mul(sx),
            self.pixel.1.saturating_mul(sy),
        );
        self.plane = plane;
        self.pixel = self.at_luma(luma);
        self.region = None;
    }

    pub(super) fn settle_pixel(&mut self, block: Option<(u32, u32)>) {
        let rect = self.info.and_then(|info| plane_rect(info, self.plane));
        if !self.chosen {
            let centre = self
                .info
                .map(|info| (info.y.x + info.y.width / 2, info.y.y + info.y.height / 2));
            self.pixel = self.at_luma(block.or(centre).unwrap_or_default());
        }
        if let Some(r) = rect.filter(|r| r.width > 0 && r.height > 0) {
            self.pixel.0 = self.pixel.0.clamp(r.x, r.x + r.width - 1);
            self.pixel.1 = self.pixel.1.clamp(r.y, r.y + r.height - 1);
        }
    }

    fn mark(&mut self, pixel: (u32, u32)) {
        self.choose(pixel);
        self.mark_chosen();
    }

    /// The main picture marks the pixel of the panel too.
    pub(super) const fn mark_chosen(&mut self) {
        self.followed.mark = true;
    }

    /// The choices that need nothing else from the document.
    pub(super) fn set(&mut self, input: &StageInput) {
        match *input {
            StageInput::Plane(index) => {
                if let Some(&plane) = usize::try_from(index).ok().and_then(|i| PLANES.get(i))
                    && plane != self.plane
                {
                    self.replay = None;
                    self.set_plane(plane);
                }
            }
            StageInput::Pixel(ref x, ref y) => self.type_pixel(x, y),
            StageInput::Difference(on) => self.difference = on,
            StageInput::Calculation(open) => self.calculation = open,
            StageInput::Advanced(open) => self.advanced = open,
            StageInput::Choose(second, index) => {
                if let Ok(index) = usize::try_from(index)
                    && index < DecodeStage::ALL.len()
                {
                    self.compared[usize::from(second)] = index;
                }
            }
            StageInput::Mode(mode) => self.mode = mode.clamp(0, 2),
            StageInput::Zoom(zoom) => self.zoom = zoom.clamp(0, 3),
            StageInput::Gain(gain) => self.gain = gain.clamp(0, 2),
            StageInput::Grain(on) => self.include_grain = on,
            _ => {}
        }
    }

    fn type_pixel(&mut self, x: &str, y: &str) {
        let point = coordinates(x, y);
        let rect = self.info.and_then(|info| plane_rect(info, self.plane));
        match (point, rect) {
            (Some(point), None)
                if point.0.checked_add(STAGE_SIDE).is_some()
                    && point.1.checked_add(STAGE_SIDE).is_some() =>
            {
                self.mark(point);
            }
            (Some(point), Some(r)) if contains(r, point) => self.mark(point),
            (_, Some(r)) => {
                self.input_error = Some(format!(
                    "Enter X from {} to {} and Y from {} to {}.",
                    r.x,
                    r.x + r.width.saturating_sub(1),
                    r.y,
                    r.y + r.height.saturating_sub(1)
                ));
            }
            (_, None) => self.input_error = Some("Enter a column and a row.".into()),
        }
    }
}

impl Document {
    pub(super) fn pick_stage_pixel(&mut self, zoomed: bool, column: i32, row: i32) {
        let area = self
            .stage_area()
            .and_then(|area| area.stages.iter().find_map(|samples| samples.region));
        let Some(crop) = area.map(|area| self.stages.crop(area, self.stages.pixel, zoomed)) else {
            return;
        };
        if let (Ok(column), Ok(row)) = (u32::try_from(column), u32::try_from(row))
            && column < crop.width
            && row < crop.height
        {
            self.stages.mark((crop.x + column, crop.y + row));
        }
    }

    pub(super) fn choose_step(&mut self, row: impl Fn(i64) -> i64) {
        let (steps, selected) = self.stage_steps();
        let at = steps.iter().position(|step| step.stage == selected);
        let last = i64::try_from(steps.len()).unwrap_or(1) - 1;
        let to = row(i64::try_from(at.unwrap_or_default()).unwrap_or_default()).clamp(0, last);
        if let Some(step) = usize::try_from(to).ok().and_then(|to| steps.get(to)) {
            self.stages.replay = None;
            self.stages.step = Some(step.stage);
        }
    }

    pub(super) fn choose_stage_region(&mut self, bounds: &[String; 4]) {
        let Some(mut capture) = self.stage_selection() else {
            return;
        };
        let [x, y, width, height] = bounds;
        let typed =
            coordinates(x, y)
                .zip(coordinates(width, height))
                .map(|((x, y), (width, height))| SampleRect {
                    x,
                    y,
                    width,
                    height,
                });
        capture.region = typed.unwrap_or(SampleRect {
            width: 0,
            ..capture.region
        });
        if capture.tile_count().is_some() {
            self.stages.region = typed;
        } else {
            let r = capture.extent;
            self.stages.input_error = Some(format!(
                "Enter a region inside the plane: {} × {} pixels from ({}, {}).",
                r.width, r.height, r.x, r.y
            ));
        }
    }

    /// The pixel of this picture that input `index` of the calculation read.
    pub(crate) fn read_pixel(&self, index: usize) -> Option<(SamplePlane, (u32, u32))> {
        let Some(Explanation::Ready(evidence, _)) = &self.stages.explanation else {
            return None;
        };
        let (plane, pixel) = match evidence.operation.as_deref()? {
            // The other prediction reads an earlier picture.
            SampleOperation::Prediction(p)
                if !matches!(p.operation, PredictionOperation::Horizontal { .. }) =>
            {
                let read = p.operands.get(index)?;
                (self.stages.plane, (read.x, read.y))
            }
            SampleOperation::Ccso {
                branch: CcsoBranch::Applied(lookup),
                ..
            } => {
                let read = lookup.luma.get(index)?;
                (SamplePlane::Y, (read.x, read.y))
            }
            _ => return None,
        };
        // A read can be of the padding around the picture.
        let rect = self.stages.info.and_then(|info| plane_rect(info, plane));
        rect.is_none_or(|rect| contains(rect, pixel))
            .then_some((plane, pixel))
    }

    pub(super) fn follow_read(&mut self, index: i32) {
        if let Some((plane, pixel)) = usize::try_from(index)
            .ok()
            .and_then(|index| self.read_pixel(index))
        {
            self.stages.plane = plane;
            self.stages.mark(pixel);
        }
    }
}

impl Analysis {
    /// Takes the pixel that the user selected on the main picture, also while
    /// the panel is closed.
    pub(crate) fn follow_pixel(&mut self, shown: &ShownPixel) {
        let Some(at) = self.index_of(shown.document) else {
            return;
        };
        let stages = &mut self.documents[at].stages;
        let before = (
            stages.plane,
            stages.pixel,
            stages.include_grain,
            stages.info,
        );
        stages.info = Some(shown.info);
        if stages.followed.grain.replace(shown.grain) != Some(shown.grain) {
            stages.include_grain = shown.grain;
        }
        let pixel = shown.point.map(|point| (shown.plane, point));
        if let Some((plane, point)) = pixel
            && stages.followed.pixel != pixel
        {
            // RGB and Y are one surface here, so they keep the plane of the panel.
            let last = stages.followed.pixel.map_or(SamplePlane::Y, |last| last.0);
            if plane != SamplePlane::Y || last != plane {
                stages.plane = plane;
            }
            stages.followed.pixel = pixel;
            stages.followed.mark = false;
            let to = stages.at_luma(point);
            if to != stages.pixel || stages.plane != before.0 || !stages.chosen {
                stages.choose(to);
            }
        }
        if before
            != (
                stages.plane,
                stages.pixel,
                stages.include_grain,
                stages.info,
            )
        {
            self.dirty = true;
        }
    }

    pub(crate) fn shows_stages(&self) -> bool {
        self.workbench.task == AnalyzeTask::Inspect
            && self.workbench.inspect_detail == InspectDetail::Stages
            && self.shown().is_some_and(Document::stages_open)
    }

    /// The pixel that the main picture has to mark, when the panel is on
    /// screen and chose it.
    pub(crate) fn stage_mark(&self) -> Option<(SamplePlane, (u32, u32))> {
        let stages = &self.shown().filter(|_| self.shows_stages())?.stages;
        stages.followed.mark.then_some((stages.plane, stages.pixel))
    }

    pub(crate) fn stage_marked(&mut self) {
        if let Some(at) = self.open_index() {
            self.documents[at].stages.followed.mark = false;
        }
    }
}

const fn contains(r: SampleRect, (x, y): (u32, u32)) -> bool {
    x >= r.x && x - r.x < r.width && y >= r.y && y - r.y < r.height
}

fn coordinates(x: &str, y: &str) -> Option<(u32, u32)> {
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}
