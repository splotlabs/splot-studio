// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::analysis::AnalysisFailure;

use super::*;
use crate::compare::Compare;
use crate::metrics::tests::{compared, measured, row};
use crate::metrics::{Metrics, Step};

#[test]
fn a_pair_that_is_not_read_or_not_comparable_names_the_reason() {
    let nothing = view(&Compare::default(), &Metrics::default());
    assert!(!nothing.available && nothing.status.is_empty());

    let compare = compared((5, 8), (5, 8));
    let ready = view(&compare, &Metrics::default());
    assert!(ready.available && ready.can_measure && !ready.problem);
    assert_eq!(
        ready.status,
        "Not measured. A measurement decodes both sides and compares 5 pairs."
    );
    assert!(ready.aggregate.is_empty() && ready.graph.commands.is_empty());
    assert!(!ready.can_export && !ready.running);

    let deep = view(&compared((5, 8), (5, 10)), &Metrics::default());
    assert!(deep.available && !deep.can_measure && deep.problem);
    assert_eq!(
        deep.status,
        "Quality metrics are not available. The sample values of the two sides cannot be compared. Studio applies no conversion."
    );
}

/// 2 x 2 pictures in 4:2:0: four luma samples and one sample of each chroma plane.
#[test]
fn the_table_the_aggregate_and_the_selection_show_the_same_values() {
    let compare = compared((3, 8), (3, 8));
    let rows = [row(0, [4, 9, 0]), row(1, [0, 0, 0]), row(2, [16, 1, 4])];
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Complete));
    let shown = view(&compare, &metrics);
    assert_eq!(shown.status, "Measured 3 pairs.");
    assert_eq!(
        shown.scope,
        "These values cover all 3 pictures of both sides."
    );
    assert!(!shown.partial && shown.can_export && shown.can_measure);

    // Row 0: Y has MSE 1, so 20 log10(255). All planes: SSE 13 over 6 samples.
    let first = &shown.frames[0];
    assert_eq!((first.a.as_str(), first.b.as_str()), ("0", "0"));
    assert_eq!(first.values, ["48.13", "38.59", "∞", "44.77"]);
    assert_eq!(first.mse, "2.167");
    // The identical pair has no finite PSNR.
    assert_eq!(shown.frames[1].values, ["∞", "∞", "∞", "∞"]);
    assert_eq!(shown.frames[1].mse, "0.000");
    assert!(
        shown.frames[1]
            .label
            .contains("infinite, the samples are identical")
    );
    // The aggregate sums the error first: Y has SSE 20 over 12 samples.
    let plane = |at: usize| {
        let line = &shown.aggregate[at];
        (line.plane, line.mse.as_str(), line.psnr.as_str())
    };
    assert_eq!(plane(0), ("Y", "1.667", "45.91"));
    assert_eq!(plane(1), ("U", "3.333", "42.90"));
    assert_eq!(plane(2), ("V", "1.333", "46.88"));
    assert_eq!(plane(3), ("All planes", "1.889", "45.37"));
    assert!(
        shown
            .policy
            .iter()
            .any(|line| line.contains("the peak is 255"))
    );
    assert!(
        shown
            .policy
            .iter()
            .any(|line| line.contains("not a mean of per-picture PSNR"))
    );

    assert_eq!(shown.selected, None);
    assert!(shown.selection.starts_with("No pair is selected."));
    metrics.select(2);
    let shown = view(&compare, &metrics);
    assert_eq!(shown.selected, Some(2));
    assert_eq!(
        shown.selection,
        "Selected pair 3 of 3. Picture 2 of side A and picture 2 of side B. \
         PSNR of all planes: 42.69 dB. Y: 42.11 dB. U: 48.13 dB. V: 42.11 dB. MSE of all planes: 3.500."
    );
    assert_eq!(
        shown.frames[2].label,
        shown.selection["Selected pair 3 of 3. ".len()..]
    );
}

#[test]
fn a_partial_or_unmatched_result_is_not_called_a_score_of_the_streams() {
    // Side B has two more pictures. They have no match.
    let longer = compared((3, 8), (5, 8));
    let rows = [row(0, [4, 0, 0]), row(1, [4, 0, 0]), row(2, [4, 0, 0])];
    let complete = view(
        &longer,
        &measured(&longer, &rows, Some(MetricEnd::Complete)),
    );
    assert_eq!(
        complete.scope,
        "These values cover the matched pictures only: 3 pairs. Not measured, because they have no match: 0 of side A, 2 of side B."
    );
    assert!(!complete.partial);

    let compare = compared((3, 8), (3, 8));
    let running = view(&compare, &measured(&compare, &rows[..1], None));
    assert_eq!(running.status, "Measuring. 1 of 3 pairs are measured.");
    assert!(running.running && running.can_stop && !running.can_measure && !running.can_export);
    assert!((running.progress - 1.0 / 3.0).abs() < 1e-6);
    assert!(running.partial);

    let stopped = view(
        &compare,
        &measured(&compare, &rows[..2], Some(MetricEnd::Cancelled)),
    );
    assert_eq!(stopped.status, "Stopped after 2 of 3 pairs.");
    assert_eq!(
        stopped.scope,
        "Partial result: 2 of 3 pairs. These values are not a score of the streams."
    );
    assert!(stopped.partial && stopped.can_export && stopped.can_measure);
    // Every pair is measured, but the stop came before the inputs were verified.
    let late = view(
        &compare,
        &measured(&compare, &rows, Some(MetricEnd::Cancelled)),
    );
    assert!(late.partial);

    let failed = MetricEnd::Failed {
        code: AnalysisFailure::Unsupported,
        message: "Cannot decode the stream.".into(),
    };
    let failed = view(&compare, &measured(&compare, &rows[..1], Some(failed)));
    assert_eq!(
        failed.status,
        "The measurement failed after 1 of 3 pairs. Cannot decode the stream."
    );
    assert!(failed.problem && failed.partial);

    // No row: no value and no graph.
    let none = view(
        &compare,
        &measured(&compare, &[], Some(MetricEnd::Cancelled)),
    );
    assert!(none.aggregate.is_empty() && none.frames.is_empty() && none.scope.is_empty());
    // The process ends after a complete measurement: the values are still complete.
    let mut ended = measured(&compare, &rows, Some(MetricEnd::Complete));
    ended.interrupted("exit status 9");
    let ended = view(&compare, &ended);
    assert_eq!(
        ended.status,
        "Measured 3 pairs. The engine process ended. Measure again to export a report."
    );
    assert!(!ended.partial && !ended.can_export && ended.can_measure);
    // The process ends during the measurement. The engine did not check the
    // files after the rows, so the section shows no value of them.
    let mut interrupted = measured(&compare, &rows[..2], None);
    interrupted.select(1);
    interrupted.interrupted("exit status 9");
    assert_eq!(interrupted.selected_row(), None);
    let interrupted = view(&compare, &interrupted);
    assert_eq!(
        interrupted.status,
        "The engine stopped after 2 of 3 pairs. exit status 9. Studio did not check the files \
         after the measured pairs. Their values are not a result. Studio keeps none of them. \
         Measure again."
    );
    assert!(interrupted.problem && !interrupted.can_export && interrupted.can_measure);
    assert!(interrupted.scope.is_empty() && !interrupted.partial);
    assert!(interrupted.aggregate.is_empty() && interrupted.frames.is_empty());
    assert!(interrupted.graph.commands.is_empty() && interrupted.selection.is_empty());
    assert_eq!(interrupted.policy.len(), 4);
}

#[test]
fn the_table_shows_the_page_of_the_selection() {
    let compare = compared((20, 8), (20, 8));
    let rows: Vec<_> = (0..20).map(|n| row(n, [n + 1, 0, 0])).collect();
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Complete));
    let shown = view(&compare, &metrics);
    assert_eq!(shown.page, "Rows 1 to 8 of 20");
    assert!(!shown.earlier && shown.later);
    assert_eq!(
        shown.frames.iter().map(|f| f.index).collect::<Vec<_>>(),
        (0..8).collect::<Vec<_>>()
    );

    metrics.select(9);
    let shown = view(&compare, &metrics);
    assert_eq!(shown.page, "Rows 9 to 16 of 20");
    assert_eq!((shown.selected, shown.frames[1].index), (Some(1), 9));
    assert!(shown.earlier && shown.later);
    metrics.step(Step::End);
    let shown = view(&compare, &metrics);
    assert_eq!(shown.page, "Rows 17 to 20 of 20");
    assert_eq!((shown.frames.len(), shown.selected), (4, Some(3)));
    assert!(shown.earlier && !shown.later);
}

fn path_points(commands: &str) -> Vec<(f32, f32)> {
    let numbers: Vec<f32> = commands
        .split_whitespace()
        .filter_map(|part| part.parse().ok())
        .collect();
    numbers.chunks(2).map(|pair| (pair[0], pair[1])).collect()
}

#[test]
fn the_graph_has_one_point_for_each_pair_and_selects_it() {
    let compare = compared((4, 8), (4, 8));
    // PSNR of all planes: about 55.9 dB, 49.9 dB, infinite and 43.9 dB.
    let rows = [
        row(0, [1, 0, 0]),
        row(1, [4, 0, 0]),
        row(2, [0; 3]),
        row(3, [16, 0, 0]),
    ];
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Complete));
    let shown = view(&compare, &metrics);
    assert_eq!(
        shown.graph.caption,
        "PSNR of all planes for each measured pair, in dB. Bottom edge: 43 dB. Top edge: 56 dB. \
         Identical pictures have an infinite PSNR. They are at the top edge."
    );
    let points = path_points(&shown.graph.commands);
    assert_eq!(points.len(), 4);
    // One column for each pair, at its centre.
    for (point, centre) in points.iter().zip([0.5_f32, 1.5, 2.5, 3.5]) {
        assert!((point.0 - centre * GRAPH_WIDTH / 4.0).abs() < 0.01);
        assert!((1.0..=GRAPH_HEIGHT - 1.0).contains(&point.1), "{point:?}");
    }
    // A higher PSNR is higher on the screen. The identical pair is at the top edge.
    assert!(points[0].1 < points[1].1 && points[1].1 < points[3].1);
    assert!((points[2].1 - 1.0).abs() < f32::EPSILON);
    assert_eq!(shown.graph.marker, None);

    // A click in the third quarter selects the third pair, and the marker is at its point.
    assert_eq!(row_at(&metrics, 0.6), Some(2));
    assert_eq!(row_at(&metrics, 0.0), Some(0));
    assert_eq!(row_at(&metrics, 1.0), Some(3));
    assert_eq!(row_at(&metrics, f32::NAN), Some(0));
    metrics.select(2);
    let marker = view(&compare, &metrics).graph.marker.unwrap_or(f32::NAN);
    assert!((marker * GRAPH_WIDTH - points[2].0).abs() < 0.01);

    // One pair is a level line. Identical pairs only have no scale.
    let one = measured(&compare, &rows[..1], Some(MetricEnd::Cancelled));
    assert!(view(&compare, &one).graph.commands.starts_with("M 0 "));
    let same = measured(
        &compare,
        &[row(0, [0; 3]), row(1, [0; 3])],
        Some(MetricEnd::Cancelled),
    );
    let same = view(&compare, &same).graph;
    assert_eq!(
        same.caption,
        "All measured pictures are identical. PSNR is infinite."
    );
    assert!(
        path_points(&same.commands)
            .iter()
            .all(|p| (p.1 - 1.0).abs() < f32::EPSILON)
    );
    assert_eq!(row_at(&Metrics::default(), 0.5), None);
}

#[test]
fn a_column_of_more_pairs_shows_and_selects_its_lowest_value() {
    let pairs = (GRAPH_COLUMNS * 2) as u64;
    let compare = compared((pairs, 8), (pairs, 8));
    // The second pair of each column has the larger error.
    let rows: Vec<_> = (0..pairs)
        .map(|n| row(n, [1 + (n % 2) * 99, 0, 0]))
        .collect();
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Complete));
    let shown = view(&compare, &metrics);
    assert!(
        shown
            .graph
            .caption
            .contains("Each column shows the lowest value of its pairs.")
    );
    let points = path_points(&shown.graph.commands);
    assert_eq!(points.len(), GRAPH_COLUMNS);
    // Every column shows its second pair, so the line is level at the bottom value.
    assert!(
        points
            .iter()
            .all(|point| (point.1 - points[0].1).abs() < 0.01)
    );
    assert_eq!(row_at(&metrics, 0.0), Some(1));
    assert_eq!(row_at(&metrics, 0.999), Some(rows.len() - 1));
    // One pair more than columns: the last pair is in the last column.
    let odd = (GRAPH_COLUMNS + 1) as u64;
    let compare_odd = compared((odd, 8), (odd, 8));
    let odd_rows: Vec<_> = (0..odd).map(|n| row(n, [1, 0, 0])).collect();
    let mut odd_metrics = measured(&compare_odd, &odd_rows, Some(MetricEnd::Complete));
    odd_metrics.select(GRAPH_COLUMNS);
    assert_eq!(row_at(&odd_metrics, 0.9999), Some(GRAPH_COLUMNS - 1));
    let marker = view(&compare_odd, &odd_metrics)
        .graph
        .marker
        .unwrap_or(f32::NAN);
    assert!((marker * GRAPH_WIDTH - points[GRAPH_COLUMNS - 1].0).abs() < 0.01);
    // The marker of a selected pair is in the column that holds it.
    metrics.select(rows.len() - 2);
    let marker = view(&compare, &metrics).graph.marker.unwrap_or(f32::NAN);
    assert!((marker * GRAPH_WIDTH - points[GRAPH_COLUMNS - 1].0).abs() < 0.01);
}

#[test]
fn jobs_names_the_inputs_and_the_progress_of_the_measurement() {
    let compare = compared((4, 8), (4, 8));
    let metrics = measured(&compare, &[row(0, [1, 0, 0])], None);
    let measurement = metrics.measurement().unwrap_or_else(|| unreachable!());
    let (name, detail, share) = job(measurement);
    assert_eq!(name, "a.ivf and b.ivf");
    assert_eq!(detail, "Measuring. 1 of 4 pairs are measured.");
    assert_eq!(share, Some(0.25));
    // A stop says why it takes time: the rest of each file is read.
    let mut stopping = measured(&compare, &[row(0, [1, 0, 0])], None);
    let _ = stopping.stop();
    let detail = job(stopping.measurement().unwrap_or_else(|| unreachable!())).1;
    assert_eq!(
        detail,
        "Stopping. Studio reads the rest of each file to check that it did not change. \
         Then it keeps the measured pairs."
    );
    assert_eq!(view(&compare, &stopping).status, detail);
    let job = crate::jobs::measurement(&metrics).unwrap_or_else(|| unreachable!());
    assert_eq!(job.state, crate::jobs::State::Running);
    assert!(job.can_cancel() && job.can_show() && !job.can_remove());
    let line = crate::present::jobs::line(&job);
    assert_eq!((line.kind, line.fraction), ("Measure", Some(0.25)));
    assert!(crate::jobs::measurement(&Metrics::default()).is_none());
}

#[test]
fn a_saved_measurement_shows_its_aggregate_only_while_its_comparison_is_the_same() {
    let compare = compared((3, 8), (3, 8));
    let rows = [row(0, [4, 9, 0]), row(1, [0, 0, 0]), row(2, [16, 1, 4])];
    let live = view(
        &compare,
        &measured(&compare, &rows, Some(MetricEnd::Complete)),
    );
    let Some(saved) = measured(&compare, &rows, Some(MetricEnd::Complete))
        .saved()
        .cloned()
    else {
        unreachable!("an ended measurement is saved");
    };
    assert_eq!((saved.measured, saved.sse), (3, [20, 10, 4]));

    // The same comparison: the aggregate of the saved sums equals the live one.
    let restored = Metrics::restored(Some(saved.clone()), Vec::new());
    assert_ne!(
        saved.request.identity.grain,
        studio_domain::preview::GrainPolicy::Skip
    );
    let shown = view(&compare, &restored);
    assert_eq!(
        shown.status,
        "Saved measurement. Measured 3 pairs. Measure again to see each pair or to export a report."
    );
    assert!(!shown.problem && shown.can_measure && !shown.can_export);
    assert_eq!(shown.aggregate, live.aggregate);
    assert_eq!(shown.scope, live.scope);
    assert!(shown.frames.is_empty() && shown.graph.commands.is_empty());

    // Another film grain policy gives another identity: nothing of it is shown.
    let mut other = saved;
    other.request.identity.grain = studio_domain::preview::GrainPolicy::Skip;
    let stale = view(&compare, &Metrics::restored(Some(other), Vec::new()));
    assert!(stale.problem && stale.can_measure);
    assert!(
        stale
            .status
            .starts_with("The saved measurement does not apply.")
    );
    assert!(stale.aggregate.is_empty() && stale.scope.is_empty());

    // A stopped measurement stays a partial result when it is restored.
    let stopped = measured(&compare, &rows[..1], Some(MetricEnd::Cancelled));
    let shown = view(
        &compare,
        &Metrics::restored(stopped.saved().cloned(), Vec::new()),
    );
    assert!(shown.partial);
    assert!(shown.status.contains("Stopped after 1 of 3 pairs."));
}
