// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricRefusal, MetricReportFormat, MetricRequest, StructuralMetric,
};
use studio_domain::compare::{ComparisonSetup, Reference};
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, Event};
use studio_domain::settings::OutputKind;

use super::{Clip, Inspect, TestResult, encoded, measure, session, stream};

const METRIC: StructuralMetric = StructuralMetric::MsSsimWang2003Gaussian11V1;

#[test]
fn ms_ssim_measures_native_planes_in_the_inspect_process() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    // The local Clip generator writes the ramps under the repository license.
    for (colorspace, digest) in [
        (
            "444",
            "885c1287db2c57a189eb85cd703f52b5d901c5e8cc25da9d7bc543bd10be3d09",
        ),
        (
            "444p10",
            "946b6a8324720d49f01f57f5205e766a96898bfb34b2424a47dd0fa5504a577e",
        ),
    ] {
        let clip = Clip::new(176, 176, colorspace, 1);
        check_digest(&clip, digest);
        let (job, provenance) = encoded(dir.path(), &clip, colorspace, OutputKind::Ivf)?;
        let result = stream(&job, None);
        let identical = session(
            &mut inspect,
            ComparisonSetup::new(Reference::Stream(result.clone()), result),
        )?;
        let request =
            MetricRequest::of_with_structural(&identical, MetricRange::All, Some(METRIC))?;
        let (measurement, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!((rows.len(), end), (1, MetricEnd::Complete));
        let scores = rows[0]
            .structural
            .ok_or("The measurement does not contain MS-SSIM scores.")?;
        assert_eq!(scores.metric, METRIC);
        assert_eq!(
            scores
                .planes
                .map(|score| score.map(|score| score.value().to_bits())),
            [Some(1.0_f64.to_bits()); 3]
        );
        assert_eq!(scores.all.value().to_bits(), 1.0_f64.to_bits());
        assert_eq!(rows[0].sse, [0; 3]);
        if colorspace == "444" {
            check_report(&mut inspect, measurement, dir.path())?;
        }

        let source = session(
            &mut inspect,
            ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance))),
        )?;
        let request = MetricRequest::of_with_structural(&source, MetricRange::All, Some(METRIC))?;
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!((rows.len(), end), (1, MetricEnd::Complete));
        let scores = rows[0]
            .structural
            .ok_or("The measurement does not contain MS-SSIM scores.")?;
        assert!((0.0..1.0).contains(&scores.all.value()));
        assert!(rows[0].sse.iter().any(|&value| value > 0));

        Clip::new(176, 176, colorspace, 2).write(&job.source.to_path_buf()?)?;
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert!(rows.is_empty());
        assert!(matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ));
    }
    Ok(())
}

#[test]
fn ms_ssim_refuses_small_chroma_in_the_request_and_in_the_worker() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let clip = Clip::new(176, 176, "420", 1);
    let digest = "8cb8e5dac43859a415e25a6c8f91c28b9c7c20debe34ef1c631a2ad5fee59606";
    check_digest(&clip, digest);
    let (job, provenance) = encoded(dir.path(), &clip, "small-chroma", OutputKind::Ivf)?;
    let source = session(
        &mut inspect,
        ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance))),
    )?;
    assert!(matches!(
        MetricRequest::of_with_structural(&source, MetricRange::All, Some(METRIC)),
        Err(MetricRefusal::StructuralSize { minimum: 176 })
    ));

    let mut request = MetricRequest::of_with_structural(
        &source,
        MetricRange::All,
        Some(StructuralMetric::SsimWang2004Gaussian11V1),
    )?;
    let (_, rows, end) = measure(&mut inspect, &request)?;
    assert_eq!((rows.len(), end), (1, MetricEnd::Complete));

    request.structural = Some(METRIC);
    let (_, rows, end) = measure(&mut inspect, &request)?;
    assert!(rows.is_empty());
    assert!(matches!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::InvalidRequest,
            ..
        }
    ));
    Ok(())
}

fn check_report(inspect: &mut Inspect, measurement: u64, directory: &Path) -> TestResult {
    for (format, extension) in [
        (MetricReportFormat::Json, "json"),
        (MetricReportFormat::Csv, "csv"),
    ] {
        let path = directory.join(format!("identity.{extension}"));
        let prepared = inspect.ask(Command::CompareMetricsExport {
            measurement,
            destination: WirePath::from_path(&path),
            format,
        })?;
        assert!(
            matches!(prepared, Event::CompareMetricsExportPrepared { .. }),
            "{prepared:?}"
        );
        let done = inspect.next()?.body;
        assert!(
            matches!(done, Event::CompareMetricsExported { .. }),
            "{done:?}"
        );
        let text = fs::read_to_string(path)?;
        match format {
            MetricReportFormat::Json => {
                let report: serde_json::Value = serde_json::from_str(&text)?;
                let policy = &report["metadata"]["metric"]["structural"];
                let multiscale = &policy["multiscale"];
                assert_eq!(policy["id"], METRIC.id());
                assert_eq!(multiscale["scale_count"], 5);
                assert_eq!(multiscale["minimum_plane_side"], 176);
                assert_eq!(
                    multiscale["weights"],
                    serde_json::json!([0.0448, 0.2856, 0.3001, 0.2363, 0.1333])
                );
                assert_eq!(report["metadata"]["aggregate"]["structural"]["all"], 1.0);
                assert_eq!(report["frames"][0]["structural"]["all"], 1.0);
            }
            MetricReportFormat::Csv => {
                assert!(text.contains(&format!("metric.structural.id,{}\n", METRIC.id())));
                assert!(text.contains("metric.structural.multiscale.weights.4,0.1333\n"));
                assert!(text.contains(",structural_y,structural_u,structural_v,structural_all\n"));
                assert!(text.ends_with(",1,1,1,1\n"));
            }
        }
    }
    Ok(())
}

fn check_digest(clip: &Clip, expected: &str) {
    let mut actual = String::with_capacity(64);
    for byte in Sha256::digest(clip.bytes()) {
        let _ = write!(actual, "{byte:02x}");
    }
    assert_eq!(actual, expected);
}
