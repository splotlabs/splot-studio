// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c08-accounting. Byte layout and independent observations are in fixtures/README.md.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use studio_domain::analysis::AnalysisFailure;
use studio_domain::blocks::BlockCoverage;
use studio_domain::identity::IdentityCompletion;
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::GrainPolicy;
use studio_domain::protocol::{Command, ErrorCode, Event};
use studio_domain::statistics::{
    CapturePolicy, MAX_COST_PAGES, MAX_STATISTICS_FRAMES, MAX_STATISTICS_RECORDS,
    STATISTICS_SCHEMA, Statistics, StatisticsCoverage, StatisticsEnd, StatisticsKey,
    StatisticsQuery,
};

use super::{Inspect, TestResult};

const EIGHT: &str = "syn-output-ci-2frame-64x64.ivf";
const TEN: &str = "syn-2frame-sameref-compound-64x32-10bit-q150.ivf";

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/inspect/fixtures")
        .join(name)
}

fn open(engine: &mut Inspect, path: &Path) -> Result<StatisticsQuery, Box<dyn Error>> {
    let source = engine.open(1, path)?;
    let scan = engine.next_id;
    let selection = LayerDecodeSelection::Default;
    let grain = GrainPolicy::Skip;
    let Event::AnalysisIdentityScanned { summary, .. } =
        engine.ask(Command::AnalysisIdentityScan {
            document: 1,
            selection,
            grain,
        })?
    else {
        return Err("Missing scan".into());
    };
    assert_eq!(summary.completion, IdentityCompletion::Complete);
    Ok(StatisticsQuery {
        path: WirePath::from_path(path),
        key: StatisticsKey {
            schema: STATISTICS_SCHEMA,
            document: 1,
            scan,
            digest: *source.digest.ok_or("Missing source digest")?,
            codec_revision: summary.codec_revision,
            selection,
            grain,
            filter: None,
            policy: CapturePolicy {
                first: 0,
                stride: 1,
                frames: MAX_STATISTICS_FRAMES,
                records: MAX_STATISTICS_RECORDS,
                cost_pages: MAX_COST_PAGES,
            },
        },
    })
}

fn command(query: &StatisticsQuery) -> Command {
    Command::Statistics {
        query: Box::new(query.clone()),
    }
}

fn read(engine: &mut Inspect, query: &StatisticsQuery) -> Result<Statistics, Box<dyn Error>> {
    let id = engine.send(vec![command(query)])?[0];
    let mut previous = None;
    loop {
        let reply = engine.next()?;
        assert_eq!(reply.request_id, id);
        match reply.body {
            Event::StatisticsProgress {
                frames,
                selected,
                pages,
            } => {
                assert!(frames <= selected && selected <= query.key.policy.frames);
                assert!(previous.is_none_or(|(f, p)| f <= frames && p <= pages));
                previous = Some((frames, pages));
            }
            Event::StatisticsReady { report } => {
                assert!(previous.is_some());
                assert_eq!(report.key, query.key);
                return Ok(*report);
            }
            other => return Err(format!("Unexpected statistics reply {other:?}").into()),
        }
    }
}

#[test]
fn shared_headers_and_costs_have_separate_denominators() -> TestResult {
    for (name, length, obus, assigned, offsets, leaves, observations, estimates) in [
        (
            EIGHT,
            118,
            6,
            20,
            [83, 109],
            [2, 1],
            [14, 6],
            [31_823_100, 5_728_377],
        ),
        (
            TEN,
            298,
            5,
            213,
            [70, 207],
            [6, 2],
            [820, 627],
            [898_946_006, 656_608_337],
        ),
    ] {
        let mut engine = Inspect::spawn()?;
        let query = open(&mut engine, &fixture(name))?;
        let stats = read(&mut engine, &query)?;
        assert_eq!(stats.end, StatisticsEnd::EndOfStream);
        assert_eq!(stats.coverage(), StatisticsCoverage::Complete);
        assert_eq!(stats.cost_coverage(), StatisticsCoverage::Complete);
        assert_eq!((stats.coded, stats.outputs, stats.frames.len()), (2, 2, 2));
        let exact = stats.bytes;
        assert!(exact.reconciles());
        assert_eq!(exact.timeline.file, length);
        assert_eq!(
            (exact.wrapper, exact.prefixes, exact.headers),
            (56, obus, obus)
        );
        assert_eq!(exact.payloads, length - 56 - 2 * obus);
        assert_eq!(exact.timeline.assigned_obu, assigned);
        assert_eq!(
            exact.timeline.unassigned_obu,
            if name == EIGHT { 36 } else { 24 }
        );
        for (i, row) in stats.frames.iter().enumerate() {
            assert_eq!(row.frame.sequence_offset, 47);
            assert_eq!(row.frame.coded_offset, offsets[i]);
            assert_eq!(row.frame.layers.temporal, 0);
            assert_eq!(row.coverage, BlockCoverage::Complete);
            assert_eq!((row.blocks, row.complete_costs), (leaves[i], leaves[i]));
            assert_eq!(row.cost.observed, observations[i]);
            assert_eq!(row.cost.microbits, estimates[i]);
            assert_eq!(
                row.cost.bypass_bits,
                if name == EIGHT {
                    [16, 0][i]
                } else {
                    [178, 157][i]
                }
            );
            assert_eq!(row.enabled.cfl, Some(name == EIGHT));
            assert_eq!(row.shared.inter, u32::from(i == 1));
            assert_eq!(row.enabled.bawp, Some(name == EIGHT));
            assert_eq!(row.enabled.adaptive_mvd, Some(true));
        }
        let count = if name == EIGHT { 1 } else { 3 };
        assert_eq!((stats.luma.intra, stats.chroma.intra), (count, count));
        assert_eq!(stats.chroma.chroma_predictors, count);
        assert_eq!(stats.shared.inter, 1);
        assert_eq!(stats.shared.bawp, 0);
        assert_eq!(stats.chroma.cfl, 0);
        assert_eq!(stats.shared.adaptive_mvd, u32::from(name == TEN));
        let c = stats.costs;
        assert_eq!(
            (c.y.observed, c.u.observed, c.v.observed, c.block.observed),
            if name == EIGHT {
                (8, 1, 1, 10)
            } else {
                (874, 290, 246, 37)
            }
        );
        let sum: u64 = [c.y, c.u, c.v, c.shared_uv, c.block]
            .iter()
            .map(|g| g.microbits)
            .sum();
        assert_eq!(sum, estimates.iter().sum::<u64>());
    }
    Ok(())
}

#[test]
fn range_and_cost_limits_leave_uncaptured_evidence_explicit() -> TestResult {
    let mut engine = Inspect::spawn()?;
    let mut q = open(&mut engine, &fixture(TEN))?;
    q.key.policy.frames = 1;
    q.key.policy.cost_pages = 1;
    let first = read(&mut engine, &q)?;
    assert_eq!(first.end, StatisticsEnd::FrameLimit);
    assert_eq!(first.pages, 1);
    assert_eq!(first.cost_coverage(), StatisticsCoverage::Partial);
    assert!(first.frames[0].cost.observed > 0);
    assert!(first.frames[0].complete_costs < 6);
    q.key.policy.first = 1;
    q.key.policy.cost_pages = 0;
    let second = read(&mut engine, &q)?;
    assert_eq!(second.frames[0].frame.coded_offset, 207);
    assert_eq!(second.frames[0].complete_costs, 0);
    assert_eq!(first.bytes, second.bytes);
    q.key.policy.first = 0;
    q.key.policy.stride = 2;
    let sampled = read(&mut engine, &q)?;
    assert_eq!(sampled.end, StatisticsEnd::EndOfStream);
    assert_eq!(sampled.frames.len(), 1);
    assert_eq!(sampled.coverage(), StatisticsCoverage::Sampled);
    assert_eq!(sampled.cost_coverage(), StatisticsCoverage::NotRequested);
    assert_eq!(sampled.frames[0].ordinal, 0);
    q.key.policy.records = 1;
    let stopped = read(&mut engine, &q)?;
    assert_eq!(stopped.end, StatisticsEnd::CaptureStopped);
    assert_eq!(stopped.frames[0].coverage, BlockCoverage::Truncated);
    assert_eq!(stopped.frames[0].blocks, 1);
    assert_eq!(stopped.bytes, first.bytes);
    Ok(())
}

#[test]
fn reject_stale_scopes_and_invalid_budgets() -> TestResult {
    let mut engine = Inspect::spawn()?;
    let q = open(&mut engine, &fixture(EIGHT))?;
    for case in 0..11 {
        let mut bad = q.clone();
        match case {
            0 => bad.key.scan += 1,
            1 => bad.key.digest.bytes += 1,
            2 => bad.key.schema += 1,
            3 => bad.key.codec_revision.clear(),
            4 => bad.key.policy.stride = 0,
            5 => bad.key.policy.frames = u32::MAX,
            6 => bad.key.policy.first = u64::MAX,
            7 => bad.key.grain = GrainPolicy::Apply,
            8 => bad.key.policy.cost_pages += 1,
            9 => bad.key.policy.records = 0,
            _ => {
                bad.key.selection = LayerDecodeSelection::OperatingPoint {
                    scope: studio_domain::layers::LayerScope::Global,
                    set: 0,
                    point: 0,
                }
            }
        }
        assert!(matches!(
            engine.ask(command(&bad))?,
            Event::AnalysisFailed {
                code: AnalysisFailure::InvalidRequest,
                ..
            }
        ));
    }
    let mut alias = q.clone();
    alias.path = WirePath::from_path(&fixture(TEN));
    assert!(matches!(
        engine.ask(command(&alias))?,
        Event::AnalysisFailed {
            code: AnalysisFailure::InvalidRequest,
            ..
        }
    ));
    let previous = engine.next_id;
    assert_eq!(read(&mut engine, &q)?.frames.len(), 2);
    engine.next_id = previous;
    assert!(matches!(
        engine.ask(command(&q))?,
        Event::AnalysisFailed {
            code: AnalysisFailure::InvalidRequest,
            ..
        }
    ));
    Ok(())
}

fn cancel_range(engine: &mut Inspect, q: &StatisticsQuery) -> TestResult {
    let job = engine.next_id;
    engine.send(vec![
        command(q),
        Command::StatisticsCancel { document: 1, job },
    ])?;
    let mut acknowledged = false;
    loop {
        let reply = engine.next()?;
        match reply.body {
            Event::CancelRequested => acknowledged = true,
            Event::StatisticsProgress { .. } => {}
            Event::StatisticsReady { report } => {
                assert_eq!(reply.request_id, job);
                if report.end == StatisticsEnd::Cancelled {
                    assert!(acknowledged);
                    assert_eq!(report.coverage(), StatisticsCoverage::Partial);
                } else {
                    assert_eq!(report.end, StatisticsEnd::FrameLimit);
                    assert_eq!(report.frames.len(), MAX_STATISTICS_FRAMES as usize);
                }
                if !acknowledged {
                    let late = engine.next()?;
                    assert_eq!(late.request_id, job + 1);
                    assert!(matches!(
                        late.body,
                        Event::Error {
                            code: ErrorCode::WrongState,
                            ..
                        }
                    ));
                }
                assert!(report.frames.len() <= MAX_STATISTICS_FRAMES as usize);
                break;
            }
            other => return Err(format!("Unexpected cancellation reply {other:?}").into()),
        }
    }
    Ok(())
}

#[test]
fn cancellation_and_sequence_resets_preserve_only_observed_counts() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("repeat.ivf");
    let source = fs::read(fixture(TEN))?;
    let mut data = source[..32].to_vec();
    data[24..28].copy_from_slice(&128_u32.to_le_bytes());
    for _ in 0..64 {
        data.extend_from_slice(&source[32..]);
    }
    fs::write(&path, data)?;
    let mut engine = Inspect::spawn()?;
    let mut q = open(&mut engine, &path)?;
    cancel_range(&mut engine, &q)?;
    q.key.policy.cost_pages = 0;
    for first in [0, 32, 64, 96] {
        q.key.policy.first = first;
        let result = read(&mut engine, &q)?;
        assert_eq!(result.frames.len(), 32);
        assert_eq!(result.frames[0].ordinal, first);
        assert_eq!(
            result.frames[2].frame.sequence_offset - result.frames[0].frame.sequence_offset,
            266
        );
        assert_eq!(result.shared.inter, 16);
        assert_eq!(result.chroma.intra, 48);
        assert_eq!(result.bytes.timeline.file, 32 + 64 * 266);
    }
    #[cfg(unix)]
    {
        fs::write(&path, &source)?;
        assert!(matches!(
            engine.ask(command(&q))?,
            Event::AnalysisFailed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        ));
        assert!(matches!(
            engine.ask(command(&q))?,
            Event::AnalysisFailed {
                code: AnalysisFailure::UnknownDocument,
                ..
            }
        ));
    }
    Ok(())
}

#[test]
fn separate_layers_and_unavailable_bridge_keep_their_own_scope() -> TestResult {
    let mut engine = Inspect::spawn()?;
    let mut q = open(&mut engine, &fixture("syn-xlayer3-7-global-lcr-10bit.obu"))?;
    q.key.policy.cost_pages = 0;
    let stats = read(&mut engine, &q)?;
    let bytes = stats.bytes;
    assert_eq!(
        (bytes.wrapper, bytes.prefixes, bytes.headers, bytes.payloads),
        (0, 19, 23, 8111)
    );
    assert_eq!(stats.frames.len(), 6);
    for pair in stats.frames.as_chunks::<2>().0 {
        assert_eq!(
            (pair[0].frame.sequence_offset, pair[0].frame.layers.extended),
            (14, 3)
        );
        assert_eq!(
            (pair[1].frame.sequence_offset, pair[1].frame.layers.extended),
            (2473, 7)
        );
    }
    assert_eq!((stats.frames[0].blocks, stats.frames[1].blocks), (157, 231));
    let mut engine = Inspect::spawn()?;
    let q = open(&mut engine, &fixture("syn-bridge-celu-64x64.ivf"))?;
    let stats = read(&mut engine, &q)?;
    assert_eq!((stats.coded, stats.outputs), (3, 2));
    assert_eq!(stats.frames[1].coverage, BlockCoverage::Unavailable);
    assert_eq!(stats.coverage(), StatisticsCoverage::Partial);
    assert_eq!(stats.cost_coverage(), StatisticsCoverage::Partial);
    Ok(())
}

#[test]
fn worker_exit_invalidates_the_scan() -> TestResult {
    let mut engine = Inspect::spawn()?;
    let q = open(&mut engine, &fixture("syn-xlayer3-7-global-lcr-10bit.obu"))?;
    engine.send(vec![command(&q)])?;
    assert!(matches!(
        engine.next()?.body,
        Event::StatisticsProgress { .. }
    ));
    engine.child.kill()?;
    engine.child.wait()?;
    let mut restarted = Inspect::spawn()?;
    assert!(matches!(
        restarted.ask(command(&q))?,
        Event::AnalysisFailed {
            code: AnalysisFailure::UnknownDocument,
            ..
        }
    ));
    Ok(())
}

#[test]
fn truncated_input_cannot_supply_a_complete_denominator() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("truncated.ivf");
    let source = fs::read(fixture(TEN))?;
    fs::write(&path, &source[..source.len() - 1])?;
    let mut engine = Inspect::spawn()?;
    let mut query = open(&mut engine, &fixture(TEN))?;
    let broken = engine.open(2, &path)?;
    assert_ne!(
        broken.outcome,
        studio_domain::analysis::ScanOutcome::Complete
    );
    query.path = WirePath::from_path(&path);
    query.key.document = 2;
    query.key.scan = engine.next_id;
    if let Some(digest) = broken.digest {
        query.key.digest = *digest;
    }
    let scan = engine.ask(Command::AnalysisIdentityScan {
        document: 2,
        selection: query.key.selection,
        grain: query.key.grain,
    })?;
    if let Event::AnalysisIdentityScanned { summary, .. } = scan {
        assert!(summary.completion != IdentityCompletion::Complete || !summary.matches_structure);
    } else {
        assert!(matches!(scan, Event::AnalysisFailed { .. }));
    }
    assert!(matches!(
        engine.ask(command(&query))?,
        Event::AnalysisFailed { .. }
    ));
    Ok(())
}

#[test]
fn foreground_reads_and_close_can_interrupt_a_cost_job() -> TestResult {
    let mut engine = Inspect::spawn()?;
    let q = open(&mut engine, &fixture("syn-xlayer3-7-global-lcr-10bit.obu"))?;
    let ids = engine.send(vec![
        command(&q),
        Command::AnalysisBytes {
            document: 1,
            offset: 0,
            len: 1,
        },
        Command::AnalysisClose { document: 1 },
    ])?;
    let mut read = false;
    let mut closed = false;
    let mut settled = false;
    while !closed || !settled {
        let reply = engine.next()?;
        match reply.body {
            Event::StatisticsProgress { .. } => assert_eq!(reply.request_id, ids[0]),
            Event::AnalysisBytes { bytes, .. } => {
                assert_eq!(reply.request_id, ids[1]);
                assert_eq!(bytes.len(), 1);
                read = true;
            }
            Event::AnalysisClosed { document: 1 } => {
                assert!(read);
                closed = true;
            }
            Event::AnalysisFailed {
                code: AnalysisFailure::UnknownDocument,
                ..
            } => {
                assert_eq!(reply.request_id, ids[0]);
                assert!(closed);
                settled = true;
            }
            Event::StatisticsReady { report } => {
                // The worker can finish before the reader routes the close.
                assert!(!closed);
                assert_eq!(report.key, q.key);
                settled = true;
            }
            other => return Err(format!("Unexpected reply during close {other:?}").into()),
        }
    }
    Ok(())
}

#[path = "statistics/query.rs"]
mod query;
