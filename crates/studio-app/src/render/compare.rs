// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the Compare workspace into the window's `Comparison` global, as
//! display strings.

use slint::{ComponentHandle, SharedString};

use super::model;
use crate::compare::{Compare, OperationKind, SideActions};
use crate::present::compare::{self as text, SideText, State};
use crate::present::number;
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
            Ok(output) => format!("Open Output {} in Analyze", number(*output)).into(),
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
    super::semantic::render(window, session);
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
    global.set_drop_notice(view.drop_notice.into());
    global.set_drop_notice_problem(view.drop_notice_problem);
    global.set_drop_busy(view.drop_busy);
    global.set_drop_targets_side_a(view.drop_targets_side_a);
    global.set_reference_draft_seq(view.reference_draft_seq);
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
    global.set_grain_side_b_only(matches!(
        compare.status().setup().map(|setup| &setup.a),
        Some(studio_domain::compare::Reference::External(_))
    ));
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

/// Renders the scan state and available actions for the current comparison.
pub fn render_first_difference(window: &AppWindow, session: &Session) {
    use studio_domain::compare::Side;
    use studio_domain::compare::scan::{ScanOutcome, ScanResult};

    use crate::jobs::State;
    use crate::ui::{DifferenceDetails, FirstDifference};

    let controls = window.global::<FirstDifference>();
    let refusal = session.difference_request().err();
    let state = session.difference_job().map(|job| job.state);
    controls.set_can_start(refusal.is_none() && state.is_none_or(|state| !state.is_active()));
    controls.set_can_stop(state == Some(State::Running));
    let result = session.first_difference();
    let causal_note = result.and_then(ScanResult::causal_note);
    let details = result.map_or_else(DifferenceDetails::default, |result| {
        let ScanOutcome::FirstMismatch { sample } = result.outcome else {
            return DifferenceDetails::default();
        };
        let location = format!(
            "{:?} ({}, {})",
            sample.point.plane, sample.point.x, sample.point.y
        );
        let handoff = session.mismatch_analysis_side().map(|side| {
            let output = match side {
                Side::A => sample.output_a,
                Side::B => sample.output_b,
            };
            format!(
                "First difference · Side {side}, Output {} · {location}",
                number(output)
            )
        });
        let mut coverage = format!(
            "{} samples compared · {} of {} pairs completed",
            result.scanned_samples, result.scanned_pairs, result.coverage.pairs,
        );
        if result.coverage.only_a != 0 || result.coverage.only_b != 0 {
            use std::fmt::Write as _;
            let _ = write!(
                coverage,
                " · Unmatched outputs: A {}, B {}",
                result.coverage.only_a, result.coverage.only_b
            );
        }
        DifferenceDetails {
            location: location.into(),
            outputs: format!(
                "Output {} of A, output {} of B",
                number(sample.output_a),
                number(sample.output_b)
            )
            .into(),
            sample_a: sample.a.to_string().into(),
            sample_b: sample.b.to_string().into(),
            delta: format!("{:+}", sample.delta).into(),
            coverage: coverage.into(),
            handoff: handoff.unwrap_or_default().into(),
        }
    });
    let mut details = details;
    if let Some(side) = session.semantic_return() {
        details.handoff = format!("AV2 comparison · Side {side}").into();
    }
    controls.set_details(details);
    controls.set_can_jump(causal_note.is_some());
    controls.set_causal_note(causal_note.unwrap_or_default().into());
    controls.set_can_analyze_a(session.can_analyze_mismatch(Side::A));
    controls.set_can_analyze_b(session.can_analyze_mismatch(Side::B));
    controls.set_return_available(session.can_return_to_comparison());
    controls.set_message(session.difference_message().into());
    controls.set_unavailable(refusal.unwrap_or_default().into());
}

/// Updates the Analyze actions and the canvas section of Compare.
pub fn render_canvases(window: &AppWindow, session: &Session) {
    use crate::investigation::canvas::{side_text, summary};
    use studio_domain::preview::CanvasInputs;
    let (a, b, label) = session.canvas_actions();
    let playback = window.global::<crate::Playback>();
    playback.set_can_set_canvas(a);
    playback.set_can_compare_canvas(b);
    playback.set_canvas_anchor(label.into());
    let global = window.global::<Comparison>();
    global.set_canvas_pending(session.canvas_pending());
    if let Some((pair, readings)) = session.canvas_result() {
        global.set_canvas_status(summary(pair.point, readings).into());
        let rows = ["A", "B"]
            .into_iter()
            .zip(&pair.sides)
            .zip(readings)
            .map(|((side, location), reading)| crate::ui::CanvasSide {
                value: format!(
                    "Canvas {side} · {} · {} bit · {} × {}",
                    reading.value,
                    reading.domain.bit_depth,
                    reading.domain.width,
                    reading.domain.height
                )
                .into(),
                details: side_text(location, reading).into(),
                texture: !matches!(reading.inputs, CanvasInputs::Background),
                mask: matches!(reading.inputs, CanvasInputs::Blend { .. }),
            })
            .collect();
        if let Some(model) = super::refill(&global.get_canvas_sides(), rows) {
            global.set_canvas_sides(model);
        }
    } else {
        global.set_canvas_status(session.canvas_message().into());
        global.set_canvas_sides(slint::ModelRc::default());
    }
}
