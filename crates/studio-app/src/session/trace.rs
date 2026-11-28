// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The decision trace controls of the session: edits of the capture draft,
//! and the engine process that checks the trace file of a converted file.

use std::time::Instant;

use studio_domain::protocol::Command;
use studio_domain::trace::TraceRequest;

use super::{Changed, Delivery, Outcome, Role, Route, Session, ending_text};
use crate::state::Intent;
use crate::trace::{self, Input, Trace};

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
    /// converted file. Dropping the earlier process stops its read.
    fn trace_verify(&mut self) -> Outcome {
        let Some((item, job)) = self.state.trace_job() else {
            return Outcome::nothing();
        };
        self.trace_worker = None;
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
        let changed = match delivery {
            Delivery::Event(envelope) => self.trace.event(envelope.request_id, envelope.body),
            Delivery::Ended(ending) => {
                self.trace_worker = None;
                self.trace.interrupted(&ending_text(&ending))
            }
            _ => false,
        };
        if !changed {
            return Outcome::nothing();
        }
        // One process answers one check.
        self.trace_worker = None;
        Outcome {
            changed: Changed::Phase,
            ..Outcome::nothing()
        }
    }
}
