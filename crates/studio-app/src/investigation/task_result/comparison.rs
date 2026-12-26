// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fmt::Write as _;

use studio_domain::compare::baseline::{
    Baseline, ComparisonIdentity, CoveragePolicy, Measurement, MeasurementScores, PsnrValue,
    Regression, Threshold,
};
use studio_domain::compare::metrics::{
    Coverage, MetricRange, MetricRow, PictureFormat, Psnr, Scope, StructuralScores,
};
use studio_domain::compare::task::{ComparisonSummary, MetricDiagnostic, MetricResult};
use studio_domain::compare::{AlignmentBasis, Compatibility, SampleDomain, compare_sample_domains};
use studio_domain::layers::{LayerDecodeSelection, LayerScope};
use studio_domain::preview::GrainPolicy;
use studio_domain::task::TaskReport;

use super::{Evidence, FileError, Imported, Source};
use crate::present::compare::{domain_lines, sample_mismatch_text};
use crate::present::metrics::{
    psnr_text, structural_label, structural_policy_lines, structural_text, vmaf_policy_lines,
    vmaf_text,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
enum Command {
    Compare,
    Measure,
    Regress,
}

impl TryFrom<&str> for Command {
    type Error = FileError;

    fn try_from(name: &str) -> Result<Self, Self::Error> {
        match name {
            "compare" => Ok(Self::Compare),
            "measure" => Ok(Self::Measure),
            "regress" => Ok(Self::Regress),
            _ => Err(FileError::Result("an unknown comparison command")),
        }
    }
}

pub(super) fn import(report: TaskReport<MetricResult>) -> Result<Imported, FileError> {
    let codec = report.codec_revision.clone();
    let command = Command::try_from(report.command.as_str())?;
    let worker_status = report.result.status();
    let result_encoding_failed = matches!(
        report.result,
        MetricResult::Failure {
            diagnostic: MetricDiagnostic::ResultEncoding,
        }
    );
    super::check_status(&report, worker_status, result_encoding_failed)?;
    let delivery_override = report.status != worker_status;
    Imported::new(report, |result| match (command, result) {
        (Command::Compare, MetricResult::Comparison { comparison }) => {
            let ComparisonSummary {
                identity,
                a_domain,
                b_domain,
                compatibility,
                coverage,
            } = *comparison;
            if compatibility != compare_sample_domains(a_domain, b_domain, identity.grain) {
                return Err(FileError::Result("inconsistent sample domains"));
            }
            let grain = identity.grain;
            let (mut text, sources) = describe(identity, &codec)?;
            let domain = |domain: Option<SampleDomain>| {
                domain.map_or_else(
                    || "Unavailable".into(),
                    |domain| {
                        let format = PictureFormat::of(&domain);
                        describe_format(format)
                    },
                )
            };
            let _ = write!(text, "\nA: {}. B: {}.", domain(a_domain), domain(b_domain));
            match compatibility {
                Compatibility::Exact { .. } => {
                    text.push_str("\nThe sample domains are compatible.");
                }
                Compatibility::Refused { reasons } => {
                    text.push_str("\nThe sample domains are incomparable.");
                    for reason in reasons {
                        let reason = sample_mismatch_text(
                            reason,
                            a_domain.as_ref(),
                            b_domain.as_ref(),
                            [a_domain, b_domain].map(|domain| {
                                grain == GrainPolicy::Apply && domain.is_some_and(|d| d.film_grain)
                            }),
                        );
                        let _ = write!(text, "\n{reason}");
                    }
                }
            }
            if let Some(coverage) = coverage {
                if coverage.outside != 0
                    || coverage
                        .pairs
                        .checked_add(coverage.only_a)
                        .and_then(|sum| sum.checked_add(coverage.only_b))
                        != Some(coverage.rows)
                {
                    return Err(FileError::Result("invalid alignment counts"));
                }
                let _ = write!(text, "\n{}", describe_coverage(coverage));
            }
            Ok((text, sources, Evidence::None))
        }
        (Command::Measure, MetricResult::Measurement { measurement, rows }) => {
            measured(*measurement, rows, &codec)
        }
        (
            Command::Regress,
            MetricResult::Regression {
                measurement,
                rows,
                baseline,
                regression,
            },
        ) => {
            baseline
                .validate()
                .map_err(|_| FileError::Result("an invalid baseline"))?;
            if baseline.evaluate(&measurement) != regression {
                return Err(FileError::Result("an inconsistent regression decision"));
            }
            let (mut text, sources, evidence) = measured(*measurement, rows, &codec)?;
            let _ = write!(
                text,
                "\n{}",
                describe_baseline(&baseline, regression, delivery_override)
            );
            Ok((text, sources, evidence))
        }
        (command, MetricResult::Failure { diagnostic }) if accepts_failure(command, diagnostic) => {
            Ok((describe_failure(diagnostic), Vec::new(), Evidence::None))
        }
        _ => Err(FileError::Result("evidence for a different command")),
    })
}

fn accepts_failure(command: Command, diagnostic: MetricDiagnostic) -> bool {
    match diagnostic {
        MetricDiagnostic::MissingBaseline
        | MetricDiagnostic::InvalidBaseline
        | MetricDiagnostic::BaselineMetric { .. } => {
            matches!(command, Command::Regress)
        }
        MetricDiagnostic::BaselineCoverage
        | MetricDiagnostic::BaselineExpectation
        | MetricDiagnostic::BaselineWrite => matches!(command, Command::Measure),
        MetricDiagnostic::MeasurementRefused
        | MetricDiagnostic::MeasurementLimit
        | MetricDiagnostic::UnsupportedMeasurement
        | MetricDiagnostic::StructuralSize { .. }
        | MetricDiagnostic::VmafSize { .. }
        | MetricDiagnostic::VmafUnsupportedTransfer { .. }
        | MetricDiagnostic::RangeIncomplete => {
            matches!(command, Command::Measure | Command::Regress)
        }
        MetricDiagnostic::Input { .. }
        | MetricDiagnostic::Pairing
        | MetricDiagnostic::ResultEncoding
        | MetricDiagnostic::Worker
        | MetricDiagnostic::Cancelled => true,
    }
}

fn describe_failure(diagnostic: MetricDiagnostic) -> String {
    match diagnostic {
        MetricDiagnostic::Input { side, code } => {
            format!("Cannot read input {side:?}. {code:?}.")
        }
        MetricDiagnostic::Pairing => "The inputs cannot form a comparison.".into(),
        MetricDiagnostic::MeasurementRefused => "The comparison has no pairs to measure.".into(),
        MetricDiagnostic::MeasurementLimit => "The request exceeds the metric limits.".into(),
        MetricDiagnostic::UnsupportedMeasurement => {
            "The measurement does not support this sample format.".into()
        }
        MetricDiagnostic::StructuralSize { minimum } => {
            format!("The metric needs at least {minimum} × {minimum} samples in each native plane.")
        }
        MetricDiagnostic::VmafSize { minimum } => {
            format!("VMAF needs at least {minimum} × {minimum} visible luma samples.")
        }
        MetricDiagnostic::VmafUnsupportedTransfer { transfer } => {
            format!(
                "VMAF SDR models do not support transfer characteristic {transfer}. Studio applies no tone mapping."
            )
        }
        MetricDiagnostic::RangeIncomplete => {
            "The engine could not measure the requested range.".into()
        }
        MetricDiagnostic::MissingBaseline => "The baseline file is missing.".into(),
        MetricDiagnostic::InvalidBaseline => "Studio cannot read the baseline.".into(),
        MetricDiagnostic::BaselineMetric {
            expected,
            requested,
            expected_vmaf,
            requested_vmaf,
        } => {
            let expected = expected_vmaf
                .map(studio_domain::compare::metrics::VmafModel::id)
                .or_else(|| expected.map(structural_label))
                .unwrap_or("MSE/PSNR");
            let requested = requested_vmaf
                .map(studio_domain::compare::metrics::VmafModel::id)
                .or_else(|| requested.map(structural_label))
                .unwrap_or("MSE/PSNR");
            format!(
                "The baseline requires {expected}. The command requested {requested}. Use the same --metric option that created the baseline."
            )
        }
        MetricDiagnostic::BaselineCoverage => {
            "The measurement does not meet the baseline coverage policy.".into()
        }
        MetricDiagnostic::BaselineExpectation => {
            "The expected SSE exceeds the maximum for this measurement.".into()
        }
        MetricDiagnostic::BaselineWrite => "Studio cannot save the baseline.".into(),
        MetricDiagnostic::ResultEncoding => {
            "The CLI could not encode the result within the JSON size limit.".into()
        }
        MetricDiagnostic::Worker => "The worker stopped or sent invalid evidence.".into(),
        MetricDiagnostic::Cancelled => "The operation stopped on request.".into(),
    }
}

fn describe(identity: ComparisonIdentity, codec: &str) -> Result<(String, Vec<Source>), FileError> {
    identity
        .validate()
        .map_err(|_| FileError::Result("an invalid comparison identity"))?;
    if identity.codec_revision != codec {
        return Err(FileError::Result("two codec identities"));
    }
    let alignment = match identity.basis {
        AlignmentBasis::Provenance => "Provenance".into(),
        AlignmentBasis::Timestamps => "Exact timestamps".into(),
        AlignmentBasis::AssumedOffset { offset } => format!("Assumed offset {offset}"),
    };
    let grain = match identity.grain {
        GrainPolicy::Apply => "Apply film grain",
        GrainPolicy::Skip => "Skip film grain",
    };
    let selection = |selection| match selection {
        LayerDecodeSelection::Default => "default operating point".into(),
        LayerDecodeSelection::OperatingPoint { scope, set, point } => {
            let scope = match scope {
                LayerScope::Global => "global".into(),
                LayerScope::Extended { id } => format!("layer {id}"),
            };
            format!("{scope}, set {set}, operating point {point}")
        }
        LayerDecodeSelection::EmbeddedLayer { id } => format!("embedded layer {id} only"),
    };
    let a = Source::new(
        &format!("Source A · {}", selection(identity.a.selection)),
        Some(identity.a.digest.bytes),
        Some(identity.a.digest),
    )?;
    let b = Source::new(
        &format!("Source B · {}", selection(identity.b.selection)),
        Some(identity.b.digest.bytes),
        Some(identity.b.digest),
    )?;
    Ok((format!("Alignment: {alignment}. {grain}."), vec![a, b]))
}

fn measured(
    measurement: Measurement,
    rows: Vec<MetricRow>,
    codec: &str,
) -> Result<(String, Vec<Source>, Evidence), FileError> {
    measurement
        .validate_rows(&rows)
        .map_err(|_| FileError::Result("inconsistent measurement evidence"))?;
    let format = measurement.identity.format;
    let (mut text, sources) = describe(measurement.identity.comparison, codec)?;
    let range = match measurement.identity.range {
        MetricRange::All => "All rows".into(),
        MetricRange::Rows { first, last } => format!("Rows {first} to {last}"),
    };
    let scope = match measurement.scope {
        Scope::WholeStreams => "Whole streams",
        Scope::MatchedPairs => "Matched pairs",
        Scope::Partial => "Partial",
    };
    let _ = write!(
        text,
        "\n{range}. {scope}. {} measured. {}\n{}.",
        measurement.measured,
        describe_coverage(measurement.coverage),
        describe_format(format),
    );
    let implementation = &measurement.identity.metric_implementation;
    let schema = measurement.identity.metric_schema;
    let policy_details = if let Some(vmaf_req) = measurement.identity.vmaf {
        describe_vmaf_policy(
            &mut text,
            implementation,
            schema,
            measurement.scores,
            measurement.identity.native_domains,
            measurement.vmaf,
            vmaf_req,
            measurement.identity.vmaf_runtime.as_ref(),
            &format,
        )
    } else if let Some(metric) = measurement.identity.structural {
        let _ = write!(text, "\n{} aggregate", metric.name());
        if let Some(scores) = measurement.structural {
            append_structural_scores(&mut text, scores);
        } else {
            text.push_str("\nStructural scores are unavailable.");
        }
        let mut details = format!("Native sample error\n{implementation} (schema {schema}).");
        append_native_scores(&mut details, measurement.scores);
        if let Some(domains) = measurement.identity.native_domains {
            details.push_str("\n\nNative sample domains");
            for (side, domain) in ["A", "B"].into_iter().zip(&domains) {
                let _ = write!(details, "\nSide {side}");
                for line in domain_lines(Some(domain)) {
                    let _ = write!(details, "\n{line}");
                }
                if !domain.film_grain {
                    details.push_str("\nThe stream does not signal film grain.");
                }
            }
        }
        details.push_str("\n\nStructural policy");
        for line in structural_policy_lines(metric, &format) {
            let _ = write!(details, "\n{line}");
        }
        let policy = metric.policy(&format);
        let _ = write!(
            details,
            "\nMethod {}.\nReference {}.",
            policy.method, policy.reference
        );
        details
    } else {
        let _ = write!(text, " {implementation} (schema {schema}).");
        append_native_scores(&mut text, measurement.scores);
        String::new()
    };
    Ok((
        text,
        sources,
        Evidence::Metrics {
            format,
            rows,
            policy_details,
        },
    ))
}

#[allow(clippy::too_many_arguments)]
fn describe_vmaf_policy(
    text: &mut String,
    implementation: &str,
    schema: u32,
    scores: MeasurementScores,
    native_domains: Option<[SampleDomain; 2]>,
    pooled: Option<studio_domain::compare::metrics::VmafPooledScores>,
    vmaf_req: studio_domain::compare::metrics::VmafRequest,
    vmaf_runtime: Option<&studio_domain::compare::metrics::VmafRuntimeIdentity>,
    format: &PictureFormat,
) -> String {
    let _ = write!(text, "\n{} (luma Y) pooled", vmaf_req.model.name());
    if let Some(pooled) = pooled {
        let _ = write!(
            text,
            "\nMean {} · Harmonic mean {} · Min {} · Max {}",
            vmaf_text(pooled.mean.value()),
            vmaf_text(pooled.harmonic_mean.value()),
            vmaf_text(pooled.min.value()),
            vmaf_text(pooled.max.value()),
        );
    } else {
        text.push_str("\nVMAF scores are unavailable.");
    }
    let mut details = format!("Native sample error\n{implementation} (schema {schema}).");
    append_native_scores(&mut details, scores);
    if let Some(domains) = native_domains {
        details.push_str("\n\nNative sample domains");
        for (side, domain) in ["A", "B"].into_iter().zip(&domains) {
            let _ = write!(details, "\nSide {side}");
            for line in domain_lines(Some(domain)) {
                let _ = write!(details, "\n{line}");
            }
            if !domain.film_grain {
                details.push_str("\nThe stream does not signal film grain.");
            }
        }
    }
    details.push_str("\n\nVMAF policy");
    for line in vmaf_policy_lines(vmaf_req, vmaf_runtime, format) {
        let _ = write!(details, "\n{line}");
    }
    details
}

fn append_native_scores(text: &mut String, scores: MeasurementScores) {
    for (name, value) in [
        ("All", Some(scores.all)),
        ("Y", Some(scores.y)),
        ("U", scores.u),
        ("V", scores.v),
    ] {
        if let Some(value) = value {
            let mse = value
                .mse
                .map_or_else(|| "unavailable".into(), |mse| mse.to_string());
            let psnr = match value.psnr {
                PsnrValue::Unavailable => "unavailable".into(),
                PsnrValue::Infinite => "infinite".into(),
                PsnrValue::Decibels { decibels } => {
                    format!("{} dB", psnr_text(Psnr::Decibels(decibels)))
                }
            };
            let _ = write!(
                text,
                "\n{name} · SSE {} · {} samples · MSE {mse} · PSNR {psnr}",
                value.sse, value.samples,
            );
        }
    }
}

fn describe_coverage(coverage: Coverage) -> String {
    format!(
        "{} rows, {} pairs, {} only A, {} only B, {} outside range.",
        coverage.rows, coverage.pairs, coverage.only_a, coverage.only_b, coverage.outside,
    )
}

fn describe_format(format: PictureFormat) -> String {
    use studio_domain::job::ChromaLayout;
    let chroma = match format.chroma {
        ChromaLayout::Monochrome => "monochrome",
        ChromaLayout::Yuv420 => "4:2:0",
        ChromaLayout::Yuv422 => "4:2:2",
        ChromaLayout::Yuv444 => "4:4:4",
    };
    format!(
        "{} × {}, {}-bit {chroma}",
        format.width, format.height, format.bit_depth
    )
}

fn describe_baseline(
    baseline: &Baseline,
    regression: Regression,
    delivery_override: bool,
) -> String {
    let decision = match regression {
        Regression::Pass => "Pass",
        Regression::MetricRegression => "Metric regression",
        Regression::Incomparable => "Incomparable",
        Regression::Cancelled => "Cancelled",
        Regression::InfrastructureError => "Infrastructure failure",
    };
    let policy = match baseline.coverage_policy() {
        CoveragePolicy::WholeStreams => "Whole streams required",
        CoveragePolicy::MatchedPairs => "Selected matched pairs allowed",
    };
    let threshold = match baseline.threshold() {
        Threshold::MaxMseIncrease {
            squared_code_values,
        } => format!("Maximum MSE increase {squared_code_values} squared code values"),
        Threshold::MaxPsnrLoss { decibels } => format!("Maximum PSNR loss {decibels} dB"),
        Threshold::MaxVmafLoss { points } => format!("Maximum VMAF loss {points} points"),
    };
    let title = if delivery_override {
        "Recorded baseline decision"
    } else {
        "Baseline"
    };
    format!(
        "{title}: {decision}. {policy}. Reference SSE {}. {threshold}.",
        baseline.reference_sse(),
    )
}

pub(super) fn show_row(format: &PictureFormat, row: &MetricRow) -> (String, String) {
    let mut text = String::new();
    if let Some(vmaf) = row.vmaf {
        let _ = write!(text, "VMAF (Y) · {}", vmaf_text(vmaf.value()));
    }
    if let Some(scores) = row.structural {
        append_structural_scores(&mut text, scores);
    }
    for ((plane, errors), samples) in ["Y", "U", "V"]
        .into_iter()
        .zip(row.sse)
        .zip(format.plane_samples())
    {
        if samples > 0 {
            if !text.is_empty() {
                text.push('\n');
            }
            let _ = write!(text, "{plane} · SSE {errors} · {samples} samples");
        }
    }
    (
        format!(
            "Output A {} · Output B {}",
            crate::present::number(row.a),
            crate::present::number(row.b)
        ),
        text,
    )
}

fn append_structural_scores(text: &mut String, scores: StructuralScores) {
    let metric = structural_label(scores.metric);
    for (name, value) in ["All", "Y", "U", "V"]
        .into_iter()
        .zip(std::iter::once(Some(scores.all)).chain(scores.planes))
    {
        if let Some(value) = value {
            if !text.is_empty() {
                text.push('\n');
            }
            let _ = write!(text, "{name} · {metric} {}", structural_text(value.value()));
        }
    }
}
