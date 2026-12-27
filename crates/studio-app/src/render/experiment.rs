// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the experiment into the window's `Experiment` global: the
//! preview, the table, the plot and the actions of the selected trial.

use std::fmt::Write as _;

use slint::{ComponentHandle, SharedString};
use studio_domain::compare::metrics::{Psnr, VmafCapability};
use studio_domain::job::JobTiming;

use super::{model, refill};
use crate::experiment::{Experiment, Row, Sort, Trial, TrialOutcome, quality_value};
use crate::metrics::MetricChoice;
use crate::present::{
    self,
    metrics::{
        policy_lines, psnr_text, structural_label, structural_policy_lines, structural_text,
        vmaf_label, vmaf_policy_lines, vmaf_text,
    },
};
use crate::queue::ItemState;
use crate::session::Session;
use crate::state::AppState;
use studio_ui::{AppWindow, Experiment as Panel, TrialRow};

mod curves;
mod plot;

/// The size of the plot, in logical pixels.
const PLOT: (f32, f32) = (360.0, 160.0);
/// The space between the plot border and its outer points.
const PLOT_MARGIN: f32 = 12.0;

fn seconds(us: u64) -> String {
    // Display precision only.
    #[allow(clippy::cast_precision_loss)]
    let seconds = us as f64 / 1e6;
    format!("{seconds:.2} s")
}

/// The full timing of a trial: each part that the engine measured and the
/// wall time that the app saw.
fn timing_text(wall: Option<u64>, timing: Option<&JobTiming>) -> String {
    let mut parts = Vec::new();
    if let Some(t) = timing {
        parts.push(format!(
            "encoder with packet writes and the flush to disk {}",
            seconds(t.encoder_us)
        ));
        parts.push(format!("source reading {}", seconds(t.source_us)));
        parts.push(format!("verification {}", seconds(t.verifying_us)));
        if t.trace_us > 0 {
            parts.push(format!("trace {}", seconds(t.trace_us)));
        }
    }
    if let Some(wall) = wall {
        parts.push(format!("wall {}", seconds(wall)));
    }
    if parts.is_empty() {
        "Not measured".into()
    } else {
        parts.join(", ")
    }
}

/// The timing of a trial in the table: the encoder and the wall time.
fn timing_cell(wall: Option<u64>, timing: Option<&JobTiming>) -> String {
    let parts: Vec<String> = [
        timing.map(|t| format!("encoder and writes {}", seconds(t.encoder_us))),
        wall.map(|w| format!("wall {}", seconds(w))),
    ]
    .into_iter()
    .flatten()
    .collect();
    if parts.is_empty() {
        "Not measured".into()
    } else {
        parts.join(" · ")
    }
}

/// The state of a trial in words.
fn status(trial: &Trial, state: &AppState, measuring: bool) -> String {
    match &trial.outcome {
        Some(TrialOutcome::Completed { .. }) if measuring => "Completed. Measuring".into(),
        Some(TrialOutcome::Completed { .. }) => "Completed".into(),
        Some(TrialOutcome::Failed { message }) => format!("Failed. {message}"),
        Some(TrialOutcome::Cancelled) => "Cancelled".into(),
        Some(TrialOutcome::Lost { message }) => format!("Lost. {message}"),
        Some(TrialOutcome::Interrupted) => "Interrupted when Studio stopped".into(),
        Some(TrialOutcome::NotRun { message }) => format!("Not run. {message}"),
        None => {
            let item = trial
                .item
                .and_then(|id| state.items().iter().find(|i| i.id() == id));
            match item.map(|i| (i.state(), i.destination().exists)) {
                Some((ItemState::Running | ItemState::Publishing, _)) => "Encoding".into(),
                Some((ItemState::Waiting, true)) => {
                    "Waiting. A file is at its destination, so it cannot start.".into()
                }
                Some((ItemState::Waiting, false)) => "Waiting".into(),
                _ => "Waiting for its job".into(),
            }
        }
    }
}

fn coverage(trial: &Trial) -> String {
    match &trial.metrics {
        Some(m) => format!("{} of {} pairs", m.measured, m.request.coverage.pairs),
        None if trial.unmeasured.is_some() => "Unavailable".into(),
        None if trial.result().is_some() => "Not yet".into(),
        None => "—".into(),
    }
}

pub(crate) fn quality_name(choice: MetricChoice) -> &'static str {
    match choice {
        MetricChoice::SampleError => "PSNR",
        MetricChoice::Structural(metric) => structural_label(metric),
        MetricChoice::Vmaf(req) => vmaf_label(req.model),
    }
}

pub(crate) fn quality_text(value: f64, choice: MetricChoice) -> String {
    match choice {
        MetricChoice::Vmaf(_) => vmaf_text(value),
        MetricChoice::Structural(_) => structural_text(value),
        MetricChoice::SampleError => {
            let psnr = if value.is_infinite() {
                Psnr::Infinite
            } else {
                Psnr::Decibels(value)
            };
            psnr_text(psnr)
        }
    }
}

fn row_of(
    experiment: &Experiment,
    row: &Row,
    state: &AppState,
    measuring: Option<usize>,
) -> TrialRow {
    let trial = &experiment.trials[row.index];
    let choice = experiment.metric_choice();
    let quality = trial
        .metrics
        .as_ref()
        .filter(|m| {
            m.request.structural == experiment.structural && m.request.vmaf == experiment.vmaf
        })
        .and_then(quality_value)
        .map(|value| quality_text(value, choice));
    let size = trial.bytes().map(present::bytes);
    let timing = match &trial.outcome {
        Some(TrialOutcome::Completed {
            wall_us, timing, ..
        }) => timing_cell(*wall_us, timing.as_ref()),
        _ => "—".into(),
    };
    let status = status(trial, state, measuring == Some(row.index));
    let rank = match &row.rank {
        Ok(_) => String::new(),
        Err(why) => why.clone(),
    };
    let number = row.index + 1;
    let mut label = format!(
        "Trial {number}, rate factor {}, speed preset {}. {status}.",
        trial.crf, trial.preset
    );
    if let Some(size) = &size {
        let _ = write!(label, " Size {size}.");
    }
    if let Some(quality) = &quality {
        let metric = quality_name(choice);
        let scope = if choice.vmaf().is_some() {
            " (luma Y)"
        } else {
            " of all planes"
        };
        let unit = if choice == MetricChoice::SampleError {
            " decibels"
        } else {
            ""
        };
        let _ = write!(label, " {metric}{scope} {quality}{unit}.");
    }
    let measured = coverage(trial);
    let _ = write!(label, " Measured {measured}.");
    label.push(' ');
    label.push_str(if rank.is_empty() {
        "Ranked."
    } else {
        "Not ranked: "
    });
    label.push_str(&rank);
    TrialRow {
        index: i32::try_from(row.index).unwrap_or(-1),
        trial: number.to_string().into(),
        crf: trial.crf.to_string().into(),
        preset: trial.preset.to_string().into(),
        status: status.into(),
        size: size.unwrap_or_else(|| "—".into()).into(),
        quality: quality.unwrap_or_else(|| "—".into()).into(),
        coverage: measured.into(),
        timing: timing.into(),
        rank: rank.into(),
        ranked: row.rank.is_ok(),
        label: label.into(),
    }
}

/// The plot of size against quality of all planes for ranked trials.
/// Returns the path, the caption and the selected point.
fn plot(
    rows: &[Row],
    selected: Option<usize>,
    choice: MetricChoice,
) -> (String, String, Option<(f32, f32)>) {
    let points: Vec<(usize, u64, f64)> = rows
        .iter()
        .filter_map(|row| {
            let rank = row.rank.as_ref().ok()?;
            rank.quality
                .is_finite()
                .then_some((row.index, rank.bytes, rank.quality))
        })
        .collect();
    let infinite = rows
        .iter()
        .filter(|row| {
            row.rank
                .as_ref()
                .is_ok_and(|rank| rank.quality.is_infinite())
        })
        .count();
    if points.len() < 2 {
        return (String::new(), String::new(), None);
    }
    let (low, high) = points
        .iter()
        .fold((u64::MAX, 0), |(l, h), p| (l.min(p.1), h.max(p.1)));
    let (bottom, top) = points
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), p| {
            (l.min(p.2), h.max(p.2))
        });
    // Display precision only.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    let place = |bytes: u64, quality: f64| -> (f32, f32) {
        let share = |v: f64, lo: f64, hi: f64| if hi > lo { (v - lo) / (hi - lo) } else { 0.5 };
        let x = share(bytes as f64, low as f64, high as f64) as f32;
        let y = share(quality, bottom, top) as f32;
        (
            PLOT_MARGIN + x * (PLOT.0 - 2.0 * PLOT_MARGIN),
            PLOT.1 - PLOT_MARGIN - y * (PLOT.1 - 2.0 * PLOT_MARGIN),
        )
    };
    let mut commands = String::new();
    let mut marker = None;
    for &(index, bytes, quality) in &points {
        let (x, y) = place(bytes, quality);
        let _ = write!(
            commands,
            "M {:.1} {:.1} L {:.1} {:.1} M {:.1} {:.1} L {:.1} {:.1} ",
            x - 4.0,
            y,
            x + 4.0,
            y,
            x,
            y - 4.0,
            x,
            y + 4.0
        );
        if selected == Some(index) {
            marker = Some((x / PLOT.0, y / PLOT.1));
        }
    }
    let metric = quality_name(choice);
    let scope = if choice.vmaf().is_some() {
        " (luma Y)"
    } else {
        " of all planes"
    };
    let unit = if choice == MetricChoice::SampleError {
        " dB"
    } else {
        ""
    };
    let mut caption = format!(
        "Size against {metric}{scope} for {} ranked trials. Each cross is one trial.",
        points.len(),
    );
    if low == high {
        let _ = write!(caption, " Each trial shown is {}.", present::bytes(low));
    } else {
        let _ = write!(
            caption,
            " Size runs from {} on the left to {} on the right.",
            present::bytes(low),
            present::bytes(high),
        );
    }
    let bottom = quality_text(bottom, choice);
    let top = quality_text(top, choice);
    if bottom == top {
        let _ = write!(caption, " Each {metric} score rounds to {bottom}{unit}.");
    } else {
        let _ = write!(
            caption,
            " {metric} runs from {bottom}{unit} at the bottom to {top}{unit} at the top.",
        );
    }
    if infinite > 0 {
        let _ = write!(
            caption,
            " {infinite} ranked trials have no error and are not drawn."
        );
    }
    (commands.trim_end().to_owned(), caption, marker)
}

/// The part of the storage basis for `traced` trials with a decision trace.
fn trace_basis(traced: usize) -> String {
    match traced {
        0 => String::new(),
        1 => ", and the largest decision trace file that its request allows for the traced trial"
            .into(),
        n => format!(
            ", and the largest decision trace file that its request allows for each of the {n} traced trials"
        ),
    }
}

/// What the preview says about the free space of the output folder, and
/// whether it is a warning. It never blocks Queue: the estimate is an upper
/// bound, and the free space can change after the check.
fn space_text(estimate: Option<u64>, space: Option<&Result<u64, String>>) -> (String, bool) {
    match space {
        None => (
            "Free space in the output folder: Studio checks it.".into(),
            false,
        ),
        Some(Err(why)) => (
            format!(
                "Studio could not read the free space of the output folder. {}. You can still queue the trials.",
                why.trim_end_matches('.')
            ),
            true,
        ),
        Some(Ok(free)) if estimate.is_some_and(|bytes| bytes > *free) => (
            format!(
                "Warning: the storage estimate is larger than the free space in the output folder, {}. A trial fails if the disk becomes full. The estimate is an upper bound, so you can still queue the trials.",
                present::bytes(*free)
            ),
            true,
        ),
        Some(Ok(free)) => (
            format!(
                "Free space in the output folder: {}.",
                present::bytes(*free)
            ),
            false,
        ),
    }
}

/// The preview lines, whether they say why there is no plan, the Queue
/// text, and the free-space line with whether it is a warning.
fn plan_lines(session: &Session) -> (Vec<String>, bool, String, (String, bool)) {
    match session.experiment_plan() {
        Err(why) => (
            vec![why],
            true,
            "Queue Trials".into(),
            (String::new(), false),
        ),
        Ok(plan) => {
            let count = plan.jobs.len();
            let distinct = |value: fn(&studio_domain::job::JobSpec) -> u8| {
                plan.jobs
                    .iter()
                    .map(value)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
            };
            let counted = |n: usize, one: &str| {
                if n == 1 {
                    format!("1 {one}")
                } else {
                    format!("{n} {one}s")
                }
            };
            let mut lines = vec![format!(
                "{}: {} with {} each.",
                counted(count, "trial"),
                counted(
                    distinct(|job| job.settings.base.preset.get()),
                    "speed preset"
                ),
                counted(distinct(|job| job.settings.base.crf.get()), "rate factor"),
            )];
            if let Some(metric) = plan.structural {
                lines.push(format!("Quality policy {}.", metric.name()));
                if !metric.supports(&plan.format) {
                    let minimum = metric.minimum_plane_side();
                    lines.push(format!(
                        "{0} requires each plane to be at least {minimum} × {minimum}. Studio can encode these trials, but their {0} scores will be unavailable.",
                        quality_name(MetricChoice::Structural(metric)),
                    ));
                }
            } else if let Some(vmaf) = plan.vmaf {
                let sha = vmaf.model.sha256();
                let prefix = sha.get(..12).unwrap_or(sha);
                lines.push(format!(
                    "Quality policy {} (luma Y, SHA-256 {prefix}).",
                    vmaf.model.name()
                ));
            }
            let names: Vec<String> = plan
                .jobs
                .iter()
                .filter_map(|job| job.destination.to_path_buf().ok())
                .map(|path| present::file_name(&path))
                .collect();
            lines.push(format!(
                "Outputs, next to the source: {}.",
                names.join(", ")
            ));
            let traced = plan.jobs.iter().filter(|job| job.trace.is_some()).count();
            lines.push(match plan.estimate {
                Some(bytes) => format!(
                    "Storage: at most about {} for all outputs. Basis: each output at most the size of the uncompressed source pictures{}. Real outputs are usually much smaller.",
                    present::bytes(bytes),
                    trace_basis(traced),
                ),
                None => "Storage: Studio cannot estimate it, because the check of the source did not count its frames.".into(),
            });
            if plan.omits {
                lines.push("The outputs are video only. Queue to leave the other tracks and chapters of the source out.".into());
            }
            if traced > 0 {
                lines.push("Each trial also captures the decision trace that Encode asks for. Its time shows as trace time.".into());
            }
            if session.experiment().experiment().is_some() {
                lines.push("Queue replaces the experiment in this panel. Its jobs and output files stay. Save the investigation first to keep its results.".into());
            }
            (
                lines,
                false,
                if count == 1 {
                    "Queue 1 Trial".into()
                } else {
                    format!("Queue {count} Trials")
                },
                space_text(plan.estimate, session.experiment().space()),
            )
        }
    }
}

fn summary(
    experiment: &Experiment,
    rows: &[Row],
    measuring: Option<usize>,
    source_changed: bool,
) -> String {
    let count = |f: fn(&TrialOutcome) -> bool| {
        experiment
            .trials
            .iter()
            .filter(|t| t.outcome.as_ref().is_some_and(f))
            .count()
    };
    let completed = count(|o| matches!(o, TrialOutcome::Completed { .. }));
    let pending = experiment.trials.len() - count(|_| true);
    let ranked = rows.iter().filter(|r| r.rank.is_ok()).count();
    let mut text = format!(
        "{} trials: {completed} completed, {} ended without an output, {pending} wait or run. {ranked} ranked.",
        experiment.trials.len(),
        experiment.trials.len() - completed - pending,
    );
    if let Some(trial) = measuring {
        let _ = write!(text, " Studio measures trial {}.", trial + 1);
    }
    if source_changed {
        text.push_str(
            " The source file changed after this experiment, or it is missing. The results \
             and the ranking are about the old source.",
        );
    }
    text
}

/// The source of a new experiment in words.
fn source_text(state: &AppState) -> String {
    state.experiment_source().map_or_else(
        |_| "Source: none. Select a checked source in Encode.".to_owned(),
        |(item, facts)| {
            let frames = facts.frame_count.map_or_else(
                || "frame count not known".to_owned(),
                |n| format!("{n} frames"),
            );
            format!(
                "Source: {}, {} × {}, {}-bit, {frames}.",
                present::file_name(item.source()),
                facts.width,
                facts.height,
                facts.bit_depth,
            )
        },
    )
}

/// The configuration, status and recorded measurements of the selected trial.
fn detail_text(
    experiment: &Experiment,
    selected: Option<usize>,
    state: &AppState,
    measuring: Option<usize>,
) -> String {
    let Some((at, trial)) = selected.and_then(|at| Some((at, experiment.trials.get(at)?))) else {
        return String::new();
    };
    let name = trial
        .job
        .destination
        .to_path_buf()
        .map_or_default(|path| present::file_name(&path));
    let timing = match &trial.outcome {
        Some(TrialOutcome::Completed {
            wall_us, timing, ..
        }) => format!(" Time: {}.", timing_text(*wall_us, timing.as_ref())),
        _ => String::new(),
    };
    let metric = trial.metrics.as_ref().map_or_else(String::new, |metrics| {
        let choice = MetricChoice::from_request(&metrics.request);
        let name = match choice {
            MetricChoice::SampleError => "PSNR (dB)",
            MetricChoice::Structural(metric) => metric.name(),
            MetricChoice::Vmaf(req) => req.model.name(),
        };
        let scope = if choice.vmaf().is_some() {
            "luma Y"
        } else {
            "all planes"
        };
        let value_text = quality_value(metrics)
            .map_or_else(|| "Unavailable".into(), |value| quality_text(value, choice));
        format!(
            " Measured quality of {scope} ({name}) {value_text}. Coverage is {}.",
            coverage(trial)
        )
    });
    let status = status(trial, state, measuring == Some(at));
    format!(
        "Trial {}. CRF {}. Preset {}. {name}. {}.{timing}{metric}",
        at + 1,
        trial.crf,
        trial.preset,
        status.trim_end_matches('.'),
    )
}

fn experiment_policy(experiment: &Experiment, rows: &[Row]) -> Vec<SharedString> {
    let codec = &experiment.codec.codec_revision;
    let mut policy = vec![
        "Ranked trials cover every picture against the same source. They share the metric policy, picture format, alignment, grain policy and codec.".into(),
        "Times are one run on this computer. Studio runs no two trials at once and measures no trial while one encodes, but other work on the computer changes the times. Studio does not rank trials by time. The encoder time includes the packet writes and the flush of the output file to disk. The encoder can use its own threads, so its parts do not add up to the wall time.".into(),
        format!("Codec {}. Engine option schema {}.", codec.get(..12).unwrap_or(codec), experiment.codec.schema),
        experiment.estimate.map_or_else(
            || "Storage estimate when queued: not known.".to_owned(),
            |bytes| format!(
                "Storage estimate when queued: at most about {}, the size of the uncompressed source pictures of each trial{}.",
                present::bytes(bytes),
                trace_basis(experiment.trials.iter().filter(|t| t.job.trace.is_some()).count()),
            ),
        ),
    ];
    let ranked_metrics = rows
        .iter()
        .find(|row| row.rank.is_ok())
        .and_then(|row| experiment.trials[row.index].metrics.as_ref());
    if let Some(metrics) = ranked_metrics {
        policy.extend(policy_lines(
            &metrics.request,
            metrics.vmaf_runtime.as_ref(),
        ));
    } else if let Some(vmaf) = experiment.vmaf {
        policy.extend(vmaf_policy_lines(vmaf, None, &experiment.format));
    } else if let Some(metric) = experiment.structural {
        policy.extend(structural_policy_lines(metric, &experiment.format));
    } else {
        policy.push(
            "PSNR compares native code values of all planes. It weights each sample equally."
                .into(),
        );
    }
    policy.into_iter().map(SharedString::from).collect()
}

/// Empties the results of the panel.
fn clear(global: &Panel<'_>) {
    global.set_summary(SharedString::new());
    global.set_policy_name(SharedString::new());
    global.set_policy(model(Vec::new()));
    global.set_rows(model(Vec::new()));
    global.set_selected(-1);
    global.set_can_stop(false);
    global.set_can_continue(false);
    global.set_can_open(false);
    global.set_can_change_settings(false);
    global.set_plot_commands(SharedString::new());
    global.set_plot_caption(SharedString::new());
    global.set_detail(SharedString::new());
}

fn render_metric_choices(
    global: &Panel<'_>,
    selected: MetricChoice,
    vmaf: Option<&VmafCapability>,
) {
    let choices = MetricChoice::available(vmaf);
    let labels: Vec<SharedString> = choices.iter().map(|choice| choice.label().into()).collect();
    if let Some(updated) = refill(&global.get_metric_choices(), labels) {
        global.set_metric_choices(updated);
    }
    let choice = choices
        .iter()
        .position(|&choice| choice == selected)
        .and_then(|index| i32::try_from(index).ok())
        .unwrap_or(-1);
    if global.get_metric_choice() != choice {
        global.set_metric_choice(choice);
    }
}

/// Pushes the whole panel.
pub fn render_experiment(window: &AppWindow, session: &Session) {
    let lab = session.experiment();
    curves::render(window, session);
    let state = session.state();
    let global = window.global::<Panel>();
    global.set_shown(lab.shown());
    render_metric_choices(
        &global,
        lab.next_metric,
        session.metrics().vmaf_capability(),
    );
    render_plan(&global, session);
    let (notice, notice_problem) = lab.notice().unwrap_or(("", false));
    global.set_notice(notice.into());
    global.set_notice_problem(notice_problem);
    global.set_sort(match lab.sort() {
        Sort::Trial => 0,
        Sort::Size => 1,
        Sort::Quality => 2,
    });
    let Some(experiment) = lab.experiment() else {
        clear(&global);
        return;
    };
    let rows = experiment.rows(lab.sort());
    let measuring = lab.measuring();
    global.set_summary(summary(experiment, &rows, measuring, lab.source_changed()).into());
    let choice = experiment.metric_choice();
    global.set_quality_name(quality_name(choice).into());
    global.set_policy_name(
        match choice {
            MetricChoice::SampleError => "MSE and PSNR",
            MetricChoice::Structural(metric) => metric.name(),
            MetricChoice::Vmaf(req) => req.model.name(),
        }
        .into(),
    );
    global.set_policy(model(experiment_policy(experiment, &rows)));
    let selected = lab.selected();
    global.set_rows(model(
        rows.iter()
            .map(|row| row_of(experiment, row, state, measuring))
            .collect(),
    ));
    global.set_selected(
        selected
            .and_then(|s| rows.iter().position(|r| r.index == s))
            .and_then(|at| i32::try_from(at).ok())
            .unwrap_or(-1),
    );
    global.set_detail(detail_text(experiment, selected, state, measuring).into());
    let pending = !experiment.pending().is_empty();
    global.set_can_stop(pending || measuring.is_some());
    global.set_can_continue(
        session.experiment_waits() && !state.running() && state.related_refusal().is_none(),
    );
    let output = session.trial_output();
    global.set_can_open(output.is_ok());
    global.set_open_reason(output.err().unwrap_or_default().into());
    let (available, current, other) = session.trial_trace_actions();
    global.set_can_trace(available);
    global.set_trace_a(current);
    global.set_can_pair(other);
    let job = session.trial_job();
    global.set_can_change_settings(job.is_ok());
    global.set_change_settings_reason(job.err().unwrap_or_default().into());
    let (commands, caption, marker) = plot(&rows, selected, choice);
    global.set_plot_width(PLOT.0);
    global.set_plot_height(PLOT.1);
    global.set_plot_commands(commands.into());
    global.set_plot_caption(caption.into());
    let (x, y) = marker.unwrap_or((-1.0, -1.0));
    global.set_plot_x(x);
    global.set_plot_y(y);
}

fn render_plan(global: &Panel<'_>, session: &Session) {
    let lab = session.experiment();
    let state = session.state();
    let (crfs, presets) = lab.typed();
    if global.get_crfs() != crfs {
        global.set_crfs(crfs.into());
    }
    if global.get_presets() != presets {
        global.set_presets(presets.into());
    }
    global.set_source(source_text(state).into());
    // The preview checks the destinations on disk: only while the panel shows it.
    let (plan, problem, queue_text, (space, space_problem)) = if lab.shown() {
        plan_lines(session)
    } else {
        (
            Vec::new(),
            true,
            "Queue Trials".into(),
            (String::new(), false),
        )
    };
    global.set_plan(model(plan.into_iter().map(SharedString::from).collect()));
    global.set_plan_problem(problem);
    let (crfs_err, presets_err) = if lab.shown() {
        session.experiment_field_errors()
    } else {
        (None, None)
    };
    global.set_crfs_invalid(crfs_err.is_some());
    global.set_crfs_error(crfs_err.unwrap_or_default().into());
    global.set_presets_invalid(presets_err.is_some());
    global.set_presets_error(presets_err.unwrap_or_default().into());
    global.set_space(space.into());
    global.set_space_problem(space_problem);
    global.set_can_queue(!problem && !state.running());
    global.set_queue_text(queue_text.into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experiment::Ranked;

    fn row(index: usize, bytes: u64, db: f64) -> Row {
        Row {
            index,
            rank: Ok(Ranked { bytes, quality: db }),
        }
    }

    #[test]
    fn the_plot_draws_only_ranked_trials_with_a_finite_psnr() {
        let rows = vec![
            row(0, 1000, 30.0),
            row(1, 3000, 40.0),
            Row {
                index: 2,
                rank: Err("not measured".into()),
            },
            Row {
                index: 3,
                rank: Ok(Ranked {
                    bytes: 9000,
                    quality: f64::INFINITY,
                }),
            },
        ];
        let (commands, caption, marker) = plot(&rows, Some(1), MetricChoice::SampleError);
        // Two crosses of two strokes each.
        assert_eq!(commands.matches('M').count(), 4);
        assert!(caption.contains("2 ranked trials"), "{caption}");
        assert!(
            caption.contains("1 ranked trials have no error"),
            "{caption}"
        );
        // The largest and best trial is at the top right.
        let (x, y) = marker.unwrap_or_default();
        assert!(x > 0.9 && y < 0.1, "{x} {y}");
        // One point is not a plot.
        assert_eq!(plot(&rows[..1], None, MetricChoice::SampleError).0, "");
    }

    #[test]
    fn the_free_space_warns_only_when_the_estimate_is_larger_and_never_blocks() {
        let free = Ok(1_000_000);
        let (text, warning) = space_text(Some(999_999), Some(&free));
        assert!(
            !warning && text.starts_with("Free space in the output folder: "),
            "{text}"
        );
        let (text, warning) = space_text(Some(1_000_000), Some(&free));
        assert!(!warning && text.starts_with("Free space"), "{text}");
        let (text, warning) = space_text(Some(1_000_001), Some(&free));
        assert!(
            warning && text.starts_with("Warning: the storage estimate is larger"),
            "{text}"
        );
        assert!(text.contains("you can still queue"), "{text}");
        // No estimate: nothing to compare.
        let (text, warning) = space_text(None, Some(&free));
        assert!(!warning && text.starts_with("Free space"), "{text}");
        let failed = Err("No such file or directory (os error 2)".to_owned());
        let (text, warning) = space_text(Some(1), Some(&failed));
        assert!(warning, "{text}");
        assert_eq!(
            text,
            "Studio could not read the free space of the output folder. No such file or \
             directory (os error 2). You can still queue the trials."
        );
        let (text, warning) = space_text(Some(1), None);
        assert!(!warning && text.contains("Studio checks it"), "{text}");
    }

    #[test]
    fn timings_say_what_they_measure_and_never_invent_a_value() {
        assert_eq!(timing_text(None, None), "Not measured");
        let timing = JobTiming {
            source_us: 250_000,
            encoder_us: 1_500_000,
            verifying_us: 120_000,
            trace_us: 0,
        };
        assert_eq!(
            timing_text(Some(2_000_000), Some(&timing)),
            "encoder with packet writes and the flush to disk 1.50 s, source reading 0.25 s, \
             verification 0.12 s, wall 2.00 s"
        );
        assert_eq!(
            timing_cell(Some(2_000_000), Some(&timing)),
            "encoder and writes 1.50 s · wall 2.00 s"
        );
    }
}
