// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Bounded results from a completed benchmark in Jobs.

use crate::export::{BenchmarkResult, BenchmarkStats, ExportRequest};
use serde::{Deserialize, Serialize};

/// Published job identity. A visit rereads the report and verifies the media.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadBenchmark {
    /// Original workload and report destination.
    pub request: ExportRequest,
    /// Published byte count.
    pub bytes: u64,
    /// Selected output count.
    pub outputs: u64,
    /// Selected wall times recorded in Jobs.
    pub result: BenchmarkResult,
    /// A selected call group and the report that supplied it.
    pub visit: Option<(String, HotSpot)>,
}

/// One group in a recorded pass. Intervals can overlap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotSpot {
    /// Temporal unit index.
    pub unit: u64,
    /// Header location within that unit.
    pub obu_offset: u64,
    /// Decoder task.
    pub stage: String,
    /// Aggregate over retained calls.
    pub time: TaskTime,
}

/// Monotonic nanoseconds on the executing threads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskTime {
    /// Retained invocations.
    pub calls: u64,
    /// Sum of inclusive times.
    pub inclusive_ns: u64,
    /// Union of the intervals within this group.
    pub covered_ns: u64,
}

/// Measurement environment as recorded by the worker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    /// CPU model when available.
    pub cpu: Option<String>,
    /// Operating system family.
    pub os: String,
    /// Host architecture.
    pub arch: String,
    /// Logical processors available to the process.
    pub available_threads: Option<u64>,
    /// Selected SIMD backend.
    pub backend: String,
}

/// Engine and decoder identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    /// Studio package version.
    pub studio: String,
    /// Studio commit if supplied.
    pub commit: Option<String>,
    /// Digest of the worker image, when available.
    pub engine_sha256: Option<String>,
    /// Full Splot revision.
    pub codec: String,
    /// Rust compiler.
    pub compiler: String,
    /// Build target.
    pub target: String,
    /// Cargo profile.
    pub profile: String,
    /// Engine optimisation level.
    pub engine_opt_level: String,
}

/// Summary of the three observer pairs and one detailed capture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    /// Full SHA-256 pass distribution with recording off.
    pub off: BenchmarkStats,
    /// Full SHA-256 pass distribution with recording on.
    pub on: BenchmarkStats,
    /// Number of complete captures.
    pub complete: u8,
    /// Number of captures without retained calls.
    pub unavailable: u8,
    /// Whether the first capture represents a complete pass.
    pub first_complete: bool,
    /// Missing events across all three passes.
    pub dropped: u64,
    /// Retained events without detail rows across all three passes.
    pub omitted: u64,
    /// First pass totals across retained events.
    pub recorded: TaskTime,
    /// Number of detail rows in the first pass.
    pub rows: usize,
    /// Highest inclusive times in that pass.
    pub hot: Vec<HotSpot>,
}

/// A compact description of one local benchmark, without paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Measurement {
    /// Identity of the bytes read from the report.
    pub digest: String,
    /// Native sample SHA-256.
    pub samples: String,
    /// Recorded host.
    pub host: Host,
    /// Build configuration.
    pub build: Build,
    /// Selected wall times in run order.
    pub runs: Vec<u64>,
    /// Stage measurements if requested.
    pub profile: Option<Profile>,
}
