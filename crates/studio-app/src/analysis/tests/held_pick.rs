// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A point pick that waits for its capture when the picture of the same
//! output is replaced, as a stage resize does.

use studio_domain::analysis::SourceDigest;
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockFrame, BlockId, BlockQuery, BlockRecord,
    BlockRect, BlockTree,
};
use studio_domain::identity::DecodeLayers;
use studio_domain::job::ChromaLayout;
use studio_domain::preview::{
    ColorBasis, ColorMatrix, DocumentPictureInfo, OutputEvent, PictureHeader, PictureOptions,
    PictureOrigin, PictureView, SamplePlane, SamplePoint, SampleRect,
};

use super::*;
use crate::preview::{BlockPicture, BlockViewport};

const POINT: SamplePoint = SamplePoint {
    plane: SamplePlane::Y,
    x: 17,
    y: 9,
};
const BLOCK: BlockRect = BlockRect {
    x: 16,
    y: 8,
    width: 8,
    height: 8,
};

const ID: BlockId = BlockId {
    tile: 0,
    tree: BlockTree::Shared,
    coded: BLOCK,
};

/// The block beside `ID`.
const OTHER: BlockId = BlockId {
    tile: 0,
    tree: BlockTree::Shared,
    coded: BlockRect {
        x: 24,
        y: 8,
        width: 8,
        height: 8,
    },
};

/// Answers the point capture `request` of output 1 with the block `id`.
fn answer(analysis: &mut Analysis, request: u64, query: BlockQuery, document: u64, id: BlockId) {
    let evidence = BlockEvidence {
        query,
        frame: Some(BlockFrame {
            coded_offset: 9,
            sequence_offset: 0,
            layers: DecodeLayers {
                extended: 0,
                embedded: 0,
                temporal: 0,
            },
        }),
        replayed_through: 18,
        coverage: BlockCoverage::Complete,
        records: vec![BlockRecord {
            id,
            visible: Some(id.coded),
            parent: None,
            data: BlockData::Coding {
                prediction: None,
                segment: 0,
                qindex: 64,
                has_chroma: true,
            },
        }],
        coefficients: None,
        stages: Vec::new(),
        operation: None,
        entropy: None,
    };
    let _ = analysis.event(
        request,
        Event::AnalysisBlocksReady {
            document,
            evidence: Box::new(evidence),
        },
    );
}

/// The picture of output `ordinal` in a stage that paints `width` columns.
pub(super) fn picture(analysis: &Analysis, ordinal: u64, width: u16) -> BlockPicture {
    let rect = |width, height| SampleRect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let header = PictureHeader {
        planar: false,
        generation: 1,
        origin: PictureOrigin::Document,
        output: None,
        options: PictureOptions::default(),
        document_info: Some(Box::new(DocumentPictureInfo {
            bit_depth: 8,
            chroma: ChromaLayout::Yuv420,
            coded_width: 64,
            coded_height: 64,
            y: rect(64, 64),
            u: Some(rect(32, 32)),
            v: Some(rect(32, 32)),
            color: None,
            chroma_position: None,
            film_grain: false,
        })),
        frame: 0,
        time: None,
        frame_count: Some(2),
        width,
        height: 64,
        frame_width: 64,
        frame_height: 64,
        view: PictureView::Native { x: 0, y: 0 },
        basis: ColorBasis {
            matrix: ColorMatrix::Bt709,
            assumed: false,
        },
    };
    BlockPicture {
        document: doc(analysis).id(),
        selection: doc(analysis).layer_decode_selection(),
        output: OutputEvent {
            ordinal,
            unit_offset: 0,
            unit_len: 9,
            coded_offset: Some(9 * ordinal),
            showing_offset: Some(9 * ordinal),
            sequence_offset: Some(0),
            extended_layer: 0,
            embedded_layer: 0,
            temporal_layer: 0,
            interval: None,
        },
        viewport: BlockViewport::from_header(&header)
            .unwrap_or_else(|| unreachable!("a valid viewport")),
    }
}

/// The point captures that `effects` ask for: the request and its query.
fn point_captures(effects: &[Effect]) -> Vec<(u64, BlockQuery)> {
    effects
        .iter()
        .filter_map(|effect| match &effect.command {
            Command::AnalysisBlocks { query, .. }
                if query.region.is_some_and(|region| {
                    (region.x, region.y, region.width, region.height) == (POINT.x, POINT.y, 1, 1)
                }) =>
            {
                Some((effect.request_id, *query))
            }
            _ => None,
        })
        .collect()
}

/// An open document with the digest that a mismatch pick needs.
fn verified() -> Analysis {
    let (mut analysis, _) = opened(6);
    if let Phase::Open(summary) = &mut analysis.documents[0].phase {
        summary.digest = Some(Box::new(SourceDigest {
            sha256: String::new(),
            bytes: summary.fingerprint.len,
        }));
    }
    analysis
}

/// An open document, and the pending capture of a mismatch pick in it.
fn picked() -> (Analysis, BlockPicture) {
    let mut analysis = verified();
    let wide = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(wide), POINT, None);
    assert_eq!(point_captures(&effects).len(), 1);
    (analysis, wide)
}

/// An open document, and the request id of the pending capture of a
/// mismatch pick in it.
pub(super) fn pending_pick() -> (Analysis, u64) {
    let mut analysis = verified();
    let picture = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(picture), POINT, None);
    let [(request, _)] = point_captures(&effects)[..] else {
        unreachable!("the pick sent no capture: {effects:?}");
    };
    (analysis, request)
}

#[test]
fn query_history_keeps_only_the_block_of_the_selected_document() {
    let mut analysis = verified();
    let wide = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(wide), POINT, None);
    let [(request, query)] = point_captures(&effects)[..] else {
        unreachable!("the pick sent no capture: {effects:?}");
    };
    answer(&mut analysis, request, query, wide.document, ID);
    let _ = analysis.sync_overlay(None);
    let selected = analysis.overlay.selected;
    assert!(selected.is_some());
    let effects = analysis.input(Input::Open(vec![PathBuf::from("/media/other.obu")]));
    Engine { rows: stream(6) }.settle(&mut analysis, effects);
    assert_ne!(doc(&analysis).id(), wide.document);
    assert_eq!(analysis.overlay.selected, selected);

    for (at, expected) in [(1, None), (0, selected)] {
        let doc = &mut analysis.documents[at];
        doc.timeline.statistics.jump = Some(Box::new(statistics::Jump {
            origin: doc.current_place(),
            destination: None,
            deferred_output: None,
        }));
        analysis.select(
            at,
            obu(1, 8, 8, 7, 0),
            Position::Row(1),
            true,
            &mut Vec::new(),
        );
        let current = &analysis.documents[at];
        assert_eq!(current.selected_coded_offset(), Some(9));
        assert_eq!(current.history[current.at].block, expected);
        assert_eq!(current.history[current.at].statistics, None);
    }
}

#[test]
fn a_pending_pick_selects_its_block_after_a_stage_resize() {
    let (mut analysis, _) = picked();
    // The preview has no inspectable picture while it reads the new size.
    assert_eq!(point_captures(&analysis.sync_overlay(None)), []);
    let narrow = picture(&analysis, 1, 32);
    let effects = analysis.sync_overlay(Some(narrow));
    let [(request, query)] = point_captures(&effects)[..] else {
        unreachable!("the pick is not sent again: {effects:?}");
    };
    answer(&mut analysis, request, query, narrow.document, ID);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    // The pick is done. A later picture of the output does not send it again.
    let _ = analysis.sync_overlay(None);
    let wide = picture(&analysis, 1, 64);
    assert_eq!(point_captures(&analysis.sync_overlay(Some(wide))), []);
}

#[test]
fn a_pending_pick_goes_with_the_picture_when_only_its_view_changes() {
    let (mut analysis, _) = picked();
    let narrow = picture(&analysis, 1, 32);
    assert_eq!(
        point_captures(&analysis.sync_overlay(Some(narrow))).len(),
        1
    );
}

#[test]
fn a_stop_or_another_output_discards_a_held_pick() {
    let (mut analysis, wide) = picked();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.change_overlay(BlockOverlayInput::Stop, None, None, None);
    assert_eq!(point_captures(&analysis.sync_overlay(Some(wide))), []);

    let (mut analysis, wide) = picked();
    let other = picture(&analysis, 2, 64);
    assert_eq!(point_captures(&analysis.sync_overlay(Some(other))), []);
    assert_eq!(point_captures(&analysis.sync_overlay(Some(wide))), []);

    // The user moved to another output before a picture of it came.
    let (mut analysis, wide) = picked();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.forget_held_pick();
    assert_eq!(point_captures(&analysis.sync_overlay(Some(wide))), []);
    assert_eq!(analysis.selected_block(), None);
}

/// Review of #383: navigation forgets the pick before the preview sync
/// removes the picture. The sync must not hold the pending pick again, or a
/// return to the output replays it.
#[test]
fn navigation_before_the_sync_discards_a_pending_pick() {
    let (mut analysis, wide) = picked();
    let _ = analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    assert_eq!(point_captures(&analysis.sync_overlay(Some(wide))), []);
    assert_eq!(analysis.selected_block(), None);
}

/// Issue #395: the capture answers after the user asked for another output
/// and before the output moved. Leaving the output also removes the block
/// that the pick selected, so a return to the output does not show it.
#[test]
fn leaving_the_output_removes_the_block_of_an_answered_pick() {
    let mut analysis = verified();
    let wide = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(wide), POINT, None);
    let [(request, query)] = point_captures(&effects)[..] else {
        unreachable!("the pick sent no capture: {effects:?}");
    };
    answer(&mut analysis, request, query, wide.document, ID);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    let _ = analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    assert_eq!(analysis.selected_block(), None);
}

/// Review of #396: a block that the user selected by hand on the output of
/// the jump stays when the user leaves the output.
#[test]
fn leaving_the_output_keeps_a_block_selected_by_hand() {
    let mut analysis = verified();
    let wide = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(wide), POINT, None);
    let [(request, query)] = point_captures(&effects)[..] else {
        unreachable!("the pick sent no capture: {effects:?}");
    };
    answer(&mut analysis, request, query, wide.document, ID);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    // The user picks a point of the other block.
    let pick = BlockOverlayInput::Pick {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };
    let effects = analysis.change_overlay(pick, Some(wide), Some((25, 9)), None);
    let [(request, query)] = effects
        .iter()
        .filter_map(|effect| match &effect.command {
            Command::AnalysisBlocks { query, .. } => Some((effect.request_id, *query)),
            _ => None,
        })
        .collect::<Vec<_>>()[..]
    else {
        unreachable!("the hand pick sent no capture: {effects:?}");
    };
    answer(&mut analysis, request, query, wide.document, OTHER);
    assert_eq!(analysis.selected_block(), Some((9, OTHER)));
    let _ = analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    assert_eq!(analysis.selected_block(), Some((9, OTHER)));
}

/// Review of #396: after a map change, the user picks the point of the jump
/// by hand. That selection is not the block of the jump, and it stays when
/// the user leaves the output.
#[test]
fn leaving_the_output_keeps_a_hand_pick_at_the_point_of_the_jump() {
    let mut analysis = verified();
    let wide = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(wide), POINT, None);
    let [(request, query)] = point_captures(&effects)[..] else {
        unreachable!("the pick sent no capture: {effects:?}");
    };
    answer(&mut analysis, request, query, wide.document, ID);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(1), Some(wide), None, None);
    assert_eq!(analysis.selected_block(), None);
    let pick = BlockOverlayInput::Pick {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };
    let effects = analysis.change_overlay(pick, Some(wide), Some((POINT.x, POINT.y)), None);
    let [(request, query)] = point_captures(&effects)[..] else {
        unreachable!("the hand pick sent no capture: {effects:?}");
    };
    answer(&mut analysis, request, query, wide.document, ID);
    let hand = analysis.saved_block("test");
    assert!(hand.is_some());
    let _ = analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    assert_eq!(analysis.saved_block("test"), hand);
}

/// Review of #395: a change from the Tools map and back keeps the mark of the
/// jump.
/// A hand pick of the same block then makes the selection the user's, so
/// leaving the output keeps it.
#[test]
fn leaving_the_output_keeps_a_hand_pick_of_the_jump_block() {
    let mut analysis = verified();
    let wide = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(wide), POINT, None);
    let [(request, query)] = point_captures(&effects)[..] else {
        unreachable!("the pick sent no capture: {effects:?}");
    };
    answer(&mut analysis, request, query, wide.document, ID);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(1), Some(wide), None, None);
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(5), Some(wide), None, None);
    let pick = BlockOverlayInput::Pick {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };
    let effects = analysis.change_overlay(pick, Some(wide), Some((POINT.x, POINT.y)), None);
    if let [(request, query)] = point_captures(&effects)[..] {
        answer(&mut analysis, request, query, wide.document, ID);
    }
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    let _ = analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    assert_eq!(analysis.selected_block(), Some((9, ID)));
}
