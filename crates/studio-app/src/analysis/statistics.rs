// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One statistics range and one verified page per timeline generation.

use std::fmt::Write;
use std::num::NonZeroU64;
use std::sync::Arc;

use studio_domain::analysis::{Element, LocateTarget, MAX_PAGE_ELEMENTS, Row};
use studio_domain::blocks::BlockTree;
use studio_domain::job::WirePath;
use studio_domain::preview::SamplePlane;
use studio_domain::protocol::{Command, Event};
use studio_domain::statistics::{
    BlockFilter, BlockHit, CapturePolicy, HIT_PAGE_SIZE, HitPage, Statistics, StatisticsKey,
    StatisticsQuery, Tool,
};
use studio_domain::timeline::{TimelineTarget, TimelineView};

use super::block_overlay::{self, Key, Mode};
use super::{Analysis, AnalyzeTask, Asked, Effect, Input, InspectDetail, Purpose};
use crate::present::count;

/// The coded frames that the next capture reads.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum FrameRange {
    /// Each frame of the stream.
    #[default]
    All,
    /// The selected frame and each frame after it.
    FromSelected,
    /// Only the selected frame.
    Selected,
}

/// Actions on the coding statistics of the shown timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatisticsInput {
    /// Change the tool, the block costs and the frames, and read them.
    Configure(Option<Tool>, bool, FrameRange),
    /// Capture one range of coding decisions.
    Read(CapturePolicy, BlockFilter),
    /// Read the frames that a stopped or failed capture left out.
    Continue,
    /// Stop the active capture.
    Cancel,
    /// Select a zero-based retained match.
    Select(u64),
    /// The list of matches shows these rows.
    View {
        /// The first row in view.
        first: u64,
        /// The rows in view.
        rows: u32,
    },
    /// Show the exact coded frame of the selected match.
    Timeline,
    /// Select the decoded block in the picture or symbol inspector.
    Inspect(InspectDetail),
}

/// What a capture reads. Another job of the same query has the same results.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Query {
    scan: u64,
    policy: CapturePolicy,
    filter: Option<BlockFilter>,
}

/// What a document does with its query when it is shown again, because the
/// memory budget of all documents had no room for its results.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Resume {
    #[default]
    No,
    /// The capture was stopped. Read the rest.
    Continue,
    /// The results were freed. Read them again.
    Again,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum History {
    Query {
        query: Query,
        selected: u64,
        playback: bool,
    },
    Buffer {
        pass: u64,
        selected: u32,
        playback: bool,
    },
    Syntax(u64),
    Timeline,
    Inspect(InspectDetail),
}

/// Keep the query outside history until a selection commits. A replacement
/// input can cancel the destination while Back still needs the origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Jump {
    pub(super) origin: super::document::Place,
    pub(super) destination: Option<History>,
    pub(super) deferred_output: Option<u64>,
}

/// The matches near the rows in view. They stay until the next ones arrive.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct List {
    first: u64,
    rows: u32,
    pub(crate) page: Option<Box<HitPage>>,
    /// The request that reads them, with its first match and its size.
    reading: Option<(u64, u64, u32)>,
}

impl List {
    /// The page that starts at `first`, when the list has all its matches.
    fn page_at(&self, first: u64) -> Option<Box<HitPage>> {
        let page = self.page.as_deref()?;
        let from = usize::try_from(first.checked_sub(page.first)?).ok()?;
        let count = (page.counts.retained - first).min(HIT_PAGE_SIZE.into());
        let to = from.checked_add(usize::try_from(count).ok()?)?;
        Some(Box::new(HitPage {
            first,
            hits: page.hits.get(from..to)?.to_vec(),
            ..page.clone()
        }))
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) visible: bool,
    pub(super) jump: Option<Box<Jump>>,
    pub(crate) draft: Option<(Option<Tool>, bool)>,
    pub(crate) frames: FrameRange,
    pub(crate) coded: u64,
    pub(crate) key: Option<StatisticsKey>,
    pub(crate) report: Option<Arc<Statistics>>,
    /// The page with the selected match. A saved file has it.
    pub(crate) page: Option<Box<HitPage>>,
    pub(crate) list: List,
    pub(crate) selected: u64,
    pub(crate) notice: String,
    pub(crate) pending: Option<u64>,
    pub(crate) stopping: bool,
    /// The last capture, which can still run.
    pub(crate) capture: Option<u64>,
    /// Counted and selected frames of the running capture.
    pub(crate) progress: (u64, u64),
    /// The capture of the report.
    pub(crate) job: Option<u64>,
    pub(super) resume: Resume,
}

/// The result on screen, for a JSON file.
#[derive(Debug, Clone)]
pub struct CodingReport {
    report: Arc<Statistics>,
    page: Option<Box<HitPage>>,
    selected: u64,
}

impl CodingReport {
    /// The report with its coverage and the shown page of matches.
    ///
    /// # Errors
    /// Returns an error when a value has no JSON form.
    pub fn json(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(&self.report.export(self.page.as_deref(), self.selected))
    }
}

impl super::Document {
    /// Counted and selected frames of the last capture.
    #[must_use]
    pub fn coding_progress(&self) -> (u64, u64) {
        self.timeline().statistics.progress
    }

    /// The coding statistics that the user can save.
    #[must_use]
    pub fn coding_report(&self) -> Option<CodingReport> {
        let view = &self.timeline().statistics;
        Some(CodingReport {
            report: view.report.clone().filter(|_| view.pending.is_none())?,
            page: view.page.clone(),
            selected: view.selected,
        })
    }
}

impl View {
    pub(super) fn retire_destination(&mut self) {
        if let Some(jump) = &mut self.jump {
            jump.destination = None;
            jump.deferred_output = None;
        }
    }

    pub(crate) fn hit(&self) -> Option<BlockHit> {
        let page = self.page.as_ref()?;
        page.hits
            .get(usize::try_from(self.selected.checked_sub(page.first)?).ok()?)
            .copied()
    }

    pub(crate) fn running(&self) -> bool {
        self.pending.is_some() && self.capture == self.pending
    }

    /// The read part of the capture, from 0 to 1.
    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn fraction(&self) -> f32 {
        let (read, all) = self.progress;
        read as f32 / all.max(1) as f32
    }

    pub(super) fn query(&self) -> Option<Query> {
        self.key.as_ref().map(|key| Query {
            scan: key.scan,
            policy: key.policy,
            filter: key.filter,
        })
    }

    pub(super) fn fail(&mut self, request: u64, message: String) {
        // The next scroll reads the rows again.
        self.list.reading = self.list.reading.filter(|reading| reading.0 != request);
        if self.pending == Some(request) {
            let running = self.running();
            self.pending = None;
            self.stopping = false;
            self.resume = Resume::No;
            self.notice = message;
            if self.report.is_some() {
                let next = if running {
                    // The engine gave the results of the earlier frames to this
                    // capture. No later request can read them.
                    self.report = None;
                    self.page = None;
                    self.job = None;
                    "The earlier results are lost. Select Run Again to read them."
                } else {
                    "Select Retry to read the matches."
                };
                self.notice
                    .truncate(self.notice.trim_end_matches('.').len());
                let _ = write!(self.notice, ". {next}");
            }
        }
    }

    /// Frees the results, if there are any.
    pub(super) fn free(&mut self) {
        let Some(report) = self.report.take() else {
            return;
        };
        self.page = None;
        self.list.page = None;
        self.job = None;
        self.pending = None;
        if report.resumes_at().is_some() && self.resume == Resume::No {
            self.notice =
                "Studio freed these results to limit memory. Select Run Again to read them.".into();
        } else {
            self.notice.clear();
            self.resume = Resume::Again;
        }
    }
}

impl Analysis {
    /// Runs the shown query once. A stopped or failed query waits for the user.
    pub(super) fn load_statistics(&mut self, at: usize, out: &mut Vec<Effect>) {
        let view = &self.documents[at].timeline.statistics;
        if view.visible
            && view.pending.is_none()
            && let Some(key) = &view.key
        {
            let input = match (view.resume, key.filter) {
                (Resume::Again, Some(filter)) => Some(StatisticsInput::Read(key.policy, filter)),
                (Resume::Continue, _) => Some(StatisticsInput::Continue),
                _ => None,
            };
            if let Some(input) = input {
                return self.statistics_input(at, input, None, out);
            }
        }
        let Some(key) = view.key.as_ref().filter(|_| {
            view.visible
                && view.pending.is_none()
                && view.report.is_none()
                && view.notice.is_empty()
                && view.coded > 0
        }) else {
            return;
        };
        let (tool, costs) = view
            .draft
            .unwrap_or((key.filter.and_then(|filter| filter.tool), key.policy.costs));
        let selected = self.documents[at]
            .timeline
            .selection()
            .map(|selection| selection.coded_ordinal);
        let (first, frames) = match (view.frames, selected) {
            (FrameRange::All, _) => (0, None),
            (FrameRange::FromSelected, Some(first)) => (first, None),
            (FrameRange::Selected, Some(first)) => (first, Some(NonZeroU64::MIN)),
            (_, None) => {
                self.documents[at].timeline.statistics.notice =
                    "No frame is selected. Select one in Frames, then select Run Again.".into();
                return;
            }
        };
        let policy = CapturePolicy {
            first,
            frames,
            costs,
            ..key.policy
        };
        let filter = BlockFilter {
            tool,
            ..key.filter.unwrap_or_default()
        };
        self.statistics_input(at, StatisticsInput::Read(policy, filter), None, out);
    }

    pub(super) fn statistics_input(
        &mut self,
        at: usize,
        input: StatisticsInput,
        picture: Option<crate::preview::HistoryView>,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.statistics;
        match input {
            StatisticsInput::Cancel => self.stop_statistics(at, out),
            StatisticsInput::View { first, rows } => {
                (view.list.first, view.list.rows) = (first, rows.min(MAX_PAGE_ELEMENTS));
                self.read_hits(at, out);
            }
            _ if view.pending.is_some() => {}
            StatisticsInput::Configure(tool, costs, frames) => {
                view.draft = Some((tool, costs));
                view.frames = frames;
                view.report = None;
                view.page = None;
                view.resume = Resume::No;
                view.notice.clear();
            }
            StatisticsInput::Read(policy, filter) => {
                let before = view.query();
                let Some(key) = &mut view.key else { return };
                if policy.selected(view.coded).is_none() {
                    view.notice = "Choose a coded frame in this stream.".into();
                    return;
                }
                key.policy = policy;
                key.filter = Some(filter);
                let key = key.clone();
                let following = view.jump.is_some();
                let query = Box::new(StatisticsQuery {
                    key: key.clone(),
                    path: WirePath::from_path(doc.path()),
                });
                let document = doc.id;
                if following {
                    self.cancel_pending_selection(at);
                }
                let id = self.send(document, Asked::Statistics, out, |_| Command::Statistics {
                    query,
                    resume: None,
                });
                let view = &mut self.documents[at].timeline.statistics;
                *view = View {
                    visible: true,
                    frames: view.frames,
                    coded: view.coded,
                    list: List {
                        first: view.list.first,
                        rows: view.list.rows,
                        ..List::default()
                    },
                    selected: if view.query() == before {
                        view.selected
                    } else {
                        0
                    },
                    progress: (0, policy.selected(view.coded).unwrap_or_default()),
                    key: Some(key),
                    pending: Some(id),
                    capture: Some(id),
                    notice: "Reading coding decisions…".into(),
                    ..View::default()
                };
            }
            StatisticsInput::Continue => self.continue_statistics(at, out),
            StatisticsInput::Select(index) => self.select_hit(at, index, out),
            StatisticsInput::Timeline | StatisticsInput::Inspect(_) => {
                self.follow_hit(at, input, picture, out);
            }
        }
    }

    fn continue_statistics(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let view = &doc.timeline.statistics;
        let (Some(key), Some(report)) = (&view.key, &view.report) else {
            return;
        };
        if report.resumes_at().is_none() {
            return;
        }
        let progress = (report.frames.len() as u64, view.progress.1);
        let query = Box::new(StatisticsQuery {
            key: key.clone(),
            path: WirePath::from_path(doc.path()),
        });
        let (document, resume) = (doc.id, view.job);
        let id = self.send(document, Asked::Statistics, out, |_| Command::Statistics {
            query,
            resume,
        });
        let view = &mut self.documents[at].timeline.statistics;
        view.pending = Some(id);
        view.capture = Some(id);
        view.progress = progress;
        view.resume = Resume::No;
        view.notice = "Reading the remaining frames…".into();
    }

    pub(super) fn stop_statistics(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.statistics;
        if let Some(job) = view.capture
            && view.running()
            && !view.stopping
        {
            view.stopping = true;
            view.notice = "Stopping capture…".into();
            let id = doc.id;
            self.send(id, Asked::Cancel, out, |document| {
                Command::StatisticsCancel { document, job }
            });
        }
    }

    pub(super) fn discard_statistics(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.stop_statistics(at, out);
        if let Some(request) = self.documents[at].timeline.statistics.pending {
            self.stop_request(request);
        }
    }

    pub(super) fn statistics_event(
        &mut self,
        at: usize,
        id: u64,
        event: Event,
        out: &mut Vec<Effect>,
    ) {
        let view = &mut self.documents[at].timeline.statistics;
        if let Some((_, first, count)) = view.list.reading.take_if(|reading| reading.0 == id) {
            if let (Event::StatisticsPage { page }, Some(job), Some(report)) =
                (event, view.job, view.report.as_deref())
                && page.matches(report, job, first, count)
            {
                view.list.page = Some(page);
                self.read_hits(at, out);
            }
            return;
        }
        if view.pending != Some(id) {
            return;
        }
        match event {
            Event::StatisticsProgress { frames, selected } if view.running() => {
                view.progress = (frames, selected);
                if !view.stopping {
                    view.notice =
                        format!("Read {} of {} coded frames", count(frames), count(selected));
                }
            }
            Event::StatisticsReady { report }
                if view.running()
                    && view.key.as_ref() == Some(&report.key)
                    && report.coded == view.coded
                    && report.bytes.reconciles()
                    && report.bytes.timeline.file == report.key.digest.bytes =>
            {
                view.pending = None;
                view.stopping = false;
                view.notice.clear();
                view.job = view.capture;
                if report.resumes_at().is_none() {
                    view.resume = Resume::No;
                }
                let last = report.hits.unwrap_or_default().retained.saturating_sub(1);
                view.report = Some(Arc::from(report));
                view.page = None;
                view.list.page = None;
                view.selected = view.selected.min(last);
                let selected = view.selected;
                self.select_hit(at, selected, out);
                self.read_hits(at, out);
                self.trim_results(super::memory::MAX_RESULT_BYTES, out);
            }
            Event::StatisticsPage { page }
                if !view.running()
                    && view
                        .job
                        .zip(view.report.as_deref())
                        .is_some_and(|(job, report)| {
                            page.matches(report, job, page_start(view.selected), HIT_PAGE_SIZE)
                        }) =>
            {
                view.pending = None;
                view.notice.clear();
                view.page = Some(page);
            }
            _ => view.fail(id, "The statistics do not match this request.".into()),
        }
    }

    fn select_hit(&mut self, at: usize, index: u64, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.statistics;
        let Some(job) = view.job else { return };
        if view
            .report
            .as_ref()
            .and_then(|r| r.hits)
            .is_none_or(|h| index >= h.retained)
        {
            return;
        }
        if view.selected != index
            && view
                .jump
                .as_ref()
                .is_some_and(|jump| jump.destination.is_some())
        {
            self.cancel_pending_selection(at);
        }
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.statistics;
        view.selected = index;
        if view.hit().is_some() {
            return;
        }
        view.page = view.list.page_at(page_start(index));
        if view.page.is_some() {
            view.notice.clear();
            return;
        }
        view.notice = "Reading matching blocks…".into();
        let document = doc.id;
        let request = self.send(document, Asked::Statistics, out, |document| {
            Command::StatisticsPage {
                document,
                job,
                first: page_start(index),
                count: HIT_PAGE_SIZE,
            }
        });
        self.documents[at].timeline.statistics.pending = Some(request);
    }

    /// Reads the matches in view with as many before and after them, so that
    /// a scroll finds its next rows here.
    fn read_hits(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let view = &doc.timeline.statistics;
        let List {
            first,
            rows,
            page,
            reading,
        } = &view.list;
        let retained = view
            .report
            .as_ref()
            .and_then(|report| report.hits)
            .map_or(0, |hits| hits.retained);
        let end = first.saturating_add((*rows).into()).min(retained);
        let held = page
            .as_ref()
            .is_some_and(|page| page.first <= *first && end <= page.first + page.hits.len() as u64);
        let Some(job) = view.job else { return };
        if held || *first >= end || reading.is_some() || view.running() {
            return;
        }
        let margin = (*rows).min(MAX_PAGE_ELEMENTS.saturating_sub(*rows) / 2);
        let first = first.saturating_sub(margin.into());
        let count = rows + 2 * margin;
        let request = self.send(doc.id, Asked::Statistics, out, |document| {
            Command::StatisticsPage {
                document,
                job,
                first,
                count,
            }
        });
        self.documents[at].timeline.statistics.list.reading = Some((request, first, count));
    }

    fn follow_hit(
        &mut self,
        at: usize,
        input: StatisticsInput,
        picture: Option<crate::preview::HistoryView>,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let view = &doc.timeline.statistics;
        let (Some(hit), Some(query)) = (view.hit(), view.query()) else {
            return;
        };
        let selected = view.selected;
        let inspect = match input {
            StatisticsInput::Inspect(
                detail @ (InspectDetail::Summary | InspectDetail::Entropy),
            ) if hit.output.is_some() => Some(detail),
            StatisticsInput::Timeline => None,
            _ => return,
        };
        doc.user_selected = true;
        let mut origin = doc.current_place();
        origin.view = picture;
        origin.statistics = Some(History::Query {
            query,
            selected,
            playback: doc.playback_open(),
        });
        self.cancel_pending_selection(at);
        let view = &mut self.documents[at].timeline.statistics;
        view.visible = false;
        view.jump = Some(Box::new(Jump {
            origin,
            destination: Some(inspect.map_or(History::Timeline, History::Inspect)),
            deferred_output: None,
        }));
        if let Some(detail) = inspect {
            self.choose_inspect_detail(detail, out);
            self.locate(
                at,
                LocateTarget::Offset {
                    offset: hit.frame.coded_offset,
                },
                Purpose::InspectHit,
                out,
            );
        } else {
            self.order_frames(at, TimelineView::Coded, out);
            self.timeline_input(
                at,
                &Input::TimelineSelect(TimelineTarget::Coded { index: hit.ordinal }),
                out,
            );
        }
    }

    pub(super) fn refuse_inspect_hit(&mut self, at: usize, out: &mut Vec<Effect>) {
        let view = &mut self.documents[at].timeline.statistics;
        let output = view.jump.as_ref().and_then(|jump| jump.deferred_output);
        view.retire_destination();
        if let Some(output) = output
            && at == self.shown
        {
            self.timeline_input(at, &Input::SyncTimelineOutput(output), out);
        }
    }

    pub(super) fn commit_inspect_hit(
        &mut self,
        at: usize,
        row: &Row,
        out: &mut Vec<Effect>,
    ) -> bool {
        let doc = &mut self.documents[at];
        let view = &doc.timeline.statistics;
        let (Some(hit), Some(key)) = (view.hit(), view.key.as_ref()) else {
            return false;
        };
        let Some(jump) = &view.jump else { return false };
        if jump.destination != Some(History::Inspect(self.workbench.inspect_detail))
            || at != self.shown
            || self.workbench.task != AnalyzeTask::Inspect
            || !matches!(jump.origin.statistics, Some(History::Query { query, selected, .. })
                if view.query() == Some(query) && selected == view.selected)
            || doc.layer_decode_selection() != key.selection
        {
            return false;
        }
        let Some(output) = hit.output else {
            return false;
        };
        if !matches!(&row.element, Element::Obu { obu } if obu.header.offset == hit.frame.coded_offset)
        {
            doc.notice =
                Some("The block does not match the selected frame. Run the query again.".into());
            return false;
        }
        let block = block_overlay::History {
            document: doc.id,
            frame: hit.frame,
            output,
            policy: key.selection,
            key: Key::Coding(hit.id),
            point: (hit.id.coded.x, hit.id.coded.y),
            mode: Mode::Tools,
            plane: Some(key.filter.and_then(|filter| filter.plane).unwrap_or(
                if hit.id.tree == BlockTree::Chroma {
                    SamplePlane::U
                } else {
                    SamplePlane::Y
                },
            )),
            view: None,
        };
        doc.layers.shown = false;
        self.focus_byte(at, hit.frame.coded_offset);
        self.restore_block_selection(Some(&block), out);
        self.timeline_picture = Some((block.document, Some(output)));
        true
    }

    /// Keep a zoomed crop only when it shows the linked coding block.
    pub(crate) fn reveal_statistics_block(
        &mut self,
        picture: Option<crate::preview::BlockPicture>,
    ) {
        let Some(doc) = self.documents.get_mut(self.shown) else {
            return;
        };
        let Some(place) = doc.history.get(doc.at) else {
            return;
        };
        let (Some(History::Inspect(_)), Some(block)) = (place.statistics, place.block) else {
            return;
        };
        let Key::Coding(id) = block.key else { return };
        if !picture.is_some_and(|p| {
            p.document == block.document
                && p.selection == block.policy
                && p.output.ordinal == block.output
                && p.viewport
                    .project(block_overlay::sample_rect(id.coded))
                    .is_some()
        }) {
            doc.zoom = 0;
        }
    }

    pub(super) fn restore_query_picture(
        &mut self,
        at: usize,
        playback: bool,
        view: Option<crate::preview::HistoryView>,
    ) {
        let doc = &mut self.documents[at];
        let output = view
            .and_then(crate::preview::HistoryView::output)
            .or_else(|| doc.timeline.selection()?.output_ordinal);
        if playback && output.is_none() {
            doc.playback = super::document::ViewerVisibility::Open;
        } else {
            self.timeline_picture = Some((doc.id, output.filter(|_| playback)));
        }
        self.reference_view = view.map(|view| (doc.id, view));
    }

    pub(super) fn restore_statistics(
        &mut self,
        at: usize,
        history: Option<History>,
        out: &mut Vec<Effect>,
    ) {
        let timeline = &mut self.documents[at].timeline;
        timeline.buffer.visible = false;
        let view = &mut timeline.statistics;
        view.jump = None;
        view.visible = false;
        match history {
            Some(History::Query {
                query, selected, ..
            }) if view.query() == Some(query) => {
                view.visible = true;
                view.draft = None;
                if view.running() || view.report.is_none() {
                    // The match is read when the capture ends.
                    view.selected = selected;
                    self.choose_task(AnalyzeTask::Statistics, out);
                    return;
                }
                if let Some(request) = view.pending.take() {
                    self.stop_request(request);
                }
                self.choose_task(AnalyzeTask::Statistics, out);
                self.select_hit(at, selected, out);
            }
            Some(History::Query { .. }) => {
                self.documents[at].notice = Some(
                    "This coding query expired. Run the query again in Statistics → Coding Tools."
                        .into(),
                );
            }
            Some(History::Timeline) => {
                self.choose_task(AnalyzeTask::Statistics, out);
                self.order_frames(at, TimelineView::Coded, out);
            }
            Some(History::Buffer { pass, selected, .. }) => {
                self.restore_buffer(at, pass, selected, out);
            }
            Some(History::Syntax(_)) => self.choose_task(AnalyzeTask::Bitstream, out),
            Some(History::Inspect(detail)) => self.choose_inspect_detail(detail, out),
            None => {}
        }
    }
}

fn page_start(index: u64) -> u64 {
    index - index % u64::from(HIT_PAGE_SIZE)
}
