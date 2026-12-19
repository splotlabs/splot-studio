// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Read the exact report retained by Jobs. Only a visit reads media.

use std::io::Read;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use splot_core::stream_reader::TemporalUnitReader;
use studio_domain::analysis::{Framing, SourceDigest};
use studio_domain::benchmark::{
    Build, Host, HotSpot, Measurement, Profile, ReadBenchmark, TaskTime,
};
use studio_domain::export::{
    BenchmarkSettings, BenchmarkStats, ExportFormat, ExportRange, ExportSampleFormat,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::Event;

use super::{ExportControl, Source, distribution};
use crate::artifact::hex;
use crate::source::open_verified;

const INVALID: &str = "The report does not match the saved job. Run the benchmark again.";
const MISSING: &str =
    "Studio cannot read the saved report. Check the file or repeat the benchmark.";

pub(super) fn engine_digest(control: &dyn ExportControl) -> Option<String> {
    let path = std::env::current_exe().ok()?;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 65536];
    while !control.cancelled() {
        let n = file.read(&mut buffer).ok()?;
        if n == 0 {
            return Some(hex(&hash.finalize()));
        }
        hash.update(&buffer[..n]);
    }
    None
}

#[derive(Deserialize)]
struct Report {
    schema: String,
    status: String,
    source: SourceDigest,
    framing: Framing,
    range: ExportRange,
    operating_point: LayerDecodeSelection,
    grain: GrainPolicy,
    format: ExportSampleFormat,
    settings: BenchmarkSettings,
    frame_delay: u8,
    host: Host,
    build: Build,
    samples_sha256: String,
    outputs: u64,
    runs: Vec<Run>,
    selected_wall: BenchmarkStats,
    stage_profile: Option<Stages>,
}

#[derive(Deserialize)]
struct Run {
    outputs: u64,
    selected_ns: u64,
    pass_wall_ns: u64,
}

#[derive(Deserialize)]
struct Stages {
    on: Series,
    off: Series,
}

#[derive(Deserialize)]
struct Series {
    runs: Vec<Run>,
    pass_wall: BenchmarkStats,
    #[serde(default)]
    captures: Vec<Capture>,
}

#[derive(Deserialize)]
struct Capture {
    status: String,
    dropped_events: u64,
    events_without_rows: u64,
    recorded: TaskTime,
    rows: Vec<HotSpot>,
}

fn valid_digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Stages {
    fn summary(self, outputs: u64) -> Result<Profile, &'static str> {
        for series in [&self.off, &self.on] {
            if series.runs.len() != 3
                || series.runs.iter().any(|r| r.outputs != outputs)
                || distribution(series.runs.iter().map(|r| r.pass_wall_ns).collect())
                    != series.pass_wall
            {
                return Err(INVALID);
            }
        }
        let mut captures = self.on.captures;
        if captures.len() != 3 || !self.off.captures.is_empty() {
            return Err(INVALID);
        }
        let mut complete = 0;
        let mut unavailable = 0;
        let mut dropped = 0_u64;
        let mut omitted = 0_u64;
        for c in &captures {
            if c.rows.len() > super::profile::ROW_LIMIT
                || c.recorded.covered_ns > c.recorded.inclusive_ns
                || c.rows.iter().any(|r| {
                    r.time.calls == 0
                        || r.time.covered_ns > r.time.inclusive_ns
                        || r.stage.is_empty()
                        || r.stage.len() > 32
                        || !r.stage.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                })
            {
                return Err(INVALID);
            }
            let mut calls = c.events_without_rows;
            let mut inclusive = 0_u64;
            for row in &c.rows {
                calls = calls.checked_add(row.time.calls).ok_or(INVALID)?;
                inclusive = inclusive
                    .checked_add(row.time.inclusive_ns)
                    .ok_or(INVALID)?;
            }
            if calls != c.recorded.calls
                || inclusive > c.recorded.inclusive_ns
                || (c.events_without_rows == 0 && inclusive != c.recorded.inclusive_ns)
            {
                return Err(INVALID);
            }
            match c.status.as_str() {
                "complete"
                    if c.dropped_events == 0
                        && c.events_without_rows == 0
                        && !c.rows.is_empty() =>
                {
                    complete += 1;
                }
                "partial" if c.recorded.calls > 0 => (),
                "unavailable" if c.recorded == TaskTime::default() => {
                    unavailable += 1;
                }
                _ => return Err(INVALID),
            }
            dropped = dropped.checked_add(c.dropped_events).ok_or(INVALID)?;
            omitted = omitted.checked_add(c.events_without_rows).ok_or(INVALID)?;
        }
        let first = captures.swap_remove(0);
        let mut hot = first.rows;
        let rows = hot.len();
        hot.sort_by_key(|r| std::cmp::Reverse(r.time.inclusive_ns));
        hot.truncate(10);
        Ok(Profile {
            complete,
            unavailable,
            first_complete: first.status == "complete",
            dropped,
            omitted,
            rows,
            hot,
            recorded: first.recorded,
            off: self.off.pass_wall,
            on: self.on.pass_wall,
        })
    }
}

impl Report {
    fn summary(
        self,
        job: &ReadBenchmark,
        settings: &BenchmarkSettings,
        digest: String,
    ) -> Result<Measurement, &'static str> {
        let request = &job.request;
        let schema = if settings.profile.is_some() {
            "splot-decode-benchmark-v2"
        } else {
            "splot-decode-benchmark-v1"
        };
        let labels = [
            Some(&self.host.arch),
            Some(&self.host.backend),
            Some(&self.host.os),
            self.host.cpu.as_ref(),
            Some(&self.build.studio),
            Some(&self.build.compiler),
            Some(&self.build.target),
            Some(&self.build.profile),
            Some(&self.build.engine_opt_level),
        ];
        if labels
            .into_iter()
            .flatten()
            .any(|label| label.is_empty() || label.len() > 256 || label.contains(char::is_control))
            || self
                .build
                .commit
                .as_ref()
                .is_some_and(|id| id.len() != 40 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
            || self.build.codec.len() != 40
            || !self.build.codec.bytes().all(|b| b.is_ascii_hexdigit())
            || self.schema != schema
            || self.status != "complete"
            || self.source != request.source.digest
            || self.framing != request.source.framing
            || self.range != request.range
            || self.operating_point != request.selection
            || self.grain != request.grain
            || Some(self.format) != request.expected
            || self.settings != *settings
            || self.frame_delay != 1
            || self.outputs != job.outputs
            || self.outputs == 0
            || !valid_digest(&self.samples_sha256)
            || self.runs.len() != usize::from(settings.repetitions)
            || self.runs.iter().any(|r| {
                r.outputs != self.outputs || r.selected_ns == 0 || r.pass_wall_ns < r.selected_ns
            })
            || self.stage_profile.is_some() != settings.profile.is_some()
            || settings.profile.as_ref().is_some_and(|p| {
                p.engine_version != self.build.studio || p.codec_revision != self.build.codec
            })
            || self
                .build
                .engine_sha256
                .as_deref()
                .is_some_and(|s| !valid_digest(s))
        {
            return Err(INVALID);
        }
        let runs: Vec<_> = self.runs.iter().map(|r| r.selected_ns).collect();
        if self.selected_wall != job.result.stats
            || distribution(runs.clone()) != self.selected_wall
        {
            return Err(INVALID);
        }
        let profile = self
            .stage_profile
            .map(|stages| stages.summary(self.outputs))
            .transpose()?;
        Ok(Measurement {
            digest,
            samples: self.samples_sha256,
            host: self.host,
            build: self.build,
            runs,
            profile,
        })
    }
}

pub(crate) fn read(job: &ReadBenchmark, stop: &dyn Fn() -> bool) -> Result<Event, &'static str> {
    job.request.validate().map_err(|_| INVALID)?;
    let ExportFormat::Benchmark { path, settings } = &job.request.format else {
        return Err(INVALID);
    };
    let path = path.to_path_buf().map_err(|_| MISSING)?;
    if job.bytes > 8 << 20
        || !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == job.bytes)
    {
        return Err(MISSING);
    }
    let file = open_verified(&path).map_err(|_| MISSING)?;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() == job.bytes)
    {
        return Err(MISSING);
    }
    let mut bytes = Vec::new();
    file.take(job.bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| MISSING)?;
    let digest = hex(&Sha256::digest(&bytes));
    if stop()
        || bytes.len() as u64 != job.bytes
        || job.result.report_sha256.as_ref() != Some(&digest)
    {
        return Err(INVALID);
    }
    let doc: Report = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    let result = doc.summary(job, settings, digest)?;
    let offset = if let Some((expected, spot)) = &job.visit {
        if result.digest != *expected
            || result.build.codec != env!("SPLOT_CODEC_REVISION")
            || !result
                .profile
                .as_ref()
                .is_some_and(|p| p.hot.contains(spot))
        {
            return Err(INVALID);
        }
        Some(locate(job, spot, stop)?)
    } else {
        None
    };
    Ok(Event::BenchmarkRead {
        result: Box::new(result),
        offset,
    })
}

fn locate(
    job: &ReadBenchmark,
    spot: &HotSpot,
    stop: &dyn Fn() -> bool,
) -> Result<u64, &'static str> {
    const CHANGED: &str =
        "The source changed or is unavailable. Reopen it and run the benchmark again.";
    let mut source = Source::open(&job.request.source, open_verified).map_err(|_| CHANGED)?;
    let bytes = source.extraction_bytes(stop).map_err(|_| CHANGED)?;
    let mut reader =
        TemporalUnitReader::with_max_unit_bytes(&bytes[..], crate::stream::MAX_UNIT_BYTES);
    while let Some(unit) = reader.next_temporal_unit().map_err(|_| CHANGED)? {
        if stop() {
            return Err("Stopped the source check.");
        }
        if unit.index as u64 == spot.unit && spot.obu_offset < unit.bytes.len() as u64 {
            return unit
                .offset
                .get()
                .checked_add(spot.obu_offset)
                .ok_or(INVALID);
        }
    }
    Err(INVALID)
}
