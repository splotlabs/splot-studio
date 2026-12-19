// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Inclusive task times and interval unions for one authenticated memory workload.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use splot_decode::block_evidence::{DecoderStage, StageTiming, StageTimingReport};
use studio_domain::export::ExportRange;

use super::{
    BenchmarkSink, Pass, Stop, Workload, check_cancelled, distribution, ns, unsupported, verify,
};

pub(super) const EVENT_LIMIT: usize = 131_072;
pub(super) const ROW_LIMIT: usize = 4096;

pub(super) fn measure(
    workload: &Workload<'_>,
    warmup: &Pass,
    now: impl Fn() -> Result<Duration, Stop> + Copy,
) -> Result<Value, Stop> {
    let mut off = Vec::new();
    let mut on = Vec::new();
    let mut captures = Vec::new();
    for record in [false, true, true, false, false, true] {
        check_cancelled(workload.control)?;
        let pass = workload.run(BenchmarkSink::Sha256, record, now)?;
        verify(warmup, &pass, BenchmarkSink::Sha256)?;
        if record {
            let report = pass
                .recording
                .ok_or_else(|| unsupported("The decoder did not return stage measurements."))?;
            captures.push(aggregate(report, workload.request.range, || {
                check_cancelled(workload.control)?;
                now().map(|_| ())
            })?);
            on.push(pass.timing);
        } else {
            off.push(pass.timing);
        }
    }
    let baseline = distribution(off.iter().map(|run| run.pass_wall_ns).collect());
    let observed = distribution(on.iter().map(|run| run.pass_wall_ns).collect());
    Ok(json!({
        "scope":"All coded tasks in each observed pass, including prerequisites and possible read-ahead. Locations use the zero-based temporal unit and OBU byte offset in that unit. Range attribution stays partial even if the decoder drains. Show-existing outputs can reuse earlier work.",
        "clock":"Monotonic wall nanoseconds. Inclusive times sum task calls including waits. Covered time counts each instant once within each group. Groups can overlap. No exclusive or CPU time.",
        "boundaries":"Serial walk combines parsing and reconstruction. Inline finish includes filtering and storage. Split stages follow decoder task calls. Excludes input reads, scheduling between tasks, film grain, presentation and the recorder lock.",
        "hardware_counters":"Unavailable. Studio does not request counter permissions.",
        "policy":"Three SHA-256 pairs in off/on, on/off, off/on order. All six matched the warmup. Compare full pass wall times including setup and teardown, excluding report retrieval and aggregation.",
        "event_limit":EVENT_LIMIT, "row_limit":ROW_LIMIT,
        "off":{"runs":off, "pass_wall":baseline},
        "on":{"runs":on, "pass_wall":observed, "captures":captures},
        "median_delta_ns":i128::from(observed.median_ns) - i128::from(baseline.median_ns),
    }))
}

#[derive(Default, Serialize)]
struct Time {
    calls: u64,
    inclusive_ns: u64,
    covered_ns: u64,
    #[serde(skip)]
    end: u64,
}

impl Time {
    // Events arrive in start order. A nested call cannot move the frontier back.
    fn add(&mut self, start: u64, duration: u64) {
        let end = start + duration;
        self.calls += 1;
        self.inclusive_ns += duration;
        self.covered_ns += end.saturating_sub(self.end.max(start));
        self.end = self.end.max(end);
    }
}

#[derive(Default)]
struct Totals {
    all: Time,
    stages: BTreeMap<&'static str, Time>,
    rows: BTreeMap<(u64, u64, &'static str), Time>,
    omitted: u64,
}

impl Totals {
    fn add(&mut self, key: (u64, u64, &'static str), start: u64, duration: u64) {
        self.all.add(start, duration);
        self.stages.entry(key.2).or_default().add(start, duration);
        if self.rows.len() < ROW_LIMIT || self.rows.contains_key(&key) {
            self.rows.entry(key).or_default().add(start, duration);
        } else {
            self.omitted += 1;
        }
    }
}

fn aggregate(
    mut report: StageTimingReport,
    range: ExportRange,
    check: impl Fn() -> Result<(), Stop>,
) -> Result<Value, Stop> {
    let mut totals = Totals::default();
    let mut threads = HashSet::new();
    let storage = report.events.capacity() * size_of::<StageTiming>();
    check()?;
    report.events.sort_unstable_by_key(|event| event.start);
    for (index, event) in report.events.into_iter().enumerate() {
        if index % 1024 == 0 {
            check()?;
        }
        threads.insert(event.thread);
        totals.add(
            (
                event.coded.user_data,
                event.coded.offset.get(),
                name(event.stage),
            ),
            ns(event.start),
            ns(event.elapsed),
        );
    }
    let rows = totals.rows.into_iter().map(|((unit, offset, stage), timing)| {
        json!({"unit":unit, "obu_offset":offset, "stage":stage, "time":timing})
    }).collect::<Vec<_>>();
    let status = if totals.all.calls == 0 {
        "unavailable"
    } else if range != ExportRange::All
        || !report.drained
        || report.dropped != 0
        || totals.omitted != 0
    {
        "partial"
    } else {
        "complete"
    };
    Ok(json!({
        "status":status, "drained":report.drained, "dropped_events":report.dropped,
        "events_without_rows":totals.omitted, "event_capacity_bytes":storage,
        "observed_threads":threads.len(), "recorded":totals.all, "stages":totals.stages, "rows":rows
    }))
}

fn name(stage: DecoderStage) -> &'static str {
    match stage {
        DecoderStage::Walk => "walk",
        DecoderStage::InlineFinish => "inline_finish",
        DecoderStage::Parse => "parse",
        DecoderStage::Prepare => "prepare",
        DecoderStage::Attach => "attach",
        DecoderStage::Resolve => "resolve",
        DecoderStage::Project => "project",
        DecoderStage::Precompute => "precompute",
        DecoderStage::Commit => "commit",
        DecoderStage::Frontier => "frontier",
        DecoderStage::Filter => "filter",
        DecoderStage::Output => "output",
        DecoderStage::TipInit => "tip_init",
        DecoderStage::TipBand => "tip_band",
        _ => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_clock_counts_parallel_and_nested_work_once_in_the_union() {
        let mut totals = Totals::default();
        // Worker A runs [2,12) with [3,6) inside. Worker B runs [8,15).
        // The second unit runs after an idle gap, at [20,22).
        totals.add((0, 7, "walk"), 2, 10);
        totals.add((0, 7, "parse"), 3, 3);
        totals.add((0, 7, "walk"), 8, 7);
        totals.add((1, 7, "walk"), 20, 2);
        assert_eq!(
            (
                totals.all.calls,
                totals.all.inclusive_ns,
                totals.all.covered_ns
            ),
            (4, 22, 15)
        );
        let walk = &totals.stages["walk"];
        assert_eq!((walk.inclusive_ns, walk.covered_ns), (19, 15));
        let first = &totals.rows[&(0, 7, "walk")];
        assert_eq!((first.inclusive_ns, first.covered_ns), (17, 13));
    }

    #[test]
    fn bounded_detail_keeps_stage_totals_and_counts_missing_rows() {
        let mut totals = Totals::default();
        for unit in 0..=ROW_LIMIT as u64 {
            totals.add((unit, 0, "walk"), unit, 1);
        }
        totals.add((0, 0, "walk"), ROW_LIMIT as u64 + 1, 1);
        assert_eq!(totals.rows.len(), ROW_LIMIT);
        assert_eq!(totals.omitted, 1);
        assert_eq!(totals.all.covered_ns, ROW_LIMIT as u64 + 2);
        assert_eq!(totals.rows[&(0, 0, "walk")].calls, 2);
    }

    #[test]
    fn empty_capture_distinguishes_dropped_work_from_cancellation() -> Result<(), Stop> {
        let mut report = StageTimingReport::default();
        report.dropped = 9;
        let result = aggregate(report, ExportRange::All, || Ok(()))?;
        assert_eq!(result["dropped_events"], 9);
        assert_eq!(result["status"], "unavailable");
        assert!(matches!(
            aggregate(StageTimingReport::default(), ExportRange::All, || Err(
                Stop::Cancelled
            )),
            Err(Stop::Cancelled)
        ));
        Ok(())
    }
}
