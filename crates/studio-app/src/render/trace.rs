// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the decision trace controls and summary into the window's
//! `DecisionTraces` global, as display strings.

use slint::ComponentHandle;

use super::model;
use crate::state::AppState;
use crate::trace::{self, FIELDS, Trace};
use crate::ui::{AppWindow, DecisionTraces, TraceFact, TraceField};

/// Pushes the capture controls, and the trace of the selected converted file.
///
/// Public so renderer snapshots and UI tests can show a state.
pub fn render_trace(window: &AppWindow, state: &AppState, session: &Trace) {
    let global = window.global::<DecisionTraces>();
    let request = state.visible_trace();
    global.set_enabled(request.is_some());
    global.set_locked(state.settings_view().read_only);
    let shown = request.unwrap_or_default();
    global.set_fields(model(
        FIELDS
            .iter()
            .map(|(id, label, help)| TraceField {
                id: (*id).into(),
                label: (*label).into(),
                text: trace::field_text(&shown, id).into(),
                help: (*help).into(),
            })
            .collect(),
    ));
    global.set_partition_trials(shown.kinds.partition_trials);
    global.set_mode_trials(shown.kinds.mode_trials);
    global.set_committed_blocks(shown.kinds.committed_blocks);
    global.set_error(session.error.as_str().into());
    global.set_revision(session.revision);

    let view = state.trace_outcome().map(|(item, outcome)| {
        let source = trace::SourceMatch::of_item(state, item);
        trace::result_view(outcome, session.verdict(item), source)
    });
    global.set_shown(view.is_some());
    let view = view.unwrap_or_default();
    global.set_status(view.status.into());
    global.set_status_problem(view.status_problem);
    global.set_facts(model(
        view.facts
            .into_iter()
            .map(|(label, value)| TraceFact {
                exact: matches!(label, "Output" | "Identity"),
                label: label.into(),
                value: value.into(),
            })
            .collect(),
    ));
    global.set_verdict(view.verdict.into());
    global.set_verdict_problem(view.verdict_problem);
    global.set_can_verify(view.can_verify);
}
