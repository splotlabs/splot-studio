// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The decision trace controls of the session: edits of the capture draft,
//! and the engine process that checks the trace file of a converted file.

use std::time::Instant;

use studio_domain::protocol::Command;
use studio_domain::trace::{TraceAssociation, TraceRequest};

use super::{Changed, Delivery, Outcome, Role, Route, Session, ending_text};
use crate::queue::ItemId;
use crate::state::Intent;
use crate::trace::{self, Input, Trace, Verdict};

impl Session {
    /// The answer to the last edit and the check of a trace file.
    #[must_use]
    pub const fn trace(&self) -> &Trace {
        &self.trace
    }

    /// Something the user did in the trace controls.
    pub fn trace_input(&mut self, input: Input, now: Instant) -> Outcome {
        let current = self.state.visible_trace();
        let edited = match input {
            Input::Verify => return self.trace_verify(),
            Input::Toggle(on) => Ok(on.then(TraceRequest::default)),
            Input::Edit { id, text } => {
                trace::edit(current.unwrap_or_default(), &id, &text).map(Some)
            }
            Input::Kind { id, on } => {
                Ok(Some(trace::set_kind(current.unwrap_or_default(), &id, on)))
            }
        };
        let mut outcome = match edited {
            Ok(request) => {
                self.trace.answered(None);
                self.dispatch(Intent::TraceEdited(request), now)
            }
            Err(error) => {
                self.trace.answered(Some(error));
                Outcome::nothing()
            }
        };
        outcome.changed = Changed::Phase;
        outcome
    }

    /// Asks a new inspect process to check the trace file of the selected
    /// converted file.
    fn trace_verify(&mut self) -> Outcome {
        let job = self.state.trace_job();
        self.verify_trace_job(job)
    }

    /// Asks a new inspect process to check the trace file of `job`.
    /// Dropping the earlier process stops its read and ends the inspector
    /// of its trace.
    pub(super) fn verify_trace_job(&mut self, job: Option<(ItemId, TraceAssociation)>) -> Outcome {
        let Some((item, job)) = job else {
            return Outcome::nothing();
        };
        self.trace_worker = None;
        self.trace_pair = None;
        self.decisions.detach();
        let request = self.trace.begin(item);
        let spawn = self.trace_workers_started;
        self.trace_workers_started += 1;
        let started = self
            .spawn_as(Role::Inspect, Route::Trace(spawn))
            .and_then(|mut worker| {
                worker
                    .send(request, Command::TraceAssociate { job: Box::new(job) })
                    .map_err(|error| format!("Cannot send the request. {error}"))?;
                Ok(worker)
            });
        match started {
            Ok(worker) => self.trace_worker = Some((spawn, worker)),
            Err(error) => {
                self.trace.interrupted(&error);
            }
        }
        Outcome {
            changed: Changed::Phase,
            decisions: true,
            ..Outcome::nothing()
        }
    }

    pub(super) fn deliver_trace(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        if self
            .trace_worker
            .as_ref()
            .is_none_or(|(current, _)| *current != spawn)
        {
            return Outcome::nothing();
        }
        if self.trace_pair.is_some() {
            return self.deliver_pair(delivery);
        }
        let checked = match delivery {
            Delivery::Event(envelope) if self.trace.awaits(envelope.request_id) => {
                self.trace.event(envelope.request_id, envelope.body)
            }
            // Other answers are reads of the attached trace.
            Delivery::Event(envelope) => {
                let (changed, effects) = self.decisions.event(envelope.request_id, envelope.body);
                self.send_decisions(effects);
                return Outcome {
                    decisions: changed,
                    ..Outcome::nothing()
                };
            }
            Delivery::Ended(ending) => {
                self.trace_worker = None;
                let why = ending_text(&ending);
                let interrupted = self.trace.interrupted(&why);
                if self.decisions.attached().is_some() || self.decisions.waiting() {
                    self.decisions
                        .refused(format!("The process that holds the trace ended. {why}"));
                }
                return Outcome {
                    changed: if interrupted {
                        Changed::Phase
                    } else {
                        Changed::Nothing
                    },
                    decisions: true,
                    ..Outcome::nothing()
                };
            }
            _ => false,
        };
        if !checked {
            return Outcome::nothing();
        }
        if let Some((item, summary)) = self.trace.attached() {
            // The process keeps the trace for the inspector.
            let effects = self.decisions.attach(item, Box::new(summary.clone()));
            self.send_decisions(effects);
        } else {
            // One process answers one check that does not attach.
            self.trace_worker = None;
            let why = match self.trace.last_verdict() {
                Some(Verdict::Refused(refusal)) => crate::trace::refusal_text(refusal),
                Some(Verdict::Stopped(why)) => why.clone(),
                _ => String::new(),
            };
            if self.decisions.waiting() {
                self.decisions
                    .refused(format!("Studio did not attach the trace. {why}"));
            } else if self.decisions.attached().is_some() {
                self.decisions.detach();
            }
        }
        Outcome {
            changed: Changed::Phase,
            decisions: true,
            ..Outcome::nothing()
        }
    }
}
