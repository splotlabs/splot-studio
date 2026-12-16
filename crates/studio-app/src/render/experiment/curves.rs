// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Present all trials in both series. Only complete, compatible sets get a score.

use std::fmt::Write as _;

use slint::{ComponentHandle, SharedString};
use studio_domain::compare::rd;

use super::{Experiment, Trial, coverage, plot, present, refill, status};
use crate::experiment::Lab;
use crate::session::Session;
use crate::state::AppState;
use crate::ui::{AppWindow, CurvePlot, CurveRow, Curves};

fn role(anchor: bool) -> &'static str {
    if anchor { "Anchor" } else { "Test" }
}

fn point_row(
    lab: &Lab,
    state: &AppState,
    anchor: bool,
    trial: &Trial,
    point: Result<rd::Point<'_>, rd::Refusal>,
) -> CurveRow {
    let measuring = lab
        .measuring()
        .and_then(|i| lab.experiment()?.trials.get(i))
        .is_some_and(|t| std::ptr::eq(t, trial));
    let (rate, quality, reason) = match point.and_then(|p| Ok((p.bits_per_second()?, p.quality()?)))
    {
        Ok((rate, quality)) => (format!("{rate:.1}"), format!("{quality:.3}"), String::new()),
        Err(error) => {
            let reason = if trial.result().is_none() || measuring {
                status(trial, state, measuring)
            } else if let Some(why) = &trial.unmeasured {
                why.clone()
            } else if trial.metrics.is_none() {
                "Waiting for measurement.".into()
            } else {
                format!("{} · {error}", coverage(trial))
            };
            ("—".into(), "—".into(), reason)
        }
    };
    let label = format!(
        "{} preset {}, CRF {}. {rate} bits per second. PSNR {quality} dB. {reason}",
        role(anchor),
        trial.preset,
        trial.crf
    );
    CurveRow {
        anchor,
        crf: trial.crf.to_string().into(),
        rate: rate.into(),
        quality: quality.into(),
        reason: reason.into(),
        label: label.into(),
        ..Default::default()
    }
}

fn source(experiment: &Experiment) -> String {
    let name = experiment
        .source
        .path
        .to_path_buf()
        .map_or_default(|p| present::file_name(&p));
    let format = &experiment.format;
    let mut text = format!(
        "{name} · Track {} · {} × {} · {}-bit",
        experiment.source.video_stream, format.width, format.height, format.bit_depth
    );
    if let Some(fps) = experiment.frame_rate {
        let _ = write!(text, " · {}/{} fps", fps.num, fps.den);
    }
    text
}

fn configuration(experiment: &Experiment, preset: u8) -> String {
    let mut text = format!(
        "Preset {preset} · {}",
        experiment
            .codec
            .codec_revision
            .get(..10)
            .unwrap_or(&experiment.codec.codec_revision)
    );
    if let Some(t) = experiment.trials.iter().find(|t| t.preset == preset) {
        let settings = &t.job.settings;
        let _ = write!(text, " · {}", settings.base.output.label());
        for (key, value) in settings.values.iter().take(6) {
            let _ = write!(text, " · {key} {}", crate::advanced::display(value));
        }
        if settings.values.len() > 6 {
            let _ = write!(text, " · {} more overrides", settings.values.len() - 6);
        }
    }
    text
}

fn detail(lab: &Lab) -> String {
    let Some((anchor, _, trial)) = lab.curve_rows().nth(lab.curves.selected) else {
        return String::new();
    };
    let name = trial
        .job
        .destination
        .to_path_buf()
        .map_or_default(|p| present::file_name(&p));
    let mut text = format!(
        "{} · Preset {} · CRF {} · {name} · {}",
        role(anchor),
        trial.preset,
        trial.crf,
        coverage(trial)
    );
    if let Some(bytes) = trial.bytes() {
        let _ = write!(text, " · {bytes} bytes");
    }
    text
}

pub(super) fn render(window: &AppWindow, session: &Session) {
    let panel = window.global::<Curves>();
    let lab = session.experiment();
    let Some(experiment) = lab.experiment() else {
        panel.set_active(false);
        return;
    };
    let selection = &lab.curves;
    let series = lab.series();
    let labels: Vec<SharedString> = series
        .iter()
        .map(|&(e, preset)| {
            if std::ptr::eq(e, experiment) {
                format!("Preset {preset}").into()
            } else {
                format!("Reference · Preset {preset}").into()
            }
        })
        .collect();
    if let Some(model) = refill(&panel.get_anchors(), labels.clone()) {
        panel.set_anchors(model);
    }
    if let Some(model) = refill(&panel.get_tests(), labels) {
        panel.set_tests(model);
    }
    let index = |i: usize| {
        series
            .get(i)
            .and_then(|_| i32::try_from(i).ok())
            .unwrap_or(-1)
    };
    let source_label = source(experiment);
    let (result, plot, rows) = chart(lab, session.state());
    if panel.get_anchor_index() != index(selection.anchor)
        || panel.get_test_index() != index(selection.test)
        || panel.get_source() != source_label.as_str()
        || panel.get_result() != result.as_str()
    {
        panel.set_export_status(SharedString::default());
    }
    panel.set_anchor_index(index(selection.anchor));
    panel.set_test_index(index(selection.test));
    panel.set_source(source_label.into());
    panel.set_can_keep(lab.can_keep_anchor());
    panel.set_can_export(series.len() >= 2 && session.codec_revision().is_some());
    panel.set_reference(
        lab.reference()
            .map_or_else(SharedString::default, |(e, preset)| {
                let mut label = format!("Reference · {}", configuration(e, preset));
                if e.source != experiment.source
                    || e.format != experiment.format
                    || e.frame_rate != experiment.frame_rate
                {
                    let _ = write!(label, " · {}", source(e));
                }
                label.into()
            }),
    );
    let mut method = format!(
        "Native PSNR across all samples and frames. Count all file bytes. PCHIP fits log rate to PSNR. The shaded interval must cover at least half of each range. Negative means fewer bits for the test. Method {}.",
        rd::METHOD
    );
    for (anchor, i) in [(true, selection.anchor), (false, selection.test)] {
        if let Some(&(e, preset)) = series.get(i) {
            let _ = write!(method, "\n{} · {}", role(anchor), configuration(e, preset));
        }
    }
    panel.set_result(result.into());
    panel.set_plot(plot);
    panel.set_method(method.into());
    if let Some(model) = refill(&panel.get_rows(), rows) {
        panel.set_rows(model);
    }
    panel.set_selected(i32::try_from(selection.selected).unwrap_or(-1));
    panel.set_detail(detail(lab).into());
    panel.set_can_open(lab.curve_trial().and_then(Trial::result).is_some());
}

fn chart(lab: &Lab, state: &AppState) -> (String, CurvePlot, Vec<CurveRow>) {
    let mut rows = Vec::new();
    let mut a = Vec::new();
    let mut b = Vec::new();
    for (anchor, e, trial) in lab.curve_rows() {
        let point = e.rd_point(trial);
        rows.push(point_row(lab, state, anchor, trial, point));
        if anchor {
            a.push(point);
        } else {
            b.push(point);
        }
    }
    let comparison = || {
        if lab.source_changed() {
            return Err("The source changed or is missing. Check the original file.".to_owned());
        }
        if b.is_empty() {
            return Err("Keep the anchor and queue another experiment, or queue two presets. Use four rate factors per preset.".to_owned());
        }
        let compare = || {
            let a = a.into_iter().collect::<Result<Vec<_>, _>>()?;
            let b = b.into_iter().collect::<Result<Vec<_>, _>>()?;
            rd::compare(&a, &b)
        };
        compare().map_err(|why| why.to_string())
    };
    let (result, plot) = match comparison() {
        Ok(c) => {
            let percent = if c.percent.abs() < 0.005 {
                "0.00".to_owned()
            } else {
                format!("{:+.2}", c.percent)
            };
            (
                format!(
                    "BD-rate {percent}% · Test relative to anchor · {:.2}–{:.2} dB · {} frames",
                    c.interval.low, c.interval.high, c.anchor[0].encode.frames
                ),
                plot::draw(&c, &mut rows),
            )
        }
        Err(reason) => (
            format!("BD-rate unavailable. {reason}"),
            CurvePlot::default(),
        ),
    };
    (result, plot, rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experiment::{TrialOutcome, tests::curves};
    use crate::testing::Scratch;
    use studio_domain::compare::metrics::{MetricEnd, StructuralMetric};

    #[test]
    fn c13_experiment_ui_preserves_trial_identity_in_both_directions() {
        let scratch = Scratch::new("rd-curves");
        let state = AppState::default();
        let equal = Lab::restored(Some(curves(&scratch.0, 1000)));
        let (score, plot, rows) = chart(&equal, &state);
        assert!(score.starts_with("BD-rate 0.00%"), "{score}");
        assert_eq!(plot.anchor, plot.test);
        assert_eq!(rows.len(), 8);
        let e = curves(&scratch.0, 800);
        let mut lab = Lab::restored(Some(e.clone()));
        let (score, plot, rows) = chart(&lab, &state);
        assert!(score.starts_with("BD-rate -20.00%"), "{score}");
        assert!(score.contains("42.14–51.17 dB"), "{score}");
        assert_eq!(plot.anchor.matches('C').count(), 3);
        assert_eq!(plot.test.matches('C').count(), 3);
        assert_eq!(rows[0].rate, "400000.0");
        assert_eq!(rows[4].rate, "320000.0");
        assert!(rows[0].x_share > rows[4].x_share);
        assert!((rows[0].y_share - rows[4].y_share).abs() < f32::EPSILON);
        lab.curves.selected = 6;
        assert_eq!(lab.curve_trial(), Some(&e.trials[6]));
        lab.choose_series(true, 1);
        assert!(chart(&lab, &state).0.starts_with("BD-rate +25.00%"));
        assert_eq!(lab.curve_trial(), Some(&e.trials[4]));
        assert_eq!(lab.experiment(), Some(&e));
        lab.source_changed = true;
        assert!(lab.curve_trial().is_none());
        assert!(chart(&lab, &state).0.contains("source changed"));
    }

    #[test]
    fn reference_survives_new_runs_and_keeps_encoder_and_measurement_builds_separate() {
        let scratch = Scratch::new("rd-reference");
        let state = AppState::default();
        let first = curves(&scratch.0, 800);
        let mut next = first.clone();
        next.trials.drain(..4);
        next.codec.codec_revision = "cd".repeat(20);
        for trial in &mut next.trials {
            trial.job.identity = Some(next.codec.clone());
            let Some(TrialOutcome::Completed { result, .. }) = &mut trial.outcome else {
                unreachable!()
            };
            result
                .encode
                .as_mut()
                .unwrap_or_else(|| unreachable!())
                .codec = trial.job.identity.clone();
        }
        assert_eq!(next.validate(), Ok(()));
        let mut lab = Lab::restored(Some(first.clone()));
        lab.keep_anchor();
        lab.choose_series(true, 1);
        assert_eq!(lab.series().len(), 2);
        lab.start_experiment(next.clone());
        let mut original = first.trials[..4].to_vec();
        for t in &mut original {
            t.item = None;
        }
        let (saved, preset) = lab.reference().unwrap_or_else(|| unreachable!());
        assert_eq!(preset, 10);
        assert_eq!(saved.trials, original);
        assert_eq!(saved.codec, first.codec);
        assert_eq!(lab.curve_trial(), original.first());
        assert!(chart(&lab, &state).0.starts_with("BD-rate -20.00%"));
        lab.choose_series(true, 0);
        assert!(chart(&lab, &state).0.starts_with("BD-rate +25.00%"));
        lab.keep_anchor();
        assert_eq!(lab.experiment(), Some(&next));

        let mut mismatch = next.clone();
        for m in mismatch
            .trials
            .iter_mut()
            .filter_map(|t| t.metrics.as_mut())
        {
            m.request.identity.codec_revision = "cd".repeat(20);
        }
        lab.start_experiment(mismatch);
        assert!(chart(&lab, &state).0.contains("PSNR policy"));
        for m in next.trials.iter_mut().filter_map(|t| t.metrics.as_mut()) {
            if let Some(digest) = &mut m.request.identity.a.digest {
                digest.sha256 = "11".repeat(32);
            }
        }
        lab.start_experiment(next);
        assert!(chart(&lab, &state).0.contains("same source"));
        assert_eq!(lab.curve_trial(), original.first());
        lab.clear_reference();
        assert!(lab.saved_curves().is_none());
        assert_eq!(lab.series().len(), 1);
        assert_eq!(lab.curve_rows().count(), 4);
    }

    #[test]
    fn excluded_trials_remain_visible_without_a_score_or_fit() {
        let scratch = Scratch::new("rd-refusals");
        let original = curves(&scratch.0, 800);
        let refusal = |e: Experiment, reason: &str| {
            let lab = Lab::restored(Some(e));
            let (score, plot, rows) = chart(&lab, &AppState::default());
            assert!(!score.contains('%') && score.contains(reason), "{score}");
            assert!(plot.anchor.is_empty() && plot.test.is_empty());
            assert_eq!(rows.len(), 8);
            rows[5].reason.to_string()
        };
        let mut e = original.clone();
        e.trials[5].outcome = Some(TrialOutcome::Failed {
            message: "Disk full.".into(),
        });
        e.trials[5].metrics = None;
        assert!(refusal(e, "all frames").contains("Disk full"));
        let mut e = original.clone();
        e.frame_rate = None;
        assert!(refusal(e, "frame rate").contains("frame rate"));
        let mut e = original.clone();
        e.structural = Some(StructuralMetric::SsimWang2004Gaussian11V1);
        assert!(refusal(e, "PSNR policy").contains("PSNR policy"));
        let mut e = original.clone();
        if let Some(m) = &mut e.trials[5].metrics {
            m.end = MetricEnd::Cancelled;
            m.measured = 2;
        }
        assert!(refusal(e, "all frames").contains("2 of 4"));
        let mut e = original;
        for t in &mut e.trials[4..] {
            if let Some(m) = &mut t.metrics {
                m.sse[0] *= 16;
            }
        }
        refusal(e, "do not overlap");
    }
}
