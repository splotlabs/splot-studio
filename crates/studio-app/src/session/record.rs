// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Answers the temporary files that engine processes announce.
//!
//! An engine process writes nothing to an announced file before
//! [`Command::TempRecorded`] names it. The session sends that answer when
//! the journal writer has saved a journal that holds the file: the wait is on
//! the writer thread, never on this one. A session that saves no journal (no
//! data folder, or a newer journal) answers at once, as the app-process
//! report writers save without a record then.
//!
//! A journal that cannot be encoded or written does not stop the work of the
//! user. The session lets the process continue and shows the caution of the
//! app-process writers ([`crate::present::unrecorded`]) for that job or
//! report. Only a file that the state does not hold gets a failure: the
//! process then removes it and ends the job or the report.
//!
//! Decoded exports do not use this answer: their worker waits for
//! [`Command::ExportProceed`], which the session sends after a confirmed
//! journal write that names all their files.

use std::path::Path;
use std::sync::Arc;

use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, Envelope, Event};

use super::{Delivery, Outcome, Route, Session, Worker};

/// An answer that waits for a journal write.
pub(super) struct Pending {
    key: u64,
    /// The route of the process that announced the file.
    route: Route,
    request: u64,
    partial: WirePath,
}

/// The request ID and the file of an announcement in `delivery`.
pub(super) fn announced(delivery: &Delivery) -> Option<(u64, WirePath)> {
    let Delivery::Event(Envelope {
        request_id, body, ..
    }) = delivery
    else {
        return None;
    };
    match body {
        Event::Working { partial }
        | Event::BatchExportPrepared { partial, .. }
        | Event::CompareMetricsExportPrepared { partial, .. } => {
            Some((*request_id, partial.clone()))
        }
        _ => None,
    }
}

impl Session {
    /// Answers the announcement of `partial` by the process of `route` once
    /// a journal that holds it is on disk, or once the journal failed. Call
    /// it after the delivery of the announcement. A file that the state did
    /// not take gets a failure: the process removes it and ends the job or
    /// the report.
    pub(super) fn acknowledge_temp(&mut self, route: Route, request: u64, partial: WirePath) {
        if !self.announcer_current(route) {
            return;
        }
        if !self.holds_temp(route, &partial) {
            let failure = "Studio did not take the announced temporary file.".to_owned();
            self.send_recorded(route, request, partial, Some(failure));
            return;
        }
        if self.journal.is_none() {
            self.send_recorded(route, request, partial, None);
            return;
        }
        // Submits the state that holds the file, unless it is already submitted.
        if !self.persist() {
            self.unrecorded(route, "Studio could not encode the journal.".to_owned());
            self.send_recorded(route, request, partial, None);
            return;
        }
        let Some(writer) = &self.journal else {
            return;
        };
        let key = self.records_made;
        self.records_made += 1;
        self.records.push(Pending {
            key,
            route,
            request,
            partial,
        });
        let post = Arc::clone(&self.post);
        writer.after_write(move |result| {
            post(Route::TempRecorded(key), Delivery::JournalSaved(result));
        });
    }

    /// The journal write that answer `key` waits for ended.
    pub(super) fn temp_journalled(&mut self, key: u64, delivery: Delivery) -> Outcome {
        let Delivery::JournalSaved(result) = delivery else {
            return Outcome::nothing();
        };
        if let Some(at) = self.records.iter().position(|pending| pending.key == key) {
            let Pending {
                route,
                request,
                partial,
                ..
            } = self.records.swap_remove(at);
            // A process that ended waits for nothing. A worker ignores the
            // answer to a job that ended meanwhile.
            if self.announcer_current(route) {
                let failure = if self.holds_temp(route, &partial) {
                    if let Err(why) = result {
                        self.unrecorded(route, why);
                    }
                    None
                } else {
                    Some("Studio let go of the temporary file before its record was saved.".into())
                };
                self.send_recorded(route, request, partial, failure);
            }
        }
        Outcome::nothing()
    }

    /// Keeps `why` for the caution of the job or report of `route`, whose
    /// temporary file has no record in the journal.
    fn unrecorded(&mut self, route: Route, why: String) {
        match route {
            Route::Job(id) => self.state.unrecorded(id, why),
            Route::Batch(_) => self.batch.unrecorded(why),
            Route::Metrics(_) => self.metrics.unrecorded(why),
            _ => {}
        }
    }

    fn announcer_current(&self, route: Route) -> bool {
        match route {
            Route::Job(id) => current(self.job.as_ref(), id),
            Route::Batch(spawn) => current(self.batch_worker.as_ref(), spawn),
            Route::Metrics(spawn) => current(self.metrics_worker.as_ref(), spawn),
            _ => false,
        }
    }

    fn holds_temp(&self, route: Route, partial: &WirePath) -> bool {
        let Ok(path) = partial.to_path_buf() else {
            return false;
        };
        let named = |held: Option<(&Path, &Path)>| held.is_some_and(|(file, _)| file == path);
        match route {
            Route::Job(id) => self.state.holds_partial(id, &path),
            Route::Batch(_) => named(self.batch.partial()),
            Route::Metrics(_) => named(self.metrics.partial()),
            _ => false,
        }
    }

    fn send_recorded(
        &mut self,
        route: Route,
        request: u64,
        partial: WirePath,
        failure: Option<String>,
    ) {
        let worker = match route {
            Route::Job(_) => self.job.as_mut(),
            Route::Batch(_) => self.batch_worker.as_mut(),
            Route::Metrics(_) => self.metrics_worker.as_mut(),
            _ => None,
        };
        if let Some((_, worker)) = worker
            && worker
                .send(request, Command::TempRecorded { partial, failure })
                .is_err()
        {
            // A process that cannot read its answer ends by itself.
            worker.close_input();
        }
    }
}

fn current(worker: Option<&(u64, Worker)>, number: u64) -> bool {
    worker.is_some_and(|(current, _)| *current == number)
}
