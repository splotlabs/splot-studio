// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::sync::Arc;

use studio_domain::analysis::{Element, LocateTarget, Row};
use studio_domain::identity::{IDENTITY_SCHEMA, IdentityCompletion};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{Command, Event};
use studio_domain::timeline::{
    TimelineClock, TimelinePage, TimelineSelection, TimelineTarget, TimelineView,
};

use super::chart::ChartView;
use super::frames::{Frames, Goal, PART, Rows, goal};
use super::{Analysis, Asked, Effect, Input, Pick, Position, Purpose, Selected, extent};
use crate::present::count;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Request {
    Build(LayerDecodeSelection),
    Cancel,
    Frames {
        scan: u64,
        view: TimelineView,
        first: u64,
    },
    Locate {
        scan: u64,
        target: TimelineTarget,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScanOutcome {
    completion: IdentityCompletion,
    matches_structure: bool,
    outputs: u64,
}

/// The timeline state of one open source generation.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Timeline {
    pub(crate) buffer: super::buffer::View,
    pub(crate) statistics: super::statistics::View,
    scan: Option<u64>,
    decode_selection: Option<LayerDecodeSelection>,
    pub(super) collecting: bool,
    cancelling: bool,
    outcome: Option<ScanOutcome>,
    frames: Frames,
    chart: ChartView,
    reading: Option<u64>,
    refresh_after_finish: bool,
    locating: Option<u64>,
    queued_target: Option<(TimelineTarget, bool)>,
    pending_sync_output: Option<u64>,
    next_selection: Option<(TimelineSelection, u64, bool)>,
    selection: Option<TimelineSelection>,
    notice: Option<String>,
}

impl Timeline {
    /// Whether the timeline has been requested.
    #[must_use]
    pub const fn shown(&self) -> bool {
        self.scan.is_some() || self.notice.is_some()
    }

    /// The retained identity generation.
    #[must_use]
    pub const fn scan(&self) -> Option<u64> {
        self.scan
    }

    pub(super) fn scan_for(&self, policy: LayerDecodeSelection) -> Option<u64> {
        self.scan.filter(|_| self.decode_selection == Some(policy))
    }

    pub(crate) fn has_verified_index(&self, policy: LayerDecodeSelection) -> bool {
        self.scan.is_some()
            && self.decode_selection == Some(policy)
            && self.outcome.as_ref().is_some_and(|outcome| {
                outcome.completion == IdentityCompletion::Complete && outcome.matches_structure
            })
    }

    /// Whether an identity scan or timeline request is active.
    #[must_use]
    pub const fn busy(&self) -> bool {
        self.collecting
            || self.reading.is_some()
            || self.locating.is_some()
            || self.next_selection.is_some()
    }

    pub(crate) const fn selection_pending(&self) -> bool {
        self.locating.is_some()
            || self.queued_target.is_some()
            || self.next_selection.is_some()
            || self.pending_sync_output.is_some()
    }

    /// Whether the selected frame can still change without the user: the index
    /// is not read, or it has not placed the selection.
    pub(crate) const fn resolving(&self) -> bool {
        self.collecting || self.selection_pending()
    }

    /// Whether the identity scan still accepts cancellation.
    #[must_use]
    pub const fn can_cancel(&self) -> bool {
        self.collecting && !self.cancelling
    }

    /// The final scan outcome, when the engine has returned it.
    #[must_use]
    pub const fn completion(&self) -> Option<&IdentityCompletion> {
        match &self.outcome {
            Some(outcome) => Some(&outcome.completion),
            None => None,
        }
    }

    /// Whether a visible timeline can refresh its partial rows.
    #[must_use]
    pub const fn can_refresh(&self) -> bool {
        self.can_cancel() && self.reading.is_none()
    }

    /// Whether a new scan can give more than the frames on screen.
    #[must_use]
    pub fn can_build(&self) -> bool {
        let whole = self.page().is_some_and(|page| {
            page.complete && page.verified && self.frames.rows.len() as u64 == page.total
        });
        !self.busy() && !whole
    }

    /// The order that the user chose. The frames follow when they are read.
    #[must_use]
    pub const fn order(&self) -> TimelineView {
        self.frames.order
    }

    /// Every frame that is read, in the order of [`Self::page`].
    #[must_use]
    pub const fn frames(&self) -> &Arc<Rows> {
        &self.frames.rows
    }

    /// Whether the frames on screen wait for the ones in the chosen order.
    pub(crate) fn reordering(&self) -> bool {
        self.page().is_some() && !self.frames.settled()
    }

    /// The part of the frames that the chart shows.
    #[must_use]
    pub const fn chart(&self) -> ChartView {
        self.chart
    }

    /// The facts of the frames on screen, and the frames near the selection.
    #[must_use]
    pub fn page(&self) -> Option<&TimelinePage> {
        self.frames.page.as_deref()
    }

    /// Tells the frames on screen from the ones before.
    pub(crate) const fn revision(&self) -> u64 {
        self.frames.revision
    }

    /// The selected frame in the order on screen.
    pub(crate) fn selected(&self) -> Option<u64> {
        self.selection?.ordinal(self.page()?.view)
    }

    /// Whether each output has a time that never goes back.
    pub(crate) fn has_times(&self) -> bool {
        self.page()
            .is_some_and(|page| page.complete && page.verified && page.clock == TimelineClock::Ivf)
    }

    /// The target of the frame `index` in the order on screen.
    fn target(&self, index: u64) -> TimelineTarget {
        match self.page().map_or(self.order(), |page| page.view) {
            TimelineView::Coded => TimelineTarget::Coded { index },
            TimelineView::Output => TimelineTarget::Output { index },
        }
    }

    fn total(&self) -> u64 {
        self.page().map_or(0, |page| page.total)
    }

    /// The target `delta` frames from the selection.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn step(&self, delta: i32) -> TimelineTarget {
        let index = match self.selected() {
            Some(index) => index.saturating_add_signed(delta.into()),
            // The first step selects a frame in view.
            None if delta.abs() == 1 => self.chart.first(self.total()) as u64,
            None => 0_u64.saturating_add_signed(delta.into()),
        };
        self.target(match self.total() {
            0 => index,
            total => index.min(total - 1),
        })
    }

    /// The target of the text in the "Go to frame" field, or what to enter.
    fn goal(&self, text: &str) -> Result<TimelineTarget, String> {
        let total = self.total();
        let help = format!("Enter a frame number from 1 to {}", count(total));
        match goal(text) {
            Some(Goal::Frame(_)) if self.reordering() => {
                Err("Studio still reads the frames in this order. Try again in a moment.".into())
            }
            Some(Goal::Frame(number)) if (1..=total).contains(&number) => {
                Ok(self.target(number - 1))
            }
            Some(Goal::Time(time)) if self.has_times() => Ok(TimelineTarget::Time { time }),
            Some(Goal::Time(_)) => Err(format!("The frames have no usable times. {help}.")),
            _ if self.has_times() => Err(format!("{help}, or a time such as 1.5 s.")),
            _ => Err(format!("{help}.")),
        }
    }

    fn select(&mut self, selection: Option<TimelineSelection>) {
        self.selection = selection;
        self.show_selection();
    }

    /// Scrolls the chart the least that shows the selected frame.
    fn show_selection(&mut self) {
        let selected = self.selected();
        self.frames.surround(selected);
        if let Some(frame) = selected {
            self.chart.reveal(frame, self.total());
        }
    }

    /// Total decoded outputs indexed so far across the entire stream.
    #[must_use]
    pub fn total_outputs(&self) -> Option<u64> {
        if let Some(outcome) = &self.outcome {
            return Some(outcome.outputs);
        }
        let page = self.page()?;
        if page.view == TimelineView::Output {
            return Some(page.total);
        }
        if page.outputs > 0 || page.total == 0 {
            Some(page.outputs)
        } else {
            None
        }
    }

    /// The selection in the active navigator and byte view.
    #[must_use]
    pub const fn selection(&self) -> Option<&TimelineSelection> {
        self.selection.as_ref()
    }

    pub(super) fn selection_for(&self, policy: LayerDecodeSelection) -> Option<&TimelineSelection> {
        self.decode_selection
            .filter(|selection| *selection == policy)?;
        self.selection()
    }

    /// The latest timeline error, when applicable.
    #[must_use]
    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    fn has_indexed_target(&self, target: TimelineTarget) -> bool {
        self.page().is_some_and(|page| match (page.view, target) {
            (TimelineView::Coded, TimelineTarget::Coded { index })
            | (TimelineView::Output, TimelineTarget::Output { index }) => index < page.total,
            // The filmstrip uses output order even when the graph uses coded order.
            (TimelineView::Coded, TimelineTarget::Output { index }) => index < page.outputs,
            // A coded frame can be indexed before its display event arrives.
            (TimelineView::Coded, TimelineTarget::CodedOffset { offset }) => self
                .frames
                .rows
                .iter()
                .any(|entry| entry.coded_offset == offset && entry.output_ordinal.is_some()),
            _ => false,
        })
    }

    fn has_pending_explicit_target(&self) -> bool {
        self.queued_target
            .is_some_and(|(_, from_preview)| !from_preview)
            || self
                .next_selection
                .is_some_and(|(_, _, from_preview)| !from_preview)
    }

    pub(super) fn history(&self) -> Option<(u64, TimelineSelection)> {
        self.scan.zip(self.selection)
    }

    pub(super) fn restore_selection(&mut self, selection: Option<(u64, TimelineSelection)>) {
        self.select(selection.map(|(_, selection)| selection));
    }

    pub(super) fn fail_link(&mut self, message: String) {
        self.next_selection = None;
        self.notice = Some(message);
    }

    pub(super) fn clear_selection(&mut self) {
        self.select(None);
    }

    pub(super) fn fail(&mut self, id: u64, request: Request, message: String) {
        match request {
            Request::Build(_) if self.scan == Some(id) => {
                self.collecting = false;
                self.scan = None;
            }
            Request::Frames { view, .. } if self.reading == Some(id) => {
                self.reading = None;
                if self.frames.order != view {
                    return;
                }
                self.frames.fail();
            }
            Request::Locate { target, .. } if self.locating == Some(id) => {
                self.locating = None;
                if self.queued_target.map(|(queued, _)| queued) != Some(target) {
                    return;
                }
                self.queued_target = None;
            }
            _ => return,
        }
        self.notice = Some(message);
    }
}

impl Analysis {
    /// Take a picture navigation request for the currently shown document.
    pub(crate) fn take_timeline_picture(&mut self) -> Option<(u64, Option<u64>)> {
        self.timeline_picture
            .take()
            .filter(|(document, _)| self.shown().is_some_and(|doc| doc.id() == *document))
    }

    pub(super) fn cancel_timeline_location(&mut self, at: usize) {
        if let Some(doc) = self.documents.get_mut(at) {
            doc.timeline.queued_target = None;
            doc.timeline.pending_sync_output = None;
            if doc.timeline.next_selection.take().is_some() {
                doc.locating = None;
            }
        }
    }

    pub(super) fn cancel_timeline_if_selection_changes(&mut self, at: usize, input: &Input) {
        let selects = matches!(
            input,
            Input::RowClicked(_)
                | Input::Move(_)
                | Input::ByteClicked(_)
                | Input::Cursor(_)
                | Input::SelectAtCursor
                | Input::Back
                | Input::Forward
                | Input::GoTo(_)
                | Input::EvidencePick(_)
                | Input::EvidenceMove(_)
                | Input::FindingStep(_)
                | Input::TimelineSelect(_)
                | Input::TimelinePick(_)
                | Input::TimelineGoTo(_)
                | Input::TimelineStep(_)
        );
        if selects {
            self.cancel_pending_selection(at);
        } else if matches!(input, Input::TimelineCancel) {
            self.documents[at].output_target = None;
        }
    }

    /// The user's selection takes precedence over a delayed Compare output.
    pub(super) fn cancel_pending_selection(&mut self, at: usize) {
        self.cancel_timeline_location(at);
        let doc = &mut self.documents[at];
        if doc.timeline.statistics.jump.is_some() {
            doc.timeline.statistics.retire_destination();
            doc.locating = None;
        }
        doc.output_target = None;
    }

    pub(super) fn invalidate_timeline_policy(&mut self, at: usize, out: &mut Vec<Effect>) {
        self.clear_frame_evidence(at, out);
        self.stop_buffer(at, out);
        self.discard_statistics(at, out);
        let shown = self.documents[at].timeline.shown();
        self.timeline_input(at, &Input::TimelineCancel, out);
        self.cancel_timeline_location(at);
        let doc = &mut self.documents[at];
        doc.timeline = Timeline::default();
        if shown {
            doc.timeline.notice =
                Some("The playback request changed. Read the frames again.".into());
        }
        if self
            .timeline_picture
            .is_some_and(|(document, _)| document == doc.id)
        {
            self.timeline_picture = None;
        }
    }

    pub(super) fn timeline_input(&mut self, at: usize, input: &Input, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        match *input {
            Input::TimelineBuild if !doc.timeline.collecting => {
                let document = doc.id;
                let selection = doc.layer_decode_selection();
                self.clear_frame_evidence(at, out);
                self.discard_statistics(at, out);
                let timeline = &mut self.documents[at].timeline;
                *timeline = Timeline {
                    buffer: std::mem::take(&mut timeline.buffer),
                    ..Timeline::default()
                };
                let id = self.send(
                    document,
                    Asked::Timeline(Request::Build(selection)),
                    out,
                    |document| Command::AnalysisIdentityScan {
                        document,
                        grain: GrainPolicy::Skip,
                        selection,
                    },
                );
                let timeline = &mut self.documents[at].timeline;
                timeline.scan = Some(id);
                timeline.decode_selection = Some(selection);
                timeline.collecting = true;
            }
            Input::TimelineCancel if doc.timeline.can_cancel() => {
                if let Some(scan) = doc.timeline.scan {
                    let document = doc.id;
                    doc.timeline.cancelling = true;
                    doc.timeline.pending_sync_output = None;
                    doc.auto_init = super::document::AutoInit::Done;
                    self.send(
                        document,
                        Asked::Timeline(Request::Cancel),
                        out,
                        |document| Command::AnalysisCancelIdentity { document, scan },
                    );
                }
            }
            Input::TimelineRefresh if doc.timeline.can_refresh() => {
                let first = doc.timeline.frames.unsettled();
                self.request_frames(at, first, out);
            }
            Input::TimelineOrder(view) => self.order_frames(at, view, out),
            Input::Chart(input) => {
                let timeline = &mut doc.timeline;
                let selected = timeline.selected();
                timeline.chart.apply(input, timeline.total(), selected);
            }
            Input::TimelineSelect(target) => self.request_timeline_target(at, target, false, out),
            Input::TimelinePick(index) => {
                if let Ok(index) = u64::try_from(index) {
                    let target = doc.timeline.target(index);
                    self.request_timeline_target(at, target, false, out);
                }
            }
            Input::TimelineGoTo(ref text) => match doc.timeline.goal(text) {
                Ok(target) => self.request_timeline_target(at, target, false, out),
                Err(help) => doc.timeline.notice = Some(help),
            },
            Input::SyncTimelineOutput(index) => self.sync_timeline_output(at, index, out),
            Input::TimelineStep(delta) => {
                let target = doc.timeline.step(delta);
                self.request_timeline_target(at, target, false, out);
            }
            Input::TimelineLinkFindings => {
                self.workbench.task = super::AnalyzeTask::Findings;
                self.workbench.focus_viewer = false;
                doc.layers.shown = false;
                doc.evidence.tab = 2;
                doc.evidence.first = 0;
                doc.bytes.shown = true;
                self.link_timeline_finding(at);
                self.fetch_bytes(at, out);
                self.ensure_syntax(at, out);
            }
            _ => {}
        }
    }

    pub(super) fn sync_timeline_output(&mut self, at: usize, index: u64, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let timeline = &mut doc.timeline;
        if timeline.scan.is_none() || timeline.cancelling || timeline.has_pending_explicit_target()
        {
            return;
        }
        if doc.locating.is_some()
            && let Some(jump) = &mut timeline.statistics.jump
        {
            match jump.destination {
                Some(super::statistics::History::Inspect(_)) => {
                    // A successful explicit jump will move the picture itself.
                    jump.deferred_output = Some(index);
                    return;
                }
                Some(super::statistics::History::Syntax(_)) => {
                    // A later preview step supersedes the pending byte link.
                    timeline.statistics.retire_destination();
                    doc.locating = None;
                }
                _ => {}
            }
        }
        let target = TimelineTarget::Output { index };
        if !timeline.collecting || timeline.has_indexed_target(target) {
            timeline.pending_sync_output = None;
            self.request_timeline_target(at, target, true, out);
        } else {
            timeline.pending_sync_output = Some(index);
        }
    }

    /// Shows the frames in the order `view`. The frames on screen stay until
    /// the new ones arrive.
    pub(super) fn order_frames(&mut self, at: usize, view: TimelineView, out: &mut Vec<Effect>) {
        let frames = &mut self.documents[at].timeline.frames;
        if frames.order != view {
            frames.order = view;
            frames.restart();
            self.request_frames(at, 0, out);
        }
    }

    fn request_frames(&mut self, at: usize, first: u64, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let timeline = &doc.timeline;
        let Some(scan) = timeline.scan else { return };
        if timeline.reading.is_some() || timeline.cancelling {
            return;
        }
        let view = timeline.frames.order;
        let id = self.send(
            doc.id,
            Asked::Timeline(Request::Frames { scan, view, first }),
            out,
            |document| Command::AnalysisTimeline {
                document,
                scan,
                view,
                first,
                limit: PART.into(),
                buckets: PART,
            },
        );
        self.documents[at].timeline.reading = Some(id);
    }

    fn request_timeline_target(
        &mut self,
        at: usize,
        target: TimelineTarget,
        from_preview: bool,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let timeline = &mut doc.timeline;
        let Some(scan) = timeline.scan else { return };
        if from_preview && timeline.has_pending_explicit_target() {
            return;
        }
        if timeline.collecting && !timeline.has_indexed_target(target) {
            if !from_preview {
                timeline.notice =
                    Some("Studio did not read this frame yet. Choose an earlier frame.".into());
            }
            return;
        }
        if !from_preview {
            timeline.pending_sync_output = None;
        }
        timeline.notice = None;
        timeline.queued_target = Some((target, from_preview));
        timeline.next_selection = None;
        doc.locating = None;
        doc.wanted = None;
        if timeline.locating.is_none() {
            self.send_timeline_target(at, scan, out);
        }
    }

    fn send_timeline_target(&mut self, at: usize, scan: u64, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let Some((target, _)) = doc.timeline.queued_target else {
            return;
        };
        let id = self.send(
            doc.id,
            Asked::Timeline(Request::Locate { scan, target }),
            out,
            |document| Command::AnalysisTimelineLocate {
                document,
                scan,
                target,
            },
        );
        self.documents[at].timeline.locating = Some(id);
    }

    pub(super) fn timeline_event(
        &mut self,
        at: usize,
        id: u64,
        request: Request,
        event: Event,
        out: &mut Vec<Effect>,
    ) {
        let selection = self.documents[at].layer_decode_selection();
        let timeline = &mut self.documents[at].timeline;
        match (request, event) {
            (Request::Build(requested), Event::AnalysisIdentityScanned { summary, .. })
                if timeline.scan == Some(id)
                    && requested == selection
                    && summary.selection == requested
                    && summary.schema == IDENTITY_SCHEMA =>
            {
                self.finish_timeline_scan(at, id, *summary, out);
            }
            (
                Request::Frames { scan, view, first },
                Event::AnalysisTimeline {
                    scan: answered,
                    page,
                    ..
                },
            ) if scan == answered
                && timeline.scan == Some(scan)
                && timeline.reading == Some(id) =>
            {
                timeline.reading = None;
                let refresh = std::mem::take(&mut timeline.refresh_after_finish);
                let restart = timeline.frames.order != view || !timeline.frames.continues(first);
                if restart || refresh {
                    timeline.frames.restart();
                    self.request_frames(at, 0, out);
                } else if page.view == view
                    && page.first == first
                    && page.decode_selection == selection
                {
                    self.show_frames(at, page, out);
                } else {
                    timeline.frames.fail();
                    timeline.notice =
                        Some("The engine returned other frames than Studio asked for.".into());
                }
            }
            (
                Request::Locate { scan, target },
                Event::AnalysisTimelineLocated {
                    scan: answered,
                    selection,
                    ..
                },
            ) if scan == answered
                && timeline.scan == Some(scan)
                && timeline.locating == Some(id) =>
            {
                timeline.locating = None;
                let Some((queued, from_preview)) = timeline.queued_target else {
                    return;
                };
                if queued != target {
                    self.send_timeline_target(at, scan, out);
                    return;
                }
                timeline.queued_target = None;
                if !Self::timeline_target_matches(target, &selection) {
                    timeline.notice = Some("The engine returned a different frame.".into());
                    return;
                }
                let offset = match target {
                    TimelineTarget::Coded { .. } | TimelineTarget::CodedOffset { .. } => {
                        selection.coded_offset
                    }
                    _ => selection.showing_offset.unwrap_or(selection.coded_offset),
                };
                if matches!(target, TimelineTarget::CodedOffset { .. })
                    && self.confirm_operation_frame(at, *selection)
                {
                    return;
                }
                let doc = &mut self.documents[at];
                doc.timeline.next_selection = Some((*selection, offset, from_preview));
                self.locate(at, LocateTarget::Offset { offset }, Purpose::Timeline, out);
            }
            (Request::Cancel, Event::CancelRequested) => {}
            _ => {
                timeline.fail(
                    id,
                    request,
                    "The engine returned an unexpected reply for the frames.".into(),
                );
                self.retry_timeline_after_failure(at, Asked::Timeline(request), out);
            }
        }
    }

    fn show_frames(&mut self, at: usize, page: Box<TimelinePage>, out: &mut Vec<Effect>) {
        let timeline = &mut self.documents[at].timeline;
        let before = timeline.page().map(|page| page.view);
        let next = timeline.frames.store(page);
        if timeline.page().map(|page| page.view) == before {
            // More frames leave the chart where the user put it.
            timeline.frames.surround(timeline.selected());
        } else {
            timeline.show_selection();
        }
        timeline.notice = None;
        if let Some(first) = next {
            self.request_frames(at, first, out);
        }
        let timeline = &mut self.documents[at].timeline;
        if let Some(index) = timeline.pending_sync_output
            && timeline.has_indexed_target(TimelineTarget::Output { index })
        {
            timeline.pending_sync_output = None;
            self.request_timeline_target(at, TimelineTarget::Output { index }, true, out);
        } else {
            self.maybe_sync_deferred_selection(at, out);
        }
    }

    // A late initial scan can confirm the OBU we already selected.
    // A second byte locate would interrupt the operation's tile reads.
    fn confirm_operation_frame(&mut self, at: usize, selection: TimelineSelection) -> bool {
        let doc = &mut self.documents[at];
        if doc.timeline.selection.is_some()
            || doc.timeline.statistics.jump.is_some()
            || doc.locating.is_some()
            || doc.selected_coded_offset() != Some(selection.coded_offset)
            || (doc.stages.replay.is_none() && doc.stages.explanation.is_none())
        {
            return false;
        }
        doc.timeline.select(Some(selection));
        if let Some(place) = doc.history.get_mut(doc.at) {
            place.timeline = doc.timeline.history();
        }
        self.timeline_picture = Some((doc.id, selection.output_ordinal));
        true
    }

    fn finish_timeline_scan(
        &mut self,
        at: usize,
        id: u64,
        summary: studio_domain::identity::IdentitySummary,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let outputs = summary.outputs;
        doc.timeline.statistics.coded = summary.coded;
        doc.timeline.statistics.key =
            studio_domain::statistics::StatisticsKey::from_scan(doc.id, id, &summary);
        doc.timeline.collecting = false;
        doc.timeline.cancelling = false;
        doc.timeline.outcome = Some(ScanOutcome {
            completion: summary.completion,
            matches_structure: summary.matches_structure,
            outputs,
        });
        doc.timeline.refresh_after_finish = doc.timeline.reading.is_some();
        doc.timeline.frames.restart();
        let pending_sync = doc.timeline.pending_sync_output.take();
        self.request_frames(at, 0, out);
        if let Some(index) = pending_sync
            && index < outputs
        {
            self.documents[at].auto_init = super::document::AutoInit::Done;
            self.request_timeline_target(at, TimelineTarget::Output { index }, true, out);
        } else {
            self.maybe_sync_deferred_selection(at, out);
        }
    }

    pub(super) fn maybe_sync_deferred_selection(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        if doc.auto_init != super::document::AutoInit::SyncSelectionWhenIndexed
            || doc.timeline.scan.is_none()
            || doc.locating.is_some()
            || doc.timeline.selection_pending()
        {
            return;
        }
        let target = doc
            .selected_coded_offset()
            .map(|offset| TimelineTarget::CodedOffset { offset });
        if doc.timeline.collecting
            && !target.is_some_and(|target| doc.timeline.has_indexed_target(target))
        {
            return;
        }
        doc.auto_init = super::document::AutoInit::Done;
        if doc.output_target.is_none()
            && doc.timeline.selection.is_none()
            && let Some(target) = target
        {
            self.request_timeline_target(at, target, false, out);
        }
    }

    fn timeline_target_matches(target: TimelineTarget, selection: &TimelineSelection) -> bool {
        match target {
            TimelineTarget::Coded { index } => selection.coded_ordinal == index,
            TimelineTarget::CodedOffset { offset } => selection.coded_offset == offset,
            TimelineTarget::Output { index } => selection.output_ordinal == Some(index),
            TimelineTarget::Time { .. } => {
                selection.time.is_some() && selection.output_ordinal.is_some()
            }
        }
    }

    pub(super) fn retry_timeline_after_failure(
        &mut self,
        at: usize,
        request: Asked,
        out: &mut Vec<Effect>,
    ) {
        let timeline = &mut self.documents[at].timeline;
        match request {
            Asked::Timeline(Request::Frames { scan, view, .. }) if timeline.scan == Some(scan) => {
                let refresh = std::mem::take(&mut timeline.refresh_after_finish);
                if refresh || (timeline.frames.order != view && !timeline.frames.settled()) {
                    timeline.frames.restart();
                    self.request_frames(at, 0, out);
                }
            }
            Asked::Timeline(Request::Locate { scan, .. })
                if timeline.scan == Some(scan) && timeline.locating.is_none() =>
            {
                self.send_timeline_target(at, scan, out);
            }
            _ => {}
        }
    }

    pub(super) fn timeline_located(
        &mut self,
        at: usize,
        request: u64,
        row: Row,
        position: Position,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        if doc.locating != Some(request) {
            return;
        }
        doc.locating = None;
        let Some((selection, offset, from_preview)) = doc.timeline.next_selection.take() else {
            return;
        };
        let Element::Obu { obu } = &row.element else {
            doc.timeline.notice = Some("The selected frame has no indexed OBU.".into());
            return;
        };
        if obu.obu.offset != offset {
            doc.timeline.notice = Some("The linked OBU offset differs from the index.".into());
            return;
        }
        let jump = doc.timeline.statistics.jump.as_ref();
        let destination = jump.and_then(|jump| jump.destination).filter(|target| {
            !from_preview
                && matches!(
                    target,
                    super::statistics::History::Timeline | super::statistics::History::Inspect(_)
                )
        });
        let changed = destination.is_some()
            || doc.timeline.selection != Some(selection)
            || doc.bytes.cursor != offset
            || doc
                .selected
                .as_ref()
                .is_none_or(|selected| selected.row.index != row.index);
        if changed {
            self.clear_frame_evidence(at, out);
        }
        let doc = &mut self.documents[at];
        doc.timeline.select(Some(selection));
        doc.restore = None;
        doc.wanted = None;
        doc.bytes.shown = true;
        doc.bytes.show(offset, self.byte_lines);
        doc.selected = Some(Selected { row, position });
        doc.evidence.selected = None;
        if !from_preview {
            self.timeline_picture = Some((doc.id, selection.output_ordinal));
        }
        self.link_timeline_finding(at);
        if changed {
            let doc = &mut self.documents[at];
            doc.remember_selection();
            doc.history[doc.at].statistics = destination;
        }
        if let Position::Row(position) = position {
            self.reveal(at, position);
        } else if position == Position::Unknown {
            self.position_selection(at, out);
        }
        self.fill(at, out);
        self.fetch_bytes(at, out);
        self.ensure_syntax(at, out);
    }

    fn link_timeline_finding(&mut self, at: usize) {
        let doc = &mut self.documents[at];
        if doc.evidence.tab != 2 || doc.timeline.selection().is_none() {
            return;
        }
        let Some((report, _)) = doc.evidence.validation.as_ref() else {
            return;
        };
        let Some((start, end)) = doc
            .selected
            .as_ref()
            .map(|selection| extent(&selection.row.element))
        else {
            return;
        };
        let pick = doc
            .evidence
            .findings
            .iter()
            .position(|finding| {
                finding
                    .file_offset
                    .is_some_and(|offset| (start..end).contains(&offset))
            })
            .map(|index| Pick::Finding {
                report: *report,
                index,
            });
        if pick.is_some() || doc.evidence.has_all_findings() {
            doc.evidence.selected = pick;
            doc.evidence.reveal_selection();
        }
    }
}
