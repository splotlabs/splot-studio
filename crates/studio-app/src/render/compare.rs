// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the Compare workspace into the window's `Comparison` global, as
//! display strings.

use slint::{ComponentHandle, SharedString};

use super::model;
use crate::compare::{Compare, OperationKind, SideActions};
use crate::present::compare::{self as text, SideText, State};
use crate::session::Session;
use crate::ui::{AppWindow, CompareActions, CompareSetting, CompareSide, CompareState, Comparison};

const REFERENCE_EXAMPLE: &str = r#"{
  "width": 64, "height": 48,
  "sample_format": { "bit_depth": 8, "chroma": "yuv420" },
  "storage_bits": 8, "endianness": "none",
  "planes": [
    { "name": "y", "width": 64, "height": 48, "row_bytes": 64 },
    { "name": "u", "width": 32, "height": 24, "row_bytes": 32 },
    { "name": "v", "width": 32, "height": 24, "row_bytes": 32 }
  ],
  "frame_bytes": 4608, "frames": 4,
  "frame_rate": { "num": 25, "den": 1 },
  "primaries": null, "transfer": null, "matrix": null,
  "full_range": false, "chroma_position": null
}"#;

fn lines<T: AsRef<str>>(lines: &[T]) -> slint::ModelRc<SharedString> {
    model(lines.iter().map(|line| line.as_ref().into()).collect())
}

fn side(side: &SideText) -> CompareSide {
    CompareSide {
        name: side.name.as_str().into(),
        lines: lines(&side.lines),
        exact: lines(&side.exact),
        points: lines(&side.points),
        can_choose_point: side.can_choose_point,
        point_reason: side.point_reason.as_str().into(),
    }
}

fn int(value: u64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn actions(actions: &SideActions) -> CompareActions {
    let mut reasons: Vec<String> = Vec::new();
    for reason in [&actions.analyze, &actions.job]
        .into_iter()
        .filter_map(|action| action.as_ref().err())
    {
        if !reasons.contains(reason) {
            reasons.push(reason.clone());
        }
    }
    CompareActions {
        analyze_text: match &actions.analyze {
            Ok(output) => format!("Open Output {output} in Analyze").into(),
            Err(_) => "Open in Analyze".into(),
        },
        can_analyze: actions.analyze.is_ok(),
        can_reuse: actions.job.is_ok(),
        reason: reasons.join(" ").into(),
    }
}

/// Pushes the actions of both sides. They depend on the comparison, its
/// selected row and the Encode queue, so every change redraws them.
///
/// Public so UI tests can show a state.
pub fn render_compare_actions(window: &AppWindow, session: &Session) {
    use studio_domain::compare::Side;
    let global = window.global::<Comparison>();
    global.set_a_actions(actions(&session.compare_actions(Side::A)));
    global.set_b_actions(actions(&session.compare_actions(Side::B)));
}

/// Pushes the whole Compare workspace.
///
/// Public so renderer snapshots and UI tests can show a state.
pub fn render_compare(window: &AppWindow, compare: &Compare) {
    let view = text::view(compare);
    let global = window.global::<Comparison>();
    global.set_state(match view.state {
        State::Empty => CompareState::Empty,
        State::Reading => CompareState::Reading,
        State::Ready => CompareState::Ready,
        State::Failed => CompareState::Failed,
    });
    global.set_message(view.message.into());
    let reference = compare.reference_draft();
    window
        .global::<crate::ui::ComparePictures>()
        .set_focus_viewer_available(reference.is_none() && compare.running().is_none());
    global.set_reference_setup(reference.is_some());
    global.set_reference_awaits_b(compare.waiting_for_b());
    let running = compare.running();
    global.set_stop_label(running.map_or("", |running| running.stop_label()).into());
    global.set_stop_description(
        running
            .map_or_else(String::new, |running| running.stop_description())
            .into(),
    );
    global
        .set_stop_takes_focus(running.is_some_and(|running| running.kind == OperationKind::Import));
    global.set_setup_locked(running.is_some_and(|running| running.kind.locks_reference_setup()));
    if reference.is_some() {
        global.set_reference_example(REFERENCE_EXAMPLE.into());
    }
    global.set_reference_name(
        reference
            .map_or_default(|(path, _)| text::name_text(path))
            .into(),
    );
    global.set_reference_error(reference.map_or("", |(_, error)| error).into());
    global.set_notice(view.notice.into());
    global.set_notice_problem(view.notice_problem);
    global.set_progress(view.progress.into());
    global.set_a(side(&view.a));
    global.set_b(side(&view.b));
    global.set_a_point(int(view.a.point as u64));
    global.set_b_point(int(view.b.point as u64));
    global.set_verdict(view.verdict.into());
    global.set_verdict_problem(view.verdict_problem);
    global.set_verdict_details(lines(&view.verdict_details));
    global.set_basis_labels(lines(&view.basis_labels));
    global.set_basis_index(int(view.basis_index as u64));
    global.set_offset_shown(view.offset.is_some());
    global.set_offset_limit(int(view.offset_limit));
    let offset = view.offset.unwrap_or(0);
    global.set_offset(i32::try_from(offset).unwrap_or(if offset < 0 {
        i32::MIN
    } else {
        i32::MAX
    }));
    global.set_alignment(view.alignment.into());
    global.set_alignment_problem(view.alignment_problem);
    global.set_segments(lines(&view.segments));
    global.set_grain(view.grain);
    global.set_settings_status(view.settings_status.into());
    global.set_settings(model(
        view.settings
            .into_iter()
            .map(|row| CompareSetting {
                key: row.key.into(),
                a: row.a.into(),
                b: row.b.into(),
                difference: row.difference.into(),
            })
            .collect(),
    ));
    global.set_summary(view.summary.into());
}
