// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::analysis::SourceDigest;
use studio_domain::compare::COMPARE_SCHEMA;
use studio_domain::compare::baseline::StreamIdentity;
use studio_domain::job::ChromaLayout;
use studio_domain::task::{TASK_REPORT_SCHEMA, TaskStatus};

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
        import(TaskReport {
            schema: TASK_REPORT_SCHEMA,
            engine_version: env!("CARGO_PKG_VERSION").into(),
            studio_build_commit: None,
            codec_revision: codec.clone(),
            command: "compare".into(),
            status: TaskStatus::Incomparable,
            publication_failure: None,
            result: MetricResult::Comparison {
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
        })
    };
    let varying = comparison(None)?.summary();
    assert!(varying.contains("The sample format changes inside the stream of side A."));

    let unequal = comparison(Some(a))?.summary();
    assert!(unequal.contains("The width differs: side A has 64, side B has 80."));
    assert!(unequal.contains("The height differs: side A has 48, side B has 56."));
    Ok(())
}
