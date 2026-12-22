// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c08-query uses the independent per-leaf manifest in fixtures/README.md.

use std::num::{NonZeroU32, NonZeroU64};

use studio_domain::blocks::BlockTree;
use studio_domain::preview::SamplePlane;
use studio_domain::statistics::{BlockFilter, HitPage, Tool};

use super::*;

fn request(job: u64, first: u64, count: u32) -> Command {
    Command::StatisticsPage {
        document: 1,
        job,
        first,
        count,
    }
}

fn page(engine: &mut Inspect, job: u64, first: u64, count: u32) -> Result<HitPage, Box<dyn Error>> {
    let Event::StatisticsPage { page } = engine.ask(request(job, first, count))? else {
        return Err("Missing hit page".into());
    };
    assert_eq!((page.job, page.first), (job, first));
    assert!(page.hits.len() <= count as usize);
    Ok(*page)
}

fn verify_locators(engine: &mut Inspect, result: &HitPage) -> TestResult {
    for hit in &result.hits {
        let Event::AnalysisBlocksReady { evidence, .. } = engine.ask(Command::AnalysisBlocks {
            document: result.key.document,
            query: hit.coding_query(result.key.selection),
        })?
        else {
            return Err("Missing coding evidence".into());
        };
        assert!(hit.resolve(&result.key, &evidence).is_some());
        let mut other = *hit;
        other.frame.layers.extended ^= 1;
        assert!(other.resolve(&result.key, &evidence).is_none());
        if let Some(id) = hit.transform {
            let query = hit
                .transform_query(&result.key)
                .ok_or("Missing transform query")?;
            let Event::AnalysisBlocksReady { evidence, .. } =
                engine.ask(Command::AnalysisBlocks {
                    document: result.key.document,
                    query,
                })?
            else {
                return Err("Missing transform evidence".into());
            };
            assert_eq!(
                hit.resolve_transform(&result.key, &evidence).map(|t| t.id),
                Some(id)
            );
            assert!(other.resolve_transform(&result.key, &evidence).is_none());
        }
    }
    Ok(())
}

#[test]
fn real_costs_match_each_leaf_and_pages_are_stable() -> TestResult {
    for (name, costs, offsets) in [
        (EIGHT, vec![29_210_735, 2_612_365, 5_728_377], [83, 109]),
        (
            TEN,
            vec![
                315_734_093,
                114_091_688,
                98_433_568,
                228_768_749,
                67_856_376,
                74_061_532,
                443_821_527,
                212_786_810,
            ],
            [70, 207],
        ),
    ] {
        let mut engine = Inspect::spawn()?;
        let mut q = open(&mut engine, &fixture(name))?;
        q.key.filter = Some(BlockFilter::default());
        let job = engine.next_id;
        let result = read(&mut engine, &q)?;
        let counts = result.hits.ok_or("Missing denominators")?;
        assert_eq!(counts.examined, costs.len() as u64);
        assert_eq!(counts.matched, counts.examined);
        assert_eq!(counts.unknown, 0);
        let first = page(&mut engine, job, 0, 2)?;
        assert!(first.matches(&result, job, 0, 2));
        assert!(!first.matches(&result, job, 0, 1));
        assert!(!first.matches(&result, job, 0, 0));
        let mut hits = first.hits.clone();
        let rest = page(&mut engine, job, 2, 8)?;
        assert!(rest.matches(&result, job, 2, 8));
        hits.extend_from_slice(&rest.hits);
        assert_eq!(first, page(&mut engine, job, 0, 2)?);
        assert_eq!(first.key, q.key);
        assert_eq!(rest.counts, counts);
        assert_eq!(rest.coverage, StatisticsCoverage::Complete);
        assert_eq!(hits.len(), costs.len());
        assert_eq!(
            hits[0].transform.ok_or("Missing luma transform")?.plane,
            SamplePlane::Y
        );
        let chroma = hits
            .iter()
            .find(|h| h.id.tree == BlockTree::Chroma)
            .ok_or("Missing chroma")?;
        assert_eq!(
            chroma.transform.ok_or("Missing chroma transform")?.plane,
            SamplePlane::U
        );
        for (hit, cost) in hits.iter().zip(costs) {
            assert_eq!(hit.block_microbits, Some(cost));
            assert_eq!(hit.output, Some(hit.ordinal));
            assert_eq!(
                hit.frame.coded_offset,
                offsets[usize::try_from(hit.ordinal)?]
            );
        }
        verify_locators(&mut engine, &first)?;
        verify_locators(&mut engine, &rest)?;
    }
    Ok(())
}

#[test]
fn typed_tool_geometry_and_cost_queries_distinguish_unknown_from_no_hits() -> TestResult {
    for name in [EIGHT, TEN] {
        let mut engine = Inspect::spawn()?;
        let mut q = open(&mut engine, &fixture(name))?;
        let tool = BlockFilter {
            tool: Some(Tool::AdaptiveMvd),
            min_width_luma: NonZeroU32::new(64),
            ..BlockFilter::default()
        };
        q.key.filter = Some(tool);
        q.key.policy.cost_pages = Some(0);
        let job = engine.next_id;
        let stats = read(&mut engine, &q)?;
        let found = page(&mut engine, job, 0, 4)?;
        assert_eq!(found.counts.matched, u64::from(name == TEN));
        assert_eq!(stats.hit_coverage(), StatisticsCoverage::Complete);
        if name == TEN {
            let hit = found.hits[0];
            assert_eq!(
                (hit.ordinal, hit.id.tree, hit.id.coded.y),
                (1, BlockTree::Shared, 0)
            );
            assert_eq!(hit.block_microbits, None);
            verify_locators(&mut engine, &found)?;
        }
        let filter = BlockFilter {
            min_block_microbits: Some(220_000_000),
            min_width_luma: NonZeroU32::new(64),
            ..BlockFilter::default()
        };
        q.key.filter = Some(filter);
        let missing = read(&mut engine, &q)?;
        assert_eq!(missing.hit_coverage(), StatisticsCoverage::Partial);
        assert_eq!(
            missing.hits.ok_or("Missing counts")?.unknown,
            if name == TEN { 5 } else { 3 }
        );
        q.key.policy.cost_pages = None;
        let job = engine.next_id;
        let stats = read(&mut engine, &q)?;
        assert_eq!(stats.hit_coverage(), StatisticsCoverage::Complete);
        let priced = page(&mut engine, job, 0, 4)?;
        assert_eq!(priced.hits.len(), if name == TEN { 2 } else { 0 });
        verify_locators(&mut engine, &priced)?;
        q.key.filter = Some(BlockFilter {
            qindex: Some(if name == TEN { 198 } else { 21 }),
            plane: Some(SamplePlane::U),
            tree: Some(BlockTree::Chroma),
            ..filter
        });
        let result = read(&mut engine, &q)?;
        assert_eq!(
            result.hits.ok_or("Missing counts")?.matched,
            u64::from(name == TEN)
        );
    }
    Ok(())
}

#[test]
fn layer_boundary_all_hits_and_expired_result_ids() -> TestResult {
    let mut engine = Inspect::spawn()?;
    let mut q = open(&mut engine, &fixture("syn-xlayer3-7-global-lcr-10bit.obu"))?;
    q.key.policy.cost_pages = Some(0);
    q.key.filter = Some(BlockFilter::default());
    let job = engine.next_id;
    let report = read(&mut engine, &q)?;
    let counts = report.hits.ok_or("Missing counts")?;
    assert_eq!(
        (counts.examined, counts.matched, counts.unknown),
        (710, 710, 0)
    );
    // More than the 512 locators of the former limit.
    assert_eq!(counts.retained, 710);
    assert_eq!(report.coverage(), StatisticsCoverage::Complete);
    assert_eq!(report.hit_coverage(), StatisticsCoverage::Complete);
    let boundary = page(&mut engine, job, 156, 2)?;
    assert_eq!(boundary.hits[0].frame.layers.extended, 3);
    assert_eq!(boundary.hits[1].frame.layers.extended, 7);
    verify_locators(&mut engine, &boundary)?;
    verify_retained_order(&mut engine, job, counts.retained)?;
    let first = counts.retained;
    for (offset, limit) in [(0, 0), (0, u32::MAX), (first, 1), (u64::MAX, 1)] {
        assert!(matches!(
            engine.ask(request(job, offset, limit))?,
            Event::AnalysisFailed {
                code: AnalysisFailure::InvalidRequest,
                ..
            }
        ));
    }
    assert_eq!(page(&mut engine, job, 156, 2)?, boundary);
    q.key.policy.frames = NonZeroU64::new(1);
    let next = engine.next_id;
    let partial = read(&mut engine, &q)?;
    assert_eq!(partial.hit_coverage(), StatisticsCoverage::Partial);
    assert_eq!(partial.hits.ok_or("Missing counts")?.examined, 157);
    assert!(matches!(
        engine.ask(request(job, 0, 1))?,
        Event::AnalysisFailed {
            code: AnalysisFailure::InvalidRequest,
            ..
        }
    ));
    engine.ask(Command::AnalysisIdentityScan {
        document: 1,
        selection: q.key.selection,
        grain: q.key.grain,
    })?;
    assert!(matches!(
        engine.ask(request(next, 0, 1))?,
        Event::AnalysisFailed {
            code: AnalysisFailure::InvalidRequest,
            ..
        }
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn replacing_a_source_invalidates_paged_hits() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("query.ivf");
    fs::copy(fixture(EIGHT), &path)?;
    let mut engine = Inspect::spawn()?;
    let mut q = open(&mut engine, &path)?;
    q.key.filter = Some(BlockFilter::default());
    let job = engine.next_id;
    read(&mut engine, &q)?;
    fs::write(&path, fs::read(fixture(TEN))?)?;
    assert!(matches!(
        engine.ask(request(job, 0, 1))?,
        Event::AnalysisFailed {
            code: AnalysisFailure::SourceChanged,
            ..
        }
    ));
    Ok(())
}

fn verify_retained_order(engine: &mut Inspect, job: u64, retained: u64) -> TestResult {
    let mut hits = Vec::new();
    let mut unique = std::collections::BTreeSet::new();
    for size in [studio_domain::analysis::MAX_PAGE_ELEMENTS, 37] {
        let mut first = 0;
        while first < retained {
            let next = page(engine, job, first, size)?;
            assert_ne!(next.hits.len(), 0);
            for hit in next.hits {
                if size == 37 {
                    assert_eq!(hits[usize::try_from(first)?], hit);
                } else {
                    let r = hit.id.coded;
                    assert!(unique.insert((
                        hit.ordinal,
                        hit.id.tile,
                        hit.id.tree as u8,
                        r.x,
                        r.y,
                        r.width,
                        r.height
                    )));
                    let expected = match first {
                        0..=156 => (0, 40),
                        157..=387 => (1, 2505),
                        388..=448 => (2, 5491),
                        449..=525 => (3, 6226),
                        526..=605 => (4, 7123),
                        _ => (5, 7799),
                    };
                    assert_eq!((hit.ordinal, hit.frame.coded_offset), expected);
                    hits.push(hit);
                }
                first += 1;
            }
        }
        assert_eq!(first, retained);
    }
    for (at, x) in [(255, 16), (256, 24)] {
        let id = hits[at].id;
        assert_eq!(
            (id.tree, id.coded.x, id.coded.y),
            (BlockTree::Chroma, x, 24)
        );
    }
    Ok(())
}
