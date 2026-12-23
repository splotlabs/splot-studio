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

use splot_core::stream_reader::TemporalUnitReader;
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    MetricEnd, MetricRange, MetricReportFormat, MetricRequest, MetricRow, Scope, Scores,
    StructuralMetric, StructuralScore, StructuralScores, scope,
};
use studio_domain::compare::{AlignmentBasis, ComparisonSetup, Reference, StreamInput};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{Command, ErrorCode, Event};
use studio_domain::settings::OutputKind;

use super::common::decode;
use super::compare::{encoded, session, stream};
use super::{Clip, Inspect, TestResult};

#[path = "metrics/qualification.rs"]
mod qualification;

/// Runs one measurement to its end. Returns the rows and how it ended.
pub(super) fn measure(
    inspect: &mut Inspect,
    request: &MetricRequest,
) -> Result<(u64, Vec<MetricRow>, MetricEnd), Box<dyn Error>> {
    measure_with_proof(inspect, request, None)
}

pub(super) fn measure_with_proof(
    inspect: &mut Inspect,
    request: &MetricRequest,
    y4m_header_proof: Option<[u8; 32]>,
) -> Result<(u64, Vec<MetricRow>, MetricEnd), Box<dyn Error>> {
    let (id, mut rows, measured, end) = measure_emitted(inspect, request, y4m_header_proof)?;
    // Only a changed file discards rows of pages sent before the end.
    if matches!(
        end,
        MetricEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            ..
        }
    ) {
        rows.truncate(usize::try_from(measured)?);
    }
    assert_eq!(rows.len() as u64, measured, "{end:?}");
    Ok((id, rows, end))
}

/// The request id, every row of every page sent, the measured count and the end.
type Emitted = (u64, Vec<MetricRow>, u64, MetricEnd);

pub(super) fn measure_emitted(
    inspect: &mut Inspect,
    request: &MetricRequest,
    y4m_header_proof: Option<[u8; 32]>,
) -> Result<Emitted, Box<dyn Error>> {
    let [id] = inspect.send(vec![Command::CompareMeasure {
        y4m_header_proof,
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
                // Each row is the next pair of the request, with its policy.
                let pairs: Vec<_> = request.pairs_from(first).take(page.len()).collect();
                assert_eq!(
                    page.iter().map(|row| (row.a, row.b)).collect::<Vec<_>>(),
                    pairs
                );
                assert!(page.iter().all(|row| request.accepts_row(row)));
                rows.extend(page);
            }
            Event::CompareMeasured { measured, end, .. } => return Ok((id, rows, measured, end)),
            other => return Err(format!("{other:?}").into()),
        }
    }
}

/// Runs a measurement that a check of the inputs refuses before the first
/// pair. It sends no page. Returns how it ended.
pub(super) fn measure_refused(
    inspect: &mut Inspect,
    request: &MetricRequest,
    y4m_header_proof: Option<[u8; 32]>,
) -> Result<MetricEnd, Box<dyn Error>> {
    let (_, pages, measured, end) = measure_emitted(inspect, request, y4m_header_proof)?;
    assert_eq!((pages, measured), (Vec::new(), 0), "{end:?}");
    Ok(end)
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
fn source_setup_failure_still_checks_side_b() -> TestResult {
    let dir = tempfile::tempdir()?;
    let clip = Clip::new(64, 48, "420", 1);
    let (job, provenance) = encoded(dir.path(), &clip, "setup", OutputKind::Ivf)?;
    let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
    let mut inspect = Inspect::spawn()?;
    let session = session(&mut inspect, setup)?;
    let mut request = MetricRequest::of(&session, MetricRange::All)?;
    request.format.width = 80;
    let (id, rows, end) = measure(&mut inspect, &request)?;
    assert_eq!(rows, []);
    assert!(
        matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::Unsupported,
                ..
            }
        ),
        "{end:?}"
    );

    let report = dir.path().join("failed.json");
    let (_, done) = export(&mut inspect, id, &report, MetricReportFormat::Json)?;
    assert!(matches!(done, Event::CompareMetricsExported { .. }));
    let data: serde_json::Value = serde_json::from_reader(fs::File::open(report)?)?;
    assert_eq!(data["metadata"]["coverage"]["inputs_verified"], false);

    let path = job.destination.to_path_buf()?;
    let modified = fs::metadata(&path)?.modified()?;
    let mut bytes = fs::read(&path)?;
    *bytes.last_mut().ok_or("Expected an encoded stream.")? ^= 1;
    fs::write(&path, bytes)?;
    fs::File::options()
        .write(true)
        .open(&path)?
        .set_modified(modified)?;
    assert_eq!(
        studio_domain::job::SourceFingerprint::of(&fs::metadata(&path)?),
        request.identity.b.fingerprint
    );
    let end = measure_refused(&mut inspect, &request, None)?;
    assert!(
        matches!(
            end,
            MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ),
        "{end:?}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn an_unreadable_side_b_and_a_missing_source_keep_their_codes() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir()?;
    let clip = Clip::new(64, 48, "420", 1);
    let (job, provenance) = encoded(dir.path(), &clip, "access", OutputKind::Ivf)?;
    let setup = ComparisonSetup::new(Reference::EncodeSource, stream(&job, Some(provenance)));
    let mut inspect = Inspect::spawn()?;
    let session = session(&mut inspect, setup)?;
    let request = MetricRequest::of(&session, MetricRange::All)?;
    let code = |end: &MetricEnd| match end {
        MetricEnd::Failed { code, .. } => Some(*code),
        _ => None,
    };

    // The unchanged file of side B does not open.
    let b = job.destination.to_path_buf()?;
    fs::set_permissions(&b, fs::Permissions::from_mode(0o000))?;
    // A privileged user opens the file anyway.
    if fs::File::open(&b).is_err() {
        let (_, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(rows, []);
        assert_eq!(code(&end), Some(AnalysisFailure::Io), "{end:?}");
    }
    fs::set_permissions(&b, fs::Permissions::from_mode(0o644))?;

    fs::remove_file(job.source.to_path_buf()?)?;
    let end = measure_refused(&mut inspect, &request, None)?;
    assert_eq!(code(&end), Some(AnalysisFailure::SourceChanged), "{end:?}");
    Ok(())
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
        let end = measure_refused(&mut inspect, &request, None)?;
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
fn structural_queries_check_grain_on_each_measured_pair() -> TestResult {
    // The pinned fixtures have four outputs without grain and three with grain.
    let grainless = include_bytes!("../preview/fixtures/syn-tlayer2-dependent-10bit.ivf");
    let grained = include_bytes!("../preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf");
    let dir = tempfile::tempdir()?;
    let path_a = dir.path().join("grainless.ivf");
    let path_b = dir.path().join("grained.ivf");
    let mixed = dir.path().join("mixed.obu");
    fs::write(&path_a, grainless)?;
    fs::write(&path_b, grained)?;
    let mut annexb = Vec::new();
    for ivf in [grainless.as_slice(), grained.as_slice()] {
        let mut reader = TemporalUnitReader::new(ivf);
        while let Some(unit) = reader.next_temporal_unit()? {
            annexb.extend_from_slice(unit.bytes);
        }
    }
    fs::write(&mixed, annexb)?;

    let input = |path: &Path| StreamInput {
        path: WirePath::from_path(path),
        selection: LayerDecodeSelection::Default,
        encode: None,
    };
    let setup = |a: &Path, b: &Path, grain| {
        let mut setup = ComparisonSetup::new(Reference::Stream(input(a)), input(b));
        setup.basis = AlignmentBasis::AssumedOffset { offset: 0 };
        setup.grain = grain;
        setup
    };
    let mut inspect = Inspect::spawn()?;
    let metric = Some(StructuralMetric::SsimWang2004Gaussian11V1);
    let identical = session(&mut inspect, setup(&mixed, &mixed, GrainPolicy::Apply))?;
    let perfect = StructuralScore::try_from(1.0)?;
    for (range, pairs, expected_scope) in [
        (MetricRange::All, 7, Scope::WholeStreams),
        (
            MetricRange::Rows { first: 0, last: 3 },
            4,
            Scope::MatchedPairs,
        ),
    ] {
        let request = MetricRequest::of_with_structural(&identical, range, metric)?;
        assert!(
            request
                .native_domains
                .is_some_and(|domains| domains.iter().all(|domain| domain.film_grain))
        );
        let (measurement, rows, end) = measure(&mut inspect, &request)?;
        assert_eq!(end, MetricEnd::Complete);
        assert_eq!(rows.len(), pairs);
        assert_eq!(
            scope(&request, u64::try_from(rows.len())?, Some(&end)),
            expected_scope
        );
        assert!(
            rows.iter().all(|row| row.sse == [0; 3]
                && row.structural.is_some_and(|scores| scores.all == perfect))
        );
        if matches!(range, MetricRange::Rows { .. }) {
            check_grain_reports(&mut inspect, dir.path(), measurement)?;
        }
    }

    let mismatched = session(&mut inspect, setup(&path_a, &path_b, GrainPolicy::Skip))?;
    let mut forged = MetricRequest::of_with_structural(&mismatched, MetricRange::All, metric)?;
    forged.identity.grain = GrainPolicy::Apply;
    let [a, b] = forged
        .native_domains
        .as_mut()
        .ok_or("Read both native domains.")?;
    assert!(!a.film_grain && b.film_grain);
    a.film_grain = true;
    forged.validate()?;
    let (_, rows, end) = measure(&mut inspect, &forged)?;
    assert_eq!(rows, []);
    assert!(matches!(
        end,
        MetricEnd::Failed { code: AnalysisFailure::Unsupported, ref message }
            if message.contains("applied on both outputs")
    ));
    Ok(())
}

fn check_grain_reports(inspect: &mut Inspect, dir: &Path, measurement: u64) -> TestResult {
    for (name, format) in [
        ("grain.json", MetricReportFormat::Json),
        ("grain.csv", MetricReportFormat::Csv),
    ] {
        let path = dir.join(name);
        let prepared = inspect.ask(Command::CompareMetricsExport {
            measurement,
            destination: WirePath::from_path(&path),
            format,
        })?;
        assert!(matches!(
            prepared,
            Event::CompareMetricsExportPrepared { .. }
        ));
        let exported = inspect.next()?.body;
        assert!(matches!(exported, Event::CompareMetricsExported { .. }));
        let text = fs::read_to_string(path)?;
        match format {
            MetricReportFormat::Json => {
                let report: serde_json::Value = serde_json::from_str(&text)?;
                let comparison = &report["metadata"]["comparison"];
                assert_eq!(comparison["film_grain"], "apply");
                assert!(comparison["film_grain_policy"].is_string());
                for domain in comparison["native_domains"]
                    .as_array()
                    .ok_or("Read the domains.")?
                {
                    assert_eq!(domain["width"], 64);
                    assert!(domain.get("film_grain").is_none());
                }
            }
            MetricReportFormat::Csv => {
                assert!(text.contains("comparison.film_grain,apply\n"));
                assert!(text.contains("comparison.film_grain_policy,"));
                assert!(text.contains("comparison.native_domains.0.width,64"));
                assert!(!text.contains("native_domains.0.film_grain"));
                assert!(!text.contains("native_domains.1.film_grain"));
            }
        }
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
        ("grey-ten", "mono10", OutputKind::Ivf),
        ("full-eight", "444", OutputKind::Ivf),
        ("horizontal-eight", "422", OutputKind::Ivf),
        ("horizontal-ten", "422p10", OutputKind::Ivf),
    ] {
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

/// Exports one measurement. Returns the prepared path and the terminal event.
fn export(
    inspect: &mut Inspect,
    measurement: u64,
    destination: &Path,
    format: MetricReportFormat,
) -> Result<(Option<std::path::PathBuf>, Event), Box<dyn Error>> {
    let [id] = inspect.send(vec![Command::CompareMetricsExport {
        measurement,
        destination: WirePath::from_path(destination),
        format,
    }])?[..] else {
        return Err("one id".into());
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
            other => return Ok((partial, other)),
        }
    }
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

    // Nothing is measured yet.
    let (_, refused) = export(
        &mut inspect,
        99,
        &dir.path().join("none.json"),
        MetricReportFormat::Json,
    )?;
    assert!(matches!(
        refused,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));

    let (first, rows, _) = measure(&mut inspect, &request)?;
    let json = dir.path().join("metrics.json");
    let (partial, done) = export(&mut inspect, first, &json, MetricReportFormat::Json)?;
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
    let (_, again) = export(&mut inspect, first, &json, MetricReportFormat::Csv)?;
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
    let (_, over) = export(&mut inspect, first, &result, MetricReportFormat::Csv)?;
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
    let (_, old) = export(
        &mut inspect,
        first,
        &dir.path().join("old.csv"),
        MetricReportFormat::Csv,
    )?;
    assert!(matches!(
        old,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));
    let csv = dir.path().join("part.csv");
    let (_, done) = export(&mut inspect, second, &csv, MetricReportFormat::Csv)?;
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
    let end = measure_refused(&mut inspect, &request, None)?;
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
            y4m_header_proof: None,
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
                    ..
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
            y4m_header_proof: None,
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
