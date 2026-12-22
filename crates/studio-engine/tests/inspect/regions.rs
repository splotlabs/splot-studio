// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c07-block-diff. See the expected overlaps in inspect/fixtures/README.md.

use super::{Inspect, TestResult, compare, headers};
use std::error::Error;
use std::path::Path;
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockPrediction, BlockRect, BlockReference, BlockTree,
};
use studio_domain::compare::headers::{HeaderReport, HeaderRole};
use studio_domain::compare::regions::{
    CellDifference, CoefficientComparison, Correspondence, Facts, RegionError, RegionKind,
    RegionReport, RegionRequest, Relation,
};
use studio_domain::compare::{AlignmentBasis, ComparisonSession, Position};
use studio_domain::preview::SamplePlane;
use studio_domain::protocol::{Command, Envelope, Event};

const SPLIT: &str = "syn-hrect-intra-64x64-q120.ivf";
const SDP: &str = "syn-lossless-sdp-nondc-chroma-v-intra-64x64-10bit.ivf";
const TILE: &str = "syn-2tile-zone1-edge-128x64-q192.ivf";
const PAD: &str = "../../preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf";
const CHROMA: &str = "../../preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf";
const COMPOUND: &str = "syn-2frame-sameref-compound-64x32-10bit-q150.ivf";

fn rect(x: u32, y: u32, width: u32, height: u32) -> BlockRect {
    BlockRect {
        x,
        y,
        width,
        height,
    }
}

struct Pair {
    engine: Inspect,
    session: ComparisonSession,
    report: HeaderReport,
    position: Position,
}

impl Pair {
    fn open(a: &str, b: &str, output: u64, offset: i64) -> Result<Self, Box<dyn Error>> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inspect/fixtures");
        let mut engine = Inspect::spawn()?;
        let mut q = headers::query(&mut engine, &path.join(a), &path.join(b))?;
        q.setup.basis = AlignmentBasis::AssumedOffset { offset };
        q.output = output;
        q.role = HeaderRole::Coded;
        let report = headers::compare(&mut engine, &q)?;
        let session = compare::session(&mut engine, q.setup)?;
        let position = Position {
            a: Some(output),
            b: output.checked_add_signed(offset),
        };
        Ok(Self {
            engine,
            session,
            report,
            position,
        })
    }

    fn request(
        &self,
        region: BlockRect,
        plane: SamplePlane,
        kind: RegionKind,
    ) -> Result<RegionRequest, RegionError> {
        RegionRequest::new(
            &self.session,
            &self.report,
            self.position,
            region,
            plane,
            kind,
        )
    }

    fn read(&mut self, commands: [Command; 2]) -> Result<Replies, Box<dyn Error>> {
        let ids = self
            .engine
            .send(Vec::from(commands))?
            .try_into()
            .map_err(|_| "Expected two requests.")?;
        Ok((ids, [self.engine.next()?, self.engine.next()?]))
    }
}

type Replies = ([u64; 2], [Envelope<Event>; 2]);

impl Pair {
    fn map(
        &mut self,
        area: BlockRect,
        plane: SamplePlane,
        kind: RegionKind,
    ) -> Result<RegionReport, Box<dyn Error>> {
        let request = self.request(area, plane, kind)?;
        let (ids, events) = self.read(request.commands())?;
        Ok(request.compare(&self.report.sources, ids, events, || false)?)
    }
}

fn evidence(reply: &mut Envelope<Event>) -> Result<&mut BlockEvidence, Box<dyn Error>> {
    match &mut reply.body {
        Event::AnalysisBlocksReady { evidence, .. } => Ok(evidence),
        _ => Err("Expected block evidence.".into()),
    }
}

#[test]
fn split_and_separate_trees_have_exact_overlaps_in_both_directions() -> TestResult {
    const WHOLE: &str = "syn-output-ci-2frame-64x64.ivf";
    let area = rect(0, 0, 64, 64);
    for (a, b, whole, planes) in [
        (WHOLE, SPLIT, 0, [SamplePlane::Y, SamplePlane::U]),
        (SPLIT, WHOLE, 1, [SamplePlane::Y, SamplePlane::V]),
        (SDP, SPLIT, 0, [SamplePlane::Y, SamplePlane::V]),
    ] {
        let mut pair = Pair::open(a, b, 0, 0)?;
        for plane in planes {
            let map = pair.map(area, plane, RegionKind::Blocks)?;
            let captures = map.captures();
            let mut rows = Vec::new();
            for region in map.regions() {
                if let Correspondence::Paired {
                    geometry,
                    owner,
                    facts:
                        Facts::Coding {
                            qindex, segment, ..
                        },
                } = region.correspondence
                {
                    assert_eq!(
                        (geometry, owner, qindex, segment),
                        (
                            Relation::Changed,
                            Relation::Changed,
                            Relation::Changed,
                            Relation::Same
                        )
                    );
                    let ids = [region.a.ok_or("Missing A")?, region.b.ok_or("Missing B")?];
                    let one = &captures[whole].records[ids[whole]];
                    let other = &captures[1 - whole].records[ids[1 - whole]];
                    assert_eq!(
                        one.id.tree,
                        if plane == SamplePlane::Y {
                            BlockTree::Luma
                        } else {
                            BlockTree::Chroma
                        }
                    );
                    assert_eq!(other.id.tree, BlockTree::Shared);
                    assert_eq!(one.id.coded, area);
                    assert_eq!(region.rect, other.id.coded);
                    rows.push(region.rect);
                }
            }
            assert_eq!(rows, [rect(0, 0, 64, 32), rect(0, 32, 64, 32)]);
            assert!(map.regions().iter().any(|r| r.correspondence
                == if whole == 0 {
                    Correspondence::OnlyB
                } else {
                    Correspondence::OnlyA
                }));
            if a != SDP {
                let transforms = pair.map(area, plane, RegionKind::Transforms)?;
                assert_eq!(
                    transforms
                        .regions()
                        .iter()
                        .map(|r| r.rect)
                        .collect::<Vec<_>>(),
                    rows
                );
                for (i, r) in transforms.regions().iter().enumerate() {
                    assert!(matches!(
                        r.correspondence,
                        Correspondence::Paired {
                            geometry: Relation::Changed,
                            facts: Facts::Transform,
                            ..
                        }
                    ));
                    assert!(matches!(
                        transforms.coefficients(i),
                        Err(RegionError::Transform)
                    ));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn mode_shift_and_clipped_edge_keep_native_geometry() -> TestResult {
    let mut pair = Pair::open("c03-ui-metrics-a.ivf", "c03-ui-metrics-b.ivf", 1, 0)?;
    let map = pair.map(rect(0, 0, 64, 64), SamplePlane::Y, RegionKind::Blocks)?;
    assert!(matches!(
        map.regions()[0].correspondence,
        Correspondence::Paired {
            geometry: Relation::Same,
            facts: Facts::Coding {
                mode: Relation::Changed,
                qindex: Relation::Same,
                ..
            },
            ..
        }
    ));
    let mut edge = Pair::open(PAD, PAD, 0, 0)?;
    let visible = rect(32, 64, 16, 3);
    let map = edge.map(visible, SamplePlane::Y, RegionKind::Blocks)?;
    let first = &map.regions()[0];
    assert_eq!(first.rect, visible);
    let block = &map.captures()[0].records[first.a.ok_or("Missing A")?];
    assert_eq!(block.id.coded, rect(32, 64, 16, 8));
    assert_eq!(block.visible, Some(visible));
    assert!(matches!(block.data, BlockData::Coding { qindex: 168, .. }));
    Ok(())
}

#[test]
fn reference_facts_and_ambiguous_intersections_are_distinct() -> TestResult {
    let mut pair = Pair::open(COMPOUND, COMPOUND, 1, 0)?;
    let req = pair.request(rect(0, 0, 64, 16), SamplePlane::Y, RegionKind::Blocks)?;
    let (ids, mut events) = pair.read(req.commands())?;
    let b = evidence(&mut events[1])?;
    let index = b
        .records
        .iter()
        .position(|r| matches!(r.data, BlockData::Coding { .. }))
        .ok_or("Missing block")?;
    let BlockData::Coding {
        prediction: Some(BlockPrediction::Inter { references, .. }),
        ..
    } = &mut b.records[index].data
    else {
        return Err("Missing inter prediction".into());
    };
    let Some(BlockReference::Frame { slot, .. }) = &mut references[1] else {
        return Err("Missing reference".into());
    };
    assert_eq!(*slot, 0);
    // Alter one reported observation in isolation. No bitstream is rewritten.
    *slot = 1;
    let map = req.compare(&pair.report.sources, ids, events.clone(), || false)?;
    assert!(matches!(
        map.regions()[0].correspondence,
        Correspondence::Paired {
            geometry: Relation::Same,
            facts: Facts::Coding {
                mode: Relation::Same,
                references: Relation::Changed,
                ..
            },
            ..
        }
    ));
    let b = evidence(&mut events[1])?;
    b.records.push(b.records[index].clone());
    let ambiguous = req.compare(&pair.report.sources, ids, events, || false)?;
    assert_eq!(
        ambiguous.regions()[0].correspondence,
        Correspondence::Ambiguous
    );
    Ok(())
}

#[test]
fn lazy_cells_require_the_same_scan_scale_and_basis() -> TestResult {
    for (path, output, plane, x, size, dc) in [
        (TILE, 0, SamplePlane::Y, 64, (32, 32), (-1, -312)),
        (CHROMA, 1, SamplePlane::U, 128, (4, 16), (-18, -27072)),
    ] {
        let mut pair = Pair::open(path, path, output, 0)?;
        let map = pair.map(rect(x, 0, 1, 1), plane, RegionKind::Transforms)?;
        assert!(map.captures().iter().all(|c| c.coefficients.is_none()));
        let request = map.coefficients(0)?;
        let (ids, mut events) = pair.read(request.commands())?;
        let compare = |events| request.compare(&pair.report.sources, ids, events, || false);
        assert_eq!(
            compare(events.clone())?,
            CoefficientComparison::Compared {
                width: size.0,
                height: size.1,
                differences: vec![]
            }
        );
        for change in 0..3 {
            let mut altered = events.clone();
            let right = evidence(&mut altered[1])?;
            let levels = right.coefficients.as_mut().ok_or("Missing cells")?;
            match change {
                0 => levels.scan.as_mut().ok_or("Missing scan")?.swap(0, 1),
                1 => {
                    levels
                        .quantization
                        .as_mut()
                        .ok_or("Missing scale")?
                        .denominator += 1;
                }
                _ => levels.forward_scan = !levels.forward_scan,
            }
            assert_eq!(compare(altered)?, CoefficientComparison::Incompatible);
        }
        let mut partial = events.clone();
        let right = evidence(&mut partial[1])?;
        right.coefficients = None;
        right.coverage = BlockCoverage::Truncated;
        assert_eq!(
            compare(partial)?,
            CoefficientComparison::Unknown([BlockCoverage::Complete, BlockCoverage::Truncated])
        );
        let levels = evidence(&mut events[1])?
            .coefficients
            .as_mut()
            .ok_or("Missing cells")?;
        assert_eq!((levels.quantized[0], levels.dequantized[0]), dc);
        levels.quantized[0] = i32::MAX;
        levels.dequantized[0] -= 1;
        assert_eq!(
            compare(events)?,
            CoefficientComparison::Compared {
                width: size.0,
                height: size.1,
                differences: vec![CellDifference {
                    raster: 0,
                    quantized: i64::from(i32::MAX) - i64::from(dc.0),
                    dequantized: -1
                }]
            }
        );
    }
    Ok(())
}

#[test]
fn incomplete_dense_capture_and_stale_or_cancelled_pairs_never_match() -> TestResult {
    const DENSE: &str = "syn-gdf-xtile-lr-512x256-q190.ivf";
    let area = rect(0, 0, 512, 256);
    let mut pair = Pair::open(DENSE, DENSE, 0, 0)?;
    let request = pair.request(area, SamplePlane::Y, RegionKind::Blocks)?;
    let (ids, mut events) = pair.read(request.commands())?;
    let sources = &pair.report.sources;
    let map = request.compare(sources, ids, events.clone(), || false)?;
    // The region has more blocks than the bits of one machine word.
    assert!(
        map.captures()
            .iter()
            .all(|e| e.coverage == BlockCoverage::Complete && e.records.len() > 64)
    );
    assert_ne!(map.regions(), []);
    assert!(map.regions().iter().all(|r| {
        r.a.is_some()
            && r.a == r.b
            && matches!(
                r.correspondence,
                Correspondence::Paired {
                    geometry: Relation::Same,
                    ..
                }
            )
    }));
    let mut truncated = events.clone();
    evidence(&mut truncated[1])?.coverage = BlockCoverage::Truncated;
    let map = request.compare(sources, ids, truncated, || false)?;
    assert_ne!(map.regions(), []);
    assert!(
        map.regions()
            .iter()
            .all(|r| r.correspondence == Correspondence::Unknown)
    );
    let mut stale = sources.clone();
    stale[0].scan += 1;
    assert!(matches!(
        request.compare(&stale, ids, events.clone(), || false),
        Err(RegionError::Stale)
    ));
    assert!(matches!(
        request.compare(sources, ids, events.clone(), || true),
        Err(RegionError::Cancelled)
    ));
    assert!(matches!(
        request.compare(sources, [ids[1], ids[0]], events.clone(), || false),
        Err(RegionError::Stale)
    ));
    evidence(&mut events[0])?
        .frame
        .as_mut()
        .ok_or("Missing frame")?
        .layers
        .extended += 1;
    assert!(matches!(
        request.compare(sources, ids, events, || false),
        Err(RegionError::Stale)
    ));
    pair.report.sources[0].digest.bytes += 1;
    assert!(matches!(
        pair.request(area, SamplePlane::Y, RegionKind::Blocks),
        Err(RegionError::Identity)
    ));
    Ok(())
}

#[test]
fn matching_reconstruction_does_not_hide_a_different_split() -> TestResult {
    use studio_domain::blocks::{BlockEvidenceKind, BlockQuery};
    use studio_domain::preview::SampleRect;
    use studio_domain::stages::{DecodeStage, MAX_STAGE_BYTES, StageScope};
    let mut pair = Pair::open("syn-output-ci-2frame-64x64.ivf", SPLIT, 0, 0)?;
    let plane = SamplePlane::U;
    let map = pair.map(rect(0, 0, 64, 64), plane, RegionKind::Blocks)?;
    for (document, capture) in [1, 2].into_iter().zip(map.captures()) {
        let query = BlockQuery {
            kind: BlockEvidenceKind::Stages(StageScope {
                plane,
                include_grain: false,
                region: SampleRect {
                    x: 0,
                    y: 0,
                    width: 32,
                    height: 32,
                },
            }),
            region: None,
            max_events: 1,
            max_bytes: MAX_STAGE_BYTES,
            ..capture.query
        };
        let Event::AnalysisBlocksReady { evidence, .. } = pair
            .engine
            .ask(Command::AnalysisBlocks { document, query })?
        else {
            return Err("Missing stage evidence.".into());
        };
        let reference = evidence
            .stages
            .iter()
            .find(|s| s.stage == DecodeStage::Reference)
            .ok_or("Missing reference")?;
        assert!(evidence.matches(query));
        assert_eq!(evidence.coverage, BlockCoverage::Complete);
        assert_eq!(reference.bit_depth, 8);
        assert_eq!(reference.samples, [128; 1024]);
    }
    assert_eq!(
        map.regions()
            .iter()
            .filter(|region| matches!(
                region.correspondence,
                Correspondence::Paired {
                    geometry: Relation::Changed,
                    facts: Facts::Coding { .. },
                    ..
                }
            ))
            .count(),
        2
    );
    Ok(())
}

#[test]
fn current_failures_retain_the_document_and_reason() -> TestResult {
    use studio_domain::analysis::AnalysisFailure;
    let mut pair = Pair::open(TILE, TILE, 0, 0)?;
    let request = pair.request(rect(64, 0, 1, 1), SamplePlane::Y, RegionKind::Blocks)?;
    let (ids, mut events) = pair.read(request.commands())?;
    for (document, code, expected) in [
        (
            2,
            AnalysisFailure::LimitReached,
            RegionError::Capture(2, AnalysisFailure::LimitReached),
        ),
        (
            2,
            AnalysisFailure::SourceChanged,
            RegionError::Capture(2, AnalysisFailure::SourceChanged),
        ),
        (2, AnalysisFailure::Cancelled, RegionError::Cancelled),
        (1, AnalysisFailure::LimitReached, RegionError::Stale),
    ] {
        events[1].body = Event::AnalysisFailed {
            document,
            code,
            message: String::new(),
            file: None,
        };
        assert_eq!(
            request
                .compare(&pair.report.sources, ids, events.clone(), || false)
                .err(),
            Some(expected)
        );
    }
    Ok(())
}
