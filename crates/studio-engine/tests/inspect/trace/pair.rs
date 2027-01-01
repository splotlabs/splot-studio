// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c14-trace-pair. Only CRF differs between the two runs.

use std::error::Error;
use std::path::Path;
use studio_domain::blocks::{BlockRect, BlockTree};
use studio_domain::options::OptionValue;
use studio_domain::settings::{Crf, SpeedPreset};
use studio_domain::trace::pair::{
    Correspondence, MatchPage, PairId, PairQuery, PairRequest, Read, Side,
};
use studio_domain::trace::query::{TracePage, TraceQuery};
use studio_domain::trace::record::{
    TraceCommittedData, TraceEvent, TraceIntraMode, TracePrediction,
};
use studio_domain::trace::{MAX_TRACE_BYTES, MAX_TRACE_EVENTS, TRACE_SCHEMA_VERSION};
use studio_engine::trace::Sidecar;

use super::*;

fn captures(dir: &Path, tag: &'static str) -> Result<PairRequest, Box<dyn Error>> {
    let source = dir.join("clip.y4m");
    Clip::new(64, 64, tag, 1).write(&source)?;
    encode_pair(dir, &source)
}

fn encode_pair(dir: &Path, source: &Path) -> Result<PairRequest, Box<dyn Error>> {
    encode_pair_with(dir, source, |_| {})
}

/// `change` edits the options of side B.
fn encode_pair_with(
    dir: &Path,
    source: &Path,
    change: impl Fn(&mut std::collections::BTreeMap<String, OptionValue>),
) -> Result<PairRequest, Box<dyn Error>> {
    let encode = |crf| -> Result<_, Box<dyn Error>> {
        let output = dir.join(format!("crf-{crf}.ivf"));
        let mut job = spec(source, &output, OutputKind::Ivf);
        job.settings.base.preset = SpeedPreset::new(9)?;
        job.settings.base.crf = Crf::new(crf)?;
        job.settings.values =
            serde_json::from_str(include_str!("../fixtures/c14-trace-still.json"))?;
        if crf == 44 {
            change(&mut job.settings.values);
        }
        job.trace = Some(Box::new(TraceRequest {
            max_events: MAX_TRACE_EVENTS,
            max_bytes: MAX_TRACE_BYTES,
            ..TraceRequest::default()
        }));
        let (_, end) = run_job(job.clone(), |_, _| {});
        let Event::Completed { report } = end else {
            return Err(format!("{end:?}").into());
        };
        let Some(TraceOutcome::Written { summary }) = report.trace else {
            return Err("Missing trace.".into());
        };
        let digest = summary.record_digest.ok_or("Missing sidecar digest.")?;
        let job = TraceAssociation {
            sidecar: summary.sidecar,
            output: job.destination,
            source: job.source,
            fingerprint: job.fingerprint,
            video_stream: job.video_stream,
            settings: job.settings,
            options: options_identity(),
        };
        Ok((digest, job))
    };
    let (left, a) = encode(22)?;
    let (right, b) = encode(44)?;
    Ok(PairRequest {
        id: PairId { a: left, b: right },
        a,
        b,
    })
}

fn attach(inspect: &mut Inspect, request: &PairRequest) -> Result<Event, Box<dyn Error>> {
    inspect.ask(Command::TracePair {
        pair: Box::new(request.clone()),
    })
}

fn query(id: PairId, side: Side, event: u64, first: u64) -> PairQuery {
    PairQuery {
        id,
        side,
        read: Read::Match {
            event,
            first,
            count: 1,
        },
    }
}

fn matches(inspect: &mut Inspect, query: PairQuery) -> Result<Box<MatchPage>, Box<dyn Error>> {
    let event = inspect.ask(Command::TracePairRead { query })?;
    let Event::TraceMatches { page } = event else {
        return Err(format!("{event:?}").into());
    };
    assert_eq!(page.query, query);
    assert_eq!(page.coding.frame.display_index, 0);
    assert!(page.coding.bytes.is_some());
    assert!(
        page.other
            .is_some_and(|c| c.frame.display_index == 0 && c.bytes.is_some())
    );
    Ok(page)
}

fn rect(x: u32, y: u32, width: u32, height: u32) -> BlockRect {
    BlockRect {
        x,
        y,
        width,
        height,
    }
}

fn leaf(job: &TraceAssociation, area: BlockRect) -> Result<u64, Box<dyn Error>> {
    let trace =
        Sidecar::open(&job.sidecar.to_path_buf()?, &|| false).map_err(|e| format!("{e:?}"))?;
    let rows = trace
        .events(0, trace.header().events.try_into()?)
        .map_err(|e| format!("{e:?}"))?;
    rows.iter().position(|event| matches!(event, TraceEvent::Committed(node)
        if node.block.tree == BlockTree::Luma && node.block.coded == area && matches!(node.data,TraceCommittedData::Block(_))))
        .map(|index| index as u64).ok_or_else(|| "Missing luma winner.".into())
}

fn mode(event: TraceEvent) -> Result<TraceIntraMode, Box<dyn Error>> {
    if let TraceEvent::Committed(node) = event
        && let TraceCommittedData::Block(winner) = node.data
        && let TracePrediction::Intra(intra) = winner.prediction
    {
        return Ok(intra.y_mode);
    }
    Err("Missing intra prediction.".into())
}

#[test]
fn c14_trace_pair_finds_the_same_region_at_different_local_indices() -> TestResult {
    use TraceIntraMode::{D67, SmoothVertical, Vertical};
    for (tag, same, changed, expected) in [
        (
            "420",
            rect(0, 32, 32, 32),
            rect(32, 0, 32, 32),
            [Vertical, D67],
        ),
        (
            "420p10",
            rect(24, 8, 8, 8),
            rect(24, 16, 8, 16),
            [Vertical, SmoothVertical],
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let pair = captures(dir.path(), tag)?;
        let mut inspect = Inspect::spawn()?;
        let attached = attach(&mut inspect, &pair)?;
        let Event::TracePaired { summary } = attached else {
            return Err(format!("{attached:?}").into());
        };
        assert_eq!(summary.id, pair.id);
        assert_eq!(summary.picture, rect(0, 0, 64, 64));
        assert_ne!(summary.outputs[0], summary.outputs[1]);
        let browse = PairQuery {
            id: pair.id,
            side: Side::B,
            read: Read::Browse {
                query: TraceQuery::Codings { first: 0, count: 1 },
            },
        };
        assert!(
            matches!(inspect.ask(Command::TracePairRead {query:browse})?, Event::TracePage {page}
            if matches!(*page,TracePage::Codings {total:1,..}))
        );
        let history = PairQuery {
            read: Read::History {
                display_index: 0,
                first: 0,
                count: 1,
            },
            ..browse
        };
        let Event::TracePage { page } = inspect.ask(Command::TracePairRead { query: history })?
        else {
            return Err("Missing history.".into());
        };
        assert!(matches!(*page,TracePage::Codings {total:1,ref rows,..}
            if rows.len()==1 && rows[0].first_event==0 && rows[0].bytes.is_some()));
        for area in [same, changed] {
            let from = leaf(&pair.a, area)?;
            let to = leaf(&pair.b, area)?;
            assert_ne!(from, to);
            let page = matches(&mut inspect, query(pair.id, Side::A, from, 0))?;
            assert_eq!(page.correspondence, Correspondence::Matched);
            assert_eq!(page.total, 1);
            let hit = page.matches[0];
            assert_eq!(hit.row.index, to);
            assert_eq!(hit.overlap, Some(area));
            assert_eq!(hit.difference.choice_changed, Some(area != same));
            if area == same {
                assert_eq!(page.selected.event, hit.row.event);
            } else {
                assert_eq!([mode(page.selected.event)?, mode(hit.row.event)?], expected);
            }
        }
        if tag == "420p10" {
            let parent = leaf(&pair.b, rect(56, 0, 8, 16))?;
            for (first, y) in [(0, 0), (1, 8)] {
                let area = rect(56, y, 8, 8);
                let child = leaf(&pair.a, area)?;
                let page = matches(&mut inspect, query(pair.id, Side::B, parent, first))?;
                assert_eq!((page.total, page.matches.len()), (2, 1));
                assert_eq!(page.matches[0].row.index, child);
                assert_eq!(
                    page.matches[0].leaves,
                    [Some(page.selected), Some(page.matches[0].row)]
                );
                assert_eq!(page.matches[0].overlap, Some(area));
                let reverse = matches(&mut inspect, query(pair.id, Side::A, child, 0))?;
                assert_eq!(reverse.matches[0].row.index, parent);
            }
        }
    }
    Ok(())
}

#[test]
fn a_failed_check_clears_the_pair_and_invalid_queries_return_no_data() -> TestResult {
    let dir = tempfile::tempdir()?;
    let pair = captures(dir.path(), "420")?;
    let mut inspect = Inspect::spawn()?;
    let read = |id| Command::TracePairRead {
        query: query(id, Side::A, 0, 0),
    };
    assert!(matches!(
        attach(&mut inspect, &pair)?,
        Event::TracePaired { .. }
    ));
    let mut wrong = pair.clone();
    wrong.id.a = pair.id.b;
    assert!(matches!(
        inspect.ask(read(wrong.id))?,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));
    for (event, count) in [(0, 0), (0, 9), (u64::MAX, 1)] {
        let q = PairQuery {
            read: Read::Match {
                event,
                first: 0,
                count,
            },
            ..query(pair.id, Side::A, 0, 0)
        };
        assert!(matches!(
            inspect.ask(Command::TracePairRead { query: q })?,
            Event::Error {
                code: ErrorCode::Malformed,
                ..
            }
        ));
    }
    assert!(matches!(
        attach(&mut inspect, &wrong)?,
        Event::TraceRefused {
            refusal: TraceRefusal::Corrupt { .. }
        }
    ));
    assert!(matches!(
        inspect.ask(read(pair.id))?,
        Event::Error {
            code: ErrorCode::WrongState,
            ..
        }
    ));
    wrong = pair.clone();
    wrong.a.output = pair.b.output.clone();
    assert_eq!(
        attach(&mut inspect, &wrong)?,
        Event::TraceRefused {
            refusal: TraceRefusal::WrongOutput
        }
    );
    wrong = pair.clone();
    wrong.b.settings = pair.a.settings.clone();
    assert_eq!(
        attach(&mut inspect, &wrong)?,
        Event::TraceRefused {
            refusal: TraceRefusal::WrongConfiguration
        }
    );
    Ok(())
}

/// A block of a resized frame has no position in the source picture.
#[test]
fn a_resize_schedule_is_not_paired() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("clip.y4m");
    Clip::new(64, 64, "420", 2).write(&source)?;
    let pair = encode_pair_with(dir.path(), &source, |values| {
        values.insert(
            "resize_schedule".into(),
            OptionValue::List([8, 16].map(OptionValue::Integer).into()),
        );
    })?;
    assert_eq!(
        attach(&mut Inspect::spawn()?, &pair)?,
        Event::TraceRefused {
            refusal: TraceRefusal::WrongConfiguration
        }
    );
    Ok(())
}

#[test]
fn the_pair_requires_current_evidence_even_when_file_metadata_matches() -> TestResult {
    let dir = tempfile::tempdir()?;
    let pair = captures(dir.path(), "420")?;
    let mut inspect = Inspect::spawn()?;
    let source = pair.a.source.to_path_buf()?;
    let original = fs::read(&source)?;
    let timestamp = source.metadata()?.modified()?;
    let mut changed = original.clone();
    *changed.last_mut().ok_or("Missing samples.")? ^= 1;
    let replace = |bytes: &[u8]| -> TestResult {
        fs::write(&source, bytes)?;
        fs::OpenOptions::new()
            .write(true)
            .open(&source)?
            .set_modified(timestamp)?;
        assert_eq!(
            studio_domain::job::SourceFingerprint::of(&source.metadata()?),
            pair.a.fingerprint
        );
        Ok(())
    };
    replace(&changed)?;
    assert_eq!(
        attach(&mut inspect, &pair)?,
        Event::TraceRefused {
            refusal: TraceRefusal::WrongSource
        }
    );
    replace(&original)?;
    let sidecar = pair.b.sidecar.to_path_buf()?;
    fs::write(&sidecar, &fs::read(&sidecar)?[..96])?;
    assert!(matches!(
        attach(&mut inspect, &pair)?,
        Event::TraceRefused {
            refusal: TraceRefusal::Corrupt { .. }
        }
    ));
    fs::remove_file(sidecar)?;
    assert!(matches!(
        attach(&mut inspect, &pair)?,
        Event::TraceRefused {
            refusal: TraceRefusal::Unreadable { .. }
        }
    ));
    Ok(())
}

#[test]
fn the_reader_guards_all_three_files_until_the_pair_is_replaced() -> TestResult {
    let dir = tempfile::tempdir()?;
    let pair = captures(dir.path(), "420")?;
    let mut inspect = Inspect::spawn()?;
    for path in [&pair.a.source, &pair.a.output, &pair.b.sidecar] {
        let path = path.to_path_buf()?;
        let original = fs::read(&path)?;
        let timestamp = path.metadata()?.modified()?;
        assert!(matches!(
            attach(&mut inspect, &pair)?,
            Event::TracePaired { .. }
        ));
        let read = || Command::TracePairRead {
            query: query(pair.id, Side::B, 0, 0),
        };
        #[cfg(windows)]
        {
            assert!(fs::write(&path, b"changed").is_err());
            assert!(matches!(inspect.ask(read())?, Event::TraceMatches { .. }));
            assert!(matches!(
                inspect.ask(Command::TraceAssociate {
                    job: Box::new(pair.a.clone())
                })?,
                Event::TraceAssociated { .. }
            ));
        }
        #[cfg(not(windows))]
        {
            fs::write(&path, b"changed")?;
            assert!(matches!(inspect.ask(read())?, Event::TraceRefused { .. }));
        }
        assert!(matches!(
            inspect.ask(read())?,
            Event::Error {
                code: ErrorCode::WrongState,
                ..
            }
        ));
        fs::write(&path, original)?;
        fs::OpenOptions::new()
            .write(true)
            .open(path)?
            .set_modified(timestamp)?;
    }
    Ok(())
}

#[test]
fn a_search_node_that_only_one_run_tried_has_no_counterpart() -> TestResult {
    let dir = tempfile::tempdir()?;
    let pair = captures(dir.path(), "420p10")?;
    let trials = |job: &TraceAssociation| -> Result<Vec<_>, Box<dyn Error>> {
        let trace =
            Sidecar::open(&job.sidecar.to_path_buf()?, &|| false).map_err(|e| format!("{e:?}"))?;
        let events = trace
            .events(0, trace.header().events.try_into()?)
            .map_err(|e| format!("{e:?}"))?;
        Ok(events
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                if let TraceEvent::Mode(m) = e {
                    Some((i as u64, (m.block, m.stage, m.planes)))
                } else {
                    None
                }
            })
            .collect())
    };
    let a = trials(&pair.a)?;
    let b = trials(&pair.b)?;
    let mut inspect = Inspect::spawn()?;
    assert!(matches!(
        attach(&mut inspect, &pair)?,
        Event::TracePaired { .. }
    ));
    for common in [false, true] {
        let (index, key) = a
            .iter()
            .find(|(_, key)| b.iter().any(|(_, other)| key == other) == common)
            .ok_or("Missing test node.")?;
        let page = matches(&mut inspect, query(pair.id, Side::A, *index, 0))?;
        if common {
            assert_eq!(page.correspondence, Correspondence::Matched);
            assert_eq!(
                page.total,
                b.iter().filter(|(_, other)| key == other).count() as u64
            );
            assert!(b.contains(&(page.matches[0].row.index, *key)));
        } else {
            assert_eq!(page.correspondence, Correspondence::Unmatched);
            assert_eq!(page.total, 0);
            assert_eq!(page.matches, []);
        }
    }
    Ok(())
}

#[test]
fn ffmpeg_captures_open_individually_but_do_not_establish_a_common_source() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("clip.mp4");
    super::super::common::make(
        &Clip::new(64, 64, "420", 1),
        dir.path(),
        &["-c:v", "libx264", "-pix_fmt", "yuv420p"],
        &source,
    )?;
    let pair = encode_pair(dir.path(), &source)?;
    let mut inspect = Inspect::spawn()?;
    for job in [&pair.a, &pair.b] {
        assert!(
            matches!(inspect.ask(Command::TraceAssociate{job:Box::new(job.clone())})?,
            Event::TraceAssociated{summary} if summary.schema==TRACE_SCHEMA_VERSION && summary.record_digest.is_some())
        );
    }
    assert!(
        matches!(attach(&mut inspect,&pair)?,Event::TraceRefused{refusal:TraceRefusal::Incompatible{message}} if message.contains("native Y4M"))
    );
    Ok(())
}

#[path = "pair/difference.rs"]
mod difference;
