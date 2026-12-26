// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Jobs drawer presents the retained measurements in their recorded units.

use super::{Record, Session};
use crate::present::analysis::plural;
use crate::{AppWindow, BenchmarkResults, HotRow, present, render::refill};
use slint::{ComponentHandle, SharedString};
use std::fmt::Write as _;
use studio_domain::benchmark::Profile;
use studio_domain::export::{BenchmarkSink, BenchmarkStats, ExportFormat, ExportRange};
use studio_domain::layers::{LayerDecodeSelection, LayerScope};
use studio_domain::preview::GrainPolicy;

fn stats(s: BenchmarkStats) -> String {
    format!(
        "Median {} · P95 {} · MAD {} ns",
        s.median_ns, s.p95_ns, s.mad_ns
    )
}

fn delta(a: BenchmarkStats, b: BenchmarkStats) -> i128 {
    i128::from(b.median_ns) - i128::from(a.median_ns)
}

fn distribution(record: &Record) -> String {
    let times = record
        .data
        .runs
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(" · ");
    format!(
        "Job {}   {}\nRuns in ns    {times}",
        record.id,
        stats(record.job.result.stats)
    )
}

fn overhead(id: u64, p: &Profile) -> String {
    let partial = 3_u8
        .saturating_sub(p.complete)
        .saturating_sub(p.unavailable);
    format!(
        "Job {id} · {} complete · {partial} partial · {} unavailable\n{} dropped · {} calls without rows\nOff    {}\nOn    {}\nMedian change {:+} ns",
        p.complete,
        p.unavailable,
        p.dropped,
        p.omitted,
        stats(p.off),
        stats(p.on),
        delta(p.off, p.on)
    )
}

fn environment(record: &Record) -> String {
    let request = &record.job.request;
    let ExportFormat::Benchmark { settings, .. } = &request.format else {
        return String::new();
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
        BenchmarkSink::Null => "Null",
        BenchmarkSink::Sha256 => "SHA-256",
    };
    let grain = if request.grain == GrainPolicy::Apply {
        "Grain on"
    } else {
        "Grain off"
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
        .map_or_else(|| "unknown".into(), |n| n.to_string());
    let short = |value: &str| value.chars().take(12).collect::<String>();
    format!(
        "{range} · {} · {sink} · {grain}\n{op} · Source {}\n{} · {} {} · {}\n{} requested · {threads} available\nStudio {} · {} · opt {} · {}\n{}\nSplot {} · Engine {}",
        plural(record.job.outputs, "output", "outputs"),
        short(&request.source.digest.sha256),
        host.cpu.as_deref().unwrap_or("Unknown CPU"),
        host.os,
        host.arch,
        host.backend,
        plural(settings.threads.into(), "thread", "threads"),
        build.studio,
        build.profile,
        build.engine_opt_level,
        build.target,
        build.compiler,
        short(&build.codec),
        build
            .engine_sha256
            .as_deref()
            .map_or_else(|| "unknown".into(), short)
    )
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
        let mut times = distribution(record);
        let mut observer = record
            .data
            .profile
            .as_ref()
            .map_or_else(String::new, |p| overhead(record.id, p));
        if let Some(other) = &state.other {
            let diff = delta(record.job.result.stats, other.job.result.stats);
            let _ = write!(
                times,
                "\n{}\nMatched settings · Median change {diff:+} ns",
                distribution(other)
            );
            if let Some(p) = &other.data.profile {
                let _ = write!(observer, "\n{}", overhead(other.id, p));
            }
        }
        view.set_times(times.into());
        view.set_policy(environment(record).into());
        if let ExportFormat::Benchmark { settings, .. } = &record.job.request.format {
            let sink = if settings.sink == BenchmarkSink::Sha256 {
                "SHA-256"
            } else {
                "Null"
            };
            view.set_summary(
                format!(
                    "{} · {} · {} · {sink} · {} runs",
                    record.data.host.cpu.as_deref().unwrap_or("Unknown CPU"),
                    record.data.host.backend,
                    plural(settings.threads.into(), "thread", "threads"),
                    settings.repetitions
                )
                .into(),
            );
        }
        view.set_observer(observer.into());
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
        let totals = if p.recorded.calls == 0 {
            "No recorded calls. Task times are unavailable.".to_owned()
        } else {
            format!(
                "{} · {} ns inclusive · {} ns covered",
                plural(p.recorded.calls, "call", "calls"),
                p.recorded.inclusive_ns,
                p.recorded.covered_ns
            )
        };
        view.set_totals(
            format!(
                "Capture 1 · {status} · {} of {} rows\n{totals}",
                p.hot.len(),
                p.rows
            )
            .into(),
        );
        for row in &p.hot {
            rows.push(HotRow {
                location: format!(
                    "{} · Unit {} + {} B",
                    row.stage.replace('_', " "),
                    row.unit,
                    row.obu_offset
                )
                .into(),
                detail: format!(
                    "{} · {} ns inclusive · {} ns covered",
                    plural(row.time.calls, "call", "calls"),
                    row.time.inclusive_ns,
                    row.time.covered_ns
                )
                .into(),
            });
        }
    }
    if let Some(model) = refill(&view.get_hot(), rows) {
        view.set_hot(model);
    }
}
