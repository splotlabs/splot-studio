// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Display text and the graph of the quality measurement. The table, the
//! graph and the aggregate all come from the measured rows through the
//! functions of `studio_domain::compare::metrics`, as the report does.

use std::fmt::Write as _;

use studio_domain::compare::metrics::{
    MetricEnd, MetricRequest, MetricRow, PictureFormat, Psnr, SampleError, Scope, Scores,
    StructuralMetric, StructuralScore, StructuralScores, VmafModel, VmafPooledScores, VmafRequest,
    VmafRuntimeIdentity, policy, scope,
};
use studio_domain::compare::{ComparisonSession, DescribeInput, InputIdentity};

use super::{chroma, file_name, number};
use crate::compare::{Compare, Status};
use crate::metrics::{Measurement, MetricChoice, Metrics, Phase, SavedMetrics, TABLE_ROWS};

/// The width of the graph in logical pixels. The path uses this scale.
pub const GRAPH_WIDTH: f32 = 692.0;
/// The height of the graph in logical pixels.
pub const GRAPH_HEIGHT: f32 = 80.0;
/// The most columns of the graph. A column of more than one row shows the
/// row with the lowest score.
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
    /// The structural score, when measured.
    pub structural: String,
    /// The line in words.
    pub label: String,
}

/// One measured pair in the table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameText {
    /// The index of the row in the measurement.
    pub index: usize,
    /// The output number of side A.
    pub a: String,
    /// The output number of side B.
    pub b: String,
    /// The scores of Y, U, V and all planes.
    pub values: [String; 4],
    /// The MSE of all planes.
    pub mse: String,
    /// The whole row in words.
    pub label: String,
}

/// The graph of the score of all planes over the measured rows.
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
    /// The selected metric cannot measure this pair.
    pub refusal: String,
    /// Actionable VMAF runtime or model availability notice when VMAF is unavailable or partial.
    pub vmaf_status: String,
    /// The metric used by the current structural result.
    pub structural: Option<StructuralMetric>,
    /// The VMAF model used by the current VMAF result.
    pub vmaf: Option<VmafModel>,
    /// The user can select the pair with the lowest score of a complete measurement.
    pub can_select_lowest: bool,
    /// The aggregate of the measured rows.
    pub aggregate: Vec<ValueText>,
    /// The variant and native format of the result.
    pub policy_summary: String,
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

/// The display name of a structural measure.
pub(crate) const fn structural_label(metric: StructuralMetric) -> &'static str {
    match metric {
        StructuralMetric::SsimWang2004Gaussian11V1 => "SSIM",
        StructuralMetric::MsSsimWang2003Gaussian11V1 => "MS-SSIM",
    }
}

pub(crate) fn structural_text(value: f64) -> String {
    format!("{value:.6}")
}

/// Formats a VMAF score for display.
pub(crate) fn vmaf_text(value: f64) -> String {
    format!("{value:.4}")
}

/// Short column header label for a VMAF result.
pub(crate) const fn vmaf_label(model: VmafModel) -> &'static str {
    match model {
        VmafModel::VmafV061 => "VMAF 0.6.1",
        VmafModel::VmafV061Neg => "VMAF 0.6.1 NEG",
        VmafModel::Vmaf4kV061 => "VMAF 4K 0.6.1",
        VmafModel::Vmaf4kV061Neg => "VMAF 4K 0.6.1 NEG",
    }
}

pub(crate) fn aggregate(
    scores: &Scores,
    format: &PictureFormat,
    structural: Option<StructuralScores>,
    vmaf: Option<(VmafModel, VmafPooledScores)>,
) -> Vec<ValueText> {
    let line = |plane, error: &SampleError, score: Option<StructuralScore>, is_luma: bool| {
        let extra_value = if let Some((_, pooled)) = vmaf {
            if is_luma {
                vmaf_text(pooled.mean.value())
            } else {
                "–".to_owned()
            }
        } else {
            score.map_or_else(String::new, |score| structural_text(score.value()))
        };
        let psnr = error.psnr(format.peak());
        let mut label = format!(
            "{plane}. Mean squared error: {}. PSNR: {}.",
            mse_text(error),
            psnr_words(psnr)
        );
        if let Some(measure) = structural {
            let _ = write!(
                label,
                " {}: {extra_value}.",
                structural_label(measure.metric)
            );
        } else if let Some((model, pooled)) = vmaf
            && is_luma
        {
            let _ = write!(
                label,
                " {} (luma Y) mean: {} (harmonic mean {}, min {}, max {}).",
                model.name(),
                vmaf_text(pooled.mean.value()),
                vmaf_text(pooled.harmonic_mean.value()),
                vmaf_text(pooled.min.value()),
                vmaf_text(pooled.max.value()),
            );
        }
        ValueText {
            plane,
            mse: mse_text(error),
            psnr: psnr_text(psnr),
            structural: extra_value,
            label,
        }
    };
    let mut lines: Vec<_> = (0..format.planes())
        .map(|plane| {
            line(
                PLANES[plane],
                &scores.planes[plane],
                structural.and_then(|scores| scores.planes[plane]),
                plane == 0,
            )
        })
        .collect();
    lines.push(line(
        "All planes",
        &scores.all,
        structural.map(|scores| scores.all),
        false,
    ));
    lines
}

fn frame(
    index: usize,
    row: &MetricRow,
    format: &PictureFormat,
    vmaf_model: Option<VmafModel>,
) -> FrameText {
    if let (Some(model), Some(vmaf)) = (vmaf_model, row.vmaf) {
        let scores = Scores::of(std::slice::from_ref(row), format);
        let y_psnr = scores.planes[0].psnr(format.peak());
        let score = vmaf_text(vmaf.value());
        let label = format!(
            "Picture {} of side A and picture {} of side B. {} (luma Y): {score}. Y PSNR: {}.",
            number(row.a),
            number(row.b),
            model.name(),
            psnr_words(y_psnr),
        );
        return FrameText {
            index,
            a: number(row.a).to_string(),
            b: number(row.b).to_string(),
            values: [psnr_text(y_psnr), "–".to_owned(), "–".to_owned(), score],
            mse: mse_text(&scores.all),
            label,
        };
    }
    if let Some(scores) = row.structural {
        let label = structural_label(scores.metric);
        let all = structural_text(scores.all.value());
        let [y, u, v] = scores.planes.map(|score| {
            score.map_or_else(|| "–".to_owned(), |score| structural_text(score.value()))
        });
        let mut description = format!(
            "Picture {} of side A and picture {} of side B. {label} of all planes: {all}.",
            number(row.a),
            number(row.b)
        );
        for (plane, score) in PLANES.iter().zip([&y, &u, &v]).take(format.planes()) {
            let _ = write!(description, " {plane}: {score}.");
        }
        return FrameText {
            index,
            a: number(row.a).to_string(),
            b: number(row.b).to_string(),
            values: [y, u, v, all],
            mse: String::new(),
            label: description,
        };
    }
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
        number(row.a),
        number(row.b),
        psnr_words(all)
    );
    for (at, name) in PLANES.iter().enumerate().take(format.planes()) {
        let _ = write!(label, " {name}: {}.", psnr_words(plane(at)));
    }
    let _ = write!(label, " MSE of all planes: {}.", mse_text(&scores.all));
    FrameText {
        index,
        a: number(row.a).to_string(),
        b: number(row.b).to_string(),
        values: [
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

/// The first row with the lowest score in the range.
pub(crate) fn worst_row(
    range: std::ops::Range<usize>,
    rows: &[MetricRow],
    request: &MetricRequest,
) -> Option<usize> {
    if request.vmaf.is_some() {
        let score = |at: usize| {
            rows[at].vmaf.map_or(
                f64::INFINITY,
                studio_domain::compare::metrics::VmafScore::value,
            )
        };
        range.min_by(|a, b| score(*a).total_cmp(&score(*b)))
    } else if request.structural.is_some() {
        let score = |at: usize| rows[at].structural.map_or(f64::INFINITY, |s| s.all.value());
        range.min_by(|a, b| score(*a).total_cmp(&score(*b)))
    } else {
        range.min_by_key(|at| std::cmp::Reverse(error(&rows[*at], &request.format)))
    }
}

/// The lowest score of a complete measurement.
#[must_use]
pub fn lowest_row(metrics: &Metrics) -> Option<usize> {
    let measurement = metrics.measurement()?;
    if measurement.end() != Some(&MetricEnd::Complete) {
        return None;
    }
    worst_row(
        0..measurement.rows().len(),
        measurement.rows(),
        measurement.request(),
    )
}

/// The row that the graph shows at `share` of its width.
#[must_use]
#[allow(clippy::cast_precision_loss)] // At most `GRAPH_COLUMNS` columns.
pub fn row_at(metrics: &Metrics, share: f32) -> Option<usize> {
    let measurement = metrics.measurement()?;
    let rows = measurement.rows();
    let columns = rows.len().min(GRAPH_COLUMNS);
    let last = columns.checked_sub(1)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    // The share is clamped to 0..1 and there are at most GRAPH_COLUMNS columns.
    let column = (share.clamp(0.0, 1.0) * columns as f32) as usize;
    worst_row(
        column_rows(column.min(last), columns, rows.len()),
        rows,
        measurement.request(),
    )
}

fn graph_scale(request: &MetricRequest, low: f64, high: f64) -> (String, f64, f64) {
    if let Some(vmaf_req) = request.vmaf {
        let bottom = low.floor().clamp(0.0, 99.0);
        let top = high.ceil().clamp(bottom + 1.0, 100.0);
        let name = vmaf_req.model.name();
        (
            format!(
                "{name} (luma Y) for each measured pair. Bottom edge: {bottom:.2}. Top edge: {top:.2}."
            ),
            bottom,
            top,
        )
    } else if let Some(metric) = request.structural {
        let maximum = 1.0;
        let bottom = ((low * 100.0).floor() / 100.0).min(maximum - 0.01);
        let top = ((high * 100.0).ceil() / 100.0).max(bottom + 0.01);
        let name = structural_label(metric);
        (
            format!(
                "{name} of all planes for each measured pair. Bottom edge: {bottom:.2}. Top edge: {top:.2}."
            ),
            bottom,
            top,
        )
    } else if low.is_finite() {
        let (bottom, top) = (low.floor(), high.ceil().max(low.floor() + 1.0));
        (
            format!(
                "PSNR of all planes for each measured pair, in dB. Bottom edge: {bottom} dB. Top edge: {top} dB."
            ),
            bottom,
            top,
        )
    } else {
        (
            "All measured pictures are identical. PSNR is infinite.".to_owned(),
            0.0,
            1.0,
        )
    }
}

#[allow(clippy::cast_precision_loss)] // At most `GRAPH_COLUMNS` columns.
fn graph(rows: &[MetricRow], request: &MetricRequest, selected: Option<usize>) -> Graph {
    let columns = rows.len().min(GRAPH_COLUMNS);
    if columns == 0 {
        return Graph::default();
    }
    let psnr = |row: &MetricRow| {
        let score = Scores::of(std::slice::from_ref(row), &request.format)
            .all
            .psnr(request.format.peak());
        match score {
            Psnr::Decibels(value) => Some(value),
            Psnr::Infinite => Some(f64::INFINITY),
            Psnr::Unavailable => None,
        }
    };
    let values: Option<Vec<f64>> = (0..columns)
        .map(|column| {
            let row = &rows[worst_row(column_rows(column, columns, rows.len()), rows, request)?];
            if request.vmaf.is_some() {
                row.vmaf
                    .map(studio_domain::compare::metrics::VmafScore::value)
            } else if request.structural.is_some() {
                row.structural.map(|scores| scores.all.value())
            } else {
                psnr(row)
            }
        })
        .collect();
    let Some(values) = values else {
        return Graph::default();
    };
    let (low, high) = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
            (low.min(value), high.max(value))
        });
    let (mut caption, bottom, top) = graph_scale(request, low, high);
    if columns < rows.len() {
        caption.push_str(" Each column shows the lowest value of its pairs.");
    }
    if request.structural.is_none()
        && request.vmaf.is_none()
        && low.is_finite()
        && values.contains(&f64::INFINITY)
    {
        caption.push_str(" Identical pictures have an infinite PSNR. They are at the top edge.");
    }
    let mut commands = String::new();
    #[allow(clippy::cast_possible_truncation)] // Pixel coordinates.
    let height = |value: f64| {
        1.0 + ((top - value) / (top - bottom)).clamp(0.0, 1.0) as f32 * (GRAPH_HEIGHT - 2.0)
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

pub(crate) fn structural_policy_lines(
    metric: StructuralMetric,
    format: &PictureFormat,
) -> Vec<String> {
    let policy = metric.policy(format);
    let mut lines = vec![
        format!("{} · {}", policy.name, policy.id),
        format!("Implementation: {}.", policy.implementation),
        format!(
            "Gaussian window: {} × {}, σ = {}. K1 = {}, K2 = {}. Peak = {}.",
            policy.window_side, policy.window_side, policy.sigma, policy.k1, policy.k2, policy.peak
        ),
        policy.sample_range.to_owned(),
        policy.edges.to_owned(),
        policy.covariance.to_owned(),
        policy.plane_aggregation.to_owned(),
        policy.plane_weighting.to_owned(),
        policy.stream_aggregation.to_owned(),
    ];
    if let Some(scales) = policy.multiscale {
        let weights = scales.weights.map(|weight| weight.to_string()).join(", ");
        lines.extend([
            format!(
                "{} scales. Weights: {weights}. Minimum plane size: {} × {}.",
                scales.scale_count, scales.minimum_plane_side, scales.minimum_plane_side
            ),
            scales.downsampling.to_owned(),
            scales.scale_components.to_owned(),
            scales.negative_terms.to_owned(),
        ]);
    }
    lines
}

pub(crate) fn vmaf_policy_lines(
    req: VmafRequest,
    runtime: Option<&VmafRuntimeIdentity>,
    format: &PictureFormat,
) -> Vec<String> {
    let threads = runtime.map_or(req.threads, |rt| rt.threads);
    let policy = req.model.policy(format, req.cpumask, threads);
    let mut lines = vec![
        format!("{} · {}", policy.model_name, policy.model_id),
        format!("Model file: {}.", policy.model_file),
        format!("Model SHA-256: {}.", policy.model_sha256),
        format!("Viewing condition: {}.", policy.viewing_condition),
        format!("Enhancement gain: {}.", policy.enhancement_gain),
        format!(
            "Score range: {} to {}. Evaluated planes: {} (luma only). Subsample: {}.",
            policy.score_range[0], policy.score_range[1], policy.evaluated_planes, policy.subsample
        ),
        format!(
            "Execution: cpumask = {}, threads = {}, GPU = {}.",
            policy.cpumask,
            policy.threads,
            if policy.gpu_enabled {
                "enabled"
            } else {
                "disabled"
            }
        ),
        format!("Pooling: {}.", policy.pooling),
        policy.preprocessing.to_owned(),
        policy.hdr_policy.to_owned(),
        policy.grain_policy.to_owned(),
    ];
    if let Some(rt) = runtime {
        lines.push(format!(
            "Runtime: libvmaf {} (source tag {}, archive SHA-256 {}, static library SHA-256 {}).",
            rt.build.library_version,
            rt.build.source_tag,
            rt.build.source_archive_sha256,
            rt.build.library_sha256,
        ));
    }
    lines
}

fn policy_summary(
    request: &MetricRequest,
    vmaf_scores: Option<VmafPooledScores>,
    vmaf_runtime: Option<&VmafRuntimeIdentity>,
) -> String {
    let format = request.format;
    if let Some(req) = request.vmaf {
        let sha_prefix = req.model.sha256().get(..12).unwrap_or(req.model.sha256());
        let mut summary = format!(
            "{} · {} × {} · {}-bit {} · luma Y · SHA-256 {sha_prefix}",
            req.model.name(),
            format.width,
            format.height,
            format.bit_depth,
            chroma(format.chroma)
        );
        if let Some(rt) = vmaf_runtime {
            let _ = write!(summary, " · libvmaf {}", rt.build.library_version);
        }
        if let Some(pooled) = vmaf_scores {
            let _ = write!(
                summary,
                " · Mean {} · Harmonic {} · Min {} · Max {}",
                vmaf_text(pooled.mean.value()),
                vmaf_text(pooled.harmonic_mean.value()),
                vmaf_text(pooled.min.value()),
                vmaf_text(pooled.max.value()),
            );
        }
        return summary;
    }
    let metric = request
        .structural
        .map_or("MSE / PSNR", StructuralMetric::name);
    format!(
        "{metric} · {} × {} · {}-bit {}",
        format.width,
        format.height,
        format.bit_depth,
        chroma(format.chroma)
    )
}

pub(crate) fn policy_lines(
    request: &MetricRequest,
    vmaf_runtime: Option<&VmafRuntimeIdentity>,
) -> Vec<String> {
    let format = &request.format;
    let policy = policy(format);
    let mut lines = vec![
        format!(
            "{}-bit samples: the peak is {}. {}",
            format.bit_depth, policy.peak, policy.sample_range
        ),
        policy.plane_weighting.to_owned(),
        policy.aggregation.to_owned(),
        policy.area.to_owned(),
    ];
    if (request.structural.is_some() || request.vmaf.is_some())
        && let Some([a, b]) = request.native_domains
    {
        let range = |full_range| match full_range {
            Some(true) => "full range",
            Some(false) => "limited range",
            None => "range not declared",
        };
        lines.push(format!(
            "Native format: {} × {}, {}-bit, {}. Side A: {}. Side B: {}.",
            format.width,
            format.height,
            format.bit_depth,
            chroma(format.chroma),
            range(a.full_range),
            range(b.full_range)
        ));
    }
    if let Some(metric) = request.structural {
        lines.extend(structural_policy_lines(metric, format));
    }
    if let Some(vmaf_req) = request.vmaf {
        lines.extend(vmaf_policy_lines(vmaf_req, vmaf_runtime, format));
    }
    lines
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
    view.policy_summary = policy_summary(request, saved.vmaf, saved.vmaf_runtime.as_ref());
    view.policy = policy_lines(request, saved.vmaf_runtime.as_ref());
    view.structural = request.structural;
    view.vmaf = request.vmaf.map(|req| req.model);
    if saved.measured > 0 {
        (view.scope, view.partial) = scope_text(request, saved.measured, Some(&saved.end));
        let vmaf_agg = request.vmaf.map(|req| req.model).zip(saved.vmaf);
        view.aggregate = aggregate(&saved.scores(), format, saved.structural, vmaf_agg);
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

fn vmaf_capability_notice(metrics: &Metrics) -> String {
    let Some(cap) = metrics.vmaf_capability() else {
        return String::new();
    };
    if !cap.available {
        return format!(
            "VMAF unavailable: {}",
            cap.unavailable_reason.as_deref().unwrap_or(
                "runtime or pinned models missing. MSE, PSNR, SSIM and MS-SSIM remain available."
            )
        );
    }
    let missing: Vec<&str> = VmafModel::ALL
        .iter()
        .filter(|model| !cap.available_models.contains(model))
        .map(|model| model.id())
        .collect();
    if missing.is_empty() {
        String::new()
    } else {
        format!(
            "Unavailable VMAF models (missing or failed SHA-256 verification): {}.",
            missing.join(", ")
        )
    }
}

fn next_refusal(metrics: &Metrics, session: &ComparisonSession) -> Result<MetricRequest, String> {
    if let Some(model) = metrics.vmaf()
        && let Some(reason) = metrics.vmaf_unavailable_reason(model)
    {
        return Err(reason);
    }
    metrics
        .request(session)
        .map_err(|refusal| refusal.to_string())
}

/// The text of the metrics section.
#[must_use]
pub fn view(compare: &Compare, metrics: &Metrics) -> View {
    let mut view = View {
        notice: metrics.notice().unwrap_or_default().to_owned(),
        vmaf_status: vmaf_capability_notice(metrics),
        ..View::default()
    };
    let Status::Ready(session) = compare.status() else {
        return view;
    };
    view.available = true;
    let Some(measurement) = metrics.measurement() else {
        let next = next_refusal(metrics, session);
        view.can_measure = next.is_ok();
        if let Some(saved) = metrics.saved() {
            view.refusal = next.err().unwrap_or_default();
            return saved_view(view, saved, session);
        }
        match next {
            Ok(request) => {
                view.status = format!(
                    "Not measured. A measurement decodes both sides and compares {}.",
                    pairs(request.coverage.pairs)
                );
            }
            Err(refusal) => {
                view.status = format!("Quality metrics are not available. {refusal}");
                view.problem = true;
            }
        }
        return view;
    };
    let request = measurement.request();
    if MetricChoice::from_request(request) != metrics.choice()
        || metrics
            .vmaf()
            .is_some_and(|model| metrics.vmaf_unavailable_reason(model).is_some())
    {
        view.refusal = next_refusal(metrics, session).err().unwrap_or_default();
    }
    let (rows, format) = (measurement.rows(), &request.format);
    (view.status, view.problem) = status(measurement);
    if measurement.end().is_some() && !measurement.held() {
        view.status
            .push_str(" The engine process ended. Measure again to export a report.");
    }
    view.running = measurement.active();
    view.can_stop = *measurement.phase() == Phase::Running;
    view.can_measure = !view.running && view.refusal.is_empty();
    #[allow(clippy::cast_precision_loss)] // A share for a progress bar.
    {
        view.progress = rows.len() as f32 / request.coverage.pairs.max(1) as f32;
    }
    view.can_export = metrics.can_export();
    let vmaf_scores = measurement.vmaf_scores();
    let vmaf_runtime = measurement.vmaf_runtime();
    view.policy_summary = policy_summary(request, vmaf_scores, vmaf_runtime);
    view.policy = policy_lines(request, vmaf_runtime);
    view.structural = request.structural;
    view.vmaf = request.vmaf.map(|req| req.model);
    if rows.is_empty() {
        return view;
    }
    (view.scope, view.partial) = scope_text(request, rows.len() as u64, measurement.end());
    let vmaf_agg = request.vmaf.map(|req| req.model).zip(vmaf_scores);
    view.aggregate = aggregate(
        &Scores::of(rows, format),
        format,
        measurement.structural_scores(),
        vmaf_agg,
    );
    view.can_select_lowest = measurement.end() == Some(&MetricEnd::Complete);
    let selected = metrics.selected().filter(|at| *at < rows.len());
    view.graph = graph(rows, request, selected);
    let first = selected.unwrap_or(0) / TABLE_ROWS * TABLE_ROWS;
    let last = (first + TABLE_ROWS).min(rows.len());
    view.frames = (first..last)
        .map(|at| frame(at, &rows[at], format, view.vmaf))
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
                frame(at, &rows[at], format, view.vmaf).label
            )
        },
    );
    view
}

#[cfg(test)]
mod tests;
