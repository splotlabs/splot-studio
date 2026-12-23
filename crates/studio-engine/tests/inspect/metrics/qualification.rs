// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Checks the C03 and C20 fixtures through the real worker and report writers.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricRefusal, MetricReportFormat, MetricRequest, MetricRow,
    STRUCTURAL_METRICS_SCHEMA, StructuralMetric,
};
use studio_domain::compare::{ComparisonSetup, Reference, StreamInput};
use studio_domain::job::WirePath;
use studio_domain::protocol::Event;

use super::super::compare::session;
use super::{Inspect, TestResult, export, measure};

const SSIM: StructuralMetric = StructuralMetric::SsimWang2004Gaussian11V1;
const MS_SSIM: StructuralMetric = StructuralMetric::MsSsimWang2003Gaussian11V1;
const A8: &[u8] = include_bytes!("../fixtures/c03-ui-metrics-a.ivf");
const B8: &[u8] = include_bytes!("../fixtures/c03-ui-metrics-b.ivf");
const A10: &[u8] = include_bytes!("../fixtures/c03-ui-metrics-10-a.ivf");
const B10: &[u8] = include_bytes!("../fixtures/c03-ui-metrics-10-b.ivf");
const TINY: &[u8] = include_bytes!("../fixtures/c03-ui-metrics-tiny.ivf");
const PLANES: [&str; 4] = ["y", "u", "v", "all"];
const TOLERANCE: f64 = 1e-12;

fn input(path: &Path, bytes: &[u8]) -> Result<StreamInput, Box<dyn Error>> {
    fs::write(path, bytes)?;
    Ok(StreamInput {
        path: WirePath::from_path(path),
        selection: studio_domain::layers::LayerDecodeSelection::Default,
        encode: None,
    })
}

fn report(
    inspect: &mut Inspect,
    measurement: u64,
    path: &Path,
    format: MetricReportFormat,
) -> Result<String, Box<dyn Error>> {
    let (_, reply) = export(inspect, measurement, path, format)?;
    let Event::CompareMetricsExported { bytes, .. } = reply else {
        return Err(format!("Export returned {reply:?}").into());
    };
    let text = fs::read_to_string(path)?;
    assert_eq!(text.len() as u64, bytes);
    Ok(text)
}

fn check(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= TOLERANCE,
        "Expected {expected:.12}, got {actual:.15}."
    );
}

fn json_scores(scores: &Value, expected: [f64; 4]) -> TestResult {
    for (plane, score) in PLANES.into_iter().zip(expected) {
        check(scores[plane].as_f64().ok_or("Missing JSON score.")?, score);
    }
    Ok(())
}

fn csv_scores(
    csv: &str,
    request: &MetricRequest,
    rows: &[MetricRow],
    measured: &[[f64; 4]],
    aggregate: [f64; 4],
) -> TestResult {
    let (fields, table) = csv.split_once("\n\n").ok_or("Missing CSV table.")?;
    let fields: BTreeMap<_, _> = fields
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(','))
        .collect();
    let metric = request.structural.ok_or("Missing request metric.")?;
    assert_eq!(fields["metric.structural.id"], metric.id());
    assert_eq!(
        fields["metric.structural.peak"].parse::<u32>()?,
        request.format.peak()
    );
    assert_eq!(fields["metric.structural.window_side"], "11");
    assert_eq!(fields["coverage.scope"], "whole_streams");
    assert_eq!(fields["coverage.measured"], "3");
    assert_eq!(fields["coverage.outside"], "0");
    if metric == MS_SSIM {
        assert_eq!(
            fields["metric.structural.multiscale.minimum_plane_side"],
            "176"
        );
        assert_eq!(fields["metric.structural.multiscale.weights.4"], "0.1333");
    }
    for (plane, score) in PLANES.into_iter().zip(aggregate) {
        check(
            fields[format!("aggregate.structural.{plane}").as_str()].parse()?,
            score,
        );
    }
    let mut lines = table.lines();
    let header: Vec<_> = lines
        .next()
        .ok_or("Missing CSV columns.")?
        .split(',')
        .collect();
    assert_eq!(lines.clone().count(), rows.len());
    for ((line, row), expected) in lines.zip(rows).zip(measured) {
        let cells: BTreeMap<_, _> = header.iter().copied().zip(line.split(',')).collect();
        assert_eq!(
            (
                cells["a_output"].parse::<u64>()?,
                cells["b_output"].parse::<u64>()?
            ),
            (row.a, row.b)
        );
        for (plane, score) in PLANES.into_iter().zip(*expected) {
            check(
                cells[format!("structural_{plane}").as_str()].parse()?,
                score,
            );
        }
    }
    Ok(())
}

fn check_report_domain(metadata: &Value, request: &MetricRequest) -> TestResult {
    assert_eq!(metadata["format"]["bit_depth"], request.format.bit_depth);
    let domain = json!({
        "width": 352, "height": 352, "bit_depth": request.format.bit_depth, "chroma": "yuv420",
        "primaries": null, "transfer": null, "matrix": null,
        "full_range": null, "chroma_position": null
    });
    assert_eq!(
        metadata["comparison"]["native_domains"],
        json!([domain, domain])
    );
    assert_eq!(
        metadata["comparison"]["film_grain"],
        serde_json::to_value(request.identity.grain)?
    );
    Ok(())
}

#[test]
fn pq_and_hlg_preserve_one_native_code_in_scores_and_reports() -> TestResult {
    use studio_domain::compare::metrics::{VmafModel, VmafRequest};

    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let fixture = |name: &str| -> Result<StreamInput, Box<dyn Error>> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/c20-comparison")
            .join(name);
        Ok(StreamInput {
            path: WirePath::from_path(&path.canonicalize()?),
            selection: studio_domain::layers::LayerDecodeSelection::Default,
            encode: None,
        })
    };
    // Independent single-sample calculation in tests/fixtures/c20-comparison.
    for (name, transfer, ssim, multiscale) in [
        ("pq", 16, 0.999_999_992_648_069_3, 0.999_999_998_971_386_9),
        ("hlg", 18, 0.999_999_992_678_401_8, 0.999_999_999_107_757_5),
    ] {
        let a = fixture(&format!("{name}-a.ivf"))?;
        let b = fixture(&format!("{name}-b.ivf"))?;
        let pair = session(&mut inspect, ComparisonSetup::new(Reference::Stream(a), b))?;
        assert_eq!(
            MetricRequest::of_with_vmaf(
                &pair,
                MetricRange::All,
                Some(VmafRequest::new(VmafModel::VmafV061))
            ),
            Err(MetricRefusal::VmafUnsupportedTransfer { transfer })
        );
        for (metric, y) in [(SSIM, ssim), (MS_SSIM, multiscale)] {
            let request = MetricRequest::of_with_structural(&pair, MetricRange::All, Some(metric))?;
            let (id, rows, end) = measure(&mut inspect, &request)?;
            assert_eq!(end, MetricEnd::Complete);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].sse, [1, 0, 0]);
            let result: Value = serde_json::from_str(&report(
                &mut inspect,
                id,
                &dir.path().join(format!("{id}.json")),
                MetricReportFormat::Json,
            )?)?;
            let meta = &result["metadata"];
            assert_eq!(meta["coverage"]["inputs_verified"], true);
            assert_eq!(meta["metric"]["policy"]["peak"], 1023);
            assert_eq!(meta["metric"]["structural"]["id"], metric.id());
            for side in 0..2 {
                let domain = &meta["comparison"]["native_domains"][side];
                assert_eq!(domain["transfer"], transfer);
                assert_eq!(domain["full_range"], false);
                assert_eq!(domain["primaries"], 9);
                assert_eq!(domain["matrix"], 9);
            }
            json_scores(
                &result["frames"][0]["structural"],
                [y, 1.0, 1.0, (2.0 * y + 1.0) / 3.0],
            )?;
            let csv = report(
                &mut inspect,
                id,
                &dir.path().join(format!("{id}.csv")),
                MetricReportFormat::Csv,
            )?;
            assert!(csv.contains(&format!(
                "comparison.native_domains.0.transfer,{transfer}\n"
            )));
            let area = meta["metric"]["policy"]["area"]
                .as_str()
                .ok_or("Missing area policy.")?;
            for text in [area, csv.as_str()] {
                assert!(text.contains("native codes"));
                assert!(text.contains("HDR output and tone mapping are off"));
            }
        }
    }
    let mixed = session(
        &mut inspect,
        ComparisonSetup::new(
            Reference::Stream(fixture("pq-a.ivf")?),
            fixture("hlg-b.ivf")?,
        ),
    )?;
    assert_eq!(
        MetricRequest::of(&mixed, MetricRange::All),
        Err(MetricRefusal::Incompatible)
    );
    Ok(())
}

#[test]
fn structural_reports_agree_with_the_engine_and_known_scores() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    for (depth, reference_bytes, candidate_bytes, expected_ssim, expected_ms_ssim) in [
        (
            8,
            A8,
            B8,
            [0.800_063_480_821, 1.0, 0.800_028_218_674, 0.833_380_356_993],
            [0.970_703_261_505, 1.0, 0.970_697_558_428, 0.975_585_100_741],
        ),
        (
            10,
            A10,
            B10,
            [0.800_063_854_667, 1.0, 0.800_028_384_887, 0.833_380_633_926],
            [0.970_703_321_967, 1.0, 0.970_697_585_311, 0.975_585_145_530],
        ),
    ] {
        let reference = input(&dir.path().join(format!("{depth}-a.ivf")), reference_bytes)?;
        let candidate = input(&dir.path().join(format!("{depth}-b.ivf")), candidate_bytes)?;
        let session = session(
            &mut inspect,
            ComparisonSetup::new(Reference::Stream(reference), candidate),
        )?;
        for (metric, impaired) in [(SSIM, expected_ssim), (MS_SSIM, expected_ms_ssim)] {
            let request =
                MetricRequest::of_with_structural(&session, MetricRange::All, Some(metric))?;
            assert_eq!(request.format.bit_depth, depth);
            assert_eq!(
                request.format.plane_sizes(),
                [(352, 352), (176, 176), (176, 176)]
            );
            let (id, rows, end) = measure(&mut inspect, &request)?;
            assert_eq!(end, MetricEnd::Complete);
            assert_eq!(rows.len(), 3);

            let expected = [[1.0; 4], impaired, [1.0; 4]];
            let mut measured = Vec::new();
            for ((row, ordinal), expected) in rows.iter().zip(0..).zip(expected) {
                assert_eq!((row.a, row.b), (ordinal, ordinal));
                let scores = row.structural.ok_or("Missing engine score.")?;
                assert_eq!(scores.metric, metric);
                let [Some(y), Some(u), Some(v)] = scores.planes else {
                    return Err("Missing engine plane score.".into());
                };
                let actual = [y.value(), u.value(), v.value(), scores.all.value()];
                for (value, expected) in actual.into_iter().zip(expected) {
                    check(value, expected);
                }
                measured.push(actual);
            }

            let result: Value = serde_json::from_str(&report(
                &mut inspect,
                id,
                &dir.path().join(format!("{id}.json")),
                MetricReportFormat::Json,
            )?)?;
            let metadata = &result["metadata"];
            assert_eq!(
                metadata["metric"]["structural"],
                serde_json::to_value(metric.policy(&request.format))?
            );
            assert_eq!(
                metadata["coverage"],
                json!({
                    "rows": 3, "pairs": 3, "only_a": 0, "only_b": 0, "outside": 0,
                    "measured": 3, "completion": "complete", "failure": null,
                    "inputs_verified": true, "scope": "whole_streams"
                })
            );
            check_report_domain(metadata, &request)?;

            let frames = result["frames"].as_array().ok_or("Missing JSON frames.")?;
            assert_eq!(frames.len(), rows.len());
            for ((frame, row), measured) in frames.iter().zip(&rows).zip(&measured) {
                assert_eq!(
                    (frame["a"].as_u64(), frame["b"].as_u64()),
                    (Some(row.a), Some(row.b))
                );
                json_scores(&frame["structural"], *measured)?;
            }
            let aggregate = impaired.map(|score| (2.0 + score) / 3.0);
            json_scores(&metadata["aggregate"]["structural"], aggregate)?;

            let csv = report(
                &mut inspect,
                id,
                &dir.path().join(format!("{id}.csv")),
                MetricReportFormat::Csv,
            )?;
            csv_scores(&csv, &request, &rows, &measured, aggregate)?;
        }
    }
    Ok(())
}

#[test]
fn structural_geometry_refusal_does_not_measure_a_pair() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let a = input(&dir.path().join("tiny.ivf"), TINY)?;
    let session = session(
        &mut inspect,
        ComparisonSetup::new(Reference::Stream(a.clone()), a),
    )?;
    let mut request = MetricRequest::of(&session, MetricRange::All)?;
    assert_eq!(request.format.plane_sizes(), [(16, 16), (8, 8), (8, 8)]);
    for (metric, minimum) in [(SSIM, 11), (MS_SSIM, 176)] {
        assert_eq!(
            MetricRequest::of_with_structural(&session, MetricRange::All, Some(metric)),
            Err(MetricRefusal::StructuralSize { minimum })
        );
        request.schema = STRUCTURAL_METRICS_SCHEMA;
        request.structural = Some(metric);
        request.native_domains = Some([
            session.a.domain.ok_or("Missing domain of side A.")?,
            session.b.domain.ok_or("Missing domain of side B.")?,
        ]);
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(rows, []);
        assert!(
            matches!(
                end,
                MetricEnd::Failed {
                    code: AnalysisFailure::InvalidRequest,
                    ref message,
                } if message.contains("too small")
            ),
            "{end:?}"
        );
    }
    Ok(())
}
