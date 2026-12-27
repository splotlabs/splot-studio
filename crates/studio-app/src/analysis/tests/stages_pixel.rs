// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Stages panel follows one pixel and asks only for areas that it lacks.

use studio_domain::blocks::{
    BlockCoverage, BlockEvidence, BlockEvidenceKind, BlockFrame, BlockQuery,
};
use studio_domain::identity::DecodeLayers;
use studio_domain::job::ChromaLayout;
use studio_domain::preview::{DocumentPictureInfo, SamplePlane, SampleRect};
use studio_domain::stages::{DecodeStage, StageSamples, StageStatus};

use super::held_pick::{picture, verified};
use super::*;
use crate::analysis::stages::{AREA_SIDE, Change};
use crate::analysis::{BlockOverlayInput, InspectDetail, StageInput};
use crate::preview::ShownPixel;

const fn rect(x: u32, y: u32, width: u32, height: u32) -> SampleRect {
    SampleRect {
        x,
        y,
        width,
        height,
    }
}

/// The main picture, 1024 × 1024 in 4:2:0, with `point` selected. Its luma has
/// four areas and its chroma has one.
fn shown(plane: SamplePlane, point: Option<(u32, u32)>) -> ShownPixel {
    ShownPixel {
        document: 1,
        info: DocumentPictureInfo {
            bit_depth: 8,
            chroma: ChromaLayout::Yuv420,
            coded_width: 1024,
            coded_height: 1024,
            y: rect(0, 0, 1024, 1024),
            u: Some(rect(0, 0, 512, 512)),
            v: Some(rect(0, 0, 512, 512)),
            color: None,
            chroma_position: None,
            film_grain: false,
        },
        plane,
        grain: false,
        point,
    }
}

/// The requests for an area in `effects`.
fn asked(effects: &[Effect]) -> Vec<(u64, BlockQuery)> {
    effects
        .iter()
        .filter_map(|effect| match effect.command {
            Command::AnalysisBlocks { query, .. }
                if matches!(query.kind, BlockEvidenceKind::Stages(_)) =>
            {
                Some((effect.request_id, query))
            }
            _ => None,
        })
        .collect()
}

fn area(query: BlockQuery) -> (SamplePlane, u32, u32) {
    let BlockEvidenceKind::Stages(scope) = query.kind else {
        unreachable!("{query:?}");
    };
    (scope.plane, scope.region.x, scope.region.y)
}

/// The panel on a picture with no selected pixel, and its first request.
fn panel() -> (Analysis, (u64, BlockQuery)) {
    let mut analysis = verified();
    analysis.follow_pixel(&shown(SamplePlane::Y, None));
    let _ = analysis.sync_shown_picture(Some(picture(&analysis, 1, 64)));
    let effects = analysis.input(Input::ChooseInspectDetail(InspectDetail::Stages.as_index()));
    let [first] = asked(&effects)[..] else {
        unreachable!("the panel reads one area: {effects:?}");
    };
    (analysis, first)
}

/// A click in the main picture.
fn follow(analysis: &mut Analysis, shown: &ShownPixel) -> Vec<Effect> {
    analysis.follow_pixel(shown);
    let mut effects = Vec::new();
    analysis.load_shown_detail(&mut effects);
    effects
}

fn choose(analysis: &mut Analysis, x: u32, y: u32) -> Vec<Effect> {
    analysis.input(Input::Stage(StageInput::Pixel(
        x.to_string(),
        y.to_string(),
    )))
}

/// Prediction 10 + residual 5, then CDEF adds 1 in the odd columns. CCSO is
/// off.
fn answer(analysis: &mut Analysis, (id, query): (u64, BlockQuery)) -> Vec<Effect> {
    let BlockEvidenceKind::Stages(scope) = query.kind else {
        unreachable!("{query:?}");
    };
    let side = if scope.plane == SamplePlane::Y {
        1024
    } else {
        512
    };
    let stages = DecodeStage::ALL
        .into_iter()
        .filter(|stage| *stage != DecodeStage::Grain)
        .map(|stage| {
            let used = stage != DecodeStage::Ccso;
            let value = |x: u32| match stage {
                DecodeStage::Prediction => 10,
                DecodeStage::Residual => 5,
                DecodeStage::Reconstruction | DecodeStage::Deblock => 15,
                _ => 15 + i32::from(x % 2 == 1),
            };
            StageSamples {
                stage,
                status: if used {
                    StageStatus::Applied
                } else {
                    StageStatus::Skipped
                },
                bit_depth: 8,
                region: used.then_some(scope.region),
                plane_extent: used.then_some(rect(0, 0, side, side)),
                samples: if used {
                    (0..AREA_SIDE * AREA_SIDE).map(value).collect()
                } else {
                    Vec::new()
                },
            }
        })
        .collect();
    let evidence = BlockEvidence {
        query,
        frame: Some(BlockFrame {
            coded_offset: query.coded_offset,
            sequence_offset: 0,
            layers: DecodeLayers {
                extended: 0,
                embedded: 0,
                temporal: 0,
            },
        }),
        coverage: BlockCoverage::Complete,
        replayed_through: 60,
        records: Vec::new(),
        coefficients: None,
        stages,
        operation: None,
        entropy: None,
    };
    assert!(evidence.matches(query));
    analysis.event(
        id,
        Event::AnalysisBlocksReady {
            document: 1,
            evidence: Box::new(evidence),
        },
    )
}

/// The pixel of the panel, and whether its values are on screen.
fn seen(analysis: &Analysis) -> ((u32, u32), bool) {
    let doc = doc(analysis);
    (
        doc.stages.pixel,
        doc.stage_values().is_some_and(|(_, _, current)| current),
    )
}

#[test]
fn each_step_has_its_value_and_its_change() {
    let (mut analysis, first) = panel();
    // Nothing is selected, so the panel shows the centre of the picture.
    assert_eq!(area(first.1), (SamplePlane::Y, 512, 512));
    assert!(!doc(&analysis).stages.chosen);
    answer(&mut analysis, first);
    let _ = choose(&mut analysis, 513, 520);
    let (steps, selected) = doc(&analysis).stage_steps();
    let rows: Vec<_> = steps
        .iter()
        .map(|step| (step.stage, step.value, step.change))
        .collect();
    assert_eq!(
        rows,
        [
            (DecodeStage::Prediction, Some(10), Change::None),
            (DecodeStage::Residual, Some(5), Change::None),
            (DecodeStage::Reconstruction, Some(15), Change::By(5)),
            (DecodeStage::Deblock, Some(15), Change::By(0)),
            (DecodeStage::Cdef, Some(16), Change::By(1)),
            (DecodeStage::Ccso, None, Change::NotUsed),
            (DecodeStage::Restoration, Some(16), Change::By(0)),
            (DecodeStage::Gdf, Some(16), Change::By(0)),
            (DecodeStage::Reference, Some(16), Change::By(0)),
        ]
    );
    // The last step that changed the pixel, until the user chooses one.
    assert_eq!(selected, DecodeStage::Cdef);
    let _ = choose(&mut analysis, 514, 520);
    assert_eq!(doc(&analysis).stage_steps().1, DecodeStage::Reconstruction);
    let _ = analysis.input(Input::Stage(StageInput::MoveStep(1)));
    assert_eq!(doc(&analysis).stage_steps().1, DecodeStage::Deblock);
    let _ = choose(&mut analysis, 513, 520);
    assert_eq!(doc(&analysis).stage_steps().1, DecodeStage::Deblock);
    let _ = analysis.input(Input::Stage(StageInput::MoveStep(i32::MAX)));
    assert_eq!(doc(&analysis).stage_steps().1, DecodeStage::Reference);
}

#[test]
fn only_a_pixel_outside_the_areas_in_memory_needs_the_decoder() {
    let (mut analysis, first) = panel();
    answer(&mut analysis, first);
    for (x, y) in [(1023, 1023), (512, 512), (747, 640)] {
        assert_eq!(asked(&choose(&mut analysis, x, y)), []);
        assert_eq!(seen(&analysis), ((x, y), true));
    }
    let effects = choose(&mut analysis, 511, 640);
    let [second] = asked(&effects)[..] else {
        unreachable!("{effects:?}");
    };
    assert_eq!(area(second.1), (SamplePlane::Y, 0, 512));
    // The new place shows at once, with the values of the last one.
    assert_eq!(seen(&analysis), ((511, 640), false));
    assert!(doc(&analysis).stage_values().is_some());
    answer(&mut analysis, second);
    assert_eq!(asked(&choose(&mut analysis, 640, 640)), []);
    assert_eq!(seen(&analysis), ((640, 640), true));
}

#[test]
fn the_picture_of_a_step_stays_still_and_keeps_its_size_at_the_edge() {
    let (mut analysis, _) = panel();
    let stages = &mut analysis.documents[0].stages;
    let plane = rect(0, 0, 67, 20);
    for (x, first) in [(0, 0), (31, 0), (32, 32), (63, 32), (64, 35), (66, 35)] {
        assert_eq!(stages.crop(plane, (x, 7), false), rect(first, 0, 32, 20));
    }
    stages.zoom = 2;
    for (x, first) in [(32, 32), (45, 41), (63, 56), (66, 59)] {
        assert_eq!(stages.crop(plane, (x, 7), true), rect(first, 3, 8, 8));
    }
}

#[test]
fn a_series_of_clicks_reads_only_the_last_pixel() {
    let (mut analysis, first) = panel();
    let effects = choose(&mut analysis, 1, 1);
    // The decoder stops the area that the user left.
    assert_eq!(asked(&effects), []);
    let stops = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|e| {
                matches!(e.command, Command::AnalysisCancelBlocks { blocks, .. } if blocks == first.0)
            })
            .count()
    };
    assert_eq!(stops(&effects), 1);
    let effects = choose(&mut analysis, 513, 2);
    assert_eq!((asked(&effects), stops(&effects)), (Vec::new(), 0));
    let effects = answer(&mut analysis, first);
    let [last] = asked(&effects)[..] else {
        unreachable!("{effects:?}");
    };
    assert_eq!(area(last.1), (SamplePlane::Y, 512, 0));
    assert_eq!(seen(&analysis), ((513, 2), false));
    let effects = answer(&mut analysis, last);
    assert_eq!(asked(&effects), []);
    assert_eq!(seen(&analysis), ((513, 2), true));
    // A late second answer changes nothing.
    answer(&mut analysis, first);
    assert_eq!(seen(&analysis), ((513, 2), true));
}

#[test]
fn the_panel_follows_the_pixel_of_the_main_picture() {
    let (mut analysis, first) = panel();
    answer(&mut analysis, first);
    let effects = follow(&mut analysis, &shown(SamplePlane::Y, Some((800, 960))));
    assert_eq!(asked(&effects), []);
    assert_eq!(seen(&analysis), ((800, 960), true));
    // A choice in the panel stays while the main picture has the same pixel.
    let _ = choose(&mut analysis, 640, 656);
    let _ = follow(&mut analysis, &shown(SamplePlane::Y, Some((800, 960))));
    assert_eq!(seen(&analysis).0, (640, 656));
    assert_eq!(analysis.stage_mark(), Some((SamplePlane::Y, (640, 656))));
    analysis.stage_marked();
    let _ = follow(&mut analysis, &shown(SamplePlane::Y, Some((640, 656))));
    assert_eq!(analysis.stage_mark(), None);
    // The plane of the panel stays, and the pixel goes to its samples.
    let _ = analysis.input(Input::Stage(StageInput::Plane(1)));
    assert_eq!(seen(&analysis).0, (320, 328));
    let effects = follow(&mut analysis, &shown(SamplePlane::Y, Some((992, 160))));
    assert_eq!(seen(&analysis).0, (496, 80));
    assert_eq!(asked(&effects).len(), 0, "the plane change already asked");
    // The viewer shows V, so the panel does too.
    let _ = follow(&mut analysis, &shown(SamplePlane::V, Some((128, 160))));
    let stages = &doc(&analysis).stages;
    assert_eq!((stages.plane, stages.pixel), (SamplePlane::V, (64, 80)));
}

#[test]
fn a_position_outside_the_plane_changes_nothing() {
    let (mut analysis, first) = panel();
    answer(&mut analysis, first);
    let _ = choose(&mut analysis, 640, 656);
    for (x, y) in [("1024", "0"), ("0", "1024"), ("-1", "0"), ("", "3")] {
        let effects = analysis.input(Input::Stage(StageInput::Pixel(x.into(), y.into())));
        assert_eq!(asked(&effects), []);
        assert_eq!(
            doc(&analysis).stages.input_error.as_deref(),
            Some("Enter X from 0 to 1023 and Y from 0 to 1023.")
        );
        assert_eq!(seen(&analysis), ((640, 656), true));
    }
}

#[test]
fn a_stop_keeps_the_values_until_the_user_tries_again() {
    let (mut analysis, first) = panel();
    answer(&mut analysis, first);
    let effects = choose(&mut analysis, 1, 1);
    let [second] = asked(&effects)[..] else {
        unreachable!("{effects:?}");
    };
    let _ = analysis.input(Input::Stage(StageInput::Cancel));
    assert!(doc(&analysis).stages.stopping);
    let effects = analysis.event(
        second.0,
        Event::AnalysisFailed {
            document: 1,
            code: AnalysisFailure::Cancelled,
            file: None,
            message: "Cancelled.".into(),
        },
    );
    assert_eq!(asked(&effects), []);
    assert_eq!(
        doc(&analysis).stage_failure(),
        Some("You stopped the decoder.")
    );
    assert!(doc(&analysis).stage_values().is_some());
    let effects = analysis.input(Input::Stage(StageInput::Retry));
    assert_eq!(asked(&effects).len(), 1);
    assert_eq!(doc(&analysis).stage_failure(), None);
}

#[test]
fn an_overlay_keeps_the_panel_open() {
    let (mut analysis, _) = panel();
    let picture = picture(&analysis, 1, 64);
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(1), Some(picture), None, None);
    assert_eq!(analysis.workbench.inspect_detail, InspectDetail::Stages);
}
