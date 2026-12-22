// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Stage replay and local numerical inspection.

mod browser;
mod navigation;
mod operation;
mod replay;
pub(crate) use operation::Explanation;
pub(crate) use replay::Replay;
pub use replay::SavedOperation;

use studio_domain::blocks::{BlockEvidence, BlockEvidenceKind, BlockQuery};
use studio_domain::preview::{SamplePlane, SampleRect};
use studio_domain::protocol::Command;
use studio_domain::stages::{MAX_STAGE_BYTES, STAGE_SIDE, StageScope};
use studio_domain::{analysis::AnalysisFailure, blocks::BlockCoverage};

use super::{Analysis, Asked, Document, Effect};

pub(crate) const TAB: i32 = 6;

/// Inputs for the decoder stage inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageInput {
    /// Supply the plane and absolute origin for one bounded capture.
    Capture(i32, String, String, bool),
    /// Browse the full plane or a native rectangle (column, row, width, height).
    Browse([String; 4]),
    /// Inspect the selected sample or return to the stage images.
    Explain,
    /// Start from the verified native preview selection.
    ExplainSample,
    /// Follow a captured read or request a related stage.
    Follow(i32),
    /// Visit the next or previous operation.
    Step(bool),
    /// Choose a row of the captured inverse transform.
    DctRow(i32),
    /// Use the selected block's visible origin in luma coordinates.
    UseBlock,
    /// Change the plane for the next capture.
    Plane(i32),
    /// Set display amplification without altering the sample values.
    Gain(i32),
    /// Include grain on the selected frame's direct display output.
    Grain(bool),
    /// Stop the current replay.
    Cancel,
    /// Select stage A or B.
    Choose(bool, i32),
    /// Show both stages, the signed difference, or the absolute difference.
    Mode(i32),
    /// Set the linked magnification.
    Zoom(i32),
    /// Move both views by the specified number of samples.
    Pan(i32, i32),
    /// Read both operands and their difference at one absolute coordinate.
    Sample(String, String),
    /// Read from a point on one painted stage image.
    Pick(bool, i32, i32, i32, i32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Stages {
    pub(super) pending: Option<u64>,
    pub(crate) stopping: bool,
    pub(crate) browser: Option<Box<browser::Browser>>,
    pub(crate) trail: navigation::Trail,
    pub(in crate::analysis) replay: Option<Replay>,
    pub(crate) explanation: Option<Explanation>,
    pub(crate) evidence: Option<Box<BlockEvidence>>,
    pub(crate) input_error: Option<&'static str>,
    pub(crate) failure: Option<String>,
    pub(crate) selections: [usize; 2],
    pub(crate) mode: i32,
    pub(crate) gain: i32,
    pub(crate) zoom: i32,
    pub(crate) pan: (u32, u32),
    pub(crate) sample: Option<(u32, u32)>,
    pub(crate) origin: (u32, u32),
    pub(crate) plane: i32,
    pub(crate) include_grain: bool,
}

impl Default for Stages {
    fn default() -> Self {
        Self {
            pending: None,
            stopping: false,
            browser: None,
            explanation: None,
            trail: navigation::Trail::default(),
            replay: None,
            evidence: None,
            input_error: None,
            failure: None,
            selections: [0, 8],
            mode: 0,
            gain: 0,
            zoom: 0,
            pan: (0, 0),
            sample: None,
            origin: (0, 0),
            plane: 0,
            include_grain: false,
        }
    }
}

impl Stages {
    /// The choices of the user, without anything that was read.
    pub(super) fn settings(&self) -> Self {
        Self {
            selections: self.selections,
            mode: self.mode,
            gain: self.gain,
            zoom: self.zoom,
            pan: self.pan,
            sample: self.sample,
            origin: self.origin,
            plane: self.plane,
            include_grain: self.include_grain,
            ..Self::default()
        }
    }

    pub(crate) const fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn accept(&mut self, id: u64, evidence: Box<BlockEvidence>) {
        if self.pending != Some(id) {
            return;
        }
        self.pending = None;
        let selected = self.selected();
        let stopped = std::mem::take(&mut self.stopping);
        if matches!(evidence.query.kind, BlockEvidenceKind::Explain(..)) {
            self.accept_operation(evidence, stopped);
        } else if stopped || evidence.coverage == BlockCoverage::Cancelled {
            self.stopped();
        } else if let Some(browser) = &mut self.browser {
            if let Err(error) = browser.accept(*evidence, selected) {
                self.failure = Some(format!("{error} Select Change Region to try again."));
            }
        } else {
            self.evidence = Some(evidence);
        }
    }

    fn stopped(&mut self) {
        self.pending = None;
        self.stopping = false;
        self.replay = None;
        self.failure = Some(if let Some(browser) = &mut self.browser {
            browser.cancel();
            "Stage inspection stopped. Select Change Region to start again.".into()
        } else {
            "Stage inspection stopped.".into()
        });
    }

    pub(super) fn fail(&mut self, id: u64, code: Option<AnalysisFailure>, message: &str) {
        if self.pending == Some(id) {
            self.replay = None;
            if matches!(self.explanation, Some(Explanation::Loading)) {
                self.pending = None;
                self.stopping = false;
                self.explanation = Some(Explanation::Failed(message.to_owned()));
                return;
            }
            self.stopped();
            if code != Some(AnalysisFailure::Cancelled) {
                self.failure = Some(format!(
                    "Studio could not inspect the decoder stages. {message}"
                ));
            }
        }
    }

    pub(crate) const fn extent(&self) -> u32 {
        STAGE_SIDE >> self.zoom
    }

    pub(crate) fn stage(&self, right: bool) -> Option<&studio_domain::stages::StageSamples> {
        let kind = studio_domain::stages::DecodeStage::ALL[self.selections[usize::from(right)]];
        self.evidence
            .as_ref()?
            .stages
            .iter()
            .find(|stage| stage.stage == kind)
    }

    pub(crate) fn crop(&self, r: SampleRect) -> SampleRect {
        if self.browser.is_some() {
            return r;
        }
        let width = r.width.min(self.extent());
        let height = r.height.min(self.extent());
        SampleRect {
            x: r.x + self.pan.0.min(r.width - width),
            y: r.y + self.pan.1.min(r.height - height),
            width,
            height,
        }
    }

    fn navigate(&mut self, input: StageInput) {
        match input {
            StageInput::Choose(right, index) => {
                if let Ok(index) = usize::try_from(index)
                    && index < studio_domain::stages::DecodeStage::ALL.len()
                {
                    self.selections[usize::from(right)] = index;
                }
            }
            StageInput::Gain(gain) => self.gain = gain.clamp(0, 2),
            StageInput::Mode(mode) => self.mode = mode.clamp(0, 2),
            StageInput::Zoom(zoom) => {
                self.zoom = zoom.clamp(0, 3);
                if let Some(browser) = &mut self.browser {
                    browser.zoom(self.zoom, self.sample);
                }
            }
            StageInput::Pan(x, y) => {
                if let Some(browser) = &mut self.browser {
                    browser.pan(x, y);
                    if self.sample.is_none_or(|point| !browser.contains(point)) {
                        self.sample = Some((browser.window.x, browser.window.y));
                    }
                } else {
                    let (w, h) = self.pan_limit();
                    self.pan = (
                        self.pan.0.saturating_add_signed(x).min(w),
                        self.pan.1.saturating_add_signed(y).min(h),
                    );
                }
            }
            StageInput::Sample(x, y) => {
                self.sample = coords(&x, &y);
                if let Some(browser) = &mut self.browser
                    && self
                        .sample
                        .is_none_or(|point| !browser.reveal(point, self.zoom))
                {
                    self.sample = None;
                }
            }
            StageInput::Pick(right, x, y, width, height) => {
                let r = self.browser.as_ref().map(|b| b.window).or_else(|| {
                    self.stage(right)
                        .and_then(|stage| stage.region)
                        .map(|r| self.crop(r))
                });
                if let Some(r) = r
                    && let Some((col, row)) =
                        project(x, width, r.width).zip(project(y, height, r.height))
                {
                    self.sample = Some((r.x + col, r.y + row));
                }
            }
            _ => {}
        }
    }

    fn pan_limit(&self) -> (u32, u32) {
        [self.stage(false), self.stage(true)]
            .into_iter()
            .flatten()
            .filter_map(|stage| stage.region)
            .fold((0, 0), |(w, h), r| {
                (
                    w.max(r.width.saturating_sub(self.extent())),
                    h.max(r.height.saturating_sub(self.extent())),
                )
            })
    }
}

impl Analysis {
    pub(crate) fn stage_block_origin(&self, doc: &Document) -> Option<(u32, u32)> {
        let overlay = self.overlay();
        let selected = overlay.selected?;
        if overlay.picture?.document != doc.id()
            || selected.frame.coded_offset != doc.coded_offset()?
            || selected.policy != doc.layer_decode_selection()
        {
            return None;
        }
        let r = overlay.selected_record()?.visible?;
        Some((r.x, r.y))
    }

    pub(super) fn stage_input(&mut self, at: usize, input: StageInput, out: &mut Vec<Effect>) {
        if self.documents[at].evidence.tab != TAB || self.documents[at].layers.shown {
            return;
        }
        self.documents[at].stages.input_error = None;
        match input {
            StageInput::Capture(plane, x, y, grain) => {
                self.capture_stages(at, plane, &x, &y, grain, out);
            }
            StageInput::Browse(bounds) => self.browse(at, &bounds, out),
            StageInput::Explain => {
                if !self.documents[at].stages.busy() {
                    self.documents[at].stages.trail = navigation::Trail::default();
                    self.documents[at].stages.replay = None;
                    self.explain(at, out);
                }
            }
            StageInput::Follow(_) | StageInput::Step(_) => self.navigate_operation(at, &input, out),
            StageInput::DctRow(index) => {
                if let Some(Explanation::Ready(evidence, row)) =
                    &mut self.documents[at].stages.explanation
                    && let Some(studio_domain::blocks::SampleOperation::Dct(d)) =
                        evidence.operation.as_deref()
                    && let Ok(i) = usize::try_from(index)
                    && i < d.vertical.len()
                {
                    *row = i;
                }
            }
            StageInput::Cancel => self.stop_stages(at, out),
            StageInput::UseBlock => {
                if let Some(origin) = self.stage_block_origin(&self.documents[at]) {
                    self.stage_policy(at, 0, self.documents[at].stages.include_grain, out);
                    self.documents[at].stages.origin = origin;
                }
            }
            StageInput::Plane(plane) => {
                let grain = self.documents[at].stages.include_grain;
                self.stage_policy(at, plane.clamp(0, 2), grain, out);
            }
            StageInput::Grain(grain) => {
                let plane = self.documents[at].stages.plane;
                self.stage_policy(at, plane, grain, out);
            }
            input => {
                let stages = &mut self.documents[at].stages;
                let previous = (stages.sample, stages.selections);
                stages.navigate(input);
                let changed = (stages.sample, stages.selections) != previous;
                if changed {
                    stages.trail = navigation::Trail::default();
                    stages.replay = None;
                }
                if changed && stages.explanation.take() == Some(Explanation::Loading) {
                    self.retire_stage_request(at, out);
                }
                self.next_stage_tile(at, out);
            }
        }
    }

    fn stage_policy(&mut self, at: usize, plane: i32, include_grain: bool, out: &mut Vec<Effect>) {
        let stages = &self.documents[at].stages;
        if plane != stages.plane || include_grain != stages.include_grain {
            let origin = stages.origin;
            self.cancel_stages(at, out);
            self.documents[at].stages = Stages {
                origin,
                plane,
                include_grain,
                ..Stages::default()
            };
        }
    }

    fn capture_stages(
        &mut self,
        at: usize,
        plane: i32,
        x: &str,
        y: &str,
        include_grain: bool,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        if !doc.block_query_ready() || doc.stages.busy() {
            return;
        }
        let Some((x, y)) = coords(x, y) else {
            doc.stages.input_error = Some("Enter a nonnegative column and row.");
            return;
        };
        let sample_plane = match plane {
            0 => SamplePlane::Y,
            1 => SamplePlane::U,
            2 => SamplePlane::V,
            _ => return,
        };
        let Some(coded_offset) = doc.coded_offset() else {
            return;
        };
        let scope = StageScope {
            plane: sample_plane,
            include_grain,
            region: SampleRect {
                x,
                y,
                width: STAGE_SIDE,
                height: STAGE_SIDE,
            },
        };
        if !scope.is_valid() {
            doc.stages.input_error = Some("The region exceeds the coordinate limit.");
            return;
        }
        let query = BlockQuery {
            coded_offset,
            selection: doc.layer_decode_selection(),
            kind: BlockEvidenceKind::Stages(scope),
            region: None,
            detail: None,
            max_events: 1,
            max_bytes: MAX_STAGE_BYTES,
        };
        let document = doc.id;
        let request = self.send(document, Asked::Blocks(query), out, |document| {
            Command::AnalysisBlocks { document, query }
        });
        let settings = self.documents[at].stages.settings();
        let columns = x..x.saturating_add(STAGE_SIDE);
        let rows = y..y.saturating_add(STAGE_SIDE);
        self.documents[at].stages = Stages {
            pending: Some(request),
            origin: (x, y),
            sample: settings
                .sample
                .filter(|(x, y)| columns.contains(x) && rows.contains(y))
                .or(Some((x, y))),
            plane,
            include_grain,
            ..settings
        };
    }

    /// Captures at the selected block, or at the chosen origin, once.
    pub(super) fn load_stages(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let stages = &doc.stages;
        if stages.evidence.is_some()
            || stages.failure.is_some()
            || stages.input_error.is_some()
            || stages.explanation.is_some()
            || stages.replay.is_some()
            || doc.locating.is_some()
        {
            return;
        }
        let (plane, grain) = (stages.plane, stages.include_grain);
        // The block origin is in luma coordinates.
        let (x, y) = self
            .stage_block_origin(doc)
            .filter(|_| plane == 0 && stages.origin == (0, 0))
            .unwrap_or(stages.origin);
        self.capture_stages(at, plane, &x.to_string(), &y.to_string(), grain, out);
    }

    fn stop_stages(&mut self, at: usize, out: &mut Vec<Effect>) {
        if let Some(id) = self.documents[at].locating
            && matches!(
                self.pending.get(&id),
                Some((
                    _,
                    Asked::Locate {
                        purpose: super::Purpose::Operation,
                        ..
                    }
                ))
            )
        {
            self.documents[at].locating = None;
            self.stop_request(id);
        }
        let doc = &mut self.documents[at];
        doc.stages.replay = None;
        if let Some(blocks) = doc.stages.pending
            && !doc.stages.stopping
        {
            if matches!(self.pending.get(&blocks), Some((_, Asked::StageIdentity))) {
                doc.stages.stopped();
                self.stop_request(blocks);
                return;
            }
            doc.stages.stopping = true;
            let document = doc.id;
            self.send(document, Asked::Cancel, out, |document| {
                Command::AnalysisCancelBlocks { document, blocks }
            });
        }
    }

    fn retire_stage_request(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.stop_stages(at, out);
        let stages = &mut self.documents[at].stages;
        stages.stopping = false;
        if let Some(id) = stages.pending.take() {
            self.stop_request(id);
        }
    }

    pub(super) fn cancel_stages(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.retire_stage_request(at, out);
        self.documents[at].stages = Stages::default();
    }
}

fn coords(x: &str, y: &str) -> Option<(u32, u32)> {
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}

fn project(point: i32, pixels: i32, samples: u32) -> Option<u32> {
    if !(0..pixels).contains(&point) {
        return None;
    }
    u32::try_from(i64::from(point) * i64::from(samples) / i64::from(pixels)).ok()
}
