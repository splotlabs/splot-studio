// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Read one local job and optionally compare a second verified report.

use super::{Delivery, Outcome, Role, Route, Session, Worker, ending_text};
use crate::export_jobs::{ExportJob, Phase};
use std::time::Instant;
use studio_domain::benchmark::{Measurement, ReadBenchmark};
use studio_domain::export::{ExportFormat, ExportOutcome};
use studio_domain::protocol::{Command, Event};

mod display;

#[derive(Default)]
pub(super) struct Benchmarks {
    pub worker: Option<Worker>,
    generation: u64,
    pending: Option<(u64, ReadBenchmark)>,
    primary: Option<Record>,
    other: Option<Record>,
    waiting: Option<Visit>,
    message: String,
    active: bool,
}

#[derive(Clone, Copy)]
struct Visit {
    offset: u64,
    check: Option<(u64, u64)>,
    // Both the document and its selecting request must match the reply.
    location: Option<(u64, u64)>,
}

struct Record {
    id: u64,
    job: ReadBenchmark,
    data: Box<Measurement>,
}

fn read_job(file: &ExportJob) -> Option<ReadBenchmark> {
    let Phase::Finished(ExportOutcome::Completed {
        frames,
        benchmark: Some(result),
        ..
    }) = &file.phase
    else {
        return None;
    };
    result.report_sha256.as_ref()?;
    Some(ReadBenchmark {
        request: file.request.clone(),
        bytes: file.published.first()?.bytes,
        outputs: *frames,
        result: result.clone(),
        visit: None,
    })
}

fn compatible(a: &Record, b: &Record) -> Result<(), &'static str> {
    let (first, second) = (&a.data, &b.data);
    if first.host != second.host
        || first.host.cpu.as_deref().is_none_or(str::is_empty)
        || first.host.available_threads.is_none()
    {
        return Err("The CPU, system, available threads or decoder backend differ or are unknown.");
    }
    if first.build != second.build || first.build.engine_sha256.is_none() {
        return Err("The builds differ or Studio cannot verify the engine identity.");
    }
    let (left, right) = (&a.job.request, &b.job.request);
    if left.source.digest != right.source.digest
        || left.source.framing != right.source.framing
        || left.expected != right.expected
        || left.selection != right.selection
        || left.grain != right.grain
        || left.range != right.range
        || a.job.outputs != b.job.outputs
        || first.samples != second.samples
    {
        return Err("The sources, selected outputs, decoder settings or sample hashes differ.");
    }
    if !matches!((&left.format,&right.format),
        (ExportFormat::Benchmark {settings: first,..}, ExportFormat::Benchmark {settings: second,..}) if first == second)
    {
        return Err("The thread count, repetitions, hash policy or stage recording differ.");
    }
    Ok(())
}

fn redraw() -> Outcome {
    Outcome {
        analysis: true,
        ..Outcome::nothing()
    }
}

impl Session {
    /// Discard the selection and stop the private reader. Ignore late replies.
    pub fn close_benchmark(&mut self) -> Outcome {
        self.stop_benchmark_visit();
        self.benchmark = Benchmarks {
            generation: self.benchmark.generation,
            ..Default::default()
        };
        redraw()
    }

    /// Show a verified report for the selected Jobs row.
    pub fn open_benchmark(&mut self, index: usize) -> Outcome {
        let Some(crate::jobs::Work::Export(file)) = self.jobs().get(index).map(|row| row.work)
        else {
            return Outcome::nothing();
        };
        let Some(job) = read_job(file) else {
            return Outcome::nothing();
        };
        let id = file.id;
        self.close_benchmark();
        self.benchmark.active = true;
        self.read_benchmark(id, job)
    }

    fn alternatives(&self) -> impl Iterator<Item = &ExportJob> {
        self.exports.rows().iter().filter(|file| {
            self.benchmark
                .primary
                .as_ref()
                .is_some_and(|p| p.id != file.id)
                && file.benchmark().is_some_and(|b| b.report_sha256.is_some())
        })
    }

    /// Select another completed report by its export ID.
    pub fn compare_benchmark(&mut self, id: u64) -> Outcome {
        if self.benchmark_busy() {
            return Outcome::nothing();
        }
        let Some(job) = self.alternatives().find(|f| f.id == id).and_then(read_job) else {
            return Outcome::nothing();
        };
        self.benchmark.other = None;
        self.read_benchmark(id, job)
    }

    /// Verify the report and media before selecting the coded frame.
    pub fn visit_benchmark(&mut self, index: usize) -> Outcome {
        let Some(record) = &self.benchmark.primary else {
            return Outcome::nothing();
        };
        let Some(row) = record.data.profile.as_ref().and_then(|p| p.hot.get(index)) else {
            return Outcome::nothing();
        };
        let mut job = record.job.clone();
        job.visit = Some((record.data.digest.clone(), row.clone()));
        self.read_benchmark(record.id, job)
    }

    /// A read or verification is in progress.
    #[must_use]
    pub fn benchmark_busy(&self) -> bool {
        self.benchmark.worker.is_some() || self.benchmark.waiting.is_some()
    }

    fn read_benchmark(&mut self, id: u64, job: ReadBenchmark) -> Outcome {
        if self.shut_down || self.benchmark_busy() {
            return Outcome::nothing();
        }
        self.benchmark.generation += 1;
        let worker = self
            .spawn_as(Role::Inspect, Route::Benchmark(self.benchmark.generation))
            .and_then(|mut worker| {
                worker
                    .send(
                        1,
                        Command::ReadBenchmark {
                            job: Box::new(job.clone()),
                        },
                    )
                    .map_err(|why| format!("Cannot read this report. {why}"))?;
                Ok(worker)
            });
        let state = &mut self.benchmark;
        match worker {
            Ok(worker) => {
                state.worker = Some(worker);
                state.message = if job.visit.is_some() {
                    "Checking the report and source…"
                } else {
                    "Checking the report…"
                }
                .into();
                state.pending = Some((id, job));
            }
            Err(why) => state.message = why,
        }
        redraw()
    }

    pub(super) fn deliver_benchmark(
        &mut self,
        generation: u64,
        delivery: Delivery,
        now: Instant,
    ) -> Outcome {
        if generation != self.benchmark.generation || self.benchmark.worker.is_none() {
            return Outcome::nothing();
        }
        let reply = match delivery {
            Delivery::Event(envelope) if envelope.request_id == 1 => match envelope.body {
                Event::BenchmarkRead { result, offset } => Ok((result, offset)),
                Event::Error { message, .. } => Err(message),
                Event::Failed { failure, .. } => Err(failure.message),
                _ => Err("Studio received an invalid benchmark reply.".into()),
            },
            Delivery::Ended(ending) => Err(ending_text(&ending)),
            _ => return Outcome::nothing(),
        };
        let state = &mut self.benchmark;
        state.worker = None;
        let Some((id, job)) = state.pending.take() else {
            return Outcome::nothing();
        };
        let (data, offset) = match reply {
            Ok(value) => value,
            Err(why) => {
                state.message = why;
                return redraw();
            }
        };
        if !self
            .exports
            .rows()
            .iter()
            .any(|f| f.id == id && f.benchmark() == Some(&job.result))
            || job.result.report_sha256.as_ref() != Some(&data.digest)
            || offset.is_some() != job.visit.is_some()
        {
            state.message = "The job changed. Open the results again.".into();
            return redraw();
        }
        state.message.clear();
        if let Some(offset) = offset {
            let source = job.request.source;
            let Ok(path) = source.path.to_path_buf() else {
                state.message = "Cannot open the source on this system.".into();
                return redraw();
            };
            let mut outcome =
                self.analysis_input(crate::analysis::Input::OpenVerified(path, source.digest));
            if let Some(why) = self.analysis.notice() {
                self.benchmark.message = why.to_owned();
            } else {
                self.benchmark.waiting = Some(Visit {
                    offset,
                    check: None,
                    location: None,
                });
                self.benchmark.message = "Checking the Analyze document…".into();
                outcome.merge(self.finish_benchmark_visit(now, None));
            }
            outcome.analysis = true;
            return outcome;
        }
        let record = Record { id, job, data };
        if let Some(primary) = &state.primary {
            match compatible(primary, &record) {
                Ok(()) => state.other = Some(record),
                Err(why) => state.message = format!("Cannot compare job {id}. {why}"),
            }
        } else {
            state.primary = Some(record);
        }
        redraw()
    }

    pub(super) fn finish_benchmark_visit(
        &mut self,
        now: Instant,
        located: Option<(u64, u64)>,
    ) -> Outcome {
        let Some(visit) = self.benchmark.waiting else {
            return Outcome::nothing();
        };
        let (Some(doc), Some(record)) = (self.analysis.shown(), &self.benchmark.primary) else {
            return self.refuse_visit();
        };
        let source = &record.job.request.source;
        if !doc.in_engine()
            || !source
                .path
                .to_path_buf()
                .is_ok_and(|path| path == doc.path())
        {
            return self.refuse_visit();
        }
        if doc.relinking.is_some() && visit.location.is_none() {
            self.benchmark.waiting = Some(Visit {
                check: self.analysis.pending_source_check(),
                ..visit
            });
            return Outcome::nothing();
        }
        if doc.digest() != Some(&source.digest) || doc.notice().is_some() {
            return self.refuse_visit();
        }
        let Some((document, request)) = visit.location else {
            let effects = self.analysis.go_to_place(visit.offset, None);
            self.send_inspect(effects);
            if let Some(doc) = self.analysis.shown()
                && doc.in_engine()
                && let Some(request) = doc.locating
            {
                self.benchmark.waiting = Some(Visit {
                    check: None,
                    location: Some((doc.id(), request)),
                    ..visit
                });
                self.benchmark.message = "Locating the coded frame…".into();
                return redraw();
            }
            return self.refuse_visit();
        };
        if doc.id() == document && doc.locating == Some(request) {
            return Outcome::nothing();
        }
        let selected=doc.selected().is_some_and(|selected| matches!(
            &selected.row.element, studio_domain::analysis::Element::Obu {obu} if obu.header.offset==visit.offset
        ));
        if doc.id() != document || located != visit.location || doc.selection_pending() || !selected
        {
            return self.refuse_visit();
        }
        self.benchmark.waiting = None;
        self.close_benchmark();
        let at = self.analysis.shown_index();
        let mut outcome = self.show_in_analyze(at, now, |analysis| {
            analysis.input(crate::analysis::Input::ChooseTask(1))
        });
        outcome.ui.push(super::UiEffect::CloseJobs);
        outcome
    }

    fn stop_benchmark_visit(&mut self) {
        if let Some((document, request)) = self
            .benchmark
            .waiting
            .take()
            .and_then(|v| v.location.or(v.check))
        {
            let effects = self.analysis.cancel_visit(document, request);
            self.send_inspect(effects);
        }
    }

    fn refuse_visit(&mut self) -> Outcome {
        self.stop_benchmark_visit();
        self.benchmark.message =
            "Analyze could not select the verified frame. Check the source and try again.".into();
        redraw()
    }
}

#[cfg(test)]
mod tests;
