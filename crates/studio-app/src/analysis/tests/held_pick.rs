// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A point pick that waits for the records of its frame while the picture of
//! the same output is replaced, as a stage resize does.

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
use crate::analysis::InspectDetail;
use crate::analysis::block_overlay::{Mode, Overlay};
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

/// Answers the capture `request` of the frame of output 1.
fn answer(analysis: &mut Analysis, (request, query): (u64, BlockQuery), document: u64) {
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
        records: [ID, OTHER]
            .map(|id| BlockRecord {
                id,
                visible: Some(id.coded),
                parent: None,
                data: BlockData::Coding {
                    prediction: None,
                    segment: 0,
                    qindex: 64,
                    has_chroma: true,
                },
            })
            .into(),
        coefficients: None,
        stages: Vec::new(),
        operation: None,
        entropy: None,
    };
    let _ = analysis.block_list(request, document, BlockList::new(Box::new(evidence)));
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

/// The frame captures that `effects` ask for: the request and its query.
fn captures(effects: &[Effect]) -> Vec<(u64, BlockQuery)> {
    effects
        .iter()
        .filter_map(|effect| match &effect.command {
            Command::AnalysisBlocks { query, .. } => {
                assert_eq!((query.region, query.detail), (None, None));
                Some((effect.request_id, *query))
            }
            _ => None,
        })
        .collect()
}

/// An open document with the digest that a mismatch pick needs.
pub(super) fn verified() -> Analysis {
    let (mut analysis, _) = opened(6);
    if let Phase::Open(summary) = &mut analysis.documents[0].phase {
        summary.digest = Some(Box::new(SourceDigest {
            sha256: String::new(),
            bytes: summary.fingerprint.len,
        }));
    }
    analysis
}

/// An open document, the picture of a mismatch pick in it, and the one capture
/// that the pick waits for.
fn picked() -> (Analysis, BlockPicture, (u64, BlockQuery)) {
    let mut analysis = verified();
    let wide = picture(&analysis, 1, 64);
    let effects = analysis.select_mismatch_block(Some(wide), POINT, None);
    let [capture] = captures(&effects)[..] else {
        unreachable!("the pick needs one capture: {effects:?}");
    };
    assert_eq!(analysis.selected_block(), None);
    (analysis, wide, capture)
}

/// [`picked`] after the records of the frame came.
pub(super) fn answered() -> (Analysis, BlockPicture) {
    let (mut analysis, wide, capture) = picked();
    answer(&mut analysis, capture, wide.document);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    (analysis, wide)
}

/// An open document, and the request id of the pending capture of a
/// mismatch pick in it.
pub(super) fn pending_pick() -> (Analysis, u64) {
    let (analysis, _, (request, _)) = picked();
    (analysis, request)
}

/// The user picks `point` in `picture`.
fn pick(analysis: &mut Analysis, picture: BlockPicture, point: (u32, u32)) -> Vec<Effect> {
    let input = BlockOverlayInput::Pick {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };
    analysis.change_overlay(input, Some(picture), Some(point), None)
}

#[test]
fn a_hidden_document_drops_its_blocks_over_the_budget_and_reads_them_again() {
    let (mut analysis, wide) = answered();
    let _ = analysis.sync_shown_picture(Some(wide));
    let mut out = analysis.input(Input::ChooseInspectDetail(InspectDetail::Blocks.as_index()));
    analysis.load_shown_detail(&mut out);
    let files = ["b", "c"].map(|name| PathBuf::from(format!("/media/{name}.obu")));
    let effects = analysis.input(Input::Open(files.into()));
    Engine { rows: stream(6) }.settle(&mut analysis, effects);
    let map = analysis.documents[0].blocks.map.clone();
    assert!(map.is_some(), "the budget holds the map of one frame");
    let _ = analysis.input(Input::Show(1));
    analysis.documents[1].blocks.map = map;
    let _ = analysis.input(Input::Show(2));

    // Two records in each map. The document shown last keeps its map.
    let three = 3 * size_of::<studio_domain::blocks::BlockRecord>();
    analysis.trim_results(three, &mut Vec::new());
    let kept = [0, 1].map(|at| analysis.documents[at].blocks.map.is_some());
    assert_eq!(kept, [false, true]);
    // The overlay can have the records too. Without it, they are read again.
    analysis.overlay = Overlay::default();
    let mut out = analysis.input(Input::Show(0));
    analysis.load_shown_detail(&mut out);
    assert_eq!(captures(&out).len(), 1, "{out:?}");
}

#[test]
fn query_history_keeps_only_the_block_of_the_selected_document() {
    let (mut analysis, wide) = answered();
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
fn one_capture_answers_a_pick_across_a_stage_resize() {
    // The preview has no inspectable picture while it reads the new size.
    let (mut analysis, _, capture) = picked();
    assert_eq!(analysis.sync_overlay(None), []);
    let narrow = picture(&analysis, 1, 32);
    assert_eq!(analysis.sync_overlay(Some(narrow)), []);
    answer(&mut analysis, capture, narrow.document);
    assert_eq!(analysis.selected_block(), Some((9, ID)));

    // The records come before the picture of the new size.
    let (mut analysis, _, capture) = picked();
    assert_eq!(analysis.sync_overlay(None), []);
    answer(&mut analysis, capture, narrow.document);
    assert_eq!(analysis.selected_block(), None);
    assert_eq!(analysis.sync_overlay(Some(narrow)), []);
    assert_eq!(analysis.selected_block(), Some((9, ID)));

    // Only the view of the picture changes, as a pan and a zoom do.
    let (mut analysis, _, capture) = picked();
    assert_eq!(analysis.sync_overlay(Some(narrow)), []);
    answer(&mut analysis, capture, narrow.document);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
}

#[test]
fn the_records_of_a_frame_serve_each_view_and_each_map_of_the_structure() {
    let (mut analysis, wide) = answered();
    let narrow = picture(&analysis, 1, 32);
    for picture in [None, Some(narrow), None, Some(wide)] {
        assert_eq!(analysis.sync_overlay(picture), []);
    }
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    for mode in [1, 3, 4, 5] {
        let input = BlockOverlayInput::Mode(mode);
        assert_eq!(analysis.change_overlay(input, Some(wide), None, None), []);
        assert_eq!(analysis.overlay.listing().map(|list| list.len()), Some(2));
    }
    // Transforms and another output are other evidence.
    let effects = analysis.change_overlay(BlockOverlayInput::Mode(2), Some(wide), None, None);
    assert_eq!(captures(&effects).len(), 1);
    let other = picture(&analysis, 2, 64);
    assert_eq!(captures(&analysis.sync_overlay(Some(other))).len(), 1);
}

#[test]
fn a_stopped_or_failed_capture_waits_for_the_user() {
    let failure = |document| Event::AnalysisFailed {
        document,
        code: studio_domain::analysis::AnalysisFailure::Io,
        message: "The read failed.".into(),
        file: None,
    };
    for stop in [true, false] {
        let (mut analysis, wide, capture) = picked();
        if stop {
            let effects = analysis.change_overlay(BlockOverlayInput::Stop, Some(wide), None, None);
            assert!(matches!(
                commands(&effects)[..],
                [Command::AnalysisCancelBlocks { blocks, .. }] if *blocks == capture.0
            ));
        } else {
            let _ = analysis.event(capture.0, failure(wide.document));
        }
        let notice = analysis.overlay.notice.clone().unwrap_or_default();
        assert!(notice.contains(if stop { "stopped" } else { "The read failed." }));
        // A pan does not read again, and it does not hide the reason.
        let narrow = picture(&analysis, 1, 32);
        for picture in [None, Some(narrow), Some(wide)] {
            assert_eq!(analysis.sync_overlay(picture), []);
        }
        assert_eq!(analysis.overlay.notice.as_ref(), Some(&notice));
        assert!(analysis.overlay.map().is_none() && !analysis.overlay.busy());
        // A late answer has no owner.
        answer(&mut analysis, capture, wide.document);
        assert!(analysis.overlay.map().is_none());
        // A pick reads the frame again and gets its block.
        let effects = pick(&mut analysis, wide, (25, 9));
        let [again] = captures(&effects)[..] else {
            unreachable!("the pick needs a capture: {effects:?}");
        };
        answer(&mut analysis, again, wide.document);
        assert_eq!(analysis.selected_block(), Some((9, OTHER)));
    }
}

#[test]
fn a_stop_or_another_output_discards_a_held_pick() {
    let (mut analysis, wide, _) = picked();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.change_overlay(BlockOverlayInput::Stop, None, None, None);
    assert_eq!(analysis.sync_overlay(Some(wide)), []);

    let (mut analysis, wide, _) = picked();
    let other = picture(&analysis, 2, 64);
    assert_eq!(captures(&analysis.sync_overlay(Some(other))).len(), 1);
    let [again] = captures(&analysis.sync_overlay(Some(wide)))[..] else {
        unreachable!("the first frame is read again");
    };
    answer(&mut analysis, again, wide.document);
    assert_eq!(analysis.selected_block(), None);

    // The user moved to another output before a picture of it came.
    let (mut analysis, wide, capture) = picked();
    let _ = analysis.sync_overlay(None);
    analysis.forget_held_pick();
    let _ = analysis.sync_overlay(Some(wide));
    answer(&mut analysis, capture, wide.document);
    assert_eq!(analysis.selected_block(), None);
}

/// Review of #383: navigation forgets the pick before the preview sync
/// removes the picture. A return to the output must not replay it.
#[test]
fn navigation_before_the_sync_discards_a_pending_pick() {
    let (mut analysis, wide, capture) = picked();
    analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    answer(&mut analysis, capture, wide.document);
    assert_eq!(analysis.selected_block(), None);
}

#[test]
fn playback_stops_the_capture_and_a_pause_reads_the_frame() {
    let (mut analysis, wide, capture) = picked();
    let _ = analysis.sync_overlay(None);
    let mut stopped = Vec::new();
    analysis.cancel_overlay(&mut stopped);
    assert!(matches!(
        commands(&stopped)[..],
        [Command::AnalysisCancelBlocks { blocks, .. }] if *blocks == capture.0
    ));
    let [again] = captures(&analysis.sync_overlay(Some(wide)))[..] else {
        unreachable!("the pause reads the frame");
    };
    answer(&mut analysis, again, wide.document);
    assert_eq!(analysis.selected_block(), Some((9, ID)));
}

/// Issue #395: the capture answers after the user asked for another output
/// and before the output moved. Leaving the output also removes the block
/// that the pick selected, so a return to the output does not show it.
#[test]
fn leaving_the_output_removes_the_block_of_an_answered_pick() {
    let (mut analysis, wide) = answered();
    analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    assert_eq!(analysis.selected_block(), None);
}

/// Review of #396: a block that the user selected by hand on the output of
/// the jump stays when the user leaves the output.
#[test]
fn leaving_the_output_keeps_a_block_selected_by_hand() {
    let (mut analysis, wide) = answered();
    // The user picks a point of the other block.
    assert_eq!(pick(&mut analysis, wide, (25, 9)), []);
    assert_eq!(analysis.selected_block(), Some((9, OTHER)));
    analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    assert_eq!(analysis.selected_block(), Some((9, OTHER)));
}

/// Review of #396: after a map change, the user picks the point of the jump
/// by hand. That selection is not the block of the jump, and it stays when
/// the user leaves the output.
#[test]
fn leaving_the_output_keeps_a_hand_pick_at_the_point_of_the_jump() {
    let (mut analysis, wide) = answered();
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(1), Some(wide), None, None);
    assert_eq!(analysis.selected_block(), None);
    let _ = pick(&mut analysis, wide, (POINT.x, POINT.y));
    let hand = analysis.saved_block("test");
    assert!(hand.is_some());
    analysis.forget_held_pick();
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
    let (mut analysis, wide) = answered();
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(1), Some(wide), None, None);
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(5), Some(wide), None, None);
    let _ = pick(&mut analysis, wide, (POINT.x, POINT.y));
    assert_eq!(analysis.selected_block(), Some((9, ID)));
    analysis.forget_held_pick();
    let _ = analysis.sync_overlay(None);
    let _ = analysis.sync_overlay(Some(wide));
    assert_eq!(analysis.selected_block(), Some((9, ID)));
}

#[test]
fn layers_of_the_shown_picture_load_without_a_selection() {
    let mut analysis = verified();
    assert!(doc(&analysis).selected().is_none());
    let picture = picture(&analysis, 2, 64);
    let _ = analysis.sync_shown_picture(Some(picture));
    let located = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|effect| {
                matches!(
                    effect.command,
                    Command::AnalysisLocate {
                        target: LocateTarget::Offset { offset: 18 },
                        ..
                    }
                )
            })
            .count()
    };
    let detail = crate::analysis::InspectDetail::Layers.as_index();
    let mut shown = analysis.input(Input::ChooseInspectDetail(detail));
    analysis.load_shown_detail(&mut shown);
    assert_eq!(located(&shown), 1, "the element of the picture");
    // An element that is not there is not asked for again and again.
    let mut again = Vec::new();
    analysis.load_shown_detail(&mut again);
    assert_eq!(located(&again), 0);
}

#[test]
fn another_document_shows_the_open_inspect_tab() {
    let mut analysis = verified();
    let second = analysis.input(Input::Open(vec![PathBuf::from("/media/other.obu")]));
    Engine { rows: stream(6) }.settle(&mut analysis, second);
    if let Phase::Open(summary) = &mut analysis.documents[1].phase {
        summary.digest = Some(Box::new(SourceDigest {
            sha256: String::new(),
            bytes: summary.fingerprint.len,
        }));
    }
    for (first, detail) in [
        (0, InspectDetail::Blocks),
        (1, InspectDetail::Stages),
        (0, InspectDetail::References),
        (1, InspectDetail::Entropy),
        (0, InspectDetail::Layers),
    ] {
        let _ = analysis.input(Input::Show(first));
        let _ = analysis.input(Input::ChooseInspectDetail(detail.as_index()));
        let _ = analysis.input(Input::Show(1 - first));
        let effects = analysis.sync_shown_picture(Some(picture(&analysis, 1, 64)));
        let shown = doc(&analysis);
        if detail == InspectDetail::Layers {
            assert!(shown.layers.shown);
        } else {
            assert!(!shown.layers.shown);
            assert_eq!(shown.evidence.tab, detail.as_index(), "{detail:?}");
        }
        if detail == InspectDetail::Blocks {
            assert_eq!(captures(&effects).len(), 1, "the tab reads the frame");
        }
    }
}

#[test]
fn the_overlay_stays_off_when_the_user_turns_it_off_in_entropy() {
    let (mut analysis, wide) = answered();
    let detail = InspectDetail::Entropy.as_index();
    let _ = analysis.input(Input::ChooseInspectDetail(detail));
    let _ = analysis.change_overlay(BlockOverlayInput::Mode(0), Some(wide), None, None);
    let mut out = Vec::new();
    analysis.load_shown_detail(&mut out);
    assert_eq!(analysis.overlay.mode, Mode::Off);
    assert_eq!(captures(&out), []);
    // The panel opens with a block again.
    let _ = analysis.input(Input::ChooseInspectDetail(detail));
    analysis.load_shown_detail(&mut out);
    assert_eq!(analysis.overlay.mode, Mode::Partitions);
}

#[test]
fn the_overlay_and_the_blocks_panel_share_the_records_of_a_frame() {
    let (mut analysis, wide) = answered();
    let _ = analysis.sync_shown_picture(Some(wide));
    let mut out = analysis.input(Input::ChooseInspectDetail(InspectDetail::Blocks.as_index()));
    analysis.load_shown_detail(&mut out);
    assert_eq!(captures(&out), [], "the overlay has the records");
    assert!(doc(&analysis).block_map().is_some());

    let _ = analysis.change_overlay(BlockOverlayInput::Mode(0), Some(wide), None, None);
    let _ = analysis.input(Input::ChooseInspectDetail(InspectDetail::Blocks.as_index()));
    let on = analysis.change_overlay(BlockOverlayInput::Mode(1), Some(wide), None, None);
    assert_eq!(captures(&on), [], "the panel has the records");
    assert!(analysis.overlay.map().is_some());
}

#[test]
fn the_next_picture_keeps_the_settings_of_the_stages() {
    let mut analysis = verified();
    let _ = analysis.sync_shown_picture(Some(picture(&analysis, 1, 64)));
    let _ = analysis.input(Input::ChooseInspectDetail(InspectDetail::Stages.as_index()));
    let stages = &mut analysis.documents[0].stages;
    (stages.plane, stages.pixel, stages.compared) = (SamplePlane::U, (8, 16), [2, 5]);
    stages.chosen = true;
    stages.include_grain = true;
    let _ = analysis.sync_shown_picture(Some(picture(&analysis, 2, 64)));
    let stages = &doc(&analysis).stages;
    assert_eq!(
        (stages.plane, stages.pixel, stages.compared),
        (SamplePlane::U, (8, 16), [2, 5])
    );
    assert!(stages.include_grain);
    assert!(doc(&analysis).stage_area().is_none());
    // The timeline and the list go through the same path for a new element.
    let before = doc(&analysis).coded_offset();
    let _ = analysis.input(Input::RowClicked(3));
    assert_ne!(doc(&analysis).coded_offset(), before);
    let stages = &doc(&analysis).stages;
    assert_eq!((stages.plane, stages.compared), (SamplePlane::U, [2, 5]));
}
