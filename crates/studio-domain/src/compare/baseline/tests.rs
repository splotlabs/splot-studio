// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::error::Error;
use std::path::Path;

use super::*;
use crate::compare::metrics::{StructuralMetric, StructuralScore, StructuralScores};
use crate::job::{ChromaLayout, SourceFingerprint, WirePath};

type TestResult = Result<(), Box<dyn Error>>;

fn request(depth: u8) -> MetricRequest {
    let input = |sha256: String, path| InputIdentity {
        input: DescribeInput::Stream {
            path: WirePath::from_path(Path::new(path)),
            selection: LayerDecodeSelection::Default,
        },
        fingerprint: SourceFingerprint {
            len: 256,
            modified: None,
        },
        digest: Some(SourceDigest { sha256, bytes: 256 }),
    };
    MetricRequest {
        schema: METRICS_SCHEMA,
        identity: EvidenceIdentity {
            schema: COMPARE_SCHEMA,
            codec_revision: "a".repeat(40),
            a: input("b".repeat(64), "/private/a.ivf"),
            b: input("c".repeat(64), "/private/b.ivf"),
            grain: GrainPolicy::Skip,
            basis: AlignmentBasis::Timestamps,
        },
        format: PictureFormat {
            width: 4,
            height: 4,
            bit_depth: depth,
            chroma: ChromaLayout::Monochrome,
        },
        range: MetricRange::All,
        structural: None,
        vmaf: None,
        native_domains: None,
        runs: vec![PairRun {
            a: 0,
            b: 0,
            count: 2,
        }],
        coverage: Coverage {
            rows: 2,
            pairs: 2,
            only_a: 0,
            only_b: 0,
            outside: 0,
        },
    }
}

fn rows(error: u64) -> [MetricRow; 2] {
    [
        MetricRow {
            a: 0,
            b: 0,
            sse: [0; 3],
            structural: None,
            vmaf: None,
        },
        MetricRow {
            a: 1,
            b: 1,
            sse: [error, 0, 0],
            structural: None,
            vmaf: None,
        },
    ]
}

fn mse_threshold(squared_code_values: f64) -> Threshold {
    Threshold::MaxMseIncrease {
        squared_code_values,
    }
}

#[test]
#[allow(clippy::float_cmp)]
fn exact_native_aggregates_and_baseline_threshold() -> TestResult {
    for (depth, expected_psnr) in [(8, 63.182_303_391_9), (10, 75.249_012_457_4)] {
        let request = request(depth);
        let identical = Measurement::from_rows(&request, &rows(0), MetricEnd::Complete)?;
        let score = identical.scores.all;
        assert_eq!((score.sse, score.samples, score.mse), (0, 32, Some(0.0)));
        assert_eq!(score.psnr, PsnrValue::Infinite);
        assert!(identical.scores.u.is_none());
        let serialized = serde_json::to_string(&identical)?;
        assert!(!serialized.contains("/private"));
        assert!(serialized.contains(r#""psnr":{"kind":"infinite"}"#));
        let imported: Measurement = serde_json::from_str(&serialized)?;
        imported.validate()?;
        imported.validate_rows(&rows(0))?;
        assert_eq!(imported.validate_rows(&rows(1)), Err(BaselineError::Scores));
        assert_eq!(imported, identical);

        let one = Measurement::from_rows(&request, &rows(1), MetricEnd::Complete)?;
        let score = one.scores.all;
        assert_eq!(
            (score.sse, score.samples, score.mse),
            (1, 32, Some(0.03125))
        );
        let PsnrValue::Decibels { decibels } = score.psnr else {
            return Err("Expected finite PSNR.".into());
        };
        assert!((decibels - expected_psnr).abs() < 0.000_1);
        let policy = CoveragePolicy::WholeStreams;
        let threshold = 0.03125_f64;
        let below =
            Baseline::with_expected_sse(&one, 0, mse_threshold(threshold.next_down()), policy)?;
        let boundary = Baseline::with_expected_sse(&one, 0, mse_threshold(threshold), policy)?;
        for (baseline, expected) in [
            (below, Regression::MetricRegression),
            (boundary, Regression::Pass),
        ] {
            let actual: Baseline = serde_json::from_slice(&serde_json::to_vec(&baseline)?)?;
            assert_eq!(actual.threshold(), baseline.threshold());
            assert_eq!(actual.evaluate(&one), expected);
        }
        let no_loss = Threshold::MaxPsnrLoss { decibels: f64::MAX };
        let baseline = Baseline::with_expected_sse(&one, 0, no_loss, policy)?;
        assert_eq!(baseline.evaluate(&one), Regression::MetricRegression);
        assert_eq!(baseline.evaluate(&identical), Regression::Pass);

        let ten = Measurement::from_rows(&request, &rows(10), MetricEnd::Complete)?;
        let baseline = Baseline::new(&one, Threshold::MaxPsnrLoss { decibels: 10.0 }, policy)?;
        assert_eq!(baseline.evaluate(&ten), Regression::Pass);
        assert_eq!(
            Baseline::new(&one, Threshold::MaxPsnrLoss { decibels: 9.99 }, policy)?.evaluate(&ten),
            Regression::MetricRegression
        );
    }
    Ok(())
}

#[test]
fn psnr_boundary_uses_exact_powers_of_ten_and_guards_rounded_values() {
    let expected = 1 << 54;
    for (decibels, ratio) in [(0.0, 1), (10.0, 10), (20.0, 100)] {
        let threshold = Threshold::MaxPsnrLoss { decibels };
        assert!(threshold.accepts(expected, ratio * expected - 1, 0));
        assert!(threshold.accepts(expected, ratio * expected, 0));
        assert!(!threshold.accepts(expected, ratio * expected + 1, 0));
    }

    // The exact loss for a ratio of two is 3.010299956639811952... dB.
    for (decibels, passes) in [
        (3.0, false),
        (3.010_299_956_639_812, false),
        (3.010_299_956_64, true),
        (3.02, true),
    ] {
        assert_eq!(
            (Threshold::MaxPsnrLoss { decibels }).accepts(expected, 2 * expected, 0),
            passes
        );
    }
}

#[test]
fn metric_identity_and_coverage_determine_comparability() -> TestResult {
    let request = request(10);
    let measure =
        |request: &MetricRequest| Measurement::from_rows(request, &rows(0), MetricEnd::Complete);
    let all = measure(&request)?;
    let policy = CoveragePolicy::WholeStreams;
    let threshold = mse_threshold(0.0);
    let baseline = Baseline::new(&all, threshold, policy)?;
    let mut changed = request.clone();
    if let DescribeInput::Stream { path, .. } = &mut changed.identity.b.input {
        *path = WirePath::from_path(Path::new("/moved/b.ivf"));
    }
    assert_eq!(baseline.evaluate(&measure(&changed)?), Regression::Pass);
    changed.identity.codec_revision = "d".repeat(40);
    assert_eq!(
        baseline.evaluate(&measure(&changed)?),
        Regression::Incomparable
    );
    changed = request.clone();
    changed.identity.b.digest = Some(SourceDigest {
        sha256: "d".repeat(64),
        bytes: 256,
    });
    assert_eq!(
        baseline.evaluate(&measure(&changed)?),
        Regression::Incomparable
    );
    changed = request.clone();
    changed.identity.grain = GrainPolicy::Apply;
    assert_eq!(
        baseline.evaluate(&measure(&changed)?),
        Regression::Incomparable
    );
    changed = request.clone();
    changed.range = MetricRange::Rows { first: 0, last: 1 };
    assert_eq!(
        baseline.evaluate(&measure(&changed)?),
        Regression::Incomparable
    );

    let mut stored = serde_json::to_value(&baseline)?;
    stored["identity"]["metric_schema"] = serde_json::Value::from(METRICS_SCHEMA + 1);
    let modified: Baseline = serde_json::from_value(stored)?;
    modified.validate()?;
    assert_eq!(modified.evaluate(&all), Regression::Incomparable);

    changed = request;
    changed.runs[0].count = 1;
    changed.coverage.pairs = 1;
    changed.coverage.only_a = 1;
    let one = Measurement::from_rows(&changed, &rows(0)[..1], MetricEnd::Complete)?;
    assert_eq!(one.scope, Scope::MatchedPairs);
    assert_eq!(baseline.evaluate(&one), Regression::Incomparable);
    assert_eq!(
        Baseline::new(&one, threshold, policy),
        Err(BaselineError::Coverage)
    );
    let partial = Baseline::new(&one, threshold, CoveragePolicy::MatchedPairs)?;
    assert_eq!(partial.evaluate(&one), Regression::Pass);
    Ok(())
}

#[test]
fn malformed_and_incomplete_records_cannot_pass() -> TestResult {
    let request = request(8);
    let complete = Measurement::from_rows(&request, &rows(0), MetricEnd::Complete)?;
    let policy = CoveragePolicy::WholeStreams;
    let threshold = mse_threshold(0.0);
    let baseline = Baseline::new(&complete, threshold, policy)?;
    assert_eq!(
        Measurement::from_rows(&request, &rows(0)[..1], MetricEnd::Complete),
        Err(BaselineError::Coverage)
    );
    let cancelled = Measurement::from_rows(&request, &rows(0)[..1], MetricEnd::Cancelled)?;
    assert_eq!(baseline.evaluate(&cancelled), Regression::Cancelled);
    assert_eq!(
        Baseline::new(&cancelled, threshold, CoveragePolicy::MatchedPairs),
        Err(BaselineError::Coverage)
    );
    let broken = Measurement::from_rows(
        &request,
        &rows(0)[..1],
        MetricEnd::Failed {
            code: AnalysisFailure::Io,
            message: "private media error".into(),
        },
    )?;
    assert_eq!(baseline.evaluate(&broken), Regression::InfrastructureError);
    assert!(!serde_json::to_string(&broken)?.contains("private"));
    for limit in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, -1.0] {
        assert_eq!(
            Baseline::new(&complete, mse_threshold(limit), policy),
            Err(BaselineError::Threshold)
        );
    }
    let mut stored = serde_json::to_value(&baseline)?;
    stored["reference_sse"] = serde_json::Value::from(2_080_801);
    assert_eq!(
        serde_json::from_value::<Baseline>(stored)?.validate(),
        Err(BaselineError::ExpectedSse)
    );
    let mut fake_score = complete.clone();
    fake_score.scores.all.mse = Some(f64::NAN);
    assert_eq!(
        baseline.evaluate(&fake_score),
        Regression::InfrastructureError
    );
    let mut extra = rows(0);
    let perfect = StructuralScore::try_from(1.0)?;
    extra[0].structural = Some(StructuralScores {
        metric: StructuralMetric::SsimWang2004Gaussian11V1,
        planes: [Some(perfect), None, None],
        all: perfect,
    });
    assert_eq!(complete.validate_rows(&extra), Err(BaselineError::Scores));
    let mut rows = rows(0);
    rows[0].sse[1] = 1;
    assert_eq!(
        Measurement::from_rows(&request, &rows, MetricEnd::Complete),
        Err(BaselineError::Scores)
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn vmaf_baseline_enforces_identity_and_loss_threshold() -> TestResult {
    use crate::compare::SampleDomain;
    use crate::compare::metrics::{
        VMAF_METRICS_SCHEMA, VmafBuildIdentity, VmafModel, VmafRequest, VmafRuntimeIdentity,
        VmafScore,
    };

    let mut req = request(8);
    req.schema = VMAF_METRICS_SCHEMA;
    req.format = PictureFormat {
        width: 64,
        height: 48,
        bit_depth: 8,
        chroma: ChromaLayout::Yuv420,
    };
    req.vmaf = Some(VmafRequest::new(VmafModel::VmafV061));
    let domain = SampleDomain {
        width: 64,
        height: 48,
        bit_depth: 8,
        chroma: ChromaLayout::Yuv420,
        full_range: Some(false),
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        chroma_position: None,
        film_grain: false,
    };
    req.native_domains = Some([domain, domain]);

    let runtime = |model: VmafModel, threads: u32| VmafRuntimeIdentity {
        build: VmafBuildIdentity {
            source_tag: "v3.2.1".into(),
            source_archive_sha256: "a".repeat(64),
            library_sha256: "b".repeat(64),
            library_version: "3.2.0".into(),
        },
        model,
        model_sha256: model.sha256().into(),
        cpumask: 0,
        threads,
    };

    let vmaf_rows = |a: f64, b: f64| -> Result<Vec<MetricRow>, Box<dyn Error>> {
        let mut list = rows(10);
        list[0].vmaf = Some(VmafScore::try_from(a)?);
        list[1].vmaf = Some(VmafScore::try_from(b)?);
        Ok(list.to_vec())
    };

    let rt = runtime(VmafModel::VmafV061, 1);
    let expected = Measurement::from_rows_with_vmaf(
        &req,
        &vmaf_rows(90.0, 92.0)?,
        MetricEnd::Complete,
        Some(rt.clone()),
    )?;
    assert!(expected.vmaf.is_some());
    assert_eq!(expected.vmaf.map(|v| v.mean.value()), Some(91.0));

    let baseline = Baseline::new(
        &expected,
        Threshold::MaxVmafLoss { points: 1.0 },
        CoveragePolicy::WholeStreams,
    )?;
    assert_eq!(baseline.evaluate(&expected), Regression::Pass);

    let within = Measurement::from_rows_with_vmaf(
        &req,
        &vmaf_rows(89.0, 91.0)?,
        MetricEnd::Complete,
        Some(rt.clone()),
    )?;
    assert_eq!(baseline.evaluate(&within), Regression::Pass);

    let regressed = Measurement::from_rows_with_vmaf(
        &req,
        &vmaf_rows(88.5, 90.5)?,
        MetricEnd::Complete,
        Some(rt),
    )?;
    assert_eq!(baseline.evaluate(&regressed), Regression::MetricRegression);

    // Different model is Incomparable.
    let mut neg_req = req.clone();
    neg_req.vmaf = Some(VmafRequest::new(VmafModel::VmafV061Neg));
    let neg = Measurement::from_rows_with_vmaf(
        &neg_req,
        &vmaf_rows(95.0, 96.0)?,
        MetricEnd::Complete,
        Some(runtime(VmafModel::VmafV061Neg, 1)),
    )?;
    assert_eq!(baseline.evaluate(&neg), Regression::Incomparable);

    // MaxVmafLoss on a non-VMAF measurement is rejected.
    let plain = Measurement::from_rows(&request(8), &rows(0), MetricEnd::Complete)?;
    assert_eq!(
        Baseline::new(
            &plain,
            Threshold::MaxVmafLoss { points: 0.5 },
            CoveragePolicy::WholeStreams
        ),
        Err(BaselineError::Threshold)
    );

    // Inconsistent pooled VMAF values (min > max) are rejected in Measurement and Baseline.
    let mut bad_measurement = expected.clone();
    if let Some(ref mut vmaf) = bad_measurement.vmaf {
        vmaf.min = VmafScore::try_from(99.0)?;
        vmaf.max = VmafScore::try_from(1.0)?;
    }
    assert_eq!(bad_measurement.validate(), Err(BaselineError::Scores));
    let mut bad_baseline_json = serde_json::to_value(&baseline)?;
    bad_baseline_json["reference_vmaf"]["min"] = serde_json::json!(99.0);
    bad_baseline_json["reference_vmaf"]["max"] = serde_json::json!(1.0);
    assert_eq!(
        serde_json::from_value::<Baseline>(bad_baseline_json)?.validate(),
        Err(BaselineError::Identity)
    );
    Ok(())
}
