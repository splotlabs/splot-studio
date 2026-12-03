// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::baseline::StreamIdentity;
use studio_domain::compare::{COMPARE_SCHEMA, Side};
use studio_domain::job::ChromaLayout;
use studio_domain::task::{PublicationFailure, TASK_REPORT_SCHEMA};

use super::*;

#[test]
fn saved_comparison_names_each_incompatibility() -> Result<(), FileError> {
    let codec = "a".repeat(40);
    let input = |hex: &str| StreamIdentity {
        digest: SourceDigest {
            sha256: hex.repeat(64),
            bytes: 42,
        },
        selection: LayerDecodeSelection::Default,
    };
    let grain = GrainPolicy::Skip;
    let a = SampleDomain {
        width: 64,
        height: 48,
        bit_depth: 8,
        chroma: ChromaLayout::Yuv420,
        primaries: None,
        transfer: None,
        matrix: None,
        full_range: None,
        chroma_position: None,
        film_grain: false,
    };
    let b = SampleDomain {
        width: 80,
        height: 56,
        ..a
    };
    let comparison = |a_domain| {
        import(report(
            "compare",
            MetricResult::Comparison {
                comparison: Box::new(ComparisonSummary {
                    identity: ComparisonIdentity {
                        schema: COMPARE_SCHEMA,
                        codec_revision: codec.clone(),
                        a: input("b"),
                        b: input("c"),
                        grain,
                        basis: AlignmentBasis::Timestamps,
                    },
                    a_domain,
                    b_domain: Some(b),
                    compatibility: compare_sample_domains(a_domain, Some(b), grain),
                    coverage: None,
                }),
            },
        ))
    };
    let varying = comparison(None)?;
    assert!(
        varying
            .summary()
            .contains("The sample format changes inside the stream of side A.")
    );

    let unequal = comparison(Some(a))?;
    assert!(
        unequal
            .summary()
            .contains("The width differs: side A has 64, side B has 80.")
    );
    assert!(
        unequal
            .summary()
            .contains("The height differs: side A has 48, side B has 56.")
    );
    Ok(())
}

fn report(command: &str, result: MetricResult) -> TaskReport<MetricResult> {
    TaskReport {
        schema: TASK_REPORT_SCHEMA,
        engine_version: env!("CARGO_PKG_VERSION").into(),
        studio_build_commit: None,
        codec_revision: "a".repeat(40),
        command: command.into(),
        status: result.status(),
        publication_failure: None,
        result,
    }
}

#[test]
fn saved_failures_match_the_command_that_can_produce_them() {
    let all = &["compare", "measure", "regress"][..];
    let measure = &["measure"][..];
    let regress = &["regress"][..];
    let measurement = &["measure", "regress"][..];
    for (diagnostic, commands) in [
        (MetricDiagnostic::MissingBaseline, regress),
        (MetricDiagnostic::InvalidBaseline, regress),
        (MetricDiagnostic::BaselineCoverage, measure),
        (MetricDiagnostic::BaselineExpectation, measure),
        (MetricDiagnostic::BaselineWrite, measure),
        (MetricDiagnostic::MeasurementRefused, measurement),
        (MetricDiagnostic::MeasurementLimit, measurement),
        (MetricDiagnostic::UnsupportedMeasurement, measurement),
        (MetricDiagnostic::RangeIncomplete, measurement),
        (
            MetricDiagnostic::Input {
                side: Side::A,
                code: AnalysisFailure::Io,
            },
            all,
        ),
        (MetricDiagnostic::Pairing, all),
        (MetricDiagnostic::Worker, all),
        (MetricDiagnostic::ResultEncoding, all),
        (MetricDiagnostic::Cancelled, all),
    ] {
        for &command in all {
            let imported = import(report(command, diagnostic.into()));
            if commands.contains(&command) {
                assert!(imported.is_ok(), "{command} {diagnostic:?}: {imported:?}");
            } else {
                assert!(
                    matches!(
                        imported,
                        Err(FileError::Result("evidence for a different command"))
                    ),
                    "{command} {diagnostic:?}: {imported:?}"
                );
            }
        }
    }
}

#[test]
fn saved_encoding_failure_can_include_unconfirmed_delivery() -> Result<(), FileError> {
    let mut failed = report("measure", MetricDiagnostic::ResultEncoding.into());
    failed.publication_failure = Some(PublicationFailure::InstallationUnconfirmed);
    let imported = import(failed)?;
    let summary = imported.summary();
    assert!(summary.contains("The CLI could not confirm that it installed the file."));
    assert!(summary.contains("The CLI could not encode the result within the JSON size limit."));
    Ok(())
}
