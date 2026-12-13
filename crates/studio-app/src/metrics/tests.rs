// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::{Clock, SampleDomain, Side, SideFacts, StreamInput};
use studio_domain::job::{ChromaLayout, Rational, SourceFingerprint};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::protocol::ErrorCode;

use super::*;
use crate::compare::tests::Reply;
use crate::compare::{Compare, Effect as CompareEffect, Status};

/// The facts of a stream of `outputs` pictures at 25 pictures per second.
pub(crate) fn facts(len: u64, outputs: u64, bit_depth: u8) -> Event {
    Event::CompareDescribed {
        codec_revision: "658ace72".into(),
        facts: Box::new(SideFacts {
            file: None,
            y4m_header_proof: None,
            fingerprint: SourceFingerprint {
                len,
                modified: Some((1_800_000_000, 0)),
            },
            digest: Some(SourceDigest {
                sha256: "ab".repeat(32),
                bytes: len,
            }),
            outputs: Some(outputs),
            domain: Some(SampleDomain {
                width: 2,
                height: 2,
                bit_depth,
                chroma: ChromaLayout::Yuv420,
                primaries: None,
                transfer: None,
                matrix: None,
                full_range: None,
                chroma_position: None,
                film_grain: false,
            }),
            clock: Clock::constant(Rational { num: 25, den: 1 }),
            operating_points: Vec::new(),
        }),
    }
}

/// A read comparison of two streams with these picture counts and depths.
pub(crate) fn compared(a: (u64, u8), b: (u64, u8)) -> Compare {
    let stream = |name: &str| StreamInput {
        path: WirePath::Utf8(format!("/media/{name}")),
        selection: LayerDecodeSelection::Default,
        encode: None,
    };
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("a.ivf"));
    let effects = compare.pick(Side::B, stream("b.ivf"));
    let [CompareEffect::Read(requests)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    compare.reply(requests[0].0, facts(500, a.0, a.1));
    compare.reply(requests[1].0, facts(700, b.0, b.1));
    compare
}

pub(crate) fn session(compare: &Compare) -> &ComparisonSession {
    match compare.status() {
        Status::Ready(session) => session,
        other => unreachable!("{other:?}"),
    }
}

/// The row of pair `n` of a comparison with no offset.
pub(crate) fn row(n: u64, sse: [u64; 3]) -> MetricRow {
    MetricRow {
        a: n,
        b: n,
        sse,
        structural: None,
        vmaf: None,
    }
}

/// A measurement of `compare` that received `rows` and then `end`.
pub(crate) fn measured(compare: &Compare, rows: &[MetricRow], end: Option<MetricEnd>) -> Metrics {
    let mut metrics = Metrics::default();
    let id = started(&mut metrics, compare);
    for (page, first) in rows.chunks(3).zip((0..).step_by(3)) {
        let effects = metrics.event(
            id,
            Event::CompareMetricRows {
                first,
                rows: page.to_vec(),
            },
        );
        assert_eq!(effects, []);
    }
    if let Some(end) = end {
        let measured = rows.len() as u64;
        assert_eq!(
            metrics.event(
                id,
                Event::CompareMeasured {
                    measured,
                    end,
                    files: session(compare).files(),
                    vmaf_runtime: None,
                }
            ),
            []
        );
    }
    metrics
}

fn started(metrics: &mut Metrics, compare: &Compare) -> u64 {
    match metrics
        .measure(Some(session(compare)), &mut ChangedFiles::default())
        .as_slice()
    {
        [Effect::Start(id, command)] => {
            let Command::CompareMeasure {
                request,
                y4m_header_proof,
            } = &**command
            else {
                unreachable!("Expected a measurement command.");
            };
            assert_eq!(*y4m_header_proof, session(compare).a.y4m_header_proof);
            assert_eq!(
                Some(&request.identity),
                session(compare).identity().as_ref()
            );
            *id
        }
        other => unreachable!("{other:?}"),
    }
}

fn phase(metrics: &Metrics) -> &Phase {
    metrics
        .measurement()
        .map_or_else(|| unreachable!("no measurement"), Measurement::phase)
}

#[test]
fn a_y4m_measurement_sends_the_header_proof_from_side_a() {
    use studio_domain::compare::{ExternalReference, Reference, ReferenceFormat};

    let mut pair = session(&compared((4, 8), (4, 8))).clone();
    pair.setup.a = Reference::External(ExternalReference {
        path: WirePath::Utf8("/media/a.y4m".into()),
        grain: pair.setup.grain,
        format: ReferenceFormat::Y4m,
    });
    let proof = *b"0123456789abcdefFEDCBA9876543210";
    pair.a.y4m_header_proof = Some(proof);
    let effects = Metrics::default().measure(Some(&pair), &mut ChangedFiles::default());
    let [Effect::Start(_, command)] = effects.as_slice() else {
        unreachable!("Expected a measurement: {effects:?}");
    };
    assert!(
        matches!(&**command, Command::CompareMeasure { y4m_header_proof: Some(sent), .. } if *sent == proof)
    );
}

#[test]
fn a_measurement_collects_its_rows_in_order() {
    let compare = compared((4, 8), (4, 8));
    let mut metrics = Metrics::default();
    let id = started(&mut metrics, &compare);
    assert!(metrics.needs_worker() && !metrics.can_export());
    // One process measures: a second request while it runs starts nothing.
    assert_eq!(
        metrics.measure(Some(session(&compare)), &mut ChangedFiles::default()),
        []
    );

    let page = |first: u64, rows: Vec<MetricRow>| Event::CompareMetricRows { first, rows };
    assert_eq!(
        metrics.event(id, page(0, vec![row(0, [1, 0, 0]), row(1, [2, 0, 0])])),
        []
    );
    // An answer to another request changes nothing.
    assert_eq!(metrics.event(id + 7, page(2, vec![row(2, [9, 9, 9])])), []);
    assert_eq!(
        metrics.event(id, page(2, vec![row(2, [3, 0, 0]), row(3, [4, 0, 0])])),
        []
    );
    assert_eq!(*phase(&metrics), Phase::Running);
    let end = Event::CompareMeasured {
        files: [None, None],
        measured: 4,
        end: MetricEnd::Complete,
        vmaf_runtime: None,
    };
    assert_eq!(metrics.event(id, end), []);
    let measurement = metrics.measurement().unwrap_or_else(|| unreachable!());
    assert_eq!(measurement.end(), Some(&MetricEnd::Complete));
    assert_eq!(
        measurement
            .rows()
            .iter()
            .map(|row| row.sse[0])
            .collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    // The process stays: it holds the rows for a report.
    assert!(metrics.needs_worker() && metrics.can_export());
    // Rows after the end change nothing.
    assert_eq!(metrics.event(id, page(4, vec![row(4, [5, 0, 0])])), []);
    assert_eq!(metrics.measurement().map(|m| m.rows().len()), Some(4));
}

#[test]
fn rows_that_the_request_does_not_hold_end_the_measurement() {
    let compare = compared((4, 8), (4, 8));
    let page = |first: u64, rows: Vec<MetricRow>| Event::CompareMetricRows { first, rows };
    let measured = |measured, end| Event::CompareMeasured {
        files: [None, None],
        measured,
        end,
        vmaf_runtime: None,
    };
    let refused = |events: Vec<Event>| {
        let mut metrics = Metrics::default();
        let id = started(&mut metrics, &compare);
        let effects: Vec<_> = events
            .into_iter()
            .flat_map(|event| metrics.event(id, event))
            .collect();
        assert_eq!(effects, [Effect::Stop]);
        assert!(matches!(phase(&metrics), Phase::Interrupted(_)));
        assert!(!metrics.needs_worker() && !metrics.can_export());
        // The engine did not check the files after the rows: none is kept.
        assert_eq!(metrics.measurement().map(|m| m.rows().len()), Some(0));
    };
    // A gap, another pair, and more rows than pairs.
    refused(vec![page(1, vec![row(1, [0; 3])])]);
    refused(vec![page(0, vec![row(1, [0; 3])])]);
    refused(vec![page(0, (0..5).map(|n| row(n, [0; 3])).collect())]);
    // An end that keeps more rows than were sent, and a complete end with a row missing.
    refused(vec![
        page(0, vec![row(0, [0; 3])]),
        measured(2, MetricEnd::Cancelled),
    ]);
    refused(vec![
        page(0, vec![row(0, [0; 3])]),
        measured(1, MetricEnd::Complete),
    ]);
    refused(vec![Event::Error {
        code: ErrorCode::Busy,
        message: "The inspect request queue is full.".into(),
    }]);
}

#[test]
fn a_stop_and_a_failure_keep_only_the_valid_rows() {
    let compare = compared((4, 8), (4, 8));
    let mut metrics = measured(&compare, &[row(0, [1, 0, 0]), row(1, [2, 0, 0])], None);
    let id = metrics.measurement().map_or(0, |m| m.id);
    let effects = metrics.stop();
    assert!(matches!(
        effects.as_slice(),
        [Effect::Send(_, command)]
            if **command == Command::CompareMeasureCancel { measurement: id }
    ));
    assert_eq!(*phase(&metrics), Phase::Stopping);
    // One stop is sent.
    assert_eq!(metrics.stop(), []);
    let end = Event::CompareMeasured {
        files: [None, None],
        measured: 2,
        end: MetricEnd::Cancelled,
        vmaf_runtime: None,
    };
    assert_eq!(metrics.event(id, end), []);
    assert_eq!(*phase(&metrics), Phase::Ended(MetricEnd::Cancelled));
    assert_eq!(metrics.measurement().map(|m| m.rows().len()), Some(2));
    // A stop of an ended measurement sends nothing.
    assert_eq!(metrics.stop(), []);

    // An input changed: the engine keeps no row, and the selection goes with the rows.
    let mut metrics = measured(&compare, &[row(0, [1, 0, 0]), row(1, [2, 0, 0])], None);
    metrics.select(1);
    let id = metrics.measurement().map_or(0, |m| m.id);
    let end = MetricEnd::Failed {
        code: AnalysisFailure::SourceChanged,
        message: "The file of side B changed after Studio read it.".into(),
    };
    assert_eq!(
        metrics.event(
            id,
            Event::CompareMeasured {
                files: [None, None],
                measured: 0,
                end,
                vmaf_runtime: None,
            }
        ),
        []
    );
    assert_eq!(metrics.measurement().map(|m| m.rows().len()), Some(0));
    assert_eq!(metrics.selected(), None);
}

#[test]
fn a_changed_comparison_drops_the_measurement() {
    let mut compare = compared((4, 8), (4, 8));
    let rows = [row(0, [1, 0, 0])];
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Cancelled));
    let id = metrics.measurement().map_or(0, |m| m.id);
    // The same session keeps it.
    assert_eq!(
        metrics.sync(
            session(&compare).identity().as_ref(),
            &session(&compare).files(),
            &ChangedFiles::default()
        ),
        []
    );
    assert!(metrics.measurement().is_some());

    // Another alignment policy: the rows describe other pairs.
    compare.set_basis(studio_domain::compare::AlignmentBasis::AssumedOffset { offset: 1 });
    assert_eq!(
        metrics.sync(
            session(&compare).identity().as_ref(),
            &session(&compare).files(),
            &ChangedFiles::default()
        ),
        [Effect::Stop]
    );
    assert!(metrics.measurement().is_none() && !metrics.needs_worker());
    assert!(
        metrics
            .notice()
            .is_some_and(|n| n.contains("Measure again"))
    );
    // A late answer of the dropped measurement changes nothing.
    let late = Event::CompareMetricRows {
        first: 1,
        rows: vec![row(1, [0; 3])],
    };
    assert_eq!(metrics.event(id, late), []);
    assert!(metrics.measurement().is_none());
    assert_eq!(
        metrics.sync(
            session(&compare).identity().as_ref(),
            &session(&compare).files(),
            &ChangedFiles::default()
        ),
        []
    );

    // A closed comparison takes the measurement with it, with no notice.
    let compare = compared((4, 8), (4, 8));
    let mut metrics = measured(&compare, &rows, None);
    assert_eq!(
        metrics.sync(None, &[None, None], &ChangedFiles::default()),
        [Effect::Stop]
    );
    assert!(metrics.measurement().is_none() && metrics.notice().is_none());
}

#[test]
fn a_pair_that_cannot_be_measured_starts_nothing() {
    let mut metrics = Metrics::default();
    assert_eq!(metrics.measure(None, &mut ChangedFiles::default()), []);
    // 8-bit against 10-bit: Studio applies no conversion.
    let deep = compared((4, 8), (4, 10));
    assert_eq!(
        metrics.measure(Some(session(&deep)), &mut ChangedFiles::default()),
        []
    );
    assert!(metrics.measurement().is_none() && !metrics.needs_worker());
    assert!(!metrics.take_dirty());
}

#[test]
fn the_selection_stays_inside_the_measured_rows() {
    let compare = compared((30, 8), (30, 8));
    let rows: Vec<_> = (0..20).map(|n| row(n, [n, 0, 0])).collect();
    let mut metrics = measured(&compare, &rows, None);
    assert_eq!(metrics.selected(), None);
    metrics.select(20);
    assert_eq!(metrics.selected(), None);
    let mut moved = |step| {
        metrics.step(step);
        metrics.selected()
    };
    // With no selection a page down shows the second page.
    assert_eq!(moved(Step::PageDown), Some(TABLE_ROWS));
    assert_eq!(moved(Step::Up), Some(TABLE_ROWS - 1));
    assert_eq!(moved(Step::Home), Some(0));
    assert_eq!(moved(Step::Up), Some(0));
    assert_eq!(moved(Step::PageUp), Some(0));
    assert_eq!(moved(Step::End), Some(19));
    assert_eq!(moved(Step::Down), Some(19));
    assert_eq!(moved(Step::PageDown), Some(19));
    assert_eq!(moved(Step::PageUp), Some(19 - TABLE_ROWS));
    // With no selection, End selects the last row.
    let mut fresh = measured(&compare, &rows, None);
    fresh.step(Step::End);
    assert_eq!(fresh.selected(), Some(19));
    let mut empty = Metrics::default();
    empty.step(Step::Down);
    assert_eq!(empty.selected(), None);
}

#[test]
fn a_report_needs_an_ended_measurement_and_one_destination() {
    let compare = compared((4, 8), (4, 8));
    let rows = [row(0, [1, 0, 0])];
    let destination = Path::new("/reports/metrics.json");
    // No report while the engine measures.
    let mut running = measured(&compare, &rows, None);
    assert_eq!(running.ask_export(MetricReportFormat::Json), None);
    assert_eq!(running.export(Some(destination)), []);

    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Cancelled));
    let id = metrics.measurement().map_or(0, |m| m.id);
    assert_eq!(
        metrics.ask_export(MetricReportFormat::Csv),
        Some("quality-metrics.csv")
    );
    // One dialog at a time, and a cancelled dialog sends nothing.
    assert_eq!(metrics.ask_export(MetricReportFormat::Json), None);
    assert_eq!(metrics.export(None), []);
    assert_eq!(
        metrics.ask_export(MetricReportFormat::Json),
        Some("quality-metrics.json")
    );
    let effects = metrics.export(Some(destination));
    let [Effect::Send(request, command)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    let Command::CompareMetricsExport {
        measurement,
        format,
        ..
    } = &**command
    else {
        unreachable!("{command:?}");
    };
    assert_eq!((*measurement, *format), (id, MetricReportFormat::Json));
    // One export at a time.
    assert!(!metrics.can_export());
    let prepared = |partial: &str| Event::CompareMetricsExportPrepared {
        measurement: id,
        partial: WirePath::Utf8(partial.into()),
    };
    // Only the answer to the export names its temporary file.
    metrics.event(request + 1, prepared("/reports/.other.partial"));
    metrics.event(*request, prepared("/reports/.metrics.json.abc.partial"));
    // The session journals it until the export ends.
    assert_eq!(
        metrics.partial(),
        Some((Path::new("/reports/.metrics.json.abc.partial"), destination))
    );
    let exported = Event::CompareMetricsExported {
        measurement: id,
        bytes: 321,
    };
    metrics.event(*request, exported);
    assert_eq!(
        metrics.notice(),
        Some("The report was exported: metrics.json, 321 bytes.")
    );
    assert!(metrics.can_export());
    assert_eq!(metrics.partial(), None);
    assert_eq!(metrics.take_partial(), None);

    // A refusal is shown. The engine ending mid-export leaves the file to remove.
    metrics.ask_export(MetricReportFormat::Json);
    let effects = metrics.export(Some(destination));
    let [Effect::Send(request, _)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    metrics.event(
        *request,
        Event::Error {
            code: ErrorCode::WrongState,
            message: "the destination already exists".into(),
        },
    );
    assert!(
        metrics
            .notice()
            .is_some_and(|n| n.contains("already exists"))
    );
    metrics.ask_export(MetricReportFormat::Json);
    let effects = metrics.export(Some(destination));
    let [Effect::Send(request, _)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    metrics.event(*request, prepared("/reports/.metrics.json.def.partial"));
    assert_eq!(
        metrics.take_partial(),
        Some((
            PathBuf::from("/reports/.metrics.json.def.partial"),
            destination.to_path_buf()
        ))
    );
    metrics.interrupted("exit status 9");
    // The rows and the end stay, but the process that held the rows is gone.
    assert_eq!(*phase(&metrics), Phase::Ended(MetricEnd::Cancelled));
    assert_eq!(metrics.measurement().map(|m| m.rows().len()), Some(1));
    assert_eq!(metrics.measurement().map(Measurement::held), Some(false));
    assert!(!metrics.can_export() && !metrics.needs_worker());
    // A measurement that still ran has no end, and its rows were not checked.
    let mut running = measured(&compare, &rows, None);
    running.interrupted("exit status 9");
    assert!(matches!(phase(&running), Phase::Interrupted(_)));
    assert_eq!(running.measurement().map(|m| m.rows().len()), Some(0));
    assert!(!running.needs_worker());
    // A new measurement can start.
    assert!(matches!(
        metrics
            .measure(Some(session(&compare)), &mut ChangedFiles::default())
            .as_slice(),
        [Effect::Start(..)]
    ));
}

/// A complete measurement of four pairs of 10-bit 64 x 64 pictures of
/// streams `a` and `b`, with side A two pictures ahead, as a file keeps it.
pub(crate) fn saved(a: &std::path::Path, b: &std::path::Path) -> SavedMetrics {
    use studio_domain::compare::metrics::{Coverage, METRICS_SCHEMA, PairRun, PictureFormat};
    use studio_domain::compare::{AlignmentBasis, COMPARE_SCHEMA, DescribeInput, InputIdentity};
    use studio_domain::preview::GrainPolicy;
    let input = |path: &std::path::Path, len: u64| InputIdentity {
        input: DescribeInput::Stream {
            path: WirePath::from_path(path),
            selection: LayerDecodeSelection::Default,
        },
        fingerprint: SourceFingerprint {
            len,
            modified: Some((1_795_000_000, 0)),
        },
        digest: Some(SourceDigest {
            sha256: "cd".repeat(32),
            bytes: len,
        }),
    };
    SavedMetrics {
        structural: None,
        vmaf: None,
        vmaf_runtime: None,
        request: MetricRequest {
            schema: METRICS_SCHEMA,
            identity: EvidenceIdentity {
                schema: COMPARE_SCHEMA,
                codec_revision: "658ace72".into(),
                a: input(a, 900),
                b: input(b, 700),
                grain: GrainPolicy::Skip,
                basis: AlignmentBasis::AssumedOffset { offset: 2 },
            },
            format: PictureFormat {
                width: 64,
                height: 64,
                bit_depth: 10,
                chroma: ChromaLayout::Yuv420,
            },
            structural: None,
            vmaf: None,
            native_domains: None,
            range: MetricRange::All,
            runs: vec![PairRun {
                a: 2,
                b: 0,
                count: 4,
            }],
            coverage: Coverage {
                rows: 6,
                pairs: 4,
                only_a: 2,
                only_b: 0,
                outside: 0,
            },
        },
        measured: 4,
        end: MetricEnd::Complete,
        sse: [1_685_920, 40_010, 24_422],
    }
}

/// Adds a structural score to a saved 4:2:0 measurement fixture.
pub(crate) fn with_ssim(mut saved: SavedMetrics) -> SavedMetrics {
    use studio_domain::compare::metrics::{STRUCTURAL_METRICS_SCHEMA, StructuralScore};

    let metric = StructuralMetric::SsimWang2004Gaussian11V1;
    let format = saved.request.format;
    let domain = SampleDomain {
        width: format.width,
        height: format.height,
        bit_depth: format.bit_depth,
        chroma: format.chroma,
        primaries: None,
        transfer: None,
        matrix: None,
        full_range: None,
        chroma_position: None,
        film_grain: false,
    };
    saved.request.schema = STRUCTURAL_METRICS_SCHEMA;
    saved.request.structural = Some(metric);
    saved.request.native_domains = Some([domain; 2]);
    saved.structural =
        StructuralScores::from_planes(metric, [StructuralScore::try_from(0.75).ok(); 3], &format);
    assert_eq!(saved.validate(), Ok(()));
    saved
}

#[test]
fn the_selection_follows_the_row_of_the_picture_views() {
    let compare = compared((4, 8), (4, 8));
    let rows: Vec<_> = (0..4).map(|n| row(n, [n, 0, 0])).collect();
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Complete));
    let at = |a, b| Some(Position { a, b });
    metrics.follow(at(Some(2), Some(2)));
    assert_eq!(metrics.selected(), Some(2));
    assert!(metrics.take_dirty());
    // The same row again changes nothing.
    metrics.follow(at(Some(2), Some(2)));
    assert!(!metrics.take_dirty());
    // A row with one side, a pair that was not measured and no row clear it.
    for position in [at(Some(1), None), at(Some(1), Some(2)), None] {
        metrics.select(3);
        metrics.follow(position);
        assert_eq!(metrics.selected(), None, "{position:?}");
    }
}

/// The ended measurement of a pair stays when the comparison moves to
/// another identity, and comes back when the identity comes back. A pair
/// never shows the measurement of another identity.
#[test]
fn an_earlier_measurement_comes_back_with_its_identity() {
    let mut compare = compared((4, 8), (4, 8));
    let (first, basis) = (session(&compare).identity(), session(&compare).setup.basis);
    let rows = [0, 1, 2, 3].map(|n| row(n, [n, 0, 0]));
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Complete));
    let kept = metrics.saved().cloned();

    // Another identity: the measurement goes to the store. Nothing is shown.
    compare.set_basis(studio_domain::compare::AlignmentBasis::AssumedOffset { offset: 1 });
    let second = session(&compare).identity();
    assert_eq!(
        metrics.sync(
            second.as_ref(),
            &session(&compare).files(),
            &ChangedFiles::default()
        ),
        [Effect::Stop]
    );
    assert!(metrics.measurement().is_none() && metrics.saved().is_none());
    assert_eq!(metrics.earlier().len(), 1);

    // A measurement of the second identity, then back to the first.
    metrics = {
        let mut store = Metrics::restored(None, metrics.earlier().to_vec());
        let id = started(&mut store, &compare);
        let _ = store.event(
            id,
            Event::CompareMetricRows {
                first: 0,
                rows: vec![MetricRow {
                    a: 0,
                    b: 1,
                    sse: [9, 0, 0],
                    structural: None,
                    vmaf: None,
                }],
            },
        );
        let _ = store.event(
            id,
            Event::CompareMeasured {
                files: [None, None],
                measured: 1,
                end: MetricEnd::Cancelled,
                vmaf_runtime: None,
            },
        );
        store
    };
    compare.set_basis(basis);
    assert_eq!(session(&compare).identity(), first);
    assert_eq!(
        metrics.sync(
            first.as_ref(),
            &session(&compare).files(),
            &ChangedFiles::default()
        ),
        [Effect::Stop]
    );
    assert_eq!(metrics.saved(), kept.as_ref(), "the first values come back");
    assert!(
        metrics
            .saved()
            .is_some_and(|s| s.applies_to(first.as_ref()))
    );
    assert_eq!(metrics.earlier().len(), 1);
    assert!(metrics.earlier()[0].applies_to(second.as_ref()));
    // The pair while it is read shows nothing and loses nothing.
    assert_eq!(
        metrics.sync(None, &[None, None], &ChangedFiles::default()),
        []
    );
    assert!(metrics.saved().is_none());
    assert_eq!(
        metrics.sync(
            first.as_ref(),
            &session(&compare).files(),
            &ChangedFiles::default()
        ),
        []
    );
    assert_eq!(metrics.saved(), kept.as_ref());
}

/// The store keeps at most [`EARLIER_MEASUREMENTS`] identities, the newest.
#[test]
fn the_store_of_earlier_measurements_is_bounded() {
    let all: Vec<SavedMetrics> = (0..=EARLIER_MEASUREMENTS)
        .map(|n| {
            saved(
                std::path::Path::new("/media/a.ivf"),
                std::path::Path::new(&format!("/media/b{n}.ivf")),
            )
        })
        .collect();
    let metrics = Metrics::restored(None, all.clone());
    assert_eq!(metrics.earlier(), &all[1..]);
    // One identity is kept once.
    let twice = Metrics::restored(None, vec![all[0].clone(), all[0].clone()]);
    assert_eq!(twice.earlier(), &all[..1]);
}

/// A file that the record of changed files reports: the shown measurement
/// does not apply at once, for every policy of the pair. Its values come
/// back only after a read that started after the report verified the file.
#[test]
fn a_changed_file_hides_the_measurement_until_a_later_read_verifies_it() {
    let mut compare = compared((4, 8), (4, 8));
    let identity = session(&compare)
        .identity()
        .unwrap_or_else(|| unreachable!());
    let rows = [0, 1, 2, 3].map(|n| row(n, [n, 0, 0]));
    let mut metrics = measured(&compare, &rows, Some(MetricEnd::Complete));
    let kept = metrics.saved().cloned();
    let mut files = ChangedFiles::default();
    let early = files.start();
    files.observe(
        identity.b.input.path(),
        Some(identity.b.input.path()),
        None,
        0,
    );
    assert_eq!(
        metrics.sync(Some(&identity), &session(&compare).files(), &files),
        [Effect::Stop]
    );
    assert!(metrics.measurement().is_none() && metrics.saved().is_none());
    assert!(metrics.notice().is_some_and(|n| n.contains("changed")));
    assert_eq!(
        metrics.sync(Some(&identity), &session(&compare).files(), &files),
        []
    );
    // Another policy of the same files, and back: nothing comes back.
    compare.set_basis(studio_domain::compare::AlignmentBasis::AssumedOffset { offset: 1 });
    assert_eq!(
        metrics.sync(
            session(&compare).identity().as_ref(),
            &session(&compare).files(),
            &files
        ),
        []
    );
    assert_eq!(
        metrics.sync(Some(&identity), &session(&compare).files(), &files),
        []
    );
    assert!(metrics.saved().is_none());
    // A read that started before the report does not clear it.
    files.verify_identity(&identity, &session(&compare).files(), early);
    assert_eq!(
        metrics.sync(Some(&identity), &session(&compare).files(), &files),
        []
    );
    assert!(metrics.saved().is_none());
    let late = files.start();
    files.verify_identity(&identity, &session(&compare).files(), late);
    assert_eq!(
        metrics.sync(Some(&identity), &session(&compare).files(), &files),
        []
    );
    assert_eq!(metrics.saved(), kept.as_ref());
    assert_eq!(metrics.notice(), None);

    // A running measurement verifies the files at its end. Only a report
    // after its start stops it.
    let mut files = ChangedFiles::default();
    files.observe(
        identity.a.input.path(),
        Some(identity.a.input.path()),
        None,
        0,
    );
    let mut running = Metrics::default();
    compare.set_basis(identity.basis);
    let effects = running.measure(Some(session(&compare)), &mut files);
    assert!(matches!(effects.as_slice(), [Effect::Start(..)]));
    assert_eq!(
        running.sync(Some(&identity), &session(&compare).files(), &files),
        []
    );
    assert!(running.measurement().is_some_and(Measurement::active));
    files.observe(
        identity.a.input.path(),
        Some(identity.a.input.path()),
        None,
        0,
    );
    assert_eq!(
        running.sync(Some(&identity), &session(&compare).files(), &files),
        [Effect::Stop]
    );
    assert!(running.measurement().is_none() && running.earlier().is_empty());
}

/// #387: a running measurement checks the files that it measures. After the
/// comparison names another file with the same identity, a report on the
/// measured file still stops it.
#[test]
fn a_report_on_the_measured_file_stops_the_measurement_after_a_retarget() {
    let compare = compared((4, 8), (4, 8));
    let identity = session(&compare)
        .identity()
        .unwrap_or_else(|| unreachable!());
    let mut files = ChangedFiles::default();
    let mut running = Metrics::default();
    let effects = running.measure(Some(session(&compare)), &mut files);
    assert!(matches!(effects.as_slice(), [Effect::Start(..)]));
    let [a, b] = session(&compare).files();
    let measured = b.unwrap_or_else(|| unreachable!("the read named side B"));
    let retargeted = [a, Some(WirePath::Utf8("/media/copy.obu".into()))];
    assert_eq!(running.sync(Some(&identity), &retargeted, &files), []);
    // A report on the measured file under another spelling.
    let spelling = WirePath::Utf8("/media/link.obu".into());
    files.observe(&spelling, Some(&measured), None, 0);
    assert_eq!(
        running.sync(Some(&identity), &retargeted, &files),
        [Effect::Stop]
    );
}
