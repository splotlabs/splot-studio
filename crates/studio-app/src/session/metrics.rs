// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Owns the inspect process that measures the comparison. The process stays
//! while it measures and while it holds the rows for a report. Letting it go
//! closes its input, which stops its work.

use std::path::Path;

use studio_domain::compare::Position;
use studio_domain::protocol::{Command, Event};

use super::{Delivery, Outcome, Role, Route, Session, UiEffect, ending_text};
use crate::compare::Status;
use crate::metrics::{Effect, Input, Metrics};
use crate::queue::PartialFate;
use crate::recovery;

impl Session {
    /// The quality measurement of the comparison.
    #[must_use]
    pub const fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Whether an inspect process measures or holds a measurement, for
    /// tests of its lifecycle.
    #[must_use]
    pub const fn measuring(&self) -> bool {
        self.metrics_worker.is_some()
    }

    /// The user did something in the metrics section.
    pub fn metrics_input(&mut self, input: Input) -> Outcome {
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        // A pick of a row moves the pictures to it, also when the row was
        // selected before and the pictures moved since.
        let picks = matches!(
            input,
            Input::Select(_) | Input::SelectAt(_) | Input::Step(_)
        );
        let effects = match input {
            Input::Measure => {
                let session = match self.compare.status() {
                    Status::Ready(session) => Some(session),
                    _ => None,
                };
                self.metrics.measure(session)
            }
            Input::Stop => self.metrics.stop(),
            Input::Select(index) => {
                self.metrics.select(index);
                Vec::new()
            }
            Input::SelectAt(share) => {
                if let Some(index) = crate::present::metrics::row_at(&self.metrics, share) {
                    self.metrics.select(index);
                }
                Vec::new()
            }
            Input::Step(step) => {
                self.metrics.step(step);
                Vec::new()
            }
            Input::Export(format) => {
                if let Some(file_name) = self.metrics.ask_export(format) {
                    outcome.ui.push(UiEffect::ShowMetricsSaveDialog {
                        file_name: file_name.to_owned(),
                        format,
                    });
                }
                Vec::new()
            }
        };
        self.run_metrics(effects);
        if picks {
            outcome.pictures = self.show_selected_pair();
        }
        outcome.compare = self.metrics.take_dirty();
        outcome
    }

    /// The picture views of the comparison show the selected pair: its
    /// output of side A and its output of side B. Returns whether they changed.
    fn show_selected_pair(&mut self) -> bool {
        let Some(row) = self.metrics.selected_row() else {
            return false;
        };
        let position = Position {
            a: Some(row.a),
            b: Some(row.b),
        };
        self.seek_comparison(position).pictures
    }

    /// The Save dialog of a metric report closed. `None` means that it was cancelled.
    pub fn metrics_export_picked(&mut self, destination: Option<&Path>) -> Outcome {
        let effects = self.metrics.export(destination);
        self.run_metrics(effects);
        Outcome {
            compare: self.metrics.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// Drops a measurement that the comparison no longer owns. Every change
    /// of the comparison calls this.
    pub(super) fn sync_metrics(&mut self) {
        let identity = match self.compare.status() {
            Status::Ready(session) => session.identity(),
            _ => None,
        };
        let effects = self.metrics.sync(identity.as_ref());
        self.run_metrics(effects);
    }

    pub(super) fn deliver_metrics(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        if self
            .metrics_worker
            .as_ref()
            .is_none_or(|(current, _)| *current != spawn)
        {
            return Outcome::nothing();
        }
        match delivery {
            Delivery::Event(envelope) => {
                let ended = matches!(envelope.body, Event::CompareMeasured { .. });
                let effects = self.metrics.event(envelope.request_id, envelope.body);
                self.run_metrics(effects);
                if ended {
                    // The journal keeps the last ended measurement.
                    self.persist();
                }
            }
            Delivery::Ended(ending) => {
                self.metrics_worker = None;
                let kept = self.cleanup_metrics_partial();
                self.metrics
                    .interrupted(&format!("{}{kept}", ending_text(&ending)));
            }
            _ => return Outcome::nothing(),
        }
        Outcome {
            compare: self.metrics.take_dirty(),
            ..Outcome::nothing()
        }
    }

    pub(super) fn run_metrics(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Stop => {
                    // Dropping the worker ends its input. It stops and exits.
                    self.metrics_worker = None;
                    let _ = self.cleanup_metrics_partial();
                }
                Effect::Start(id, request) => {
                    // A new process: the old one and its export end.
                    self.metrics_worker = None;
                    let _ = self.cleanup_metrics_partial();
                    let spawn = self.metrics_workers_started;
                    self.metrics_workers_started += 1;
                    match self.spawn_as(Role::Inspect, Route::Metrics(spawn)) {
                        Ok(worker) => self.metrics_worker = Some((spawn, worker)),
                        Err(error) => {
                            self.metrics.interrupted(&error);
                            continue;
                        }
                    }
                    self.send_metrics(id, Command::CompareMeasure { request });
                }
                Effect::Send(id, command) => self.send_metrics(id, *command),
            }
        }
        if !self.metrics.needs_worker() {
            self.metrics_worker = None;
        }
    }

    fn send_metrics(&mut self, id: u64, command: Command) {
        let sent = match &mut self.metrics_worker {
            Some((_, worker)) => worker
                .send(id, command)
                .map_err(|error| format!("Cannot send the request. {error}")),
            None => Err("The engine process is not running.".to_owned()),
        };
        if let Err(error) = sent {
            self.metrics_worker = None;
            self.metrics.interrupted(&error);
        }
    }

    /// Removes the temporary file of a report that the engine did not finish.
    pub(super) fn cleanup_metrics_partial(&mut self) -> String {
        let Some((partial, destination)) = self.metrics.take_partial() else {
            return String::new();
        };
        match recovery::remove_partial(&partial, &destination) {
            PartialFate::Kept { path, reason } => format!(
                " Studio kept the temporary report at {}. {reason}",
                path.display()
            ),
            _ => String::new(),
        }
    }
}
