// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Parse the commands that compare and measure two AV2 streams.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::PathBuf;

use studio_domain::compare::baseline::{CoveragePolicy, Threshold};
use studio_domain::compare::metrics::{MAX_METRIC_PAIRS, MetricRange, StructuralMetric, VmafModel};
use studio_domain::preview::GrainPolicy;

use super::{Cli, TaskOutput, UsageError, task_path};

/// The comparison operation.
#[derive(Debug, Clone, PartialEq)]
pub enum MetricOperation {
    /// Resolve compatibility and output alignment.
    Compare,
    /// Measure native samples and optionally publish a baseline.
    Measure(Option<NewBaseline>),
    /// Measure native samples and check against an imported baseline.
    Regress(PathBuf),
}

/// Settings for a new baseline file.
#[derive(Debug, Clone, PartialEq)]
pub struct NewBaseline {
    /// The file to create.
    pub path: PathBuf,
    /// The permitted metric increase or loss.
    pub threshold: Threshold,
    /// The scope a baseline accepts.
    pub coverage: CoveragePolicy,
    /// Independent expected aggregate SSE, when supplied.
    pub expected_sse: Option<u128>,
}

/// Arguments for one comparison operation.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricCommand {
    /// The operation to run.
    pub operation: MetricOperation,
    /// Side A, the reference AV2 stream.
    pub reference: PathBuf,
    /// Side B, the candidate AV2 stream.
    pub candidate: PathBuf,
    /// Use timestamps unless the user supplies an offset.
    pub offset: Option<i64>,
    /// Whether to apply film grain before comparison.
    pub grain: GrainPolicy,
    /// The alignment rows to measure.
    pub range: MetricRange,
    /// Also compute this structural metric from the native samples.
    pub structural: Option<StructuralMetric>,
    /// Also compute this pinned VMAF model from the native visible luma plane.
    pub vmaf: Option<VmafModel>,
    /// The output and cancellation options common to task commands.
    pub output: TaskOutput,
}

pub(super) fn parse(
    command: &str,
    mut args: impl Iterator<Item = OsString>,
) -> Result<Cli, UsageError> {
    let reference = args.next().ok_or(UsageError::MissingValue("reference"))?;
    if reference == "--help" || reference == "-h" {
        return match args.next() {
            None => Ok(Cli::Help),
            Some(extra) => Err(UsageError::Unexpected(extra)),
        };
    }
    let mut result = MetricCommand {
        operation: MetricOperation::Compare,
        reference: task_path("reference", reference)?,
        candidate: path_arg(&mut args, "candidate")?,
        offset: None,
        grain: GrainPolicy::default(),
        range: MetricRange::All,
        structural: None,
        vmaf: None,
        output: TaskOutput::default(),
    };
    let mut baseline = None;
    let mut threshold = None;
    let mut coverage = None;
    let mut expected_sse = None;
    let mut seen = BTreeSet::new();
    while let Some(arg) = args.next() {
        let flag = flag(arg, command)?;
        if !seen.insert(flag) {
            return Err(UsageError::DuplicateFlag(flag));
        }
        match flag {
            "--json" => result.output.json = true,
            "--cancel-stdin" => result.output.cancel_stdin = true,
            "--report" => result.output.report = Some(path_arg(&mut args, flag)?),
            "--baseline" | "--write-baseline" => baseline = Some(path_arg(&mut args, flag)?),
            _ => {
                let value = next_arg(&mut args, flag)?;
                let invalid = || UsageError::Invalid {
                    flag,
                    value: value.clone(),
                };
                let text = value.to_str().ok_or_else(invalid)?;
                match flag {
                    "--grain" => {
                        result.grain = match text {
                            "apply" => GrainPolicy::Apply,
                            "skip" => GrainPolicy::Skip,
                            _ => return Err(invalid()),
                        };
                    }
                    "--offset" => result.offset = Some(text.parse().map_err(|_| invalid())?),
                    "--range" => result.range = range(text).ok_or_else(invalid)?,
                    "--metric" => {
                        let (structural, vmaf) = parse_metric_name(text).ok_or_else(invalid)?;
                        result.structural = structural;
                        result.vmaf = vmaf;
                    }
                    "--expected-sse" => expected_sse = Some(text.parse().map_err(|_| invalid())?),
                    "--coverage" => {
                        coverage = Some(match text {
                            "whole-streams" => CoveragePolicy::WholeStreams,
                            "matched-pairs" => CoveragePolicy::MatchedPairs,
                            _ => return Err(invalid()),
                        });
                    }
                    _ => {
                        if threshold.is_some() {
                            return Err(UsageError::MetricOptions("Supply one threshold."));
                        }
                        threshold = Some(parse_threshold(flag, text).ok_or_else(invalid)?);
                    }
                }
            }
        }
    }
    if matches!(threshold, Some(Threshold::MaxVmafLoss { .. })) && result.vmaf.is_none() {
        return Err(UsageError::MetricOptions(
            "Use --max-vmaf-loss only with a VMAF --metric option.",
        ));
    }
    result.operation = match command {
        "compare" => MetricOperation::Compare,
        "regress" => {
            MetricOperation::Regress(baseline.ok_or(UsageError::MissingValue("--baseline"))?)
        }
        _ => measure(baseline, threshold, coverage, expected_sse)?,
    };
    if matches!(result.operation, MetricOperation::Measure(Some(_)))
        && result.output.report.is_some()
    {
        return Err(UsageError::MetricOptions(
            "Use either --report or --write-baseline.",
        ));
    }
    Ok(Cli::Metric(result))
}

fn parse_metric_name(text: &str) -> Option<(Option<StructuralMetric>, Option<VmafModel>)> {
    Some(match text {
        "ssim" => (Some(StructuralMetric::SsimWang2004Gaussian11V1), None),
        "ms-ssim" => (Some(StructuralMetric::MsSsimWang2003Gaussian11V1), None),
        "vmaf" | "vmaf_v0.6.1" => (None, Some(VmafModel::VmafV061)),
        "vmaf-neg" | "vmaf_v0.6.1neg" => (None, Some(VmafModel::VmafV061Neg)),
        "vmaf-4k" | "vmaf_4k_v0.6.1" => (None, Some(VmafModel::Vmaf4kV061)),
        "vmaf-4k-neg" | "vmaf_4k_v0.6.1neg" => (None, Some(VmafModel::Vmaf4kV061Neg)),
        _ => return None,
    })
}

fn parse_threshold(flag: &str, text: &str) -> Option<Threshold> {
    let amount = text
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)?;
    Some(match flag {
        "--max-mse-increase" => Threshold::MaxMseIncrease {
            squared_code_values: amount,
        },
        "--max-vmaf-loss" => Threshold::MaxVmafLoss { points: amount },
        _ => Threshold::MaxPsnrLoss { decibels: amount },
    })
}

fn measure(
    baseline: Option<PathBuf>,
    threshold: Option<Threshold>,
    coverage: Option<CoveragePolicy>,
    expected_sse: Option<u128>,
) -> Result<MetricOperation, UsageError> {
    match (baseline, threshold, coverage, expected_sse) {
        (None, None, None, None) => Ok(MetricOperation::Measure(None)),
        (Some(path), Some(threshold), coverage, expected_sse) => {
            Ok(MetricOperation::Measure(Some(NewBaseline {
                path,
                threshold,
                coverage: coverage.unwrap_or(CoveragePolicy::WholeStreams),
                expected_sse,
            })))
        }
        _ => Err(UsageError::MetricOptions(
            "Supply --write-baseline and one threshold together.",
        )),
    }
}

fn flag(arg: OsString, command: &str) -> Result<&'static str, UsageError> {
    Ok(match arg.to_str() {
        Some("--json") => "--json",
        Some("--cancel-stdin") => "--cancel-stdin",
        Some("--report") => "--report",
        Some("--grain") => "--grain",
        Some("--offset") => "--offset",
        Some("--metric") if command != "compare" => "--metric",
        Some("--range") if command != "compare" => "--range",
        Some("--baseline") if command == "regress" => "--baseline",
        Some("--write-baseline") if command == "measure" => "--write-baseline",
        Some("--coverage") if command == "measure" => "--coverage",
        Some("--expected-sse") if command == "measure" => "--expected-sse",
        Some("--max-mse-increase") if command == "measure" => "--max-mse-increase",
        Some("--max-psnr-loss") if command == "measure" => "--max-psnr-loss",
        Some("--max-vmaf-loss") if command == "measure" => "--max-vmaf-loss",
        _ => return Err(UsageError::Unknown(arg)),
    })
}

fn next_arg(
    args: &mut impl Iterator<Item = OsString>,
    name: &'static str,
) -> Result<OsString, UsageError> {
    args.next()
        .filter(|arg| !arg.as_encoded_bytes().starts_with(b"--"))
        .ok_or(UsageError::MissingValue(name))
}

fn path_arg(
    args: &mut impl Iterator<Item = OsString>,
    name: &'static str,
) -> Result<PathBuf, UsageError> {
    task_path(name, args.next().ok_or(UsageError::MissingValue(name))?)
}

fn range(text: &str) -> Option<MetricRange> {
    let (first, last) = text.split_once(':')?;
    let first = first.parse::<u64>().ok()?;
    let last = last.parse::<u64>().ok()?;
    (first <= last && last < 2 * MAX_METRIC_PAIRS).then_some(MetricRange::Rows { first, last })
}
