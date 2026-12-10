// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the quality measurement into the window's `QualityMetrics` global,
//! as display strings and the path of the graph.

use slint::{ComponentHandle, SharedString};

use super::{model, refill};
use crate::compare::Compare;
use crate::metrics::{MetricChoice, Metrics};
use crate::present::metrics::{self as text, GRAPH_HEIGHT, GRAPH_WIDTH};
use crate::ui::{AppWindow, MetricFrame, MetricValue, QualityMetrics};

fn render_choices(global: &QualityMetrics<'_>, metrics: &Metrics) {
    let choices = MetricChoice::available(metrics.vmaf_capability());
    let choice_labels: Vec<SharedString> = choices.iter().map(|c| c.label().into()).collect();
    if let Some(updated) = refill(&global.get_metric_choices(), choice_labels) {
        global.set_metric_choices(updated);
    }
    let choice_index = choices
        .iter()
        .position(|choice| *choice == metrics.choice())
        .and_then(|at| i32::try_from(at).ok())
        .unwrap_or(-1);
    if global.get_metric_choice() != choice_index {
        global.set_metric_choice(choice_index);
    }
}

/// Pushes the whole metrics section.
///
/// Public so renderer snapshots and UI tests can show a state.
pub fn render_metrics(window: &AppWindow, compare: &Compare, metrics: &Metrics) {
    let view = text::view(compare, metrics);
    let global = window.global::<QualityMetrics>();
    global.set_status(view.status.into());
    global.set_refusal(view.refusal.into());
    global.set_vmaf_status(view.vmaf_status.into());
    render_choices(&global, metrics);
    let result_metric = view
        .vmaf
        .map(text::vmaf_label)
        .or_else(|| view.structural.map(text::structural_label))
        .unwrap_or("");
    global.set_result_metric(result_metric.into());
    global.set_vmaf_result(view.vmaf.is_some());
    global.set_can_select_lowest(view.can_select_lowest);
    global.set_problem(view.problem);
    global.set_can_measure(view.can_measure);
    global.set_measured(metrics.measurement().is_some());
    global.set_running(view.running);
    global.set_can_stop(view.can_stop);
    global.set_progress(view.progress);
    global.set_scope(view.scope.into());
    global.set_partial(view.partial);
    let aggregate = view
        .aggregate
        .into_iter()
        .map(|value| MetricValue {
            plane: value.plane.into(),
            mse: value.mse.into(),
            psnr: value.psnr.into(),
            structural: value.structural.into(),
            label: value.label.into(),
        })
        .collect();
    // The rows stay in place while a measurement adds pairs.
    if let Some(aggregate) = refill(&global.get_aggregate(), aggregate) {
        global.set_aggregate(aggregate);
    }
    global.set_policy_summary(view.policy_summary.into());
    global.set_policy(model(
        view.policy
            .iter()
            .map(|line| line.as_str().into())
            .collect(),
    ));
    global.set_graph_commands(view.graph.commands.into());
    global.set_graph_caption(view.graph.caption.into());
    global.set_graph_width(GRAPH_WIDTH);
    global.set_graph_height(GRAPH_HEIGHT);
    global.set_graph_marker(view.graph.marker.unwrap_or(-1.0));
    global.set_chroma(
        metrics
            .measurement()
            .is_some_and(|m| m.request().format.planes() == 3 && m.request().vmaf.is_none()),
    );
    let frames = view
        .frames
        .into_iter()
        .map(|frame| {
            let [y, u, v, all] = frame.values;
            MetricFrame {
                index: i32::try_from(frame.index).unwrap_or(i32::MAX),
                a: frame.a.into(),
                b: frame.b.into(),
                y: y.into(),
                u: u.into(),
                v: v.into(),
                all: all.into(),
                mse: frame.mse.into(),
                label: frame.label.into(),
            }
        })
        .collect();
    if let Some(frames) = refill(&global.get_frames(), frames) {
        global.set_frames(frames);
    }
    global.set_total(
        metrics
            .measurement()
            .map_or(0, |m| i32::try_from(m.rows().len()).unwrap_or(i32::MAX)),
    );
    global.set_page(view.page.into());
    global.set_earlier(view.earlier);
    global.set_later(view.later);
    global.set_selected(
        view.selected
            .and_then(|at| i32::try_from(at).ok())
            .unwrap_or(-1),
    );
    global.set_selection(view.selection.into());
    global.set_can_export(view.can_export);
    global.set_notice(view.notice.into());
}
