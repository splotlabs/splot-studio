// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Display text and the graph of the quality measurement. The table, the
//! graph and the aggregate all come from the measured rows through the
//! functions of `studio_domain::compare::metrics`, as the report does.

use std::fmt::Write as _;

use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricRequest, MetricRow, PictureFormat, Psnr, SampleError, Scope,
    Scores, policy, scope,
};
use studio_domain::compare::{ComparisonSession, DescribeInput, InputIdentity};

use super::file_name;
use crate::compare::{Compare, Status};
use crate::metrics::{Measurement, Metrics, Phase, SavedMetrics, TABLE_ROWS};

/// The width of the graph in logical pixels. The path uses this scale.
pub const GRAPH_WIDTH: f32 = 692.0;
/// The height of the graph in logical pixels.
pub const GRAPH_HEIGHT: f32 = 80.0;
/// The most columns of the graph. A column of more than one row shows the
/// row with the lowest PSNR.
pub const GRAPH_COLUMNS: usize = 173;

/// One line of the aggregate table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueText {
    /// The plane.
    pub plane: &'static str,
    /// The mean squared error.
    pub mse: String,
    /// The PSNR in dB.
    pub psnr: String,
    /// The line in words.
    pub label: String,
}

/// One measured pair in the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameText {
    /// The index of the row in the measurement.
    pub index: usize,
    /// The output ordinal of side A.
    pub a: String,
    /// The output ordinal of side B.
    pub b: String,
    /// The PSNR of Y, U, V and all planes, in dB.
    pub psnr: [String; 4],
    /// The MSE of all planes.
    pub mse: String,
    /// The whole row in words.
    pub label: String,
}

/// The graph of the PSNR of all planes over the measured rows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Graph {
    /// SVG path commands in a [`GRAPH_WIDTH`] by [`GRAPH_HEIGHT`] box.
    pub commands: String,
    /// What the graph shows and its scale.
    pub caption: String,
    /// The share of the width at the selected row.
    pub marker: Option<f32>,
}

/// Everything the metrics section shows.
#[allow(clippy::struct_excessive_bools)] // Each one is the state of one control or line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// The comparison is read: the section is shown.
    pub available: bool,
    /// What the measurement does or how it ended.
    pub status: String,
    /// The status is a refusal or a failure.
    pub problem: bool,
    /// A measurement can start.
    pub can_measure: bool,
    /// The engine measures or stops.
    pub running: bool,
    /// A stop can be sent.
    pub can_stop: bool,
    /// The share of the pairs measured.
    pub progress: f32,
    /// What the values cover.
    pub scope: String,
    /// The values are not a score of the whole range.
    pub partial: bool,
    /// The aggregate of the measured rows.
    pub aggregate: Vec<ValueText>,
    /// The policy of the measures.
    pub policy: Vec<String>,
    /// The graph.
    pub graph: Graph,
    /// The rows of the table page that holds the selection.
    pub frames: Vec<FrameText>,
    /// Which rows the table shows.
    pub page: String,
    /// The table has rows before and after its page.
    pub earlier: bool,
    /// See `earlier`.
    pub later: bool,
    /// The index in `frames` of the selected row.
    pub selected: Option<usize>,
    /// The selected pair in words: the aligned outputs and their values.
    pub selection: String,
    /// A report can be exported.
    pub can_export: bool,
    /// The outcome of the last action.
    pub notice: String,
}

pub(crate) fn pairs(count: u64) -> String {
    if count == 1 {
        "1 pair".to_owned()
    } else {
        format!("{count} pairs")
    }
}

/// A PSNR for a table cell.
#[must_use]
pub fn psnr_text(value: Psnr) -> String {
    match value {
        Psnr::Decibels(value) => format!("{value:.2}"),
        Psnr::Infinite => "∞".to_owned(),
        Psnr::Unavailable => "–".to_owned(),
    }
}

fn psnr_words(value: Psnr) -> String {
    match value {
        Psnr::Decibels(value) => format!("{value:.2} dB"),
        Psnr::Infinite => "infinite, the samples are identical".to_owned(),
        Psnr::Unavailable => "not available".to_owned(),
    }
}

fn mse_text(error: &SampleError) -> String {
    error
        .mse()
        .map_or_else(|| "–".to_owned(), |mse| format!("{mse:.3}"))
}

const PLANES: [&str; 3] = ["Y", "U", "V"];

pub(crate) fn aggregate(scores: &Scores, format: &PictureFormat) -> Vec<ValueText> {
    let line = |plane, error: &SampleError| {
        let psnr = error.psnr(format.peak());
        ValueText {
            plane,
            mse: mse_text(error),
            psnr: psnr_text(psnr),
            label: format!(
                "{plane}. Mean squared error: {}. PSNR: {}.",
                mse_text(error),
                psnr_words(psnr)
            ),
        }
    };
    let mut lines: Vec<_> = (0..format.planes())
        .map(|plane| line(PLANES[plane], &scores.planes[plane]))
        .collect();
    lines.push(line("All planes", &scores.all));
    lines
}

fn frame(index: usize, row: &MetricRow, format: &PictureFormat) -> FrameText {
    let scores = Scores::of(std::slice::from_ref(row), format);
    let peak = format.peak();
    let plane = |at: usize| {
        if at < format.planes() {
            scores.planes[at].psnr(peak)
        } else {
            Psnr::Unavailable
        }
    };
    let all = scores.all.psnr(peak);
    let mut label = format!(
        "Picture {} of side A and picture {} of side B. PSNR of all planes: {}.",
        row.a,
        row.b,
        psnr_words(all)
    );
    for (at, name) in PLANES.iter().enumerate().take(format.planes()) {
        let _ = write!(label, " {name}: {}.", psnr_words(plane(at)));
    }
    let _ = write!(label, " MSE of all planes: {}.", mse_text(&scores.all));
    FrameText {
        index,
        a: row.a.to_string(),
        b: row.b.to_string(),
        psnr: [
            psnr_text(plane(0)),
            psnr_text(plane(1)),
            psnr_text(plane(2)),
            psnr_text(all),
        ],
        mse: mse_text(&scores.all),
        label,
    }
}

/// The sum of squared differences of all planes of a row. The rows of one
/// measurement have one sample count, so the largest sum is the lowest PSNR.
fn error(row: &MetricRow, format: &PictureFormat) -> u128 {
    row.sse[..format.planes()]
        .iter()
        .map(|sse| u128::from(*sse))
        .sum()
}

/// The rows of column `column` of `columns` over `rows` rows.
fn column_rows(column: usize, columns: usize, rows: usize) -> std::ops::Range<usize> {
    column * rows / columns..(column + 1) * rows / columns
}

/// The index of the row with the lowest PSNR in each column of the graph.
fn worst_rows(rows: &[MetricRow], format: &PictureFormat) -> Vec<usize> {
    let columns = rows.len().min(GRAPH_COLUMNS);
    (0..columns)
        .filter_map(|column| {
            column_rows(column, columns, rows.len()).max_by_key(|at| {
                // The first of equal rows.
                (error(&rows[*at], format), std::cmp::Reverse(*at))
            })
        })
        .collect()
}

/// The row that the graph shows at `share` of its width.
#[must_use]
#[allow(clippy::cast_precision_loss)] // At most `GRAPH_COLUMNS` columns.
pub fn row_at(metrics: &Metrics, share: f32) -> Option<usize> {
    let measurement = metrics.measurement()?;
    let worst = worst_rows(measurement.rows(), &measurement.request().format);
    let last = worst.len().checked_sub(1)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // The share is clamped to 0..1 and there are at most GRAPH_COLUMNS columns.
    let column = (share.clamp(0.0, 1.0) * worst.len() as f32) as usize;
    worst.get(column.min(last)).copied()
}

#[allow(clippy::cast_precision_loss)] // At most `GRAPH_COLUMNS` columns.
fn graph(rows: &[MetricRow], format: &PictureFormat, selected: Option<usize>) -> Graph {
    let worst = worst_rows(rows, format);
    if worst.is_empty() {
        return Graph::default();
    }
    let peak = format.peak();
    let values: Vec<Psnr> = worst
        .iter()
        .map(|at| {
            Scores::of(std::slice::from_ref(&rows[*at]), format)
                .all
                .psnr(peak)
        })
        .collect();
    let finite = || values.iter().filter_map(|value| value.decibels());
    let identical = values.contains(&Psnr::Infinite);
    let (low, high) = finite().fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
        (low.min(value), high.max(value))
    });
    let caption = if low.is_finite() {
        let (bottom, top) = (low.floor(), high.ceil().max(low.floor() + 1.0));
        let mut caption = format!(
            "PSNR of all planes for each measured pair, in dB. Bottom edge: {bottom} dB. Top edge: {top} dB."
        );
        if worst.len() < rows.len() {
            caption.push_str(" Each column shows the lowest value of its pairs.");
        }
        if identical {
            caption
                .push_str(" Identical pictures have an infinite PSNR. They are at the top edge.");
        }
        (caption, bottom, top)
    } else {
        (
            "All measured pictures are identical. PSNR is infinite.".to_owned(),
            0.0,
            1.0,
        )
    };
    let (caption, bottom, top) = caption;
    let columns = worst.len();
    let mut commands = String::new();
    #[allow(clippy::cast_possible_truncation)] // Pixel coordinates.
    let height = |value: Psnr| match value.decibels() {
        Some(value) => 1.0 + ((top - value) / (top - bottom)) as f32 * (GRAPH_HEIGHT - 2.0),
        None => 1.0,
    };
    for (column, value) in values.iter().enumerate() {
        let y = height(*value);
        let x = (column as f32 + 0.5) * GRAPH_WIDTH / columns as f32;
        if columns == 1 {
            // One pair: a level line.
            let _ = write!(commands, "M 0 {y:.2} L {GRAPH_WIDTH} {y:.2}");
        } else {
            let _ = write!(
                commands,
                "{} {x:.2} {y:.2} ",
                if column == 0 { 'M' } else { 'L' }
            );
        }
    }
    Graph {
        commands,
        caption,
        marker: selected
            .filter(|at| *at < rows.len())
            // The column whose rows hold the selected row.
            .map(|at| ((at + 1) * columns).div_ceil(rows.len()) - 1)
            .map(|column| (column as f32 + 0.5) / columns as f32),
    }
}

pub(crate) fn scope_text(
    request: &MetricRequest,
    measured: u64,
    end: Option<&MetricEnd>,
) -> (String, bool) {
    let coverage = request.coverage;
    match scope(request, measured, end) {
        Scope::WholeStreams => (
            format!("These values cover all {measured} pictures of both sides."),
            false,
        ),
        Scope::MatchedPairs => (
            format!(
                "These values cover the matched pictures only: {}. Not measured, because they have no match: {} of side A, {} of side B.",
                pairs(measured),
                coverage.only_a,
                coverage.only_b
            ),
            false,
        ),
        Scope::Partial => (
            format!(
                "Partial result: {measured} of {}. These values are not a score of the streams.",
                pairs(coverage.pairs)
            ),
            true,
        ),
    }
}

/// Why an interrupted measurement shows no value.
pub(crate) const UNCHECKED: &str = "Studio did not check the files after the measured pairs. \
                                    Their values are not a result. Studio keeps none of them.";

fn status(measurement: &Measurement) -> (String, bool) {
    let measured = measurement.rows().len() as u64;
    let total = pairs(measurement.request().coverage.pairs);
    match measurement.phase() {
        Phase::Running => (
            format!("Measuring. {measured} of {total} are measured."),
            false,
        ),
        Phase::Stopping => (
            "Stopping. Studio reads the rest of each file to check that it did not change. \
             Then it keeps the measured pairs."
                .to_owned(),
            false,
        ),
        Phase::Ended(end) => end_text(end, measured, &total),
        Phase::Interrupted(message) => (format!("{message} {UNCHECKED} Measure again."), true),
    }
}

fn end_text(end: &MetricEnd, measured: u64, total: &str) -> (String, bool) {
    match end {
        MetricEnd::Complete => (format!("Measured {total}."), false),
        MetricEnd::Cancelled => (format!("Stopped after {measured} of {total}."), false),
        MetricEnd::Failed { message, .. } => (
            format!("The measurement failed after {measured} of {total}. {message}"),
            true,
        ),
    }
}

pub(crate) fn policy_lines(format: &PictureFormat) -> Vec<String> {
    let policy = policy(format);
    vec![
        format!(
            "{}-bit samples: the peak is {}. {}",
            format.bit_depth, policy.peak, policy.sample_range
        ),
        policy.plane_weighting.to_owned(),
        policy.aggregation.to_owned(),
        policy.area.to_owned(),
    ]
}

/// A measurement that the journal or an investigation file kept. It has no
/// rows: the section shows its aggregate only, and only while it applies.
fn saved_view(mut view: View, saved: &SavedMetrics, session: &ComparisonSession) -> View {
    if !saved.applies_to(session.identity().as_ref()) {
        view.status = "The saved measurement does not apply. The files, the codec, the film \
                       grain policy or the alignment changed after it was measured. Measure again."
            .into();
        view.problem = true;
        return view;
    }
    let (request, format) = (&saved.request, &saved.request.format);
    let (status, problem) = end_text(&saved.end, saved.measured, &pairs(request.coverage.pairs));
    view.status = format!(
        "Saved measurement. {status} Measure again to see each pair or to export a report."
    );
    view.problem = problem;
    view.policy = policy_lines(format);
    if saved.measured > 0 {
        (view.scope, view.partial) = scope_text(request, saved.measured, Some(&saved.end));
        view.aggregate = aggregate(&saved.scores(), format);
    }
    view
}

fn input_name(identity: &InputIdentity) -> String {
    let path = match &identity.input {
        DescribeInput::Source { source } => &source.path,
        DescribeInput::Stream { path, .. } => path,
        DescribeInput::Reference { reference } => &reference.path,
    };
    path.to_path_buf()
        .map_or_else(|_| "Unreadable path".to_owned(), |path| file_name(&path))
}

/// The name, the detail and the share done of the measurement in Jobs.
#[must_use]
pub fn job(measurement: &Measurement) -> (String, String, Option<f32>) {
    let request = measurement.request();
    let name = format!(
        "{} and {}",
        input_name(&request.identity.a),
        input_name(&request.identity.b)
    );
    let (detail, _) = status(measurement);
    #[allow(clippy::cast_precision_loss)] // A share for a progress bar.
    let share = measurement.rows().len() as f32 / request.coverage.pairs.max(1) as f32;
    (name, detail, Some(share))
}

/// The text of the metrics section.
#[must_use]
pub fn view(compare: &Compare, metrics: &Metrics) -> View {
    let mut view = View {
        notice: metrics.notice().unwrap_or_default().to_owned(),
        ..View::default()
    };
    let Status::Ready(session) = compare.status() else {
        return view;
    };
    view.available = true;
    let Some(measurement) = metrics.measurement() else {
        // Say why no measurement can start, before the user asks for one.
        match MetricRequest::of(session, MetricRange::All) {
            Ok(request) => {
                view.can_measure = true;
                view.status = format!(
                    "Not measured. A measurement decodes both sides and compares {}.",
                    pairs(request.coverage.pairs)
                );
                if let Some(saved) = metrics.saved() {
                    return saved_view(view, saved, session);
                }
            }
            Err(refusal) => {
                view.status = format!("Quality metrics are not available. {refusal}");
                view.problem = true;
            }
        }
        return view;
    };
    let request = measurement.request();
    let (rows, format) = (measurement.rows(), &request.format);
    (view.status, view.problem) = status(measurement);
    if measurement.end().is_some() && !measurement.held() {
        view.status
            .push_str(" The engine process ended. Measure again to export a report.");
    }
    view.running = measurement.active();
    view.can_stop = *measurement.phase() == Phase::Running;
    view.can_measure = !view.running;
    #[allow(clippy::cast_precision_loss)] // A share for a progress bar.
    {
        view.progress = rows.len() as f32 / request.coverage.pairs.max(1) as f32;
    }
    view.can_export = metrics.can_export();
    view.policy = policy_lines(format);
    if rows.is_empty() {
        return view;
    }
    (view.scope, view.partial) = scope_text(request, rows.len() as u64, measurement.end());
    view.aggregate = aggregate(&Scores::of(rows, format), format);
    let selected = metrics.selected().filter(|at| *at < rows.len());
    view.graph = graph(rows, format, selected);
    let first = selected.unwrap_or(0) / TABLE_ROWS * TABLE_ROWS;
    let last = (first + TABLE_ROWS).min(rows.len());
    view.frames = (first..last)
        .map(|at| frame(at, &rows[at], format))
        .collect();
    view.page = format!("Rows {} to {last} of {}", first + 1, rows.len());
    view.earlier = first > 0;
    view.later = last < rows.len();
    view.selected = selected.map(|at| at - first);
    view.selection = selected.map_or_else(
        || "No pair is selected. Select a row or a point of the graph.".to_owned(),
        |at| {
            format!(
                "Selected pair {} of {}. {}",
                at + 1,
                rows.len(),
                frame(at, &rows[at], format).label
            )
        },
    );
    view
}

#[cfg(test)]
mod tests;
