// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Bounded encoding experiments: a small explicit matrix of rate factors
//! and speed presets on one checked source.
//!
//! An [`Experiment`] does not change once it is queued: the source and its
//! identity, the shared requested settings, the codec identity and the
//! frozen job of each trial stay as they were. Studio only adds what
//! happened: the outcome of each trial job and its quality measurement.
//!
//! Each trial is an ordinary job of the queue. It has the preflight, the
//! verification, the safe publication, Cancel, worker loss and the restart
//! recovery of every encode. Studio runs one job at a time. It starts the
//! measurement of a trial only while no encode runs, and it stops a
//! measurement when an encode starts. So trials do not run at the same time
//! and an experiment does not measure during an encode, except for the
//! moment of that stop. Other work on the computer can still change a time.
//!
//! Comparability: the table ranks a trial only when its job completed, its
//! measurement is complete and covers every picture, and its source, metric
//! version, picture format, alignment and film grain policy, measuring codec
//! and encoder equal those of the first ranked trial. Other trials stay in
//! the table with the reason. Timings are shown and are never ranked.

use std::cmp::Ordering;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use studio_domain::compare::metrics::{
    Coverage, MetricEnd, MetricRange, MetricRequest, MetricRow, PictureFormat, Psnr,
    StructuralMetric, VmafRequest, VmafRuntimeIdentity,
};
use studio_domain::compare::rd;
use studio_domain::compare::{
    AlignmentBasis, DescribeInput, EncodeProvenance, InputIdentity, Position, SampleDomain,
    StreamInput,
};
use studio_domain::job::{JobPurpose, JobSpec, JobTiming, Rational};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, SourceRef};
use studio_domain::protocol::OptionsIdentity;

use crate::compare::Compare;
use crate::metrics::{MetricChoice, Metrics, SavedMetrics};
use crate::present::metrics::worst_row;
use crate::queue::{Ending, Item, ItemId};

mod curves;
pub use curves::Selection;

/// The most rate factors of one experiment.
pub const MAX_CRF_VALUES: usize = 4;

/// The most speed presets of one experiment.
pub const MAX_PRESET_VALUES: usize = 3;

/// The most trials of one experiment.
pub const MAX_TRIALS: usize = MAX_CRF_VALUES * MAX_PRESET_VALUES;

/// What happened to the job of a trial.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TrialOutcome {
    /// The verified output is at its destination.
    Completed {
        /// The output with the job that published it.
        result: StreamInput,
        /// From Start to the end of the job, as the app saw it: the
        /// preflight, the journal save and the process start included.
        /// `None` when the app did not see the job end.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wall_us: Option<u64>,
        /// The parts that the engine measured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timing: Option<JobTiming>,
    },
    /// The engine reported a failure. Nothing was published.
    Failed {
        /// Why, for the user.
        message: String,
    },
    /// The job stopped on request. Nothing was published.
    Cancelled,
    /// The engine process ended without an answer.
    Lost {
        /// What happened, for the user.
        message: String,
    },
    /// The app closed or stopped while the job ran.
    Interrupted,
    /// The job never started.
    NotRun {
        /// Why, for the user.
        message: String,
    },
}

/// One configuration of the matrix and what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    /// The rate factor of the trial.
    pub crf: u8,
    /// The speed preset of the trial.
    pub preset: u8,
    /// The queue item of the job in this data folder. An experiment from a
    /// file has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<ItemId>,
    /// The frozen job: source, destination and requested settings.
    pub job: JobSpec,
    /// `None` while the job waits or runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TrialOutcome>,
    /// The measurement of the output against the source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<SavedMetrics>,
    /// The measured pair with the lowest quality under its metric policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowest: Option<Position>,
    /// Why the output has no measurement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unmeasured: Option<String>,
}

impl Trial {
    /// The output with the job that published it, when the job completed.
    #[must_use]
    pub const fn result(&self) -> Option<&StreamInput> {
        match &self.outcome {
            Some(TrialOutcome::Completed { result, .. }) => Some(result),
            _ => None,
        }
    }

    /// The size of the published output.
    #[must_use]
    pub fn bytes(&self) -> Option<u64> {
        Some(self.result()?.encode.as_ref()?.bytes)
    }
}

/// A matrix of configurations on one source, and its trials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Experiment {
    /// The source, as its check identified it.
    pub source: SourceRef,
    /// The visible picture format of the source.
    pub format: PictureFormat,
    /// The exact rate from the checked source. Older experiments omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_rate: Option<Rational>,
    /// The option schema and codec revision that checked the source.
    pub codec: OptionsIdentity,
    /// The structural policy selected at queue time. Old experiments use MSE and PSNR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structural: Option<StructuralMetric>,
    /// The VMAF policy selected at queue time, when chosen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmaf: Option<VmafRequest>,
    /// The upper storage estimate of all outputs, in bytes. See [`estimate`].
    pub estimate: Option<u64>,
    /// The trials: each speed preset from the fastest, with each rate factor.
    pub trials: Vec<Trial>,
}

impl Experiment {
    /// The quality metric policy of this experiment.
    #[must_use]
    pub const fn metric_choice(&self) -> MetricChoice {
        if let Some(vmaf) = self.vmaf {
            MetricChoice::Vmaf(vmaf)
        } else if let Some(structural) = self.structural {
            MetricChoice::Structural(structural)
        } else {
            MetricChoice::SampleError
        }
    }
}

/// The unit of an estimate: the uncompressed pictures of the source.
const fn sample_bytes(format: &PictureFormat) -> u64 {
    if format.bit_depth > 8 { 2 } else { 1 }
}

/// The upper storage estimate of the outputs of `jobs`: each output at most
/// the size of the uncompressed source pictures, and each decision trace
/// file at most [`max_sidecar_bytes`] of its request. `None`
/// when the frame count is not known.
///
/// [`max_sidecar_bytes`]: studio_domain::trace::TraceRequest::max_sidecar_bytes
#[must_use]
pub fn estimate(format: &PictureFormat, frames: Option<u64>, jobs: &[JobSpec]) -> Option<u64> {
    let picture: u64 = format.plane_samples().iter().sum::<u64>() * sample_bytes(format);
    let output = picture.checked_mul(frames?)?;
    jobs.iter().try_fold(0_u64, |total, job| {
        let trace = job.trace.as_ref().map_or(0, |t| t.max_sidecar_bytes());
        total.checked_add(output)?.checked_add(trace)
    })
}

/// The values of one axis as the user typed them: whole numbers in
/// `range`, separated by commas or spaces. They are sorted and each value
/// counts once.
///
/// # Errors
/// What to type instead.
pub fn parse_values(
    text: &str,
    name: &str,
    range: RangeInclusive<u8>,
    most: usize,
) -> Result<Vec<u8>, String> {
    let mut values = Vec::new();
    for word in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|word| !word.is_empty())
    {
        let Some(value) = word.parse().ok().filter(|value| range.contains(value)) else {
            let shown: String = word.chars().filter(|c| !c.is_control()).take(12).collect();
            return Err(format!(
                "Type {name} values from {} to {}. \"{shown}\" is not one.",
                range.start(),
                range.end()
            ));
        };
        if !values.contains(&value) {
            values.push(value);
        }
    }
    if values.is_empty() {
        return Err(format!("Type at least one {name} value."));
    }
    if values.len() > most {
        return Err(format!("Type at most {most} {name} values."));
    }
    values.sort_unstable();
    Ok(values)
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// The outcome of item `item`, which ended as `ending`.
fn outcome_of(item: &Item, ending: &Ending, now: Instant) -> TrialOutcome {
    match ending {
        Ending::Completed(report) => {
            let encode = item
                .attempt()
                .and_then(|attempt| EncodeProvenance::of(&attempt.job, report, &attempt.policy));
            let Some(encode) = encode else {
                return TrialOutcome::Failed {
                    message: "The job completed, but Studio has no record of the stream it \
                              published."
                        .into(),
                };
            };
            TrialOutcome::Completed {
                result: StreamInput {
                    path: report.destination.clone(),
                    selection: LayerDecodeSelection::Default,
                    encode: Some(Box::new(encode)),
                },
                wall_us: item
                    .activity()
                    .map(|activity| micros(activity.elapsed(now))),
                timing: report.timing,
            }
        }
        Ending::Cancelled => TrialOutcome::Cancelled,
        Ending::Failed(failure) => TrialOutcome::Failed {
            message: crate::present::failure_text(failure),
        },
        Ending::Lost { why, .. } => TrialOutcome::Lost {
            message: why.clone(),
        },
        Ending::Interrupted(_) => TrialOutcome::Interrupted,
    }
}

/// The measured pair with the lowest quality of all planes.
#[must_use]
pub(crate) fn lowest(rows: &[MetricRow], request: &MetricRequest) -> Option<Position> {
    let row = if request.structural.is_some() || request.vmaf.is_some() {
        rows.get(worst_row(0..rows.len(), rows, request)?)
    } else {
        // Legacy experiments select the last pair when the error is the same.
        rows.iter()
            .max_by_key(|row| row.sse.iter().map(|&sse| u128::from(sse)).sum::<u128>())
    }?;
    Some(Position {
        a: Some(row.a),
        b: Some(row.b),
    })
}

/// The most characters of a message that an experiment keeps.
pub const MAX_MESSAGE: usize = 1024;

/// The most options that the job of one trial can record.
const MAX_OPTIONS: usize = 4096;

impl Experiment {
    /// Checks an experiment that came from a file or the journal.
    ///
    /// # Errors
    /// The reason, when a value is outside what Studio makes.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self
            .frame_rate
            .is_some_and(|rate| rate.num == 0 || rate.den == 0)
        {
            return Err("an experiment with an invalid source frame rate");
        }
        if !self.format.is_supported() {
            return Err("an experiment with a picture format that Studio does not encode");
        }
        if self.trials.is_empty() || self.trials.len() > MAX_TRIALS {
            return Err("an experiment with too many or no trials");
        }
        if self.structural.is_some() && self.vmaf.is_some() {
            return Err("an experiment with both structural and VMAF policies");
        }
        if let Some(vmaf) = self.vmaf {
            vmaf.validate()?;
        }
        let long = |text: &str| text.chars().nth(MAX_MESSAGE).is_some();
        // The settings of a trial without its axes: the same for every trial.
        let shared = |trial: &Trial| {
            let mut settings = trial.job.settings.clone();
            settings.base.crf = self.trials[0].job.settings.base.crf;
            settings.base.preset = self.trials[0].job.settings.base.preset;
            settings
        };
        let first = shared(&self.trials[0]);
        for (at, trial) in self.trials.iter().enumerate() {
            let base = trial.job.settings.base;
            if !is_trial_job(&trial.job, &self.source)
                || base.crf.get() != trial.crf
                || base.preset.get() != trial.preset
                || trial.job.settings.values.len() > MAX_OPTIONS
            {
                return Err("a trial whose job is not a trial of its experiment");
            }
            if shared(trial) != first {
                return Err(
                    "trials that differ in a setting other than the rate factor and the speed preset",
                );
            }
            if self.trials[..at]
                .iter()
                .any(|t| (t.crf, t.preset) == (trial.crf, trial.preset))
            {
                return Err("two trials with the same rate factor and speed preset");
            }
            let message = match &trial.outcome {
                Some(
                    TrialOutcome::Failed { message }
                    | TrialOutcome::Lost { message }
                    | TrialOutcome::NotRun { message },
                ) => Some(message.as_str()),
                _ => None,
            };
            if message
                .into_iter()
                .chain(trial.unmeasured.as_deref())
                .any(long)
            {
                return Err("a trial message that is too long");
            }
            if let Some(result) = trial.result() {
                let encode = result
                    .encode
                    .as_deref()
                    .ok_or("a trial result without its job")?;
                if result.path != trial.job.destination
                    || encode.source != self.source
                    || encode.effective.len() > MAX_OPTIONS
                    || encode.requested.values.len() > MAX_OPTIONS
                {
                    return Err("a trial result that its job did not publish");
                }
                // A result names the settings and the codec of its own job.
                if encode.requested != trial.job.settings || encode.codec != trial.job.identity {
                    return Err("a trial result with other settings than its trial");
                }
            }
            if let Some(metrics) = &trial.metrics {
                let identity = &metrics.request.identity;
                let output = matches!(&identity.b.input, DescribeInput::Stream { path, selection }
                    if trial.result().is_some_and(|result| path == &result.path && selection == &result.selection));
                let source = matches!(&identity.a.input,
                    DescribeInput::Source { source } if source == &self.source)
                    && identity.a.fingerprint == self.source.fingerprint;
                if !output || !source {
                    return Err("a measurement that is not of its trial and source");
                }
                metrics.validate()?;
            }
            if trial
                .lowest
                .is_some_and(|p| trial.metrics.as_ref().is_none_or(|m| !measured_pair(m, p)))
            {
                return Err("a trial pair that names no measured picture");
            }
        }
        Ok(())
    }

    /// Whether every trial has an outcome.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.trials.iter().all(|trial| trial.outcome.is_some())
    }

    /// The items of the trials that have no outcome.
    #[must_use]
    pub fn pending(&self) -> Vec<ItemId> {
        self.trials
            .iter()
            .filter(|trial| trial.outcome.is_none())
            .filter_map(|trial| trial.item)
            .collect()
    }

    /// Records the outcome of each trial whose item ended. Returns whether
    /// anything changed. An outcome is recorded once: a later retry of the
    /// item is not part of the experiment. Until then, a trial keeps the
    /// destination of its item: a destination check can give it the next
    /// free name after it was queued.
    pub fn follow(&mut self, items: &[Item], now: Instant) -> bool {
        let mut changed = false;
        for trial in self.trials.iter_mut().filter(|t| t.outcome.is_none()) {
            let outcome = match trial
                .item
                .map(|id| items.iter().find(|item| item.id() == id))
            {
                None => Some(TrialOutcome::NotRun {
                    message: "This trial did not run in this Studio.".into(),
                }),
                Some(None) => Some(TrialOutcome::NotRun {
                    message: "The job left the list before it ran.".into(),
                }),
                Some(Some(item)) => {
                    let job = item
                        .submission()
                        .map(|s| &s.job)
                        .or_else(|| item.attempt().map(|a| &a.job));
                    if let Some(job) = job.filter(|j| j.destination != trial.job.destination) {
                        trial.job.destination = job.destination.clone();
                        changed = true;
                    }
                    item.ending().map(|ending| outcome_of(item, ending, now))
                }
            };
            if outcome.is_some() {
                trial.outcome = outcome;
                changed = true;
            }
        }
        changed
    }

    /// Marks the trials that have not started as not run, for a stop by the
    /// user. Returns their items, which must leave the queue.
    pub fn stop(&mut self, waiting: &[ItemId]) -> Vec<ItemId> {
        let mut stopped = Vec::new();
        for trial in &mut self.trials {
            if trial.outcome.is_none()
                && let Some(id) = trial.item.filter(|id| waiting.contains(id))
            {
                trial.outcome = Some(TrialOutcome::NotRun {
                    message: "You stopped the experiment before this trial ran.".into(),
                });
                stopped.push(id);
            }
            if trial.result().is_some() && trial.metrics.is_none() && trial.unmeasured.is_none() {
                trial.unmeasured =
                    Some("You stopped the experiment before Studio measured it.".into());
            }
        }
        stopped
    }

    /// The first completed trial of this data folder that has no
    /// measurement and no reason for none. A trial from a file is never
    /// measured by itself: its paths are untrusted data, so only an action
    /// of the user on that trial reads its files.
    #[must_use]
    pub fn next_to_measure(&self) -> Option<usize> {
        self.trials.iter().position(|trial| {
            trial.item.is_some()
                && trial.result().is_some()
                && trial.metrics.is_none()
                && trial.unmeasured.is_none()
        })
    }

    /// Why trial `trial` cannot be ranked by itself, or its measurement.
    fn measured<'a>(&self, trial: &'a Trial) -> Result<&'a SavedMetrics, String> {
        let frames = match &trial.outcome {
            None => return Err("The trial has not ended.".into()),
            Some(TrialOutcome::Completed { result, .. }) => {
                result.encode.as_ref().map(|encode| encode.frames)
            }
            Some(_) => return Err("The trial did not complete.".into()),
        };
        let Some(metrics) = &trial.metrics else {
            return Err(trial.unmeasured.clone().unwrap_or_else(|| {
                if trial.item.is_some() {
                    "Studio has not measured it yet.".into()
                } else {
                    "Not measured. This trial came from a file. Open it in Compare to measure it."
                        .into()
                }
            }));
        };
        let coverage = &metrics.request.coverage;
        metrics.request.validate()?;
        if metrics.request.structural != self.structural || metrics.request.vmaf != self.vmaf {
            Err("Another metric policy measured it.".into())
        } else if trial.job.identity.as_ref() != Some(&self.codec) {
            Err("Another encoder revision encoded it.".into())
        } else if trial.job.fingerprint != self.source.fingerprint
            || trial.job.video_stream != self.source.video_stream
        {
            Err("It encoded another source.".into())
        } else if let MetricEnd::Failed { message, .. } = &metrics.end {
            Err(format!("The measurement failed. {message}"))
        } else if metrics.end == MetricEnd::Cancelled {
            Err(format!(
                "The measurement stopped after {} of {} pairs.",
                metrics.measured, coverage.pairs
            ))
        } else if metrics.end != MetricEnd::Complete || metrics.measured != coverage.pairs {
            Err(format!(
                "The measurement covers {} of {} pairs.",
                metrics.measured, coverage.pairs
            ))
        } else if self.vmaf.is_some() && (metrics.vmaf.is_none() || metrics.vmaf_runtime.is_none())
        {
            Err("The VMAF measurement did not produce a verified score.".into())
        } else if coverage.pairs == 0
            || frames != Some(coverage.pairs)
            || metrics.request.range != MetricRange::All
            || coverage.rows != coverage.pairs
            || coverage.only_a > 0
            || coverage.only_b > 0
            || coverage.outside > 0
        {
            Err("The measurement does not cover every picture.".into())
        } else {
            Ok(metrics)
        }
    }

    /// Retains every trial of one preset in experiment order for BD-rate.
    ///
    /// # Errors
    /// Returns the reason the series lacks complete native trial evidence.
    pub fn rd_points(&self, preset: u8) -> Result<Vec<rd::Point<'_>>, rd::Refusal> {
        self.trials
            .iter()
            .filter(|trial| trial.preset == preset)
            .map(|trial| self.rd_point(trial))
            .collect()
    }

    pub(crate) fn rd_point<'a>(&self, trial: &'a Trial) -> Result<rd::Point<'a>, rd::Refusal> {
        self.frame_rate.ok_or(rd::Refusal::Timing)?;
        if self.structural.is_some() || self.vmaf.is_some() {
            return Err(rd::Refusal::Metric);
        }
        let metrics = trial.metrics.as_ref().ok_or(rd::Refusal::Coverage)?;
        let encode = trial
            .result()
            .and_then(|stream| stream.encode.as_deref())
            .ok_or(rd::Refusal::Output)?;
        if encode.codec.as_ref() != Some(&self.codec)
            || encode.requested.base.preset.get() != trial.preset
            || encode.requested.base.crf.get() != trial.crf
        {
            return Err(rd::Refusal::Configuration);
        }
        if encode.source != self.source {
            return Err(rd::Refusal::Source);
        }
        if metrics.request.format != self.format || metrics.validate().is_err() {
            return Err(rd::Refusal::Metric);
        }
        let point = rd::Point {
            encode,
            frame_rate: self.frame_rate,
            request: &metrics.request,
            measured: metrics.measured,
            end: &metrics.end,
            error: metrics.scores().all,
        };
        point.quality()?;
        point.bits_per_second()?;
        Ok(point)
    }

    /// The trials in table order: the ranked trials sorted by `sort`, then
    /// the other trials in their order, each with why it is not ranked.
    #[must_use]
    pub fn rows(&self, sort: Sort) -> Vec<Row> {
        let mut reference: Option<&SavedMetrics> = None;
        let mut rows: Vec<Row> = self
            .trials
            .iter()
            .enumerate()
            .map(|(index, trial)| {
                let rank = self.measured(trial).and_then(|metrics| {
                    let quality = quality_value(metrics)
                        .ok_or("The measurement has no score for its metric policy.")?;
                    let key = comparable(metrics);
                    match reference {
                        None => reference = Some(metrics),
                        Some(first) if comparable(first) != key => {
                            return Err("Its measurement is not comparable with the first \
                                        ranked trial: another source, picture format, \
                                        policy or codec."
                                .into());
                        }
                        Some(_) => {}
                    }
                    Ok(Ranked {
                        bytes: trial.bytes().unwrap_or_default(),
                        quality,
                    })
                });
                Row { index, rank }
            })
            .collect();
        rows.sort_by(|x, y| match (&x.rank, &y.rank) {
            (Ok(a), Ok(b)) => sort.order(a, b).then(x.index.cmp(&y.index)),
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => x.index.cmp(&y.index),
        });
        rows
    }
}

/// Whether the saved position names a pair in the measured prefix.
fn measured_pair(metrics: &SavedMetrics, position: Position) -> bool {
    let Some((a, b)) = position.a.zip(position.b) else {
        return false;
    };
    let mut remaining = metrics.measured;
    metrics.request.runs.iter().any(|run| {
        let count = remaining.min(run.count);
        remaining -= count;
        a.checked_sub(run.a)
            .zip(b.checked_sub(run.b))
            .is_some_and(|(x, y)| x == y && x < count)
    })
}

/// The saved aggregate under the recorded metric policy.
pub(crate) fn quality_value(metrics: &SavedMetrics) -> Option<f64> {
    if metrics.request.vmaf.is_some() {
        return metrics
            .vmaf_runtime
            .as_ref()
            .and(metrics.vmaf)
            .map(|score| score.mean.value());
    }
    if let Some(metric) = metrics.request.structural {
        return metrics
            .structural
            .filter(|score| score.metric == metric)
            .map(|score| score.all.value());
    }
    match metrics.scores().all.psnr(metrics.request.format.peak()) {
        Psnr::Infinite => Some(f64::INFINITY),
        Psnr::Decibels(value) => Some(value),
        Psnr::Unavailable => None,
    }
}

/// What two measurements must share to be ranked together.
fn comparable(metrics: &SavedMetrics) -> Comparable<'_> {
    let identity = &metrics.request.identity;
    (
        metrics.request.schema,
        &identity.a,
        &metrics.request.format,
        (identity.grain, identity.basis),
        identity.codec_revision.as_str(),
        metrics.request.structural,
        metrics.request.vmaf,
        metrics.vmaf_runtime.as_ref(),
        &metrics.request.native_domains,
        metrics.request.coverage,
    )
}

/// The metric version, the source, the picture format, the policies,
/// the measuring codec, verified VMAF runtime identity and the coverage.
type Comparable<'a> = (
    u32,
    &'a InputIdentity,
    &'a PictureFormat,
    (GrainPolicy, AlignmentBasis),
    &'a str,
    Option<StructuralMetric>,
    Option<VmafRequest>,
    Option<&'a VmafRuntimeIdentity>,
    &'a Option<[SampleDomain; 2]>,
    Coverage,
);

/// The order of the ranked trials.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Sort {
    /// The trial order: each speed preset from the fastest, with each rate factor.
    #[default]
    Trial,
    /// The smallest output first.
    Size,
    /// The highest quality of all planes first.
    Quality,
}

impl Sort {
    fn order(self, a: &Ranked, b: &Ranked) -> Ordering {
        match self {
            Self::Trial => Ordering::Equal,
            Self::Size => a.bytes.cmp(&b.bytes),
            Self::Quality => b.quality.total_cmp(&a.quality),
        }
    }
}

/// The values a ranked trial is sorted by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ranked {
    /// The size of the output.
    pub bytes: u64,
    /// The aggregate quality of all planes. PSNR is in dB and can be infinite.
    pub quality: f64,
}

/// One row of the results table.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// The index of the trial.
    pub index: usize,
    /// Its sort values, or why it is not ranked.
    pub rank: Result<Ranked, String>,
}

/// The measurement of one trial: the read of the pair, then the
/// measurement of its pictures. Each has its own engine process.
#[derive(Debug, Default)]
pub(crate) struct Measuring {
    /// The index of the trial.
    pub(crate) trial: usize,
    pub(crate) compare: Compare,
    pub(crate) metrics: Metrics,
}

/// The experiment of the window and what the panel shows.
#[derive(Debug, Default)]
pub struct Lab {
    pub(crate) experiment: Option<Experiment>,
    pub(crate) curves: Selection,
    pub(crate) measuring: Option<Measuring>,
    /// The matrix as typed: rate factors, then speed presets.
    pub(crate) typed: (String, String),
    /// The selected policy for the next experiment.
    pub(crate) next_metric: MetricChoice,
    pub(crate) shown: bool,
    pub(crate) sort: Sort,
    /// The index of the selected trial.
    pub(crate) selected: Option<usize>,
    pub(crate) notice: Option<(String, bool)>,
    pub(crate) dirty: bool,
    /// The experiment that an investigation file holds: the last one that
    /// Studio opened from a file or saved to one.
    pub(crate) filed: Option<Experiment>,
    pub(crate) filed_curves: Option<Selection>,
    /// The file of the source no longer has the identity of the experiment.
    pub(crate) source_changed: bool,
    /// The number of the last check of the source identity.
    pub(crate) source_check: u64,
    /// The tick of the record of changed files at the start of that check.
    pub(crate) source_started: u64,
    /// The output folder of the preview and the answer of the last check
    /// of its free space. The answer is `None` while the check runs.
    pub(crate) space: Option<(PathBuf, Option<Result<u64, String>>)>,
    /// The number of the last check of the free space.
    pub(crate) space_check: u64,
}

impl Lab {
    /// The panel of an experiment that the journal kept.
    #[must_use]
    pub fn restored(experiment: Option<Experiment>) -> Self {
        Self {
            next_metric: experiment
                .as_ref()
                .map_or(MetricChoice::SampleError, Experiment::metric_choice),
            experiment,
            typed: ("24, 32, 40".into(), "10".into()),
            ..Self::default()
        }
    }

    /// The experiment, when there is one.
    #[must_use]
    pub const fn experiment(&self) -> Option<&Experiment> {
        self.experiment.as_ref()
    }

    /// Whether the panel is shown.
    #[must_use]
    pub const fn shown(&self) -> bool {
        self.shown
    }

    /// The order of the table.
    #[must_use]
    pub const fn sort(&self) -> Sort {
        self.sort
    }

    /// The index of the selected trial.
    #[must_use]
    pub const fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub(crate) fn selected_trial(&self) -> Option<&Trial> {
        self.experiment.as_ref()?.trials.get(self.selected?)
    }

    /// The trial that Studio measures now.
    #[must_use]
    pub fn measuring(&self) -> Option<usize> {
        self.measuring.as_ref().map(|m| m.trial)
    }

    /// The matrix as typed.
    #[must_use]
    pub fn typed(&self) -> (&str, &str) {
        (&self.typed.0, &self.typed.1)
    }

    /// What the last action said, and whether it is a problem.
    #[must_use]
    pub fn notice(&self) -> Option<(&str, bool)> {
        self.notice
            .as_ref()
            .map(|(text, problem)| (text.as_str(), *problem))
    }

    pub(crate) fn say(&mut self, text: impl Into<String>, problem: bool) {
        self.notice = Some((text.into(), problem));
        self.dirty = true;
    }

    /// Whether an Open of an investigation file can replace an experiment
    /// that no file holds. Open keeps an experiment that has not ended.
    #[must_use]
    pub fn unsaved(&self) -> bool {
        self.experiment.as_ref().is_some_and(|e| {
            e.ended()
                && (self.filed.as_ref() != Some(e)
                    || self.filed_curves.as_ref() != self.saved_curves())
        })
    }

    /// Whether the source file changed after the experiment, as the last
    /// check found.
    #[must_use]
    pub const fn source_changed(&self) -> bool {
        self.source_changed
    }

    /// The free space of the output folder of the preview: `None` while
    /// Studio checks it or when there is no folder to check.
    #[must_use]
    pub fn space(&self) -> Option<&Result<u64, String>> {
        self.space.as_ref()?.1.as_ref()
    }

    /// Whether the panel changed since the last call.
    pub const fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }
}

/// Whether `job` can be the job of a trial of an experiment on `source`.
#[must_use]
pub fn is_trial_job(job: &JobSpec, source: &SourceRef) -> bool {
    job.purpose == JobPurpose::Encode
        && job.source == source.path
        && job.fingerprint == source.fingerprint
        && job.video_stream == source.video_stream
        && job.pass_artifact.is_none()
        && job.pass_digest.is_none()
}

#[cfg(test)]
pub(crate) mod tests;
