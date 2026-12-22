// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One buffer schedule per document, with a single page in event order.

use studio_domain::analysis::ScanOutcome;
use studio_domain::buffer::{
    BUFFER_PAGE, BUFFER_SCHEMA, BufferKey, BufferReport, Observation, TimingSource,
};
use studio_domain::protocol::{BuildIdentity, Command, Event};
use studio_domain::timeline::TimelineTarget;

use super::statistics::{History, Jump};
use super::{Analysis, AnalyzeTask, Asked, Document, Effect, Input, InspectDetail};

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

/// Actions in Statistics → Coded Buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferInput {
    /// Switch between this schedule and the frame timeline.
    Toggle,
    /// Analyze the open document.
    Read,
    /// Change the required timing source.
    Policy(TimingSource),
    /// Stop the pending read.
    Cancel,
    /// Select an absolute event.
    Select(u32),
    /// Go to the source of the selected event.
    Follow(BufferLink),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) visible: bool,
    pub(crate) external: bool,
    pub(crate) notice: String,
    pub(crate) pending: Option<u64>,
    pub(crate) selected: u32,
    pub(crate) report: Option<Box<BufferReport>>,
    pass: Option<u64>,
    codec: String,
    first: u32,
}

impl View {
    pub(crate) fn event(&self) -> Option<&Observation> {
        let report = self.report.as_ref()?;
        report
            .result
            .as_ref()
            .ok()?
            .events
            .get(self.selected.checked_sub(report.first)? as usize)
    }

    pub(super) fn fail(&mut self, notice: String) {
        *self = Self {
            visible: self.visible,
            external: self.external,
            notice,
            ..Self::default()
        };
    }
}

impl Document {
    pub(crate) fn buffer_unavailable(&self) -> Option<studio_domain::buffer::Unavailable> {
        use studio_domain::buffer::Unavailable;
        use studio_domain::layers::LayerDecodeSelection;
        if self.timeline.buffer.external {
            return Some(Unavailable::External);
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
        let view = &self.timeline.buffer;
        Some(BufferKey {
            document: self.id,
            digest: self.summary()?.digest.as_deref()?.clone(),
            codec_revision,
            schema: BUFFER_SCHEMA,
            selection: self.layer_decode_selection(),
            timing: if view.external {
                TimingSource::ExternalRequired
            } else {
                TimingSource::InBand
            },
        })
    }
}

impl Analysis {
    /// Runs the shown check once. A stopped or failed check waits for the user.
    pub(super) fn load_buffer(&mut self, at: usize, out: &mut Vec<Effect>) {
        let view = &self.documents[at].timeline.buffer;
        if view.visible && view.report.is_none() && view.notice.is_empty() {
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
            BufferInput::Toggle => {
                doc.timeline.statistics.visible = false;
                view.visible = !view.visible;
            }
            BufferInput::Cancel => self.stop_buffer(at, out),
            BufferInput::Policy(policy) => {
                let external = policy == TimingSource::ExternalRequired;
                if view.external != external {
                    self.stop_buffer(at, out);
                    self.documents[at].timeline.buffer = View {
                        visible: true,
                        external,
                        ..View::default()
                    };
                }
            }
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
                    external: timeline.buffer.external,
                    pending: Some(id),
                    notice: "Reading the decoder model…".into(),
                    ..View::default()
                };
            }
            BufferInput::Select(index) => self.select_buffer(at, index, out),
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
                    && report.matches(&key, pass, view.first)
                    && i32::try_from(report.total).is_ok()
                    && view
                        .report
                        .as_ref()
                        .is_none_or(|old| report.total == old.total)
                    && (report.result.is_err()
                        || doc
                            .summary()
                            .is_some_and(|s| matches!(s.outcome, ScanOutcome::Complete))) =>
            {
                let view = &mut self.documents[at].timeline.buffer;
                view.pending = None;
                view.notice.clear();
                view.report = Some(report);
                if view.event().is_none() && view.report.as_ref().is_some_and(|r| r.result.is_ok())
                {
                    view.fail(
                        "The page does not include this event. Run the analysis again.".into(),
                    );
                }
            }
            _ => self.documents[at]
                .timeline
                .buffer
                .fail("The schedule does not match this request. Run the analysis again.".into()),
        }
    }

    fn select_buffer(&mut self, at: usize, index: u32, out: &mut Vec<Effect>) {
        let doc = &mut self.documents[at];
        let view = &mut doc.timeline.buffer;
        let Some(report) = &view.report else { return };
        let Ok(page) = &report.result else { return };
        if index >= report.total {
            return;
        }
        view.selected = index;
        if view.event().is_some() {
            return;
        }
        // A reset has its own page boundaries. Start on the requested event
        // when crossing a reset so no page can skip its destination.
        let first = if (page.start..page.start + page.count).contains(&index) {
            index - (index - page.start) % u32::try_from(BUFFER_PAGE).unwrap_or(1)
        } else {
            index
        };
        let pass = report.pass;
        let document = doc.id;
        let request = self.send(document, Asked::Buffer, out, |document| {
            Command::AnalysisBufferPage {
                document,
                pass,
                first,
            }
        });
        let view = &mut self.documents[at].timeline.buffer;
        view.first = first;
        view.pending = Some(request);
        view.notice = "Reading buffer events…".into();
    }

    pub(super) fn restore_buffer(
        &mut self,
        at: usize,
        pass: u64,
        selected: u32,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        if doc
            .timeline
            .buffer
            .report
            .as_ref()
            .is_none_or(|r| r.pass != pass)
        {
            doc.notice = Some("This schedule expired. Run the buffer analysis again.".into());
            return;
        }
        let view = &mut doc.timeline.buffer;
        view.visible = true;
        view.notice.clear();
        if let Some(id) = view.pending.take() {
            self.stop_request(id);
        }
        self.choose_task(AnalyzeTask::Statistics, out);
        self.select_buffer(at, selected, out);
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
