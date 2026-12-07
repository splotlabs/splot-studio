// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::{collections::VecDeque, sync::Arc, time::Instant};

use studio_domain::job::{Failure, FailureCode, JobSpec, SourceFacts};
use studio_domain::options::{EffectiveOption, MAX_OPTIONS_PAGE_ITEMS};
use studio_domain::protocol::{BuildIdentity, Command, Event};

use crate::activity;
use crate::engine::Delivery;
use crate::state::Intent;

use super::{HELLO_ID, Outcome, Route, Session};
use crate::queue::ItemId;

// A reply can carry four rows. Limit the total across all pages too.
const MAX_POLICY_OPTIONS: u32 = 512;

pub(super) struct Request {
    pub(super) item: Option<ItemId>,
    pub(super) job: JobSpec,
    pub(super) source: SourceFacts,
}

pub(super) struct Preflight {
    pub(super) id: u64,
    pub(super) request: Request,
    policy: Vec<EffectiveOption>,
    total: Option<u32>,
}

pub(super) enum Next {
    Send(Box<Command>),
    Ready(Vec<EffectiveOption>),
    Failed(Failure),
    /// The worker ended: the job is lost, as after a kill in the encode.
    Lost(String),
    Ignore,
}

impl Request {
    /// Whether the source is not the file that the job was submitted for.
    fn source_changed(&self) -> bool {
        self.source.fingerprint != self.job.fingerprint
    }
}

impl Preflight {
    pub(super) const fn new(id: u64, request: Request) -> Self {
        Self {
            id,
            request,
            policy: Vec::new(),
            total: None,
        }
    }

    pub(super) fn handle(&mut self, delivery: Delivery) -> Next {
        match delivery {
            Delivery::Event(reply) if reply.request_id == super::HELLO_ID => match reply.body {
                Event::Hello { capabilities, .. }
                    if capabilities.options.is_some()
                        && capabilities.options == self.request.job.identity =>
                {
                    self.query()
                }
                _ => {
                    failure("The engine or encoder option schema changed. Refresh the submission.")
                }
            },
            Delivery::Event(reply) if reply.request_id == self.id => match reply.body {
                Event::OptionsResolved {
                    first,
                    total,
                    values,
                } => {
                    let end = usize::try_from(first)
                        .ok()
                        .and_then(|first| first.checked_add(values.len()));
                    if total > MAX_POLICY_OPTIONS
                        || first as usize != self.policy.len()
                        || self.total.is_some_and(|previous| previous != total)
                        || values.is_empty()
                        || values.len() > MAX_OPTIONS_PAGE_ITEMS as usize
                        || end.is_none_or(|end| end > total as usize)
                    {
                        return failure("The engine sent an invalid encoder policy page.");
                    }
                    self.total = Some(total);
                    self.policy.extend(values);
                    if self.policy.len() == total as usize {
                        Next::Ready(std::mem::take(&mut self.policy))
                    } else {
                        self.query()
                    }
                }
                Event::OptionsFailed { error } => {
                    failure(format!("{}: {}", error.field, error.message))
                }
                Event::Error { message, .. } => failure(message),
                _ => failure("The engine sent an unexpected preflight reply."),
            },
            Delivery::Ended(ending) => Next::Lost(super::ending_text(&ending)),
            _ => Next::Ignore,
        }
    }

    pub(super) fn query(&self) -> Next {
        let Some(identity) = &self.request.job.identity else {
            return failure("The engine does not report an encoder option schema.");
        };
        if self.request.source_changed()
            || self.request.source.video_stream != self.request.job.video_stream
        {
            return failure("The source changed after submission. Add the source again.");
        }
        let Ok(first) = u32::try_from(self.policy.len()) else {
            return failure("The engine option policy exceeds the supported size.");
        };
        Next::Send(Box::new(Command::ResolveOptions {
            schema: identity.schema,
            source: Box::new(self.request.source.clone()),
            settings: self.request.job.settings.clone(),
            first,
            count: MAX_OPTIONS_PAGE_ITEMS,
        }))
    }
}

fn failure(message: impl Into<String>) -> Next {
    Next::Failed(Failure {
        code: FailureCode::InvalidSettings,
        message: message.into(),
    })
}

impl Session {
    pub(super) fn begin_preflight(
        &mut self,
        id: u64,
        job: JobSpec,
        pending: &mut VecDeque<Intent>,
    ) {
        let source = self
            .state
            .items()
            .iter()
            .find(|item| item.attempt().is_some_and(|attempt| attempt.request == id))
            .and_then(crate::queue::Item::facts)
            .cloned();
        let started = source
            .ok_or_else(|| "The submitted source has no probe result.".to_owned())
            .and_then(|source| {
                if source.fingerprint != job.fingerprint {
                    // The probe read the file at its canonical path.
                    self.changed_files
                        .observe(&job.source, source.file.as_ref(), None, 0);
                }
                if source.fingerprint != job.fingerprint || source.video_stream != job.video_stream
                {
                    return Err("The source changed after submission. Add the source again.".into());
                }
                let mut worker = self.spawn(Route::Job(id))?;
                worker
                    .send(
                        HELLO_ID,
                        Command::Hello {
                            client: BuildIdentity {
                                name: crate::APP_NAME.to_owned(),
                                version: env!("CARGO_PKG_VERSION").to_owned(),
                            },
                        },
                    )
                    .map_err(|error| error.to_string())?;
                Ok((worker, source))
            });
        match started {
            Ok((worker, source)) => {
                self.preflight_queue = self
                    .state
                    .items()
                    .iter()
                    .filter(|item| self.state.queued(item))
                    .filter_map(|item| {
                        let submission = item.submitted.as_ref()?;
                        let source = item.facts()?;
                        (submission.policy.is_empty()).then(|| Request {
                            item: Some(item.id()),
                            job: submission.job.clone(),
                            source: source.clone(),
                        })
                    })
                    .collect();
                self.preflight = Some(Preflight::new(
                    id,
                    Request {
                        item: None,
                        job,
                        source,
                    },
                ));
                self.job = Some((id, worker));
            }
            Err(detail) => pending.push_back(Intent::Job {
                id,
                input: activity::Input::WorkerEnded { detail },
            }),
        }
    }

    pub(super) fn deliver_preflight(
        &mut self,
        id: u64,
        delivery: Delivery,
        now: Instant,
    ) -> Outcome {
        let Some(preflight) = self.preflight.as_mut() else {
            return Outcome::nothing();
        };
        let next = preflight.handle(delivery);
        self.preflight_next(id, next, now)
    }

    fn preflight_next(&mut self, id: u64, next: Next, now: Instant) -> Outcome {
        let result = match next {
            Next::Ignore => return Outcome::nothing(),
            Next::Send(command) => {
                return match self.send_job(id, *command) {
                    Ok(()) => Outcome::nothing(),
                    Err(detail) => self.preflight_lost(id, detail, now),
                };
            }
            Next::Lost(detail) => return self.preflight_lost(id, detail, now),
            Next::Ready(values) => Ok(values),
            Next::Failed(failure) => Err(failure),
        };
        let Some(preflight) = self.preflight.take() else {
            return Outcome::nothing();
        };
        let mut outcome = if let Some(item) = preflight.request.item {
            self.dispatch(Intent::QueuedPolicy { item, result }, now)
        } else {
            let values = match result {
                Ok(values) => values,
                Err(failure) => return self.preflight_failed(id, failure, now),
            };
            let changed = self
                .state
                .items()
                .iter()
                .filter_map(crate::queue::Item::attempt)
                .find(|attempt| attempt.request == id)
                .is_some_and(|attempt| !attempt.policy.is_empty() && attempt.policy != values);
            if changed {
                return self.preflight_failed(id, Failure {
                    code: FailureCode::InvalidSettings,
                    message: "The effective encoder policy changed. Add the source again to make a new submission.".into(),
                }, now);
            }
            self.prepared = Some((id, preflight.request.job));
            self.dispatch(Intent::JobPolicy { id, values }, now)
        };
        outcome.merge(self.continue_preflight(id, now));
        outcome
    }

    fn continue_preflight(&mut self, id: u64, now: Instant) -> Outcome {
        let mut outcome = Outcome::nothing();
        while let Some(request) = self.preflight_queue.pop_front() {
            let preflight = Preflight::new(id, request);
            if preflight.request.source_changed() {
                let request = &preflight.request;
                self.changed_files.observe(
                    &request.job.source,
                    request.source.file.as_ref(),
                    None,
                    0,
                );
            }
            let next = if self
                .prepared
                .as_ref()
                .is_some_and(|(_, active)| active.identity == preflight.request.job.identity)
            {
                preflight.query()
            } else {
                Next::Failed(Failure {
                    code: FailureCode::InvalidSettings,
                    message: "The engine or encoder option schema changed. Refresh the submission."
                        .into(),
                })
            };
            if let Next::Failed(failure) = next {
                if let Some(item) = preflight.request.item {
                    outcome.merge(self.dispatch(
                        Intent::QueuedPolicy {
                            item,
                            result: Err(failure),
                        },
                        now,
                    ));
                }
                continue;
            }
            self.preflight = Some(preflight);
            outcome.merge(self.preflight_next(id, next, now));
            return outcome;
        }
        outcome.merge(self.save_prepared(id, now));
        outcome
    }

    fn save_prepared(&mut self, id: u64, now: Instant) -> Outcome {
        let Some(writer) = &self.journal else {
            return self.start_prepared(id, now);
        };
        let journal = self.journal_snapshot(self.view());
        let post = Arc::clone(&self.post);
        self.encode_save = Some(id);
        writer.submit_confirmed(journal, move |result| {
            post(Route::Journal(id), Delivery::JournalSaved(result));
        });
        Outcome::nothing()
    }

    pub(super) fn start_prepared(&mut self, id: u64, now: Instant) -> Outcome {
        let Some((_, job)) = self.prepared.take_if(|(current, _)| *current == id) else {
            return Outcome::nothing();
        };
        let live = self.preview.start_live(id);
        if let Err(detail) = self.send_job(id, Command::StartChecked { job, live }) {
            return self.dispatch(
                Intent::Job {
                    id,
                    input: activity::Input::WorkerEnded { detail },
                },
                now,
            );
        }
        self.confirming = Some((id, 0));
        Outcome::nothing()
    }

    pub(super) fn confirm_policy(
        &mut self,
        id: u64,
        first: u32,
        total: u32,
        values: &[EffectiveOption],
        now: Instant,
    ) -> Outcome {
        let Some((_, offset)) = self.confirming.filter(|(current, _)| *current == id) else {
            return Outcome::nothing();
        };
        let next = self
            .state
            .items()
            .iter()
            .filter_map(crate::queue::Item::attempt)
            .find(|attempt| attempt.request == id)
            .and_then(|attempt| matching_page(&attempt.policy, offset, first, total, values));
        let Some(end) = next else {
            return self.preflight_failed(
                id,
                Failure {
                    code: FailureCode::InvalidSettings,
                    message:
                        "The engine policy differs from the saved policy. Submit the job again."
                            .into(),
                },
                now,
            );
        };

        if end == total as usize {
            self.confirming = None;
            if let Err(detail) = self.send_job(id, Command::ConfirmPolicy) {
                return self.preflight_lost(id, detail, now);
            }
        } else {
            self.confirming = Some((id, end));
        }
        Outcome::nothing()
    }

    pub(super) fn clear_preflight(&mut self) {
        self.preflight = None;
        self.preflight_queue.clear();
        self.prepared = None;
        self.confirming = None;
    }

    pub(super) fn send_job(&mut self, id: u64, command: Command) -> Result<(), String> {
        let Some((_, worker)) = self.job.as_mut().filter(|(current, _)| *current == id) else {
            return Err("The job worker stopped.".into());
        };
        worker.send(id, command).map_err(|error| error.to_string())
    }

    pub(super) fn stop_preflight_worker(&mut self, id: u64) {
        if let Some((_, worker)) = self.job.as_mut().filter(|(current, _)| *current == id) {
            worker.close_input();
            worker.kill();
        }
    }

    fn preflight_failed(&mut self, id: u64, failure: Failure, now: Instant) -> Outcome {
        self.clear_preflight();
        self.stop_preflight_worker(id);
        self.dispatch(
            Intent::Job {
                id,
                input: activity::Input::Event(Event::Failed {
                    failure,
                    file: None,
                }),
            },
            now,
        )
    }

    /// The worker cannot take the job: it ends as lost. A worker that is
    /// still there is stopped, so its end frees the job slot.
    fn preflight_lost(&mut self, id: u64, detail: String, now: Instant) -> Outcome {
        self.clear_preflight();
        self.stop_preflight_worker(id);
        self.dispatch(
            Intent::Job {
                id,
                input: activity::Input::WorkerEnded { detail },
            },
            now,
        )
    }
}

fn matching_page(
    expected: &[EffectiveOption],
    offset: usize,
    first: u32,
    total: u32,
    values: &[EffectiveOption],
) -> Option<usize> {
    if total > MAX_POLICY_OPTIONS
        || total as usize != expected.len()
        || first as usize != offset
        || values.is_empty()
        || values.len() > MAX_OPTIONS_PAGE_ITEMS as usize
    {
        return None;
    }
    let end = offset.checked_add(values.len())?;
    (expected.get(offset..end)? == values).then_some(end)
}

#[cfg(test)]
mod tests {
    use studio_domain::options::OptionValue;

    use super::*;

    fn option(key: &str) -> EffectiveOption {
        EffectiveOption {
            key: key.into(),
            requested: None,
            value: OptionValue::Bool(false),
            origin: OptionValue::Choice("codec default".into()),
            screen: None,
            screen_origin: None,
        }
    }

    #[test]
    fn policy_confirmation_requires_matching_order_total_and_values() {
        let expected = [option("rdoq"), option("wavefront")];
        assert_eq!(matching_page(&expected, 0, 0, 2, &expected[..1]), Some(1));
        assert_eq!(matching_page(&expected, 1, 1, 2, &expected[1..]), Some(2));
        assert_eq!(matching_page(&expected, 1, 0, 2, &expected[..1]), None);
        assert_eq!(matching_page(&expected, 0, 0, 1, &expected[..1]), None);
        assert_eq!(matching_page(&expected, 0, 0, 2, &expected[1..]), None);
        assert_eq!(matching_page(&expected, 0, 0, 2, &[]), None);
    }

    /// Item 11 of #383: a queued job whose source is not the file of its
    /// submission is a report to the record of changed files.
    #[test]
    fn a_queued_job_with_a_changed_source_is_a_report() {
        use studio_domain::job::{
            ChromaLayout, Omissions, Rational, SourceColor, SourceFingerprint, SourceReader,
        };

        use crate::state::AppState;
        use crate::testing::Scratch;

        let scratch = Scratch::new("preflight-changed");
        let job = crate::experiment::tests::sample(&scratch.0).trials[0]
            .job
            .clone();
        // The probe read the source at its path: here the canonical path.
        let facts = |fingerprint| SourceFacts {
            file: Some(job.source.clone()),
            reader: SourceReader::Y4m,
            fingerprint,
            video_stream: job.video_stream,
            video_tracks: Vec::new(),
            omissions: Omissions::default(),
            width: 64,
            height: 64,
            frame_rate: Rational { num: 30, den: 1 },
            pixel_aspect: None,
            color: SourceColor::default(),
            bit_depth: 8,
            chroma: ChromaLayout::Yuv420,
            frame_count: None,
            disclosures: Vec::new(),
        };
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(|_, _| {}),
            None,
        );
        let request = |source| Request {
            item: None,
            job: job.clone(),
            source,
        };
        session
            .preflight_queue
            .push_back(request(facts(job.fingerprint)));
        let _ = session.continue_preflight(7, Instant::now());
        assert!(!session.changed_files.reported(&job.source));

        let other = SourceFingerprint {
            len: job.fingerprint.len + 1,
            ..job.fingerprint
        };
        session.preflight_queue.push_back(request(facts(other)));
        let _ = session.continue_preflight(7, Instant::now());
        assert!(session.changed_files.reported(&job.source));
    }
}
