// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! How the decoder made one pixel, step by step.
//!
//! The panel holds a pixel, a step and what the user opened. Each change of
//! them asks [`Document::stage_work`] what is still missing, so no input has
//! its own request.

mod operation;
mod pixel;
mod replay;
mod steps;
pub(crate) use operation::{Explanation, rows};
pub(crate) use pixel::plane_index;
pub(crate) use replay::Replay;
pub use replay::SavedOperation;
pub(crate) use steps::{Change, Step, after, before, samples};
use steps::{last_change, steps};

use std::collections::VecDeque;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::{BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockQuery};
use studio_domain::preview::{DocumentPictureInfo, SamplePlane, SampleRect};
use studio_domain::protocol::{BuildIdentity, Command};
use studio_domain::stages::{DecodeStage, MAX_STAGE_BYTES, StageRegion, StageScope};

use super::{Analysis, Asked, Document, Effect};

pub(crate) const TAB: i32 = 6;

/// The width and the height of an area that one decode reads. The decode of the
/// picture takes almost all the time, so the pixels around cost very little.
pub(crate) const AREA_SIDE: u32 = 512;

/// The width and the height of the part that a picture shows.
const VIEW_SIDE: u32 = 32;

/// Areas that stay in memory, about 10 MiB each, so a step back is immediate.
const AREAS: usize = 8;

const STOPPED: &str = "You stopped the decoder.";
const NO_CODEC: &str = "The engine did not report its codec revision. Reopen the file.";

/// Inputs for the Stages panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageInput {
    /// Show how the selected pixel of the main picture was decoded.
    ExplainSample,
    /// Choose Y, U or V. The place in the picture stays.
    Plane(i32),
    /// Choose the pixel at a column and a row of the plane.
    Pixel(String, String),
    /// Choose the pixel at a column and a row of a painted picture. The
    /// pictures of the comparison have their own zoom.
    Pick(bool, i32, i32),
    /// Choose a row of the inputs of the calculation.
    Row(i32),
    /// Move the selection of an input by a number of rows.
    MoveRow(i32),
    /// Choose the pixel that an input of the calculation names.
    Read(i32),
    /// Choose a row of the list of steps.
    Step(i32),
    /// Move the selection by a number of rows.
    MoveStep(i32),
    /// Show the change that the step made in place of its result.
    Difference(bool),
    /// Open or close the calculation of the step.
    Calculation(bool),
    /// Open or close the advanced tools.
    Advanced(bool),
    /// Choose step A or B of the comparison.
    Choose(bool, i32),
    /// Show both steps, the signed difference, or the absolute difference.
    Mode(i32),
    /// Set the magnification of the comparison.
    Zoom(i32),
    /// Amplify the picture of the comparison. The values do not change.
    Gain(i32),
    /// Include the film grain of the direct display output.
    Grain(bool),
    /// The column, row, width and height to export.
    Region([String; 4]),
    /// Export the full plane.
    WholePlane,
    /// Stop the decoder.
    Cancel,
    /// Ask again after a stop or a failure.
    Retry,
}

/// What the panel can ask the engine for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    /// Every step of one area.
    Area(BlockQuery),
    /// The codec revision, which an operation and an export name.
    Codec,
    /// The inputs of one step for one pixel.
    Operands(BlockQuery),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    id: u64,
    work: Work,
    /// The panel no longer needs the answer.
    left: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct Stages {
    pending: Option<Pending>,
    pub(crate) stopping: bool,
    /// The latest areas, the one on screen last.
    areas: VecDeque<BlockEvidence>,
    /// The area and the pixel of the values on screen.
    seen: Option<(BlockQuery, (u32, u32))>,
    /// An area that ended without values waits for the user.
    failed: Option<(BlockQuery, String)>,
    codec: Option<String>,
    pub(in crate::analysis) replay: Option<Replay>,
    /// The inputs of the operation that `explained` names.
    pub(crate) explanation: Option<Explanation>,
    explained: Option<BlockQuery>,
    pub(crate) input_error: Option<String>,
    pub(crate) plane: SamplePlane,
    /// In samples of the plane, as the decoder counts them.
    pub(crate) pixel: (u32, u32),
    /// The user chose the pixel. Otherwise it is the selected block or the
    /// centre of the picture.
    pub(crate) chosen: bool,
    step: Option<DecodeStage>,
    pub(crate) difference: bool,
    pub(crate) calculation: bool,
    pub(crate) advanced: bool,
    pub(crate) compared: [usize; 2],
    pub(crate) mode: i32,
    pub(crate) gain: i32,
    pub(crate) zoom: i32,
    pub(crate) include_grain: bool,
    /// The region to export, or the text of a region that is not valid. None
    /// follows the pixel.
    pub(crate) region: Option<Result<SampleRect, [String; 4]>>,
    /// The geometry of the picture on screen.
    pub(crate) info: Option<DocumentPictureInfo>,
    followed: pixel::Followed,
}

impl Default for Stages {
    fn default() -> Self {
        Self {
            pending: None,
            stopping: false,
            areas: VecDeque::new(),
            seen: None,
            failed: None,
            codec: None,
            replay: None,
            explanation: None,
            explained: None,
            input_error: None,
            plane: SamplePlane::Y,
            pixel: (0, 0),
            chosen: false,
            step: None,
            difference: false,
            calculation: false,
            advanced: false,
            compared: [0, 8],
            mode: 0,
            gain: 0,
            zoom: 0,
            include_grain: false,
            region: None,
            info: None,
            followed: pixel::Followed::default(),
        }
    }
}

impl Stages {
    /// Whether the user waits for the decoder.
    pub(crate) fn busy(&self) -> bool {
        self.pending
            .is_some_and(|pending| pending.work != Work::Codec)
    }

    /// Whether the selected step has a calculation for the pixel.
    pub(crate) const fn can_explain(&self) -> bool {
        self.explained.is_some()
    }

    fn held(&self, query: BlockQuery) -> Option<&BlockEvidence> {
        self.areas.iter().find(|area| area.query == query)
    }

    pub(super) fn accept(&mut self, id: u64, evidence: Box<BlockEvidence>) {
        let Some(pending) = self.pending.take_if(|pending| pending.id == id) else {
            return;
        };
        let stopped = std::mem::take(&mut self.stopping);
        match pending.work {
            // An area that the pixel left is still good for a step back.
            Work::Area(_) if evidence.coverage == BlockCoverage::Complete => {
                if self.areas.len() == AREAS {
                    self.areas.pop_front();
                }
                self.areas.push_back(*evidence);
            }
            Work::Area(query) if !pending.left => {
                self.failed = Some((query, unread(evidence.coverage).into()));
            }
            Work::Operands(query) if !pending.left => {
                self.accept_operands(query, evidence, stopped);
            }
            _ => {}
        }
    }

    pub(super) fn fail(&mut self, id: u64, code: Option<AnalysisFailure>, message: &str) {
        let Some(pending) = self.pending.take_if(|pending| pending.id == id) else {
            return;
        };
        self.stopping = false;
        let stopped = code == Some(AnalysisFailure::Cancelled);
        let message = if stopped { STOPPED } else { message };
        match pending.work {
            Work::Codec => self.codec = Some(String::new()),
            _ if pending.left => {}
            Work::Area(query) => {
                self.failed = Some((
                    query,
                    if stopped {
                        message.to_owned()
                    } else {
                        format!("Studio could not decode this area. {message}")
                    },
                ));
            }
            Work::Operands(_) => self.explanation = Some(Explanation::Failed(message.to_owned())),
        }
    }

    /// Forgets the operation to open again, because the user chose another.
    fn choose(&mut self, pixel: (u32, u32)) {
        self.replay = None;
        self.pixel = pixel;
        self.chosen = true;
    }

    /// The part of the area around `pixel` that a picture shows. It is a cell of
    /// a fixed grid, so a click in it does not move the picture. A cell at the
    /// edge moves inwards to keep its size.
    pub(crate) fn crop(&self, area: SampleRect, pixel: (u32, u32), zoomed: bool) -> SampleRect {
        let side = VIEW_SIDE >> if zoomed { self.zoom } else { 0 };
        let shown = |at: u32, first: u32, count: u32| {
            let cell = count.min(VIEW_SIDE);
            let start = (at - at % VIEW_SIDE).clamp(first, first + count - cell);
            let shown = cell.min(side);
            let last = start + cell - shown;
            (at.saturating_sub(shown / 2).clamp(start, last), shown)
        };
        let (x, width) = shown(pixel.0, area.x, area.width);
        let (y, height) = shown(pixel.1, area.y, area.height);
        SampleRect {
            x,
            y,
            width,
            height,
        }
    }
}

/// Why an area has no values.
const fn unread(coverage: BlockCoverage) -> &'static str {
    match coverage {
        BlockCoverage::Cancelled => STOPPED,
        BlockCoverage::Truncated => "This area needs more memory than Studio allows.",
        BlockCoverage::FrameNotFound => "The selected element starts no picture.",
        BlockCoverage::DecodeFailed => "The decoder found an error before this picture.",
        BlockCoverage::AllocationFailed => "The decoder has too little memory for this area.",
        BlockCoverage::Unavailable | BlockCoverage::Complete => {
            "The decoder cannot show the steps of this picture."
        }
    }
}

impl Document {
    /// The request for every step of the area around the pixel.
    fn stage_query(&self) -> Option<BlockQuery> {
        let stages = &self.stages;
        let (x, y) = stages.pixel;
        let scope = StageScope {
            plane: stages.plane,
            include_grain: stages.include_grain,
            // Areas on a fixed grid, so the pixels near by need no new request.
            region: SampleRect {
                x: x - x % AREA_SIDE,
                y: y - y % AREA_SIDE,
                width: AREA_SIDE,
                height: AREA_SIDE,
            },
        };
        if !self.block_query_ready() || !scope.is_valid() {
            return None;
        }
        Some(BlockQuery {
            coded_offset: self.coded_offset()?,
            selection: self.layer_decode_selection(),
            kind: BlockEvidenceKind::Stages(scope),
            region: None,
            detail: None,
            max_events: 1,
            max_bytes: MAX_STAGE_BYTES,
        })
    }

    /// The area of the selected pixel, once it is read.
    pub(crate) fn stage_area(&self) -> Option<&BlockEvidence> {
        self.stages.held(self.stage_query()?)
    }

    /// The values on screen: their area, their pixel, and whether they are
    /// the values of the selected pixel.
    pub(crate) fn stage_values(&self) -> Option<(&BlockEvidence, (u32, u32), bool)> {
        let (query, pixel) = self.stages.seen?;
        let current = pixel == self.stages.pixel && Some(query) == self.stage_query();
        Some((self.stages.held(query)?, pixel, current))
    }

    pub(crate) fn stage_failure(&self) -> Option<&str> {
        let (query, message) = self.stages.failed.as_ref()?;
        (Some(*query) == self.stage_query()).then_some(message)
    }

    /// The steps of the pixel on screen and the selected one.
    pub(crate) fn stage_steps(&self) -> (Vec<Step>, DecodeStage) {
        let stages = &self.stages;
        let values = self.stage_values();
        let steps = steps(
            values.map(|(area, pixel, _)| (area, pixel)),
            stages.include_grain,
        );
        let chosen = stages
            .step
            .filter(|stage| steps.iter().any(|step| step.stage == *stage));
        let selected = chosen.unwrap_or_else(|| last_change(&steps));
        (steps, selected)
    }

    fn stages_open(&self) -> bool {
        self.evidence.tab == TAB && !self.layers.shown && !self.source_changed()
    }

    /// The identity of the captured area at one step, for the engine.
    pub(crate) fn stage_region(&self, stage: DecodeStage) -> Option<StageRegion> {
        let area = self.stage_area()?;
        let samples = area.stages.iter().find(|samples| samples.stage == stage)?;
        Some(StageRegion {
            document: self.id(),
            digest: self.summary()?.digest.as_deref()?.clone(),
            codec_revision: self.stages.codec.clone().unwrap_or_default(),
            frame: area.frame?,
            selection: area.query.selection,
            plane: self.stages.plane,
            stage,
            include_grain: self.stages.include_grain,
            bit_depth: samples.bit_depth,
            extent: samples.plane_extent?,
            region: samples.region?,
        })
    }

    /// The region on screen or the typed region of the selected step.
    pub(crate) fn stage_selection(&self) -> Option<StageRegion> {
        let stages = &self.stages;
        let mut capture = self.stage_region(self.stage_steps().1)?;
        capture.region = stages
            .region
            .as_ref()
            .and_then(|region| region.as_ref().ok().copied())
            .unwrap_or_else(|| stages.crop(capture.region, stages.pixel, false));
        Some(capture)
    }

    /// The selected step for an export, when nothing is in its way.
    #[must_use]
    pub fn stage_export(&self) -> Option<StageRegion> {
        let capture = self.stage_selection()?;
        (self.stages_open()
            && !self.stages.busy()
            && !matches!(self.stages.region, Some(Err(_)))
            && self.summary()?.fingerprint.len == capture.digest.bytes
            && !capture.codec_revision.is_empty()
            && capture.is_valid())
        .then_some(capture)
    }

    /// What the panel needs next from the engine.
    fn stage_work(&self) -> Option<Work> {
        let stages = &self.stages;
        let query = self.stage_query()?;
        if stages.held(query).is_none() {
            return self.stage_failure().is_none().then_some(Work::Area(query));
        }
        let operands = stages
            .explained
            .filter(|_| stages.calculation)
            .filter(|_| matches!(stages.explanation, None | Some(Explanation::Loading)));
        if stages.codec.is_none() && (operands.is_some() || stages.advanced) {
            return Some(Work::Codec);
        }
        operands.map(Work::Operands)
    }

    /// Brings the pixel, the values on screen and the operation in line with
    /// the choices of the user.
    fn settle_stages(&mut self, block: Option<(u32, u32)>) {
        self.stages.settle_pixel(block);
        let query = self.stage_query();
        let stages = &mut self.stages;
        if let Some(query) = query
            && let Some(at) = stages.areas.iter().position(|area| area.query == query)
        {
            if stages.seen.is_none_or(|(seen, _)| seen != query) {
                stages.region = None;
            }
            stages.seen = Some((query, stages.pixel));
            let area = stages.areas.remove(at);
            stages.areas.extend(area);
            stages.replay.take_if(|replay| replay.saved.is_none());
        }
        let operation = self.operation_query();
        let stages = &mut self.stages;
        if stages.explained != operation {
            stages.explained = operation;
            stages.explanation = None;
        }
        if stages.calculation
            && operation.is_some()
            && stages.explanation.is_none()
            && stages.codec.as_deref() == Some("")
        {
            stages.explanation = Some(Explanation::Failed(NO_CODEC.into()));
        }
    }
}

impl Analysis {
    /// The origin of the selected block, in coded luma samples.
    fn stage_block_origin(&self, doc: &Document) -> Option<(u32, u32)> {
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
        let doc = &mut self.documents[at];
        if doc.evidence.tab != TAB || doc.layers.shown {
            return;
        }
        doc.stages.input_error = None;
        match input {
            // The session has the pixel of the main picture.
            StageInput::ExplainSample => {}
            StageInput::Cancel => self.stop_stages(at, out),
            StageInput::Retry => {
                doc.stages.failed = None;
                doc.stages.explanation = None;
                doc.stages.codec.take_if(|codec| codec.is_empty());
            }
            StageInput::Step(row) => doc.choose_step(|_| i64::from(row)),
            StageInput::MoveStep(by) => doc.choose_step(|row| row + i64::from(by)),
            StageInput::Pick(zoomed, column, row) => doc.pick_stage_pixel(zoomed, column, row),
            StageInput::Read(index) => doc.follow_read(index),
            StageInput::Row(row) => doc.stages.choose_row(|_| i64::from(row)),
            StageInput::MoveRow(by) => doc.stages.choose_row(|row| row + i64::from(by)),
            StageInput::Region(bounds) => doc.choose_stage_region(bounds),
            StageInput::WholePlane => {
                let extent = doc.stage_selection().map(|capture| capture.extent);
                doc.stages.region = extent.map(Ok);
            }
            input => doc.stages.set(&input),
        }
    }

    /// Asks for what the panel shows and does not have. One request runs at a
    /// time, so a fast series of clicks reads only the last pixel.
    pub(super) fn load_stages(&mut self, at: usize, out: &mut Vec<Effect>) {
        let block = self.stage_block_origin(&self.documents[at]);
        let doc = &mut self.documents[at];
        if doc.locating.is_some() || !doc.block_query_ready() {
            return;
        }
        doc.settle_stages(block);
        if let Some(sum) = doc.captured_sum() {
            doc.stages.explanation = Some(doc.stages.verified_operation(sum));
        }
        let work = doc.stage_work();
        if let Some(pending) = doc.stages.pending {
            if work != Some(pending.work) && pending.work != Work::Codec {
                self.leave_stage_request(at, out);
            }
            return;
        }
        let document = doc.id();
        let id = match work {
            None => return,
            Some(Work::Codec) => {
                self.send(document, Asked::StageIdentity, out, |_| Command::Hello {
                    client: BuildIdentity {
                        name: crate::APP_NAME.into(),
                        version: env!("CARGO_PKG_VERSION").into(),
                    },
                })
            }
            Some(Work::Area(query)) => {
                doc.stages.failed = None;
                self.send(document, Asked::Blocks(query), out, |document| {
                    Command::AnalysisBlocks { document, query }
                })
            }
            Some(Work::Operands(query)) => {
                let Some(request) = doc.operation_request() else {
                    return;
                };
                doc.stages.explanation = Some(Explanation::Loading);
                self.send(document, Asked::Blocks(query), out, |_| {
                    Command::AnalysisStage {
                        request: Box::new(request),
                    }
                })
            }
        };
        self.documents[at].stages.pending = work.map(|work| Pending {
            id,
            work,
            left: false,
        });
    }

    /// The engine named its codec, or it could not.
    pub(super) fn stage_identity(&mut self, at: usize, id: u64, codec: Option<String>) {
        let stages = &mut self.documents[at].stages;
        if stages.pending.take_if(|pending| pending.id == id).is_some() {
            stages.codec = Some(codec.unwrap_or_default());
        }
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
        let stages = &mut self.documents[at].stages;
        stages.replay = None;
        if stages.busy() && !stages.stopping {
            stages.stopping = true;
            self.cancel_stage_request(at, out);
        }
    }

    /// The coded frame changes, so the operation to open is of another frame.
    pub(super) fn leave_stages(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.documents[at].stages.replay = None;
        self.leave_stage_request(at, out);
    }

    /// The engine drops a request that the panel no longer needs. Its answer
    /// still comes, and the next request waits for it.
    fn leave_stage_request(&mut self, at: usize, out: &mut Vec<Effect>) {
        if !self.documents[at].stages.stopping {
            self.cancel_stage_request(at, out);
        }
        if let Some(pending) = &mut self.documents[at].stages.pending {
            pending.left = true;
        }
    }

    fn cancel_stage_request(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        if let Some(pending) = doc.stages.pending
            && !pending.left
            && pending.work != Work::Codec
        {
            self.send(doc.id(), Asked::Cancel, out, |document| {
                Command::AnalysisCancelBlocks {
                    document,
                    blocks: pending.id,
                }
            });
        }
    }

    /// The panel closes. Its choices and the areas that it read stay.
    pub(super) fn cancel_stages(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.stop_stages(at, out);
        let stages = &mut self.documents[at].stages;
        stages.stopping = false;
        stages.explanation = None;
        if let Some(pending) = stages.pending.take() {
            self.stop_request(pending.id);
        }
    }
}
