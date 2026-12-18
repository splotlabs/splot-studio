// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The preview is read-only. Retain the selected evidence until Jobs takes it.

use super::{Delivery, Outcome, Role, Route, Session, Worker, ending_text};
use crate::export_jobs::ExportSource;
use studio_domain::compare::{Side, scan::ScanOutcome};
use studio_domain::protocol::{Command, Event};
use studio_domain::reduction::{Predicate, ReductionPreview, ReductionRequest};

#[derive(Default)]
pub(super) struct Reduction {
    pub worker: Option<Worker>,
    generation: u64,
    selection: Option<(u64, ReductionRequest)>,
    preview: Option<ReductionPreview>,
    message: String,
    stopping: bool,
}

fn redraw() -> Outcome {
    Outcome {
        analysis: true,
        ..Outcome::nothing()
    }
}

impl Session {
    fn reduction_target(&self) -> Option<(u64, ReductionRequest)> {
        let doc = self.analysis.shown()?;
        let (codec_revision, predicate) = match doc.tab() {
            2 => {
                let (_, summary) = doc.evidence.validation.as_ref()?;
                if !summary.complete()
                    || summary.context.is_some()
                    || summary.buffer.is_some()
                    || doc.evidence.running.is_some()
                {
                    return None;
                }
                let (_, finding) = doc.evidence.selected_finding()?;
                (
                    summary.codec_revision.clone(),
                    Predicate::Diagnostic {
                        // Analyze adds index locations after native validation. The verified
                        // prefix preserves the OBU at the absolute diagnostic byte.
                        finding: studio_domain::validation::Finding {
                            stream_offset: None,
                            extended_layer_id: None,
                            ..finding.clone()
                        },
                        strict: summary.strict,
                    },
                )
            }
            crate::analysis::references::TAB => {
                let side = self.mismatch_analysis_side()?;
                let ScanOutcome::FirstMismatch { sample } = self.first_difference()?.outcome else {
                    return None;
                };
                let (_, plan) = self.extraction()?;
                let target = match side {
                    Side::A => sample.output_a,
                    Side::B => sample.output_b,
                };
                if plan.last_index() != Some(target) {
                    return None;
                }
                (
                    plan.codec_revision.clone(),
                    Predicate::Difference {
                        scan: Box::new(self.difference_request().ok()?),
                        side,
                        sample,
                        coded_offset: plan.query.coded_offset,
                    },
                )
            }
            _ => return None,
        };
        let request = ReductionRequest {
            source: ExportSource::from_document(doc)?.source,
            codec_revision,
            predicate,
        };
        request.supported().then_some((doc.id(), request))
    }

    /// The action and status for the current finding or comparison output.
    #[must_use]
    pub(crate) fn reduction_status(&self) -> (bool, bool, bool, &str) {
        let state = &self.reduction;
        let target = self.reduction_target();
        let same = target.is_some() && state.selection == target;
        let busy = state.worker.is_some();
        (
            target.is_some() || busy,
            busy,
            same && state.preview.is_some(),
            if same || busy { &state.message } else { "" },
        )
    }

    /// A preview for the current source, evidence and comparison only.
    #[must_use]
    pub fn reduction_preview(&self) -> Option<(&ReductionRequest, &ReductionPreview)> {
        let selected = self.reduction.selection.as_ref()?;
        if self.reduction_target().as_ref() != Some(selected) {
            return None;
        }
        Some((&selected.1, self.reduction.preview.as_ref()?))
    }

    /// Search in a separate inspect process. Send no output paths.
    pub fn preview_reduction(&mut self) -> Outcome {
        if self.shut_down || self.reduction.worker.is_some() {
            return Outcome::nothing();
        }
        let Some((id, request)) = self.reduction_target() else {
            return Outcome::nothing();
        };
        let generation = self.reduction.generation + 1;
        let mut state = Reduction {
            generation,
            selection: Some((id, request.clone())),
            ..Default::default()
        };
        let result = self
            .spawn_as(Role::Inspect, Route::Reduction(generation))
            .and_then(|mut worker| {
                worker
                    .send(
                        1,
                        Command::PreviewReduction {
                            request: Box::new(request),
                        },
                    )
                    .map_err(|why| format!("Cannot start the search. {why}"))?;
                Ok(worker)
            });
        match result {
            Ok(worker) => {
                state.worker = Some(worker);
                state.message = "Checking shorter cases in memory…".into();
            }
            Err(why) => state.message = why,
        }
        self.reduction = state;
        redraw()
    }

    /// Discard a result even if the worker finished before it received the stop.
    pub fn stop_reduction(&mut self) -> Outcome {
        let state = &mut self.reduction;
        let Some(worker) = &mut state.worker else {
            return Outcome::nothing();
        };
        state.stopping = true;
        state.message = "Stopping the search…".into();
        if worker
            .send(2, Command::CancelReduction { search: 1 })
            .is_err()
        {
            state.worker = None;
            state.message = "The search stopped. Studio saved no file.".into();
        }
        redraw()
    }

    pub(super) fn deliver_reduction(&mut self, generation: u64, delivery: Delivery) -> Outcome {
        if generation != self.reduction.generation || self.reduction.worker.is_none() {
            return Outcome::nothing();
        }
        let current = self.reduction_target();
        let state = &mut self.reduction;
        let message = match delivery {
            Delivery::Event(envelope) if envelope.request_id == 1 => match envelope.body {
                Event::ReductionReady { preview }
                    if !state.stopping
                        && state.selection == current
                        && current
                            .as_ref()
                            .is_some_and(|(_, request)| preview.matches(request)) =>
                {
                    let text = format!(
                        "Units {}–{} · {} bytes · {} tried · 1 accepted · Checked twice.",
                        preview.first, preview.last, preview.digest.bytes, preview.attempted
                    );
                    state.preview = Some(preview);
                    text
                }
                Event::Failed { failure, .. } => failure.message,
                Event::Error { message, .. } => message,
                Event::Cancelled | Event::ReductionReady { .. } => {
                    "Search stopped or selection changed. Studio saved no file.".into()
                }
                _ => return Outcome::nothing(),
            },
            Delivery::Ended(ending) => ending_text(&ending),
            _ => return Outcome::nothing(),
        };
        state.worker = None;
        state.message = message;
        redraw()
    }
}
