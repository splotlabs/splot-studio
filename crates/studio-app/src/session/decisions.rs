// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Encoder Decisions inspector of the session: its reads go to the
//! inspect process that attached the trace, a decoded block of Analyze
//! leads to its decisions, and a coding leads back to its bytes in Analyze.

use std::time::Instant;

use studio_domain::analysis::SourceDigest;
use studio_domain::trace::TraceAssociation;

use super::{Outcome, Session};
use crate::analysis::{Document, Origin};
use crate::decisions::{self, Decisions, Input, Place, text};
use crate::investigation::{Bookmark, MAX_LABEL, Target, clean};
use crate::queue::ItemId;

impl Session {
    /// The Encoder Decisions inspector.
    #[must_use]
    pub const fn decisions(&self) -> &Decisions {
        &self.decisions
    }

    /// Something the user did in the inspector, or the Explain action of
    /// a decoded block in Analyze.
    pub fn decisions_input(&mut self, input: Input, now: Instant) -> Outcome {
        let mut outcome = Outcome {
            decisions: true,
            ..Outcome::nothing()
        };
        if self.shut_down {
            return outcome;
        }
        if let Some(result) = self.pair_action(&input, now) {
            return result;
        }
        match input {
            Input::JobTrace(id, second) => return self.pick_trace(id, second),
            Input::OpenFromAnalyze => self.open_decisions_from_analyze(&mut outcome),
            Input::ExplainBlock => self.explain_block(&mut outcome),
            Input::ShowBytes => outcome.merge(self.show_decision_bytes(now)),
            Input::Bookmark => self.bookmark_decision(),
            input => {
                let effects = self.decisions.input(input);
                self.send_decisions(effects);
            }
        }
        outcome
    }

    /// The plain text explanation of the selection of the inspector.
    #[must_use]
    pub fn decisions_explanation(&self, app_version: &str) -> Option<String> {
        if let Some(pair) = self.decisions.pair() {
            return pair.report();
        }
        let source =
            crate::trace::SourceMatch::of_item(&self.state, self.decisions.attached()?.item);
        text::explanation(&self.decisions, app_version, source)
    }

    /// Shows what an export said.
    pub fn decisions_said(&mut self, (text, problem): (String, bool)) -> Outcome {
        self.decisions.say(text, problem);
        Outcome {
            decisions: true,
            ..Outcome::nothing()
        }
    }

    /// Opens the inspector at a bookmarked place of the attached trace.
    pub(super) fn decisions_go_to(&mut self, place: Place) -> Outcome {
        let effects = self.decisions.go_to(place);
        self.send_decisions(effects);
        Outcome {
            decisions: true,
            ..Outcome::nothing()
        }
    }

    pub(super) fn send_decisions(&mut self, effects: Vec<decisions::Effect>) {
        if effects.is_empty() {
            return;
        }
        let Some((_, worker)) = &mut self.trace_worker else {
            self.decisions
                .refused("No process holds the trace. Use Verify Trace again.".into());
            return;
        };
        for effect in effects {
            if let Err(error) = worker.send(effect.request_id, effect.command) {
                self.decisions
                    .refused(format!("Studio cannot read the trace. {error}"));
                return;
            }
        }
    }

    /// The trace job of the converted file that document `doc` shows.
    fn result_trace(&self, doc: &Document) -> Option<(ItemId, TraceAssociation)> {
        let Origin::Result(result) = doc.origin() else {
            return None;
        };
        self.state.trace_job_of(result.item)
    }

    fn attached_output(&self, digest: &SourceDigest) -> bool {
        self.decisions
            .attached()
            .is_some_and(|attached| attached.is_output(digest))
    }

    /// Whether the currently shown Analyze document has an attached or recorded
    /// encoder decision trace that can be opened from Inspect.
    #[must_use]
    pub fn can_open_decisions_in_analyze(&self) -> bool {
        let Some(doc) = self.analysis.shown() else {
            return false;
        };
        if self.can_return_to_pair() {
            return true;
        }
        let Some(digest) = doc.digest() else {
            return false;
        };
        self.attached_output(digest) || self.result_trace(doc).is_some()
    }

    fn open_decisions_from_analyze(&mut self, outcome: &mut Outcome) {
        let Some(doc) = self.analysis.shown() else {
            return;
        };
        let Some(digest) = doc.digest().cloned() else {
            return;
        };
        if self.attached_output(&digest) {
            let effects = self.decisions.input(Input::Open);
            self.send_decisions(effects);
        } else if let Some(job) = self.result_trace(doc) {
            outcome.merge(self.verify_trace_job(Some(job)));
            self.decisions.wait_open(digest);
            if self.trace_worker.is_none() {
                let why = match self.trace.last_verdict() {
                    Some(crate::trace::Verdict::Stopped(why)) => why.clone(),
                    _ => String::new(),
                };
                self.decisions
                    .refused(format!("Studio cannot check the trace. {why}"));
            }
        }
    }

    /// Why the selected decoded block cannot show its encoder decisions now,
    /// or `None` when it can.
    #[must_use]
    pub fn explain_refusal(&self) -> Option<&'static str> {
        let Some(doc) = self.analysis.shown() else {
            return Some("Open the output in Analyze first.");
        };
        if self.analysis.selected_block().is_none() {
            return Some("Select a block of the decoder overlay first.");
        }
        let Some(digest) = doc.digest() else {
            return Some("Studio must read the stream to its end first.");
        };
        if self.attached_output(digest) || self.result_trace(doc).is_some() {
            return None;
        }
        Some(
            "No verified decision trace names this stream. Encode it with Capture encoder \
             decisions, then use Verify Trace on the converted file.",
        )
    }

    fn explain_block(&mut self, outcome: &mut Outcome) {
        if self.explain_refusal().is_some() {
            return;
        }
        let (Some((coded_offset, block)), Some(doc)) =
            (self.analysis.selected_block(), self.analysis.shown())
        else {
            return;
        };
        let Some(digest) = doc.digest().cloned() else {
            return;
        };
        if self.attached_output(&digest) {
            let effects = self.decisions.explain(coded_offset, block);
            self.send_decisions(effects);
        } else {
            // The trace of the converted file is checked first.
            let job = self.result_trace(doc);
            outcome.merge(self.verify_trace_job(job));
            self.decisions.wait(coded_offset, block, digest);
            if self.trace_worker.is_none() {
                let why = match self.trace.last_verdict() {
                    Some(crate::trace::Verdict::Stopped(why)) => why.clone(),
                    _ => String::new(),
                };
                self.decisions
                    .refused(format!("Studio cannot check the trace. {why}"));
            }
        }
    }

    /// Selects the bytes of the selected coding in the Analyze document
    /// that has the output of the trace.
    fn show_decision_bytes(&mut self, now: Instant) -> Outcome {
        let Some(attached) = self.decisions.attached() else {
            return Outcome::nothing();
        };
        let Some(range) = self.decisions.codings.current().and_then(|c| c.bytes) else {
            self.decisions
                .say("This coding has no bytes in the output.", true);
            return Outcome::nothing();
        };
        let name = text::output_name(&attached.summary);
        let at = self.analysis.documents().iter().position(|doc| {
            doc.digest()
                .is_some_and(|digest| attached.is_output(digest))
        });
        let Some(at) = at else {
            self.decisions.say(
                format!(
                    "Open the output {name} in Analyze and let Studio read it to its end. \
                     Studio then selects these bytes."
                ),
                true,
            );
            return Outcome::nothing();
        };
        self.decisions.input(Input::Close);
        let mut outcome = self.show_place(at, range.offset, None, now);
        if self.analysis.workbench().task == crate::analysis::AnalyzeTask::Statistics {
            outcome.merge(self.analysis_input(crate::analysis::Input::ChooseTask(0)));
        }
        if self.analysis.workbench().task == crate::analysis::AnalyzeTask::Inspect {
            outcome.merge(self.analysis_input(crate::analysis::Input::SetInspectBytesOpen(true)));
        } else if !self.analysis.bytes_visible(at) {
            outcome.merge(self.analysis_input(crate::analysis::Input::ToggleBytes));
        }
        outcome
    }

    fn bookmark_decision(&mut self) {
        let (Some(attached), Some(place)) = (self.decisions.attached(), self.decisions.place())
        else {
            return;
        };
        let mut element = self
            .decisions
            .codings
            .current()
            .map_or_default(|coding| text::coding_row(coding).label);
        if let Some(superblock) = self.decisions.superblocks.current() {
            element = format!(
                "{element} · superblock {}",
                text::block(&superblock.search.block)
            );
        }
        if let Some(row) = self.decisions.events.current() {
            element = format!("{element} · {}", text::event_row(&row.event).label);
        }
        let target = Target::Decision {
            name: text::output_name(&attached.summary),
            digest: SourceDigest {
                sha256: attached.summary.output.sha256.clone(),
                bytes: attached.summary.output.bytes,
            },
            request: attached.summary.request,
            coding: place.coding,
            superblock: place.superblock,
            event: place.event.map(|(index, _)| index),
            block: place.event.map(|(_, block)| block),
            element: clean(&element, MAX_LABEL, false),
        };
        let before = self.investigation.record().bookmarks.len();
        self.investigation.add(Bookmark {
            note: String::new(),
            target,
        });
        if self.investigation.record().bookmarks.len() > before {
            self.decisions
                .say("Studio added a bookmark to the investigation.", false);
        } else {
            self.decisions.say(
                self.investigation
                    .status()
                    .map_or_else(String::new, |(text, _)| text.to_owned()),
                true,
            );
        }
        self.persist();
    }
}
