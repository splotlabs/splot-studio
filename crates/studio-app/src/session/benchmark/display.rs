// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Jobs drawer presents the retained measurements. The report file keeps
//! the exact nanoseconds.

use super::{Record, Session};
use crate::present::analysis::plural;
use crate::present::jobs::time_text;
use crate::{AppWindow, BenchmarkResults, Fact, HotRow, present, render::refill};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use studio_domain::benchmark::Profile;
use studio_domain::export::{BenchmarkSink, BenchmarkStats, ExportFormat, ExportRange};
use studio_domain::layers::{LayerDecodeSelection, LayerScope};
use studio_domain::preview::GrainPolicy;

fn delta(a: BenchmarkStats, b: BenchmarkStats) -> String {
    let (before, after) = (a.median_ns, b.median_ns);
    let sign = match after.cmp(&before) {
        std::cmp::Ordering::Less => "−",
        std::cmp::Ordering::Equal => return "None".to_owned(),
        std::cmp::Ordering::Greater => "+",
    };
    let change = after.abs_diff(before);
    #[expect(clippy::cast_precision_loss, reason = "a percentage with one decimal")]
    let percent = change as f64 * 100.0 / before.max(1) as f64;
    format!("{sign}{} ({sign}{percent:.1}%)", time_text(change))
}

fn fact(label: &str, value: String) -> Fact {
    Fact {
        label: label.into(),
        value: value.into(),
    }
}

/// The value of this job, and of the job it is compared with when they differ.
fn both(record: &Record, other: Option<&Record>, value: impl Fn(&Record) -> String) -> String {
    let first = value(record);
    match other.map(value) {
        Some(second) if second != first => format!("{first} → {second}"),
        _ => first,
    }
}

fn distribution(record: &Record, other: Option<&Record>) -> Vec<Fact> {
    let row = |label, value: fn(BenchmarkStats) -> u64| {
        fact(
            label,
            both(record, other, |r| time_text(value(r.job.result.stats))),
        )
    };
    let runs = |label: &str, record: &Record| {
        let times: Vec<_> = record.data.runs.iter().map(|ns| time_text(*ns)).collect();
        fact(label, times.join(" · "))
    };
    let mut facts = vec![row("Median", |s| s.median_ns)];
    if let Some(other) = other {
        facts.insert(
            0,
            fact("Jobs", format!("Job {} → Job {}", record.id, other.id)),
        );
        facts.push(fact(
            "Change",
            delta(record.job.result.stats, other.job.result.stats),
        ));
    }
    facts.push(row("95th percentile", |s| s.p95_ns));
    facts.push(row("Spread (MAD)", |s| s.mad_ns));
    if let Some(other) = other {
        facts.push(runs(&format!("Runs, job {}", record.id), record));
        facts.push(runs(&format!("Runs, job {}", other.id), other));
    } else {
        facts.push(runs("Runs", record));
    }
    facts
}

fn overhead(record: &Record, other: Option<&Record>) -> Vec<Fact> {
    if record.data.profile.is_none() {
        return Vec::new();
    }
    let row = |label, value: fn(&Profile) -> String| {
        let value = both(record, other, |r| {
            r.data
                .profile
                .as_ref()
                .map_or_else(|| "Not measured".to_owned(), value)
        });
        fact(label, value)
    };
    vec![
        row("Recorder off", |p| time_text(p.off.median_ns)),
        row("Recorder on", |p| time_text(p.on.median_ns)),
        row("Added time", |p| delta(p.off, p.on)),
        row("Captures", |p| {
            let partial = 3_u8
                .saturating_sub(p.complete)
                .saturating_sub(p.unavailable);
            format!(
                "{} complete, {partial} partial, {} unavailable",
                p.complete, p.unavailable
            )
        }),
        row("Lost records", |p| {
            format!("{} dropped, {} calls without rows", p.dropped, p.omitted)
        }),
    ]
}

fn environment(record: &Record) -> Vec<Fact> {
    let request = &record.job.request;
    let ExportFormat::Benchmark { settings, .. } = &request.format else {
        return Vec::new();
    };
    let host = &record.data.host;
    let build = &record.data.build;
    let range = match request.range {
        ExportRange::All => "Whole stream".to_owned(),
        ExportRange::Inclusive { first, last } => {
            format!(
                "Outputs {}–{}",
                crate::present::number(first),
                crate::present::number(last)
            )
        }
    };
    let sink = match settings.sink {
        BenchmarkSink::Null => "Pictures discarded",
        BenchmarkSink::Sha256 => "SHA-256 of the samples",
    };
    let grain = if request.grain == GrainPolicy::Apply {
        "Applied"
    } else {
        "Not applied"
    };
    let op = match request.selection {
        LayerDecodeSelection::Default => "Default operating point".to_owned(),
        LayerDecodeSelection::OperatingPoint { scope, set, point } => {
            let scope = match scope {
                LayerScope::Global => "Global".to_owned(),
                LayerScope::Extended { id } => format!("Layer {id}"),
            };
            format!("{scope} set {set} point {point}")
        }
        LayerDecodeSelection::EmbeddedLayer { id } => format!("Embedded layer {id} only"),
    };
    let threads = host
        .available_threads
        .map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    let short = |value: &str| value.chars().take(12).collect::<String>();
    vec![
        fact("Range", range),
        fact("Pictures", present::count(record.job.outputs)),
        fact(
            "Threads",
            format!("{} of {threads} available", settings.threads),
        ),
        fact("Output", sink.to_owned()),
        fact("Film grain", grain.to_owned()),
        fact("Layers", op),
        fact("Source", short(&request.source.digest.sha256)),
        fact(
            "Processor",
            host.cpu.clone().unwrap_or_else(|| "Unknown".to_owned()),
        ),
        fact(
            "System",
            format!("{} {} · {}", host.os, host.arch, host.backend),
        ),
        fact(
            "Studio",
            format!(
                "{} · {} · opt {}",
                build.studio, build.profile, build.engine_opt_level
            ),
        ),
        fact("Target", build.target.clone()),
        fact("Compiler", build.compiler.clone()),
        fact("Splot", short(&build.codec)),
        fact(
            "Engine",
            build
                .engine_sha256
                .as_deref()
                .map_or_else(|| "Unknown".to_owned(), short),
        ),
    ]
}

impl Session {
    /// Update the results in Jobs. Preserve keyboard focus on unchanged rows.
    pub fn render_benchmark(&self, window: &AppWindow) {
        let view = window.global::<BenchmarkResults>();
        let state = &self.benchmark;
        if !state.active {
            view.set_page(0);
        }
        view.set_active(state.active);
        view.set_busy(self.benchmark_busy());
        view.set_message(state.message.as_str().into());
        view.set_ready(state.primary.is_some());
        let Some(record) = &state.primary else { return };
        let name = record
            .job
            .request
            .source
            .path
            .to_path_buf()
            .map_or_else(|_| "Source".to_owned(), |p| present::file_name(&p));
        view.set_title(format!("{name} · Job {}", record.id).into());
        let mut options = vec![SharedString::from("Compare with another job…")];
        options.extend(self.alternatives().filter_map(|file| {
            let name = present::file_name(&file.reveal_path()?);
            Some(SharedString::from(format!("{} · {name}", file.id)))
        }));
        if let Some(model) = refill(&view.get_options(), options) {
            view.set_options(model);
        }
        let other = state.other.as_ref();
        let list = |facts| ModelRc::new(VecModel::from(facts));
        view.set_times(list(distribution(record, other)));
        view.set_observer(list(overhead(record, other)));
        view.set_policy(list(environment(record)));
        if let ExportFormat::Benchmark { settings, .. } = &record.job.request.format {
            view.set_summary(
                format!(
                    "{} · {} · {} runs",
                    record.data.host.cpu.as_deref().unwrap_or("Unknown CPU"),
                    plural(settings.threads.into(), "thread", "threads"),
                    settings.repetitions
                )
                .into(),
            );
        }
        render_tasks(&view, record);
    }
}

fn render_tasks(view: &BenchmarkResults<'_>, record: &Record) {
    let mut rows = Vec::new();
    if let Some(p) = &record.data.profile {
        let status = if p.recorded.calls == 0 {
            "Unavailable"
        } else if p.first_complete {
            "Complete"
        } else {
            "Partial"
        };
        let mut totals = vec![fact(
            "Capture",
            format!("{status} · {} of {} rows", p.hot.len(), p.rows),
        )];
        if p.recorded.calls > 0 {
            totals.push(fact("Calls", present::count(p.recorded.calls)));
            totals.push(fact("All calls", time_text(p.recorded.inclusive_ns)));
            totals.push(fact("Without overlaps", time_text(p.recorded.covered_ns)));
        }
        view.set_totals(ModelRc::new(VecModel::from(totals)));
        for row in &p.hot {
            rows.push(HotRow {
                location: format!(
                    "{} · unit {}, byte {}",
                    row.stage.replace('_', " "),
                    row.unit,
                    row.obu_offset
                )
                .into(),
                detail: format!(
                    "{} · {} in total · {} without overlaps",
                    plural(row.time.calls, "call", "calls"),
                    time_text(row.time.inclusive_ns),
                    time_text(row.time.covered_ns)
                )
                .into(),
            });
        }
    }
    if let Some(model) = refill(&view.get_hot(), rows) {
        view.set_hot(model);
    }
}
