// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

#[test]
fn reference_inspection_keeps_coded_identity_without_a_range_page() {
    use studio_domain::timeline::{TimelineSelection, TimelineTarget, TimelineView};

    let (mut analysis, engine) = opened(40);
    let scan = start_timeline(&mut analysis);
    let shown = TimelineSelection {
        coded_ordinal: 7,
        coded_offset: 19,
        output_ordinal: Some(2),
        showing_offset: Some(37),
        time: None,
    };
    resolve_timeline(
        &mut analysis,
        &engine,
        scan,
        TimelineTarget::Output { index: 2 },
        shown,
    );
    let effects = analysis.input(Input::EvidenceView(references::TAB));
    engine.settle(&mut analysis, effects);
    analysis.input(Input::TimelineRange {
        view: TimelineView::Output,
        first: 1,
        limit: 2,
        buckets: 1,
    });
    assert!(doc(&analysis).timeline().page().is_none());
    assert_eq!(doc(&analysis).bytes().cursor, 37);

    let (request, _, query) = inspect_reference(&mut analysis);
    assert_eq!(query.coded_offset, 19);
    let rebuild = analysis.input(Input::TimelineBuild);
    assert!(matches!(
        commands(&rebuild)[..],
        [
            Command::AnalysisCancelReferences { reference, .. },
            Command::AnalysisIdentityScan { .. }
        ] if *reference == request
    ));
    assert!(!doc(&analysis).references.busy());
    assert_eq!(doc(&analysis).coded_offset(), Some(37));
}

#[test]
fn reference_inspection_rejects_cancelled_and_mismatched_answers() {
    let (mut analysis, engine) = opened(5);
    let effects = analysis.input(Input::RowClicked(1));
    engine.settle(&mut analysis, effects);
    let effects = analysis.input(Input::EvidenceView(references::TAB));
    engine.settle(&mut analysis, effects);

    let (request, document, original) = inspect_reference(&mut analysis);
    assert_eq!(original.coded_offset, 10);
    let reply = |query| reference_reply(document, query);
    let stop = analysis.input(Input::StopReferences);
    assert!(stop.iter().any(|effect| matches!(
        effect.command, Command::AnalysisCancelReferences { reference, .. } if reference == request
    )));
    assert_eq!(analysis.event(request, reply(original)), Vec::new());
    assert!(doc(&analysis).references.evidence().is_none());

    let (request, _, _) = inspect_reference(&mut analysis);
    analysis.event(request, reply(original));
    assert!(doc(&analysis).references.evidence().is_none());
    assert!(!doc(&analysis).references.busy());

    let (request, _, current) = inspect_reference(&mut analysis);
    analysis.event(request, reply(current));
    assert!(doc(&analysis).references.evidence().is_some());
    let effects = analysis.input(Input::RowClicked(2));
    engine.settle(&mut analysis, effects);
    assert!(doc(&analysis).references.evidence().is_none());
}

#[test]
fn following_a_reference_keeps_the_verified_index_while_its_page_loads() {
    use studio_domain::timeline::{TimelineSelection, TimelineTarget, TimelineView};

    let (mut analysis, engine) = opened(40);
    let scan = analysis.input(Input::TimelineBuild)[0].request_id;
    let mut finished = timeline_finished();
    if let Event::AnalysisIdentityScanned { summary, .. } = &mut finished {
        summary.matches_structure = true;
    }
    analysis.event(scan, finished);
    let origin = TimelineSelection {
        coded_ordinal: 7,
        coded_offset: 19,
        output_ordinal: Some(2),
        showing_offset: Some(37),
        time: None,
    };
    resolve_timeline(
        &mut analysis,
        &engine,
        scan,
        TimelineTarget::Output { index: 2 },
        origin,
    );
    let effects = analysis.input(Input::EvidenceView(references::TAB));
    engine.settle(&mut analysis, effects);
    let (request, document, query) = inspect_reference(&mut analysis);
    analysis.event(request, reference_reply(document, query));
    let Some(target) = doc(&analysis)
        .reference_evidence()
        .and_then(|evidence| references::retained_frame(evidence, 0))
    else {
        unreachable!("expected a retained reference")
    };
    let mut preview = Vec::new();
    analysis.request_reference_preview(0, query, target, &mut preview);
    let preview_request = preview[0].request_id;
    assert!(matches!(
        preview[0].command,
        Command::AnalysisTimelineLocate {
            target: TimelineTarget::CodedOffset { offset: 10 },
            ..
        }
    ));
    assert!(doc(&analysis).reference_preview_notice().is_some());
    let referenced = TimelineSelection {
        coded_ordinal: 4,
        coded_offset: 10,
        output_ordinal: Some(0),
        showing_offset: Some(10),
        time: None,
    };
    analysis.event(preview_request, timeline_reply(scan, referenced));
    assert_eq!(
        doc(&analysis).reference_preview_picture(),
        Some((target, 0))
    );
    assert_eq!(doc(&analysis).timeline().selection(), Some(&origin));
    analysis.input(Input::TimelineRange {
        view: TimelineView::Output,
        first: 1,
        limit: 2,
        buckets: 1,
    });

    assert!(doc(&analysis).timeline().page().is_none());
    let effects = analysis.input(Input::FollowReference(0));
    assert!(matches!(
        commands(&effects)[..],
        [Command::AnalysisTimelineLocate {
            target: TimelineTarget::CodedOffset { offset: 10 },
            ..
        }]
    ));
    let links = analysis.event(effects[0].request_id, timeline_reply(scan, referenced));
    engine.settle(&mut analysis, links);
    assert_eq!(doc(&analysis).bytes().cursor, 10);
    assert!(doc(&analysis).reference_preview_picture().is_none());
    assert_eq!(analysis.take_timeline_picture(), Some((document, Some(0))));
}

#[test]
fn opening_a_different_document_cancels_the_outgoing_reference_replay() {
    let first = PathBuf::from("/media/clip.obu");
    let second = PathBuf::from("/media/other.obu");
    let (mut analysis, engine) = opened(5);

    for path in [second, first] {
        let effects = analysis.input(Input::RowClicked(1));
        engine.settle(&mut analysis, effects);
        let effects = analysis.input(Input::EvidenceView(references::TAB));
        engine.settle(&mut analysis, effects);
        let (request, document, query) = inspect_reference(&mut analysis);

        let effects = analysis.input(Input::Open(vec![path.clone()]));
        assert!(matches!(
            effects.first().map(|effect| &effect.command),
            Some(Command::AnalysisCancelReferences { document: d, reference })
                if *d == document && *reference == request
        ));
        engine.settle(&mut analysis, effects);
        assert_eq!(doc(&analysis).path, path);
        assert_ne!(doc(&analysis).id, document);
        assert_eq!(
            analysis.event(request, reference_reply(document, query)),
            []
        );
        assert!(
            analysis
                .documents
                .iter()
                .all(|doc| doc.references.pending.is_none_or(|(id, _)| id != request)),
            "the late answer finds no read"
        );
    }
}

/// The reference read in progress. The tab starts one on its own, and the
/// button starts one after a stop or a failure.
fn inspect_reference(
    analysis: &mut Analysis,
) -> (u64, u64, studio_domain::references::ReferenceQuery) {
    analysis.input(Input::InspectReferences);
    let doc = doc(analysis);
    let (request, query) = doc
        .references
        .pending
        .unwrap_or_else(|| unreachable!("expected a reference query"));
    (request, doc.id, query)
}

fn reference_reply(document: u64, query: studio_domain::references::ReferenceQuery) -> Event {
    use studio_domain::identity::DecodeLayers;
    use studio_domain::references::{
        ReferenceDependency, ReferenceEvidence, ReferenceFrame, ReferenceOrigin, ReferenceSlot,
        ReferenceSlotState,
    };

    let frame = ReferenceFrame {
        coded_offset: query.coded_offset,
        sequence_offset: 1,
        layers: DecodeLayers {
            extended: 0,
            embedded: 0,
            temporal: 0,
        },
        width: 64,
        height: 64,
    };
    Event::AnalysisReferencesReady {
        document,
        evidence: Box::new(ReferenceEvidence {
            query,
            frame,
            frame_obu_type: 7,
            refresh_mask: 1,
            resets_sequence: false,
            allowed_input_slots: None,
            required_long_term_ids: Vec::new(),
            slots: vec![ReferenceSlot {
                slot: 0,
                before: ReferenceSlotState::Retained {
                    frame: ReferenceFrame {
                        coded_offset: 10,
                        ..frame
                    },
                    long_term_id: None,
                    restricted_order_hint: false,
                },
                after: ReferenceSlotState::Empty,
            }],
            dependencies: vec![ReferenceDependency {
                index: Some(0),
                slot: 0,
                origin: ReferenceOrigin::Signaled,
                scaled: false,
            }],
        }),
    }
}

#[test]
fn reference_history_restores_non_default_decode_policy_and_filter() {
    use studio_domain::layers::{LayerDecodeSelection, LayerScope};

    let (mut analysis, engine) = opened(5);
    let requested = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    for input in [
        Input::RowClicked(1),
        Input::EvidenceView(references::TAB),
        Input::LayerFilter(1),
    ] {
        let effects = analysis.input(input);
        engine.settle(&mut analysis, effects);
    }
    let filter = doc(&analysis).filter();
    assert!(filter.layer.is_some());
    analysis.documents[0].layers.selection = requested;
    analysis.save_reference_view(None);

    let effects = analysis.input(Input::RowClicked(2));
    engine.settle(&mut analysis, effects);
    let effects = analysis.input(Input::ClearFilters);
    engine.settle(&mut analysis, effects);
    analysis.documents[0].layers.selection = LayerDecodeSelection::Default;
    analysis.save_reference_view(None);

    let effects = analysis.input(Input::Back);
    engine.settle(&mut analysis, effects);
    assert_eq!(doc(&analysis).layer_decode_selection(), requested);
    assert_eq!(doc(&analysis).filter(), filter);
    assert_eq!(
        doc(&analysis).selected().map(|selected| selected.row.index),
        Some(1)
    );

    let effects = analysis.input(Input::Forward);
    engine.settle(&mut analysis, effects);
    assert_eq!(
        doc(&analysis).layer_decode_selection(),
        LayerDecodeSelection::Default
    );
    assert!(doc(&analysis).filter().is_all());
    assert_eq!(
        doc(&analysis).selected().map(|selected| selected.row.index),
        Some(2)
    );
}

#[test]
fn extraction_drops_old_results_and_keeps_reference_evidence_on_stop() {
    use studio_domain::analysis::SourceDigest;
    use studio_domain::extraction::{ExtractionPlan, RetainedUnit};

    let (mut analysis, engine) = opened(5);
    let source = SourceDigest {
        bytes: 45,
        sha256: "1".repeat(64),
    };
    let Phase::Open(summary) = &mut analysis.documents[0].phase else {
        unreachable!()
    };
    summary.digest = Some(Box::new(source.clone()));
    for input in [Input::RowClicked(1), Input::EvidenceView(references::TAB)] {
        let effects = analysis.input(input);
        engine.settle(&mut analysis, effects);
    }
    let (id, document, scope) = inspect_reference(&mut analysis);
    analysis.event(id, reference_reply(document, scope));
    let request = |analysis: &mut Analysis| {
        let effects = analysis.input(Input::PreviewExtraction);
        let Command::AnalysisExtraction { query, .. } = effects[0].command else {
            unreachable!()
        };
        (effects[0].request_id, query)
    };
    let reply = |query, source| Event::AnalysisExtractionReady {
        document,
        plan: Box::new(ExtractionPlan {
            query,
            source,
            codec_revision: "c".repeat(40),
            samples: studio_domain::export::ExportSampleFormat {
                bit_depth: 8,
                chroma: studio_domain::job::ChromaLayout::Yuv420,
            },
            first: 0,
            sequence: 2,
            interpretation: None,
            timing: None,
            ivf_tick: None,
            units: vec![RetainedUnit {
                payload: 0..18,
                coded: 10,
                display: 10,
                pts: None,
                candidates: vec![],
            }],
        }),
    };
    let (old, q) = request(&mut analysis);
    let effects = analysis.input(Input::StopReferences);
    assert!(
        matches!(commands(&effects)[..],[Command::AnalysisCancelReferences{reference,..}] if *reference == old)
    );
    assert!(doc(&analysis).reference_evidence().is_some());
    let (fresh, current) = request(&mut analysis);
    analysis.event(old, reply(q, source.clone()));
    assert!(doc(&analysis).references.busy());
    analysis.event(fresh, reply(q, source.clone()));
    assert!(doc(&analysis).extraction().is_none());
    assert_ne!(q, current);
    let (id, q) = request(&mut analysis);
    analysis.event(
        id,
        reply(
            q,
            SourceDigest {
                sha256: "2".repeat(64),
                bytes: 45,
            },
        ),
    );
    assert!(doc(&analysis).extraction().is_none());
    let (id, q) = request(&mut analysis);
    analysis.event(id, reply(q, source.clone()));
    assert!(doc(&analysis).extraction().is_some());
    let mut repeat = held_pick::picture(&analysis, 1, 64);
    repeat.output.coded_offset = Some(10);
    repeat.output.showing_offset = Some(19);
    analysis.sync_shown_picture(Some(repeat));
    assert!(doc(&analysis).extraction().is_none());
    analysis.sync_shown_picture(None);
    let (id, q) = request(&mut analysis);
    analysis.process_ended("test");
    analysis.event(id, reply(q, source));
    assert!(doc(&analysis).extraction().is_none());
    assert!(!doc(&analysis).references.busy());
}

#[test]
fn extraction_tracks_the_picture_without_replacing_a_navigator_selection() {
    let (mut analysis, engine) = opened(5);
    for input in [Input::RowClicked(1), Input::EvidenceView(references::TAB)] {
        let effects = analysis.input(input);
        engine.settle(&mut analysis, effects);
    }
    let picture = held_pick::picture(&analysis, 2, 64);
    analysis.sync_shown_picture(Some(picture));
    assert_eq!(doc(&analysis).selected_coded_offset(), Some(10));
    let (id, document, query) = inspect_reference(&mut analysis);
    assert_eq!(query.coded_offset, 10, "the tab reads the selected frame");
    analysis.event(id, reference_reply(document, query));
    let effects = analysis.input(Input::PreviewExtraction);
    assert!(
        matches!(commands(&effects)[..],[Command::AnalysisExtraction{query,..}] if query.coded_offset==18)
    );
    let changed = held_pick::picture(&analysis, 3, 64);
    let cancel = analysis.sync_shown_picture(Some(changed));
    assert!(
        matches!(commands(&cancel)[..],[Command::AnalysisCancelReferences{reference,..}, Command::AnalysisReferences{query,..}] if *reference==effects[0].request_id && query.coded_offset==10)
    );
    assert_eq!(doc(&analysis).extraction_offset(), Some(27));
}

#[test]
fn extraction_waits_for_the_picture_and_timeline_to_agree() {
    use studio_domain::timeline::{TimelineSelection, TimelineTarget};
    let (mut analysis, engine) = opened(40);
    let scan = start_timeline(&mut analysis);
    resolve_timeline(
        &mut analysis,
        &engine,
        scan,
        TimelineTarget::Output { index: 1 },
        TimelineSelection {
            coded_ordinal: 1,
            coded_offset: 10,
            output_ordinal: Some(1),
            showing_offset: Some(10),
            time: None,
        },
    );
    let effects = analysis.input(Input::EvidenceView(references::TAB));
    engine.settle(&mut analysis, effects);
    let mut first = held_pick::picture(&analysis, 1, 64);
    first.output.coded_offset = Some(10);
    first.output.showing_offset = Some(10);
    analysis.sync_shown_picture(Some(first));
    assert_eq!(doc(&analysis).extraction_offset(), Some(10));
    let pending = analysis.input(Input::SyncTimelineOutput(2));
    assert_eq!(doc(&analysis).extraction_offset(), None);
    assert_eq!(
        analysis.input(Input::PreviewExtraction),
        Vec::<Effect>::new()
    );
    let next = held_pick::picture(&analysis, 2, 64);
    analysis.sync_shown_picture(Some(next));
    analysis.event(
        pending[0].request_id,
        Event::AnalysisFailed {
            document: 1,
            file: None,
            code: AnalysisFailure::Unsupported,
            message: "Missing output.".into(),
        },
    );
    assert_eq!(doc(&analysis).extraction_offset(), None);
    assert_eq!(
        analysis.input(Input::PreviewExtraction),
        Vec::<Effect>::new()
    );
}
