// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One buffer schedule per document, with every event in order. The chart and
//! the list then scroll and zoom without a request to the engine.

use std::sync::Arc;

use studio_domain::analysis::ScanOutcome;
use studio_domain::buffer::{
    BUFFER_SCHEMA, BufferKey, BufferPage, BufferReport, MAX_BUFFER_EVENTS, Observation,
    TimingSource, Unavailable,
};
use studio_domain::protocol::{BuildIdentity, Command, Event};
use studio_domain::timeline::TimelineTarget;

use super::statistics::{History, Jump};
use super::{
    Analysis, AnalyzeTask, Asked, ChartInput, ChartView, Document, Effect, Input, InspectDetail,
};

/// Source of the selected schedule event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferLink {
    /// Buffer removal time.
    Timing,
    /// Sequence model inputs.
    Sequence,
    /// Presentation clock.
    Content,
    /// Coded frame header.
    Frame,
    /// Picture linked by the verified frame index.
    Picture,
}

const MISMATCH: &str = "The schedule does not match this request. Run the analysis again.";

/// Actions in Statistics → Buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BufferInput {
    /// Analyze the open document.
    Read,
    /// Stop the pending read.
    Cancel,
    /// Select an absolute event.
    Select(u32),
    /// Select the event this many places from the selection.
    Step(i32),
    /// Move the chart.
    Chart(ChartInput),
    /// Go to the source of the selected event.
    Follow(BufferLink),
}

/// Every event of a stream.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Schedule {
    pub(crate) events: Vec<Observation>,
    /// The facts of each clock epoch, as pages without events. Each one starts
    /// the time at zero.
    pub(crate) epochs: Vec<BufferPage>,
}

impl Schedule {
    /// The epoch of an event, and its place in `epochs`.
    pub(crate) fn epoch(&self, event: usize) -> Option<(usize, &BufferPage)> {
        let after = self
            .epochs
            .partition_point(|epoch| epoch.start as usize <= event);
        let at = after.checked_sub(1)?;
        Some((at, &self.epochs[at]))
    }

    /// The position of the next page.
    fn next(&self) -> u32 {
        u32::try_from(self.events.len()).unwrap_or(u32::MAX)
    }

    /// Adds the page at `next`. Returns whether it continues this schedule.
    fn append(&mut self, mut page: BufferPage) -> bool {
        let events = std::mem::take(&mut page.events);
        if page.start == self.next() {
            self.epochs.push(page);
        } else if self.epochs.last() != Some(&page) {
            return false;
        }
        self.events.extend(events);
        true
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct View {
    pub(crate) visible: bool,
    pub(crate) notice: String,
    pub(crate) pending: Option<u64>,
    pub(crate) selected: u32,
    /// All events, or why there are none.
    pub(crate) result: Option<Result<Arc<Schedule>, Unavailable>>,
    pub(crate) chart: ChartView,
    /// The events of a read that is not complete.
    loading: Schedule,
    pass: Option<u64>,
    codec: String,
}

impl View {
    pub(crate) fn schedule(&self) -> Option<&Arc<Schedule>> {
        self.result.as_ref()?.as_ref().ok()
    }

    /// The pass names the events: another read has another one.
    pub(crate) const fn pass(&self) -> Option<u64> {
        self.pass
    }

    pub(crate) fn event(&self) -> Option<&Observation> {
        self.schedule()?.events.get(self.selected as usize)
    }

    fn total(&self) -> u64 {
        self.schedule().map_or(0, |all| all.events.len() as u64)
    }

    fn select(&mut self, event: u32) {
        let total = self.total();
        if u64::from(event) < total {
            self.selected = event;
            self.chart.reveal(event.into(), total);
        }
    }

    pub(super) fn fail(&mut self, notice: String) {
        *self = Self {
            visible: self.visible,
            notice,
            ..Self::default()
        };
    }
}

impl Document {
    /// Whether the stream says when a decoder takes its frames. Most streams
    /// do not, and then there is no buffer to show.
    pub(crate) fn has_decoder_timing(&self) -> bool {
        self.summary().is_some_and(|summary| {
            summary
                .obu_types
                .iter()
                .any(|kind| kind.type_name == "OBU_BUFFER_REMOVAL_TIMING")
        })
    }

    pub(crate) fn buffer_unavailable(&self) -> Option<Unavailable> {
        use studio_domain::layers::LayerDecodeSelection;
        if !self.has_decoder_timing() {
            return Some(Unavailable::MissingTiming);
        }
        if self.layer_decode_selection() != LayerDecodeSelection::Default {
            return Some(Unavailable::Layer);
        }
        let Some(summary) = self.summary() else {
            return Some(Unavailable::Partial);
        };
        match &summary.outcome {
            ScanOutcome::Complete if self.digest().is_some() && !self.changed_on_disk() => None,
            ScanOutcome::Damaged { .. } => Some(Unavailable::Malformed),
            ScanOutcome::Stopped { problem } if problem.kind == super::ProblemKind::Malformed => {
                Some(Unavailable::Malformed)
            }
            _ => Some(Unavailable::Partial),
        }
    }

    fn buffer_key(&self, codec_revision: String) -> Option<BufferKey> {
        Some(BufferKey {
            document: self.id,
            digest: self.summary()?.digest.as_deref()?.clone(),
            codec_revision,
            schema: BUFFER_SCHEMA,
            selection: self.layer_decode_selection(),
            timing: TimingSource::InBand,
        })
    }
}

impl Analysis {
    /// Runs the shown check once. A stopped or failed check waits for the user.
    pub(super) fn load_buffer(&mut self, at: usize, out: &mut Vec<Effect>) {
        let view = &self.documents[at].timeline.buffer;
        if view.visible && view.result.is_none() && view.notice.is_empty() {
            self.buffer_input(at, BufferInput::Read, None, out);
        }
    }

    pub(super) fn buffer_input(
        &mut self,
        at: usize,
        input: BufferInput,
        picture: Option<crate::preview::HistoryView>,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.buffer;
        match input {
            BufferInput::Cancel => self.stop_buffer(at, out),
            _ if view.pending.is_some() => {}
            BufferInput::Read => {
                if doc.buffer_unavailable().is_some() {
                    return;
                }
                let document = doc.id;
                let id = self.send(document, Asked::Buffer, out, |_| Command::Hello {
                    client: BuildIdentity {
                        name: crate::APP_NAME.into(),
                        version: env!("CARGO_PKG_VERSION").into(),
                    },
                });
                let timeline = &mut self.documents[at].timeline;
                timeline.statistics.visible = false;
                timeline.buffer = View {
                    visible: true,
                    pending: Some(id),
                    notice: "Reading the decoder timing of the stream…".into(),
                    ..View::default()
                };
            }
            BufferInput::Select(event) => view.select(event),
            BufferInput::Step(step) => {
                let last = u32::try_from(view.total().saturating_sub(1)).unwrap_or(u32::MAX);
                view.select(view.selected.saturating_add_signed(step).min(last));
            }
            BufferInput::Chart(input) => {
                view.chart
                    .apply(input, view.total(), Some(view.selected.into()));
            }
            BufferInput::Follow(link) => self.follow_buffer(at, link, picture, out),
        }
    }

    pub(super) fn stop_buffer(&mut self, at: usize, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.buffer;
        let Some(id) = view.pending else { return };
        let running = view.pass == Some(id);
        view.fail("Buffer analysis stopped.".into());
        let document = doc.id;
        self.stop_request(id);
        if running {
            self.send(document, Asked::Cancel, out, |document| {
                Command::AnalysisCancelBuffer { document, pass: id }
            });
        }
    }

    pub(super) fn buffer_event(&mut self, at: usize, id: u64, event: Event, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let view = &doc.timeline.buffer;
        if view.pending != Some(id) {
            return;
        }
        match event {
            Event::Hello { capabilities, .. } if view.pass.is_none() => {
                let Some(key) = capabilities
                    .analysis_evidence
                    .filter(|identity| !identity.codec_revision.is_empty())
                    .and_then(|identity| doc.buffer_key(identity.codec_revision))
                else {
                    self.documents[at]
                        .timeline
                        .buffer
                        .fail("The codec identity is unavailable. Reopen the file.".into());
                    return;
                };
                let codec = key.codec_revision.clone();
                let pass = self.send(doc.id(), Asked::Buffer, out, |_| Command::AnalysisBuffer {
                    key: Box::new(key),
                });
                let view = &mut self.documents[at].timeline.buffer;
                view.codec = codec;
                view.pending = Some(pass);
                view.pass = Some(pass);
            }
            Event::AnalysisBufferReady { report }
                if let Some(pass) = view.pass
                    && let Some(key) = doc.buffer_key(view.codec.clone())
                    && report.matches(&key, pass, view.loading.next())
                    && report.total <= MAX_BUFFER_EVENTS
                    && (report.result.is_err()
                        || doc
                            .summary()
                            .is_some_and(|s| matches!(s.outcome, ScanOutcome::Complete))) =>
            {
                self.store_buffer(at, *report, out);
            }
            _ => self.documents[at].timeline.buffer.fail(MISMATCH.into()),
        }
    }

    /// Keeps the events of one answer and asks for the next ones.
    fn store_buffer(&mut self, at: usize, report: BufferReport, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.buffer;
        let result = match report.result.map(|page| view.loading.append(page)) {
            Ok(false) => return view.fail(MISMATCH.into()),
            Ok(true) if view.loading.next() < report.total => {
                let (pass, first, document) = (report.pass, view.loading.next(), doc.id);
                let id = self.send(document, Asked::Buffer, out, |document| {
                    Command::AnalysisBufferPage {
                        document,
                        pass,
                        first,
                    }
                });
                self.documents[at].timeline.buffer.pending = Some(id);
                return;
            }
            Ok(true) => Ok(Arc::new(std::mem::take(&mut view.loading))),
            Err(why) => Err(why),
        };
        view.pending = None;
        view.notice.clear();
        view.result = Some(result);
    }

    pub(super) fn restore_buffer(
        &mut self,
        at: usize,
        pass: u64,
        selected: u32,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.buffer;
        if view.pass != Some(pass) || view.schedule().is_none() {
            doc.notice = Some("This schedule expired. Open Statistics → Buffer again.".into());
            return;
        }
        view.visible = true;
        view.select(selected);
        self.choose_task(AnalyzeTask::Statistics, out);
    }

    pub(super) fn buffer_syntax_destination(&self, at: usize) -> Option<u64> {
        match self.documents[at]
            .timeline
            .statistics
            .jump
            .as_ref()?
            .destination?
        {
            History::Syntax(offset) => Some(offset),
            _ => None,
        }
    }

    // A cached trace can already be present when the OBU selection commits.
    // For a new trace, wait for the last page before exposing the linked field.
    pub(super) fn reveal_buffer_time(&mut self, at: usize, out: &mut Vec<Effect>) {
        use studio_domain::syntax::SyntaxEvent;
        let doc = &mut self.documents[at];
        let Some(place) = doc.history.get_mut(doc.at) else {
            return;
        };
        let Some(History::Syntax(header)) = place.statistics else {
            return;
        };
        let evidence = &mut doc.evidence;
        if doc.bytes.cursor != header
            || doc.locating.is_some()
            || evidence.tab != 1
            || evidence.syntax_loading
            || evidence.selected.is_some()
        {
            return;
        }
        let Some((element, _)) = evidence.syntax.as_ref() else {
            return;
        };
        let Some((index, offset)) =
            evidence
                .events
                .iter()
                .enumerate()
                .find_map(|(index, (_, event))| match event {
                    SyntaxEvent::Signaled {
                        name,
                        span: Some(span),
                        ..
                    } if name == "br_time" => Some((index, span.start.file_bit / 8)),
                    _ => None,
                })
        else {
            return;
        };
        if !matches!(&place.row, Some(studio_domain::analysis::Row { index, element: studio_domain::analysis::Element::Obu { obu }, .. })
            if index == element && obu.header.offset == header && offset >= header && offset - header < obu.obu.len)
        {
            return;
        }
        evidence.selected = Some(super::Pick::Syntax {
            element: *element,
            index,
        });
        evidence.syntax_query.clear();
        evidence.reveal_selection();
        place.evidence = evidence.selected;
        place.cursor = offset;
        self.focus_byte(at, offset);
        let doc = &mut self.documents[at];
        doc.history[doc.at].window = doc.bytes.offset;
        self.fetch_bytes(at, out);
    }

    fn follow_buffer(
        &mut self,
        at: usize,
        link: BufferLink,
        picture: Option<crate::preview::HistoryView>,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let view = &doc.timeline.buffer;
        let (Some(pass), Some(event)) = (view.pass, view.event()) else {
            return;
        };
        let source = event.source;
        let destination = match link {
            BufferLink::Timing => History::Syntax(source.timing),
            BufferLink::Content => History::Syntax(source.content),
            BufferLink::Sequence => History::Syntax(source.sequence),
            BufferLink::Frame => History::Syntax(source.frame),
            BufferLink::Picture
                if doc
                    .timeline
                    .has_verified_index(doc.layer_decode_selection()) =>
            {
                History::Inspect(InspectDetail::Summary)
            }
            BufferLink::Picture => return,
        };
        let mut origin = doc.current_place();
        origin.view = picture;
        origin.statistics = Some(History::Buffer {
            pass,
            selected: view.selected,
            playback: doc.playback_open(),
        });
        doc.user_selected = true;
        self.cancel_pending_selection(at);
        let doc = &mut self.documents[at];
        doc.timeline.buffer.visible = false;
        doc.timeline.statistics.jump = Some(Box::new(Jump {
            origin,
            destination: Some(destination),
            deferred_output: None,
        }));
        if let History::Syntax(offset) = destination {
            doc.bytes.shown = true;
            self.apply_evidence_tab(at, 1, true, out);
            self.select_byte_at(at, offset, out);
        } else {
            self.choose_inspect_detail(InspectDetail::Summary, out);
            self.timeline_input(
                at,
                &Input::TimelineSelect(TimelineTarget::CodedOffset {
                    offset: source.frame,
                }),
                out,
            );
        }
    }
}
