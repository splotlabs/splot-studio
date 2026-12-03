// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Metric jobs of the real inspect process on encodes the job path made
//! here: a result against its source at both depths, a stop, a report and a
//! replaced input.

#[path = "metrics/multiscale.rs"]
mod multiscale;

use std::error::Error;
use std::fs;
use std::path::Path;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricReportFormat, MetricRequest, MetricRow, Scope, Scores,
    StructuralMetric, StructuralScores, scope,
};
use studio_domain::compare::{ComparisonSetup, Reference};
use studio_domain::job::WirePath;
use studio_domain::protocol::{Command, ErrorCode, Event};
use studio_domain::settings::OutputKind;

use super::common::decode;
use super::compare::{encoded, session, stream};
use super::{Clip, Inspect, TestResult};

/// Runs one measurement to its end. Returns the rows and how it ended.
fn measure(
    inspect: &mut Inspect,
    request: &MetricRequest,
) -> Result<(u64, Vec<MetricRow>, MetricEnd), Box<dyn Error>> {
    let [id] = inspect.send(vec![Command::CompareMeasure {
        request: Box::new(request.clone()),
    }])?[..] else {
        return Err("one id".into());
    };
    let mut rows = Vec::new();
    loop {
        let answer = inspect.next()?;
        assert_eq!(answer.request_id, id);
        match answer.body {
            Event::CompareMetricRows { first, rows: page } => {
                assert_eq!(usize::try_from(first).ok(), Some(rows.len()));
                assert!(!page.is_empty() && page.len() <= request.rows_per_message());
                rows.extend(page);
            }
            Event::CompareMeasured { measured, end } => {
                rows.truncate(usize::try_from(measured)?);
                assert_eq!(rows.len() as u64, measured);
                return Ok((id, rows, end));
            }
            other => return Err(format!("{other:?}").into()),
        }
    }
}

/// The sum of squared differences of each plane of each frame, by a plain
/// loop over the source samples and Splot's raw decode of the result.
fn expected(clip: &Clip, result: &Path) -> Result<Vec<[u64; 3]>, Box<dyn Error>> {
    let decoded = decode(result)?;
    let bytes = if clip.depth() > 8 { 2 } else { 1 };
    let mut at = 0;
    let mut rows = Vec::new();
    for frame in 0..clip.frames {
        let mut sse = [0_u64; 3];
        for (plane, samples) in clip.samples(frame).iter().enumerate() {
            for &source in samples {
                let value = match bytes {
                    1 => u16::from(decoded[at]),
                    _ => u16::from_le_bytes([decoded[at], decoded[at + 1]]),
                };
                at += bytes;
                sse[plane] += u64::from(source.abs_diff(value)).pow(2);
            }
        }
        rows.push(sse);
    }
    assert_eq!(at, decoded.len());
    Ok(rows)
}

#[test]
fn structural_queries_check_the_decoded_native_domain() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let metric = StructuralMetric::SsimWang2004Gaussian11V1;
    for (name, color) in [("eight", "420"), ("ten", "420p10")] {
        let clip = Clip::new(64, 48, color, 3);
        let (job, provenance) = encoded(dir.path(), &clip, name, OutputKind::Ivf)?;
        let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
        let session = session(&mut inspect, setup)?;
        let request = MetricRequest::of_with_structural(&session, MetricRange::All, Some(metric))?;
        assert_eq!(u32::from(request.format.bit_depth), clip.depth());
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(end, MetricEnd::Complete);
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| request.accepts_row(row)));
        let scores = StructuralScores::of(metric, &rows, &request.format).ok_or("SSIM scores")?;
        assert!(scores.all.value() < 1.0, "{scores:?}");
        let expected = expected(&clip, &job.destination.to_path_buf()?)?;
        assert_eq!(rows.iter().map(|row| row.sse).collect::<Vec<_>>(), expected);

        let mut wrong = request.clone();
        let [a, b] = wrong.native_domains.as_mut().ok_or("native domains")?;
        assert_eq!(a.full_range, None);
        b.full_range = Some(b.full_range != Some(true));
        wrong.validate()?;
        let (_, rows, end) = measure(&mut inspect, &wrong)?;
        assert_eq!(rows, []);
        assert!(matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::Unsupported,
                ..
            }
        ));
        Clip::new(64, 48, color, 4).write(&job.source.to_path_buf()?)?;
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(rows, []);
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
fn an_encode_is_measured_against_its_source_at_both_depths() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    for (name, colorspace, kind) in [
        ("eight", "420", OutputKind::Ivf),
        ("ten", "420p10", OutputKind::Av2AnnexB),
        ("full", "444p10", OutputKind::Ivf),
        ("grey", "mono", OutputKind::Ivf),
    ] {
        // An odd size: the chroma planes round up.
        let clip = Clip::new(66, 50, colorspace, 5);
        let (job, provenance) = encoded(dir.path(), &clip, name, kind)?;
        let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
        let session = session(&mut inspect, setup)?;
        let request = MetricRequest::of(&session, MetricRange::All)?;
        assert_eq!(u32::from(request.format.bit_depth), clip.depth());
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(end, MetricEnd::Complete, "{name}");
        let expected = expected(&clip, &job.destination.to_path_buf()?)?;
        assert_eq!(
            rows.iter().map(|row| row.sse).collect::<Vec<_>>(),
            expected,
            "{name}"
        );
        assert!(
            rows.iter()
                .zip(0..)
                .all(|(row, n)| (row.a, row.b) == (n, n))
        );
        // A lossy encode of this clip is not exact: the values are not a trivial zero.
        assert!(rows.iter().any(|row| row.sse[0] > 0), "{name}");
        assert_eq!(scope(&request, 5, Some(&end)), Scope::WholeStreams);
        let scores = Scores::of(&rows, &request.format);
        assert!(
            scores
                .all
                .psnr(request.format.peak())
                .decibels()
                .is_some_and(|value| value > 0.0),
            "{name}"
        );

        // Rows 1 to 3 only.
        let part = MetricRequest::of(&session, MetricRange::Rows { first: 1, last: 3 })?;
        let (_, rows, end) = measure(&mut inspect, &part)?;
        assert_eq!(end, MetricEnd::Complete);
        assert_eq!(
            rows.iter().map(|row| row.sse).collect::<Vec<_>>(),
            expected[1..4]
        );
        assert_eq!(scope(&part, 3, Some(&end)), Scope::MatchedPairs);
    }
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_report_comes_from_the_newest_measurement_only() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let clip = Clip::new(64, 48, "420", 4);
    let (job, provenance) = encoded(dir.path(), &clip, "clip", OutputKind::Ivf)?;
    let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
    let session = session(&mut inspect, setup)?;
    let request = MetricRequest::of(&session, MetricRange::All)?;
    let export = |inspect: &mut Inspect, measurement, name: &str, format| {
        let destination = dir.path().join(name);
        let [id] = inspect.send(vec![Command::CompareMetricsExport {
            measurement,
            destination: WirePath::from_path(&destination),
            format,
        }])?[..] else {
            return Err::<_, Box<dyn Error>>("one id".into());
        };
        let mut partial = None;
        loop {
            let answer = inspect.next()?;
            assert_eq!(answer.request_id, id);
            match answer.body {
                Event::CompareMetricsExportPrepared {
                    measurement: m,
                    partial: path,
                } if m == measurement => partial = Some(path.to_path_buf()?),
                other => return Ok((destination, partial, other)),
            }
        }
    };

    // Nothing is measured yet.
    let (_, _, refused) = export(&mut inspect, 99, "none.json", MetricReportFormat::Json)?;
    assert!(matches!(
        refused,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));

    let (first, rows, _) = measure(&mut inspect, &request)?;
    let (json, partial, done) = export(
        &mut inspect,
        first,
        "metrics.json",
        MetricReportFormat::Json,
    )?;
    let Event::CompareMetricsExported { bytes, .. } = done else {
        return Err(format!("{done:?}").into());
    };
    assert_eq!(fs::metadata(&json)?.len(), bytes);
    // The temporary file was beside the report and is gone.
    let partial = partial.ok_or("a temporary file")?;
    assert_eq!(partial.parent(), json.parent());
    assert!(!partial.exists());
    let data: serde_json::Value = serde_json::from_str(&fs::read_to_string(&json)?)?;
    assert_eq!(data["metadata"]["coverage"]["scope"], "whole_streams");
    assert_eq!(data["metadata"]["coverage"]["inputs_verified"], true);
    assert_eq!(data["metadata"]["comparison"]["side_a"]["kind"], "source");
    assert_eq!(data["metadata"]["comparison"]["side_a"]["name"], "clip.y4m");
    assert_eq!(
        data["metadata"]["comparison"]["alignment"]["kind"],
        "provenance"
    );
    let frames = data["frames"].as_array().ok_or("frames")?;
    assert_eq!(frames.len(), rows.len());
    for (frame, row) in frames.iter().zip(&rows) {
        assert_eq!(frame["y"]["sse"], row.sse[0]);
        assert_eq!(frame["v"]["sse"], row.sse[2]);
    }
    // The same destination again: the report stays as it is.
    let before = fs::read(&json)?;
    let (_, _, again) = export(&mut inspect, first, "metrics.json", MetricReportFormat::Csv)?;
    assert!(matches!(
        again,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));
    assert_eq!(fs::read(&json)?, before);
    // The result is never the destination.
    let result = job.destination.to_path_buf()?;
    let name = result
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("a name")?;
    let (_, _, over) = export(&mut inspect, first, name, MetricReportFormat::Csv)?;
    assert!(matches!(
        over,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));

    // A second measurement replaces the first. The process holds one result.
    let part = MetricRequest::of(&session, MetricRange::Rows { first: 0, last: 1 })?;
    let (second, _, _) = measure(&mut inspect, &part)?;
    let (_, _, old) = export(&mut inspect, first, "old.csv", MetricReportFormat::Csv)?;
    assert!(matches!(
        old,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));
    let (csv, _, done) = export(&mut inspect, second, "part.csv", MetricReportFormat::Csv)?;
    assert!(
        matches!(done, Event::CompareMetricsExported { .. }),
        "{done:?}"
    );
    let text = fs::read_to_string(csv)?;
    assert!(text.contains("coverage.scope,matched_pairs\n"));
    assert!(text.contains("range.kind,rows\n"));
    assert_eq!(
        text.split_once("\n\n")
            .map(|(_, table)| table.lines().count()),
        Some(3)
    );

    // The source changed after the comparison was read: nothing is measured.
    Clip::new(64, 48, "420", 5).write(&job.source.to_path_buf()?)?;
    let (_, rows, end) = measure(&mut inspect, &request)?;
    assert_eq!(rows, []);
    assert!(
        matches!(&end, MetricEnd::Failed { code, .. } if *code == AnalysisFailure::SourceChanged),
        "{end:?}"
    );
    Ok(())
}

#[test]
fn a_stop_ends_a_measurement_and_other_processes_do_not_measure() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut inspect = Inspect::spawn()?;
    let clip = Clip::new(64, 48, "420", 6);
    let (job, provenance) = encoded(dir.path(), &clip, "clip", OutputKind::Ivf)?;
    let result = stream(&job, Some(provenance));
    let setup = ComparisonSetup::new(Reference::EncodeSource, result);
    let describe = Command::CompareDescribe {
        input: setup.describe(studio_domain::compare::Side::B)?,
    };
    let session = session(&mut inspect, setup)?;
    let request = MetricRequest::of_with_structural(
        &session,
        MetricRange::All,
        Some(StructuralMetric::SsimWang2004Gaussian11V1),
    )?;

    // The stop arrives while the process still reads for the request before.
    let target = inspect.next_id + 1;
    let [_, measurement, cancel] = inspect.send(vec![
        describe,
        Command::CompareMeasure {
            request: Box::new(request.clone()),
        },
        Command::CompareMeasureCancel {
            measurement: target,
        },
    ])?[..] else {
        return Err("three ids".into());
    };
    assert_eq!(measurement, target);
    let (mut acknowledged, mut rows, mut end) = (None, 0, None);
    while acknowledged.is_none() || end.is_none() {
        let answer = inspect.next()?;
        match (answer.request_id, answer.body) {
            (id, Event::CancelRequested) if id == cancel => acknowledged = Some(end.is_none()),
            (
                id,
                Event::Error {
                    code: ErrorCode::WrongState,
                    ..
                },
            ) if id == cancel => {
                assert!(end.is_some());
                acknowledged = Some(false);
            }
            (id, Event::CompareMetricRows { rows: page, .. }) if id == measurement => {
                rows += page.len() as u64;
            }
            (
                id,
                Event::CompareMeasured {
                    measured,
                    end: ended,
                },
            ) if id == measurement => {
                assert!(measured <= rows);
                rows = measured;
                end = Some(ended);
            }
            (_, Event::CompareDescribed { .. }) => {}
            other => return Err(format!("{other:?}").into()),
        }
    }
    let end = end.ok_or("an end")?;
    if acknowledged == Some(true) {
        // A stop that the process accepted never gives a complete result.
        assert_eq!(end, MetricEnd::Cancelled);
        assert!(rows <= 6);
    }
    assert_eq!(
        scope(&request, rows, Some(&end)) == Scope::WholeStreams,
        end == MetricEnd::Complete
    );
    // A stop for a measurement that ended is refused.
    assert!(matches!(
        inspect.ask(Command::CompareMeasureCancel { measurement })?,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));
    // The process still measures after a stop.
    let (_, rows, end) = measure(&mut inspect, &request)?;
    assert_eq!((rows.len(), end), (6, MetricEnd::Complete));

    for mode in ["worker", "preview"] {
        let mut other = Inspect::spawn_mode(mode)?;
        let refused = other.ask(Command::CompareMeasure {
            request: Box::new(request.clone()),
        })?;
        assert!(
            matches!(
                refused,
                Event::Error {
                    code: ErrorCode::WrongState,
                    ..
                }
            ),
            "{mode}"
        );
    }
    Ok(())
}
