// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Identity by content: a view and a bookmark apply to a file with the same
//! digest wherever it is, and to no other file. The documents of an opened
//! investigation replace the open ones.

use std::path::Path;

use studio_domain::analysis::SourceDigest;

use crate::recovery::RestoredView;

use super::*;

fn digest(byte: &str, bytes: u64) -> SourceDigest {
    SourceDigest {
        sha256: byte.repeat(32),
        bytes,
    }
}

/// A read of `n` OBUs that hashed `digest`.
fn read(n: u64, digest: SourceDigest) -> DocumentSummary {
    DocumentSummary {
        digest: Some(Box::new(digest)),
        ..summary(n)
    }
}

/// A view on a file of 200 OBUs with digest `ab`, as another system kept it.
fn moved() -> Saved {
    Saved {
        path: PathBuf::from("/media/clip.obu"),
        origin: Origin::File,
        restore: Some(Restore {
            fingerprint: SourceFingerprint {
                modified: Some((7, 0)),
                ..summary(200).fingerprint
            },
            digest: Some(digest("ab", 1800)),
            selected: Some(151),
            filter: RowFilter::default(),
            bytes_shown: true,
            tab: 0,
            layer: studio_domain::layers::LayerDecodeSelection::Default,
            grain: studio_domain::preview::GrainPolicy::Apply,
            surface: studio_domain::preview::PictureSurface::Rgb,
            zoom: 0,
        }),
    }
}

fn restored(saved: Saved) -> Analysis {
    Analysis::restored(RestoredView {
        documents: vec![saved],
        ..RestoredView::default()
    })
}

/// Reads the shown document and answers its open with `summary`.
fn open_with(analysis: &mut Analysis, summary: DocumentSummary) {
    let engine = Engine {
        rows: stream(summary.elements),
    };
    let effects = analysis.read_shown();
    let [open] = &effects[..] else {
        unreachable!("one open, not {effects:?}")
    };
    let Command::AnalysisOpenProgressive { document, .. } = open.command else {
        unreachable!("{open:?}")
    };
    let effects = analysis.event(
        open.request_id,
        Event::AnalysisOpened {
            file: None,
            document,
            summary: Box::new(summary),
        },
    );
    engine.settle(analysis, effects);
}

#[test]
fn an_older_locate_failure_keeps_the_pending_relink_and_restore() {
    let mut analysis = restored(moved());
    let expected = digest("ab", 1800);
    open_with(&mut analysis, read(200, expected.clone()));
    let old = doc(&analysis).id();
    let path = doc(&analysis).path().to_owned();
    let view = doc(&analysis).restore();
    assert!(view.as_ref().is_some_and(|v| v.selected == Some(151)));
    let locate = analysis
        .input(Input::SelectAtCursor)
        .into_iter()
        .find(|e| matches!(e.command, Command::AnalysisLocate { .. }))
        .unwrap_or_else(|| unreachable!());
    let check = analysis
        .input(Input::OpenVerified(path, expected))
        .into_iter()
        .find(|e| {
            matches!(
                e.command,
                Command::AnalysisBytes {
                    offset: 0,
                    len: 1,
                    ..
                }
            )
        })
        .unwrap_or_else(|| unreachable!());
    let failure = |document, code| Event::AnalysisFailed {
        document,
        code,
        file: None,
        message: "file replaced".into(),
    };
    let _ = analysis.event(
        locate.request_id,
        failure(old, AnalysisFailure::SourceChanged),
    );
    assert!(analysis.needs_engine());
    let events = analysis.event(
        check.request_id,
        failure(old, AnalysisFailure::UnknownDocument),
    );
    let open = events
        .into_iter()
        .find(|e| matches!(e.command, Command::AnalysisOpenProgressive { .. }))
        .unwrap_or_else(|| unreachable!());
    let new = doc(&analysis).id();
    assert_ne!(old, new);
    let _ = analysis.event(open.request_id, failure(new, AnalysisFailure::Cancelled));
    assert!(matches!(
        doc(&analysis).phase(),
        Phase::Failed {
            by: ReadEnd::Cancel,
            ..
        }
    ));
    assert_eq!(doc(&analysis).restore(), view);
    assert!(!analysis.needs_engine());
}

#[test]
fn a_file_at_another_time_or_place_is_the_same_file_only_by_its_digest() {
    // The same content with another modification time: the view applies.
    let mut analysis = restored(moved());
    open_with(&mut analysis, read(200, digest("ab", 1800)));
    assert!(matches!(doc(&analysis).phase(), Phase::Open(_)));
    assert_eq!(selected(&analysis).map(|s| s.0), Some(151));
    // The journal now records the file as it is here.
    let kept = analysis.saved().0[0].restore.clone();
    assert_eq!(kept.map(|r| r.fingerprint), Some(summary(200).fingerprint));

    // Another content of the same size, and a digest of only a part of the
    // file: the view waits and nothing of the read is shown.
    for other in [digest("cd", 1800), digest("ab", 900)] {
        let mut analysis = restored(moved());
        open_with(&mut analysis, read(200, other));
        assert!(
            matches!(doc(&analysis).phase(), Phase::Changed { .. }),
            "{:?}",
            doc(&analysis).phase()
        );
        assert!(doc(&analysis).summary().is_none());
        assert_eq!(analysis.saved().0, [moved()]);
    }

    // The same size and time with another content: the digest decides.
    let mut same_time = moved();
    if let Some(restore) = &mut same_time.restore {
        restore.fingerprint = summary(200).fingerprint;
    }
    let mut analysis = restored(same_time);
    open_with(&mut analysis, read(200, digest("cd", 1800)));
    assert!(matches!(doc(&analysis).phase(), Phase::Changed { .. }));

    // Another size cannot be the same content: the engine answers before
    // it scans.
    let mut analysis = restored(moved());
    let effects = analysis.read_shown();
    let shorter = Engine { rows: stream(120) };
    assert_eq!(shorter.answer(&mut analysis, effects), []);
    assert!(matches!(doc(&analysis).phase(), Phase::Changed { .. }));

    // Without a recorded digest, a new modification time is a change.
    let mut old = moved();
    if let Some(restore) = &mut old.restore {
        restore.digest = None;
    }
    let mut analysis = restored(old);
    let effects = analysis.read_shown();
    let same_size = Engine { rows: stream(200) };
    assert_eq!(same_size.answer(&mut analysis, effects), []);
    assert!(matches!(doc(&analysis).phase(), Phase::Changed { .. }));
}

#[test]
fn the_documents_of_an_investigation_replace_the_open_ones() {
    let (mut analysis, engine) = opened(100);
    let effects = analysis.replace(RestoredView {
        documents: vec![moved()],
        ..RestoredView::default()
    });
    assert!(
        matches!(
            commands(&effects)[..],
            [Command::AnalysisClose { document: 1 }]
        ),
        "{effects:?}"
    );
    engine.settle(&mut analysis, effects);
    assert_eq!(analysis.documents().len(), 1);
    assert_eq!(*doc(&analysis).phase(), Phase::Unread);
    assert!(!analysis.needs_engine());
    assert_eq!(analysis.saved().0, [moved()]);

    // The new read has a new id: an answer for the closed document reaches nothing.
    let effects = analysis.read_shown();
    assert!(
        matches!(
            commands(&effects)[..],
            [Command::AnalysisOpenProgressive { document: 2, .. }]
        ),
        "{effects:?}"
    );
    let late = analysis.event(
        1,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(read(100, digest("ab", 1800))),
        },
    );
    assert_eq!(late, []);
    assert_eq!(*doc(&analysis).phase(), Phase::Opening);
}

#[test]
fn a_place_names_the_selection_by_content_and_leads_back_to_it() {
    // A read that did not hash the whole file has no place to bookmark.
    let (mut analysis, engine) = opened(100);
    let effects = analysis.input(Input::RowClicked(4));
    engine.settle(&mut analysis, effects);
    assert_eq!(doc(&analysis).place(), None);

    let mut analysis = restored(Saved {
        restore: None,
        ..moved()
    });
    open_with(&mut analysis, read(200, digest("ab", 1800)));
    assert_eq!(doc(&analysis).place(), None, "nothing is selected");
    let engine = Engine { rows: stream(200) };
    let effects = analysis.input(Input::RowClicked(4));
    engine.settle(&mut analysis, effects);
    let place = doc(&analysis)
        .place()
        .unwrap_or_else(|| unreachable!("a selection in a whole read"));
    assert_eq!(
        (
            place.digest.clone(),
            place.offset,
            place.row.index,
            place.output
        ),
        (digest("ab", 1800), 36, 4, None)
    );

    // From another selection, the place leads back to the element at its byte.
    let effects = analysis.input(Input::RowClicked(9));
    engine.settle(&mut analysis, effects);
    let effects = analysis.go_to_place(place.offset, None);
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(4));
    assert_eq!(doc(&analysis).notice(), None);
    // Back returns to where the user was.
    assert!(doc(&analysis).can_go_back());

    // An output picture without a timeline: the element is selected and the
    // notice says what is not shown.
    let effects = analysis.go_to_place(90, Some(5));
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(10));
    assert!(
        doc(&analysis)
            .notice()
            .is_some_and(|n| n.contains("output 6") && n.contains("Build the timeline")),
        "{:?}",
        doc(&analysis).notice()
    );

    // A byte that the file does not have selects nothing.
    let effects = analysis.go_to_place(1800, None);
    assert_eq!(effects, []);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(10));
    assert!(doc(&analysis).notice().is_some());
}

#[test]
#[allow(clippy::too_many_lines)] // The block, its restore and the refused values.
fn a_bookmarked_block_selects_its_frame_and_its_block_again() {
    use studio_domain::blocks::{BlockFrame, BlockId, BlockRect, BlockTransformId, BlockTree};
    use studio_domain::identity::DecodeLayers;
    use studio_domain::layers::{LayerDecodeSelection, LayerScope};
    use studio_domain::preview::SamplePlane;

    use crate::analysis::block_overlay::{Key, Mode, SavedBlock};

    let id = BlockId {
        tile: 0,
        tree: BlockTree::Shared,
        coded: BlockRect {
            x: 16,
            y: 0,
            width: 16,
            height: 16,
        },
    };
    let point = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    let block = SavedBlock {
        codec_revision: "658ace72".into(),
        frame: BlockFrame {
            coded_offset: 90,
            sequence_offset: 0,
            layers: DecodeLayers {
                extended: 0,
                embedded: 0,
                temporal: 0,
            },
        },
        output: 2,
        layer: point,
        key: Key::Coding(id),
        point: (20, 4),
        map: Mode::Quantizer,
        plane: Some(SamplePlane::Y),
    };
    assert!(block.is_valid());
    assert_eq!(block.block(), id);
    assert_eq!(block.transform(), None);
    assert_eq!(block.describe(), "block 16\u{d7}16 at 16, 0");

    let (mut analysis, engine) = opened(200);
    let document = doc(&analysis).id();
    let effects = analysis.go_to_block(&block);
    engine.settle(&mut analysis, effects);
    // The frame is selected, under the operating point of the block, and
    // the picture of the frame is asked for.
    assert_eq!(selected(&analysis).map(|s| s.0), Some(10));
    assert_eq!(doc(&analysis).layer_decode_selection(), point);
    assert_eq!(analysis.take_timeline_picture(), Some((document, Some(2))));
    let selection = analysis.overlay().selected;
    assert_eq!(
        selection.map(|s| (s.key, s.frame, s.output, s.policy, s.point, s.mode, s.plane)),
        Some((
            block.key,
            block.frame,
            2,
            point,
            (20, 4),
            Mode::Quantizer,
            Some(SamplePlane::Y)
        ))
    );
    assert_eq!(analysis.overlay().mode, Mode::Quantizer);
    // No decoder evidence holds the block yet: it is not offered as a
    // selection to bookmark.
    assert_eq!(analysis.saved_block("658ace72"), None);

    // A frame past the end of the file selects nothing.
    let far = SavedBlock {
        frame: BlockFrame {
            coded_offset: 200 * 9,
            ..block.frame
        },
        ..block.clone()
    };
    assert_eq!(analysis.go_to_block(&far), []);
    assert!(doc(&analysis).notice().is_some());

    // A selection that no map can show is not valid.
    let transform = BlockTransformId {
        block: id,
        plane: SamplePlane::U,
        coded: BlockRect {
            x: 8,
            y: 0,
            width: 8,
            height: 8,
        },
    };
    let shown_by = |key, map| {
        SavedBlock {
            key,
            map,
            ..block.clone()
        }
        .is_valid()
    };
    assert!(shown_by(Key::Transform(transform), Mode::Transforms));
    assert!(!shown_by(Key::Transform(transform), Mode::Partitions));
    assert!(!shown_by(Key::Partition(id), Mode::Quantizer));
    assert!(!shown_by(Key::Coding(id), Mode::Off));
    let empty = BlockId {
        coded: BlockRect {
            width: 0,
            ..id.coded
        },
        ..id
    };
    assert!(!shown_by(Key::Coding(empty), Mode::Partitions));
}

/// Output 3 of the file that Compare read with `fingerprint` and no digest.
fn compared(fingerprint: SourceFingerprint) -> OutputTarget {
    OutputTarget::new(
        3,
        studio_domain::layers::LayerDecodeSelection::Default,
        fingerprint,
        None,
    )
}

fn scans(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|e| matches!(e.command, Command::AnalysisIdentityScan { .. }))
        .count()
}

/// The layer list has no row for one embedded layer, so Studio selects it.
#[test]
fn a_compared_embedded_layer_is_selected_with_its_output() {
    use studio_domain::layers::LayerDecodeSelection;

    let mut analysis = restored(moved());
    open_with(&mut analysis, read(200, digest("ab", 1800)));
    let layer = LayerDecodeSelection::EmbeddedLayer { id: 1 };
    let target = OutputTarget::new(3, layer, summary(200).fingerprint, Some(digest("ab", 1800)));
    let path = doc(&analysis).path().to_owned();
    let _ = analysis.open_output(&path, Origin::File, target);
    assert_eq!(doc(&analysis).layer_decode_selection(), layer);
    assert!(
        doc(&analysis)
            .notice()
            .is_none_or(|notice| !notice.contains("other layers")),
        "{:?}",
        doc(&analysis).notice()
    );
}

#[test]
fn a_new_compare_digest_supersedes_the_trial_check_at_the_same_path() {
    let path = PathBuf::from("/media/clip.obu");
    let mut analysis = Analysis::new();
    let _ = analysis
        .open_trial_file(path.clone(), None, digest("ab", 360), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let mut target = compared(summary(40).fingerprint);
    let expected = digest("cd", 360);
    target.digest = Some(expected.clone());
    target.refresh_path = true;
    target.set_syntax_byte(83);
    let effects = analysis.open_output(&path, Origin::File, target);
    let open = effects
        .iter()
        .find(|e| matches!(e.command, Command::AnalysisOpenProgressive { .. }))
        .unwrap_or_else(|| unreachable!("{effects:?}"));
    let _ = analysis.event(
        open.request_id,
        Event::AnalysisOpened {
            document: doc(&analysis).id(),
            file: None,
            summary: Box::new(read(40, expected.clone())),
        },
    );
    assert_eq!(doc(&analysis).digest(), Some(&expected));
    assert_eq!(doc(&analysis).bytes().cursor, 83);
}

#[test]
fn matching_content_reuses_a_tab_despite_a_different_publication_time() {
    let mut analysis = restored(moved());
    let expected = digest("ab", 1800);
    open_with(&mut analysis, read(200, expected.clone()));
    let path = doc(&analysis).path().to_owned();
    let published = studio_domain::job::PublishedFile {
        fingerprint: SourceFingerprint {
            modified: Some((7, 0)),
            ..summary(200).fingerprint
        },
        file_id: None,
        digest: expected.clone(),
    };
    let paths = (1..8)
        .map(|i| PathBuf::from(format!("/media/other-{i}.obu")))
        .collect();
    let _ = analysis.input(Input::Open(paths));
    let effects = analysis
        .open_trial_file(path.clone(), Some(&published), expected, None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(analysis.documents().len(), 8);
    assert_eq!(doc(&analysis).path(), path);
    assert!(effects.iter().any(|e| matches!(
        e.command,
        Command::AnalysisBytes {
            offset: 0,
            len: 1,
            ..
        }
    )));
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e.command, Command::AnalysisOpenProgressive { .. }))
    );
}

#[test]
fn a_publisher_cannot_make_a_different_open_stream_the_trial_result() {
    let mut analysis = restored(moved());
    let current = digest("cd", 1800);
    open_with(&mut analysis, read(200, digest("ab", 1800)));
    let path = doc(&analysis).path().to_owned();
    let fingerprint = summary(200).fingerprint;
    let published = studio_domain::job::PublishedFile {
        fingerprint,
        file_id: None,
        digest: current.clone(),
    };
    let _ = analysis.input(Input::Open(vec![PathBuf::from("/media/other.obu")]));
    let shown = doc(&analysis).id();
    for target in [None, Some(compared(fingerprint))] {
        assert!(
            analysis
                .open_trial_file(path.clone(), Some(&published), current.clone(), target)
                .is_err()
        );
        assert_eq!(doc(&analysis).id(), shown);
    }
}

#[test]
fn restoring_a_digest_hides_partial_and_unverified_reads_even_at_the_same_time_and_size() {
    let mut saved = moved();
    let view = saved.restore.as_mut().unwrap_or_else(|| unreachable!());
    view.fingerprint = summary(200).fingerprint;
    for replacement in [read(200, digest("cd", 1800)), summary(200)] {
        let mut analysis = restored(saved.clone());
        let effects = analysis.read_shown();
        let open = &effects[0];
        let document = doc(&analysis).id();
        let _ = analysis.event(
            open.request_id,
            Event::AnalysisOpenProgress {
                document,
                file: None,
                summary: Box::new(summary(200)),
            },
        );
        assert!(doc(&analysis).summary().is_none());
        let _ = analysis.event(
            open.request_id,
            Event::AnalysisOpened {
                document,
                file: None,
                summary: Box::new(replacement),
            },
        );
        assert!(doc(&analysis).summary().is_none());
        assert!(doc(&analysis).source_changed());
    }
}

#[test]
fn bookmark_refresh_and_reopen_keep_the_trial_digest_until_it_matches() {
    let path = PathBuf::from("/media/trial.obu");
    let mut analysis = Analysis::new();
    let expected = digest("ab", 360);
    let _ = analysis
        .open_trial_file(path.clone(), None, expected.clone(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let mut target = compared(summary(40).fingerprint);
    target.refresh_path = true;
    let mut effects = analysis.open_output(&path, Origin::File, target);
    for (attempt, bytes) in ["cd", "cd", "ab"].into_iter().enumerate() {
        assert_eq!(analysis.saved(), (Vec::new(), 0));
        let open = effects
            .iter()
            .find(|e| matches!(e.command, Command::AnalysisOpenProgressive { .. }))
            .unwrap_or_else(|| unreachable!("{effects:?}"));
        let document = doc(&analysis).id();
        let _ = analysis.event(
            open.request_id,
            Event::AnalysisOpenProgress {
                document,
                file: None,
                summary: Box::new(summary(8)),
            },
        );
        assert!(doc(&analysis).summary().is_none());
        let _ = analysis.event(
            open.request_id,
            Event::AnalysisOpened {
                document,
                file: None,
                summary: Box::new(read(40, digest(bytes, 360))),
            },
        );
        if attempt < 2 {
            assert!(doc(&analysis).source_changed());
            assert_eq!(analysis.saved(), (Vec::new(), 0));
            effects = analysis.input(Input::Reopen);
        }
    }
    assert_eq!(doc(&analysis).digest(), Some(&expected));
    assert_eq!(
        analysis.saved().0[0]
            .restore
            .as_ref()
            .and_then(|r| r.digest.as_ref()),
        Some(&expected)
    );
}

#[test]
fn a_legacy_view_cannot_restore_an_unverified_trial_by_time_and_size() {
    let mut saved = moved();
    let view = saved.restore.as_mut().unwrap_or_else(|| unreachable!());
    view.fingerprint = summary(200).fingerprint;
    view.selected = Some(250);
    view.digest = None;
    let mut analysis = restored(saved.clone());
    let expected = digest("ab", 1800);
    open_with(&mut analysis, read(200, expected.clone()));
    assert_eq!(analysis.saved().0, [saved.clone()]);
    let effects = analysis
        .open_trial_file(saved.path, None, expected.clone(), None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(analysis.saved(), (Vec::new(), 0));
    let check = effects
        .iter()
        .find(|e| matches!(e.command, Command::AnalysisBytes { len: 1, .. }))
        .unwrap_or_else(|| unreachable!("{effects:?}"));
    let _ = analysis.event(
        check.request_id,
        Event::AnalysisBytes {
            document: doc(&analysis).id(),
            offset: 0,
            bytes: vec![0],
        },
    );
    let restored = analysis.saved().0[0]
        .restore
        .clone()
        .unwrap_or_else(|| unreachable!());
    assert_eq!(restored.digest, Some(expected));
    assert_eq!(restored.selected, Some(250));
}

pub(super) fn batch_report(path: PathBuf) -> crate::batch::Report {
    let (mut source, _) = opened(40);
    load_fixture_findings(&mut source);
    crate::batch::Report {
        path,
        fingerprint: summary(200).fingerprint,
        digest: digest("cd", 1800),
        summary: doc(&source)
            .evidence
            .validation
            .as_ref()
            .unwrap_or_else(|| unreachable!())
            .1
            .clone(),
        findings: Vec::new(),
    }
}

#[test]
fn a_plain_compare_link_replaces_a_pending_batch_read_even_with_matching_metadata() {
    let path = PathBuf::from("/media/clip.obu");
    for count in [200, 201] {
        let mut analysis = Analysis::new();
        let first = analysis.open_batch_result(batch_report(path.clone()));
        let previous = doc(&analysis).id();
        let target = compared(summary(count).fingerprint);
        let fresh = analysis.open_output(&path, Origin::File, target);
        let current = doc(&analysis).id();
        assert_ne!(previous, current);
        let _ = analysis.event(
            first[0].request_id,
            Event::AnalysisOpened {
                document: previous,
                file: None,
                summary: Box::new(read(200, digest("cd", 1800))),
            },
        );
        assert!(doc(&analysis).summary().is_none());
        let open = fresh
            .iter()
            .find(|e| matches!(e.command, Command::AnalysisOpenProgressive { .. }))
            .unwrap_or_else(|| unreachable!("{fresh:?}"));
        let expected = digest("ab", count * 9);
        let next = analysis.event(
            open.request_id,
            Event::AnalysisOpened {
                document: current,
                file: None,
                summary: Box::new(read(count, expected.clone())),
            },
        );
        assert_eq!(doc(&analysis).digest(), Some(&expected));
        assert_eq!(scans(&next), 1);
        assert!(doc(&analysis).evidence.validation.is_none());
        assert!(doc(&analysis).notice().is_none());
    }
}

#[test]
fn a_batch_read_keeps_a_held_trial_check() {
    let mut analysis = restored(moved());
    let expected = digest("ab", 1800);
    open_with(&mut analysis, read(200, expected.clone()));
    let path = doc(&analysis).path().to_owned();
    let checks = analysis
        .open_trial_file(path.clone(), None, expected, None)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert!(
        checks
            .iter()
            .any(|e| matches!(e.command, Command::AnalysisBytes { .. }))
    );
    let mut report = batch_report(path);
    let held = doc(&analysis).id();
    assert_eq!(analysis.open_batch_result(report.clone()), []);
    assert_eq!(doc(&analysis).id(), held);
    assert!(
        doc(&analysis)
            .notice()
            .is_some_and(|why| why.contains("Close this document"))
    );
    assert!(doc(&analysis).evidence.validation.is_none());
    report.digest = digest("ab", 1800);
    let effects = analysis.open_batch_result(report);
    let open = effects
        .iter()
        .find(|e| matches!(e.command, Command::AnalysisOpenProgressive { .. }))
        .unwrap_or_else(|| unreachable!("{effects:?}"));
    let _ = analysis.event(
        open.request_id,
        Event::AnalysisOpened {
            document: doc(&analysis).id(),
            file: None,
            summary: Box::new(read(200, digest("cd", 1800))),
        },
    );
    assert!(doc(&analysis).source_changed());
    assert!(doc(&analysis).evidence.validation.is_none());
}

#[test]
fn a_saved_trial_waits_for_the_whole_digest_before_starting_the_timeline() {
    let mut analysis = restored(moved());
    let expected = digest("ab", 1800);
    let summary = read(200, expected.clone());
    open_with(&mut analysis, summary.clone());
    let path = doc(&analysis).path().to_owned();
    let mut target = compared(summary.fingerprint);
    target.digest = Some(expected.clone());
    let effects = analysis
        .open_trial_file(path, None, expected, Some(target))
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(scans(&effects), 0);
    assert_eq!(doc(&analysis).phase(), &Phase::Opening);
    let (request, document) = effects
        .iter()
        .find_map(|e| match e.command {
            Command::AnalysisOpenProgressive { document, .. } => Some((e.request_id, document)),
            _ => None,
        })
        .unwrap_or_else(|| unreachable!());
    let next = analysis.event(
        request,
        Event::AnalysisOpened {
            file: None,
            document,
            summary: Box::new(summary),
        },
    );
    assert_eq!(scans(&next), 1);
}

#[test]
fn a_compared_output_uses_the_open_document_and_builds_its_timeline() {
    let (mut analysis, _) = opened(40);
    let path = PathBuf::from("/media/clip.obu");
    let fingerprint = summary(40).fingerprint;
    let effects = analysis.open_output(&path, Origin::File, compared(fingerprint));
    // No second document and no second read: the timeline build only.
    assert_eq!(analysis.documents().len(), 1);
    assert_eq!(scans(&effects), 1);
    assert_eq!(effects.len(), 1);
    // A second request while the build runs starts nothing.
    let effects = analysis.open_output(&path, Origin::File, compared(fingerprint));
    assert_eq!(effects, []);
}

/// A document read from other bytes than Compare read may be older than a
/// change of the file. It is read again. When the new read still differs,
/// nothing is selected.
#[test]
fn a_compared_output_of_a_changed_file_is_not_selected() {
    let (mut analysis, engine) = opened(40);
    let changed = SourceFingerprint {
        modified: Some((9, 0)),
        ..summary(40).fingerprint
    };
    let effects = analysis.open_output(
        Path::new("/media/clip.obu"),
        Origin::File,
        compared(changed),
    );
    assert!(
        matches!(
            commands(&effects)[..],
            [
                Command::AnalysisClose { document: 1 },
                Command::AnalysisOpenProgressive { document: 2, .. }
            ]
        ),
        "{effects:?}"
    );
    assert_eq!(analysis.documents().len(), 1);
    // The engine reads the file as it was before: Compare read other bytes.
    engine.settle(&mut analysis, effects);
    assert!(
        doc(&analysis)
            .notice()
            .is_some_and(|n| n.contains("changed after Compare read it")),
        "{:?}",
        doc(&analysis).notice()
    );
}

/// The same request, and the new read has the bytes that Compare read:
/// the timeline build starts.
#[test]
fn a_document_older_than_the_compared_file_is_read_again_and_used() {
    let (mut analysis, _) = opened(40);
    let now = SourceFingerprint {
        modified: Some((9, 0)),
        ..summary(40).fingerprint
    };
    let effects = analysis.open_output(Path::new("/media/clip.obu"), Origin::File, compared(now));
    let Some(open) = effects
        .iter()
        .find(|e| matches!(e.command, Command::AnalysisOpenProgressive { .. }))
    else {
        unreachable!("{effects:?}")
    };
    let effects = analysis.event(
        open.request_id,
        Event::AnalysisOpened {
            file: None,
            document: 2,
            summary: Box::new(DocumentSummary {
                fingerprint: now,
                ..summary(40)
            }),
        },
    );
    let engine = Engine { rows: stream(40) };
    let mut started = scans(&effects);
    let mut effects = effects;
    while !effects.is_empty() {
        effects = engine.answer(&mut analysis, effects);
        started += scans(&effects);
    }
    assert_eq!(started, 1, "the timeline build starts once");
    assert_eq!(doc(&analysis).notice(), None);
}

#[test]
fn semantic_target_uses_the_replacement_length_before_checking_its_digest() {
    let (mut analysis, _) = opened(40);
    let current = summary(200).fingerprint;
    let digest = digest("cd", current.len);
    let mut target = compared(current);
    target.digest = Some(digest.clone());
    target.refresh_path = true;
    target.set_syntax_byte(83);
    let effects = analysis.open_output(Path::new("/media/clip.obu"), Origin::File, target);
    let request = effects
        .iter()
        .find_map(|effect| match effect.command {
            Command::AnalysisOpenProgressive {
                document: 2,
                expected: Some(studio_domain::analysis::ExpectedFile::Size { len }),
                ..
            } if len == current.len => Some(effect.request_id),
            _ => None,
        })
        .unwrap_or_else(|| unreachable!("{effects:?}"));
    let _ = analysis.event(
        request,
        Event::AnalysisOpened {
            file: None,
            document: 2,
            summary: Box::new(read(200, digest.clone())),
        },
    );
    assert_eq!(doc(&analysis).digest(), Some(&digest));
    assert_eq!(doc(&analysis).tab(), 1);
    assert_eq!(doc(&analysis).bytes().cursor, 83);
}

/// With a verified timeline the output is selected only when the engine
/// locates it. The engine checks the file first: a file that changed after
/// both reads fails the document, and nothing is selected.
#[test]
fn a_compared_output_waits_for_the_engine_check_of_the_file() {
    use studio_domain::identity::{IDENTITY_SCHEMA, IdentityCompletion, IdentitySummary};

    let (mut analysis, _) = opened(40);
    let effects = analysis.input(Input::TimelineBuild);
    let scan = effects[0].request_id;
    let verified = IdentitySummary {
        schema: IDENTITY_SCHEMA,
        codec_revision: "codec".into(),
        spec_revision: "spec".into(),
        fingerprint: summary(40).fingerprint,
        grain: studio_domain::preview::GrainPolicy::Skip,
        selection: studio_domain::layers::LayerDecodeSelection::Default,
        digest: None,
        matches_structure: true,
        completion: IdentityCompletion::Complete,
        temporal: 1,
        coded: 9,
        continuations: 0,
        outputs: 4,
    };
    let _ = analysis.event(
        scan,
        Event::AnalysisIdentityScanned {
            document: 1,
            summary: Box::new(verified),
        },
    );
    let effects = analysis.open_output(
        Path::new("/media/clip.obu"),
        Origin::File,
        compared(summary(40).fingerprint),
    );
    let Some(locate) = effects.iter().find(|e| {
        matches!(
            e.command,
            Command::AnalysisTimelineLocate {
                target: TimelineTarget::Output { index: 3 },
                ..
            }
        )
    }) else {
        unreachable!("{effects:?}")
    };
    assert!(doc(&analysis).timeline().selection().is_none());
    let _ = analysis.event(
        locate.request_id,
        Event::AnalysisFailed {
            file: None,
            document: 1,
            code: AnalysisFailure::SourceChanged,
            message: "the file changed or was replaced since it was opened".into(),
        },
    );
    assert!(matches!(doc(&analysis).phase(), Phase::Failed { .. }));
    assert!(doc(&analysis).timeline().selection().is_none());
}

/// Jobs Open in Analyze uses a document that reads the file already, also
/// one opened as a plain file. The document takes the converted result.
#[test]
fn a_result_opens_in_the_document_of_its_file_whatever_its_origin() {
    let (mut analysis, _) = opened(40);
    let result = ResultOf {
        item: 7,
        source: PathBuf::from("/media/clip.y4m"),
        output: PathBuf::from("/media/clip.obu"),
        bytes: 999,
        file: None,
    };
    let effects = analysis.input(Input::OpenResult(result.clone()));
    assert_eq!(effects, []);
    assert_eq!(analysis.documents().len(), 1);
    assert_eq!(*doc(&analysis).origin(), Origin::Result(result));
    assert!(
        doc(&analysis)
            .caution()
            .is_some_and(|n| n.contains("999 bytes")),
        "{:?}",
        doc(&analysis).caution()
    );
    // A plain open of the same file shows that document too.
    let effects = analysis.input(Input::Open(vec![PathBuf::from("/media/clip.obu")]));
    assert_eq!(effects, []);
    assert_eq!(analysis.documents().len(), 1);
}

#[test]
fn a_compared_output_of_another_file_waits_for_its_read() {
    let (mut analysis, engine) = opened(40);
    let fingerprint = summary(40).fingerprint;
    let effects = analysis.open_output(
        Path::new("/media/other.obu"),
        Origin::File,
        compared(fingerprint),
    );
    assert_eq!(analysis.documents().len(), 2);
    assert_eq!(scans(&effects), 0);
    // The read ends, then the timeline build starts by itself.
    let (mut effects, mut started) = (effects, 0);
    while !effects.is_empty() {
        effects = engine.answer(&mut analysis, effects);
        started += scans(&effects);
    }
    assert_eq!(started, 1);
}

#[test]
fn report_relink_during_an_open_keeps_the_pending_compared_output() {
    let (mut analysis, engine) = opened(40);
    let path = PathBuf::from("/media/other.obu");
    let opening = analysis.open_output(&path, Origin::File, compared(summary(40).fingerprint));
    let id = doc(&analysis).id();
    assert_eq!(doc(&analysis).phase(), &Phase::Opening);
    let relink = analysis.input(Input::OpenVerified(path, digest("ab", 360)));
    assert_eq!(relink, []);
    assert_eq!(doc(&analysis).id(), id);
    assert!(
        analysis
            .notice()
            .is_some_and(|text| text.contains("Wait for Analyze"))
    );
    let next = engine.answer(&mut analysis, opening);
    assert_eq!(scans(&next), 1);
}

#[test]
fn report_element_wins_over_a_late_compare_timeline() {
    let (mut analysis, engine) = opened(40);
    let build = analysis.open_output(
        Path::new("/media/clip.obu"),
        Origin::File,
        compared(summary(40).fingerprint),
    );
    let [scan] = build.as_slice() else {
        unreachable!("Expected the index build, got {build:?}");
    };
    let locate = analysis.go_to_place(90, None);
    engine.settle(&mut analysis, locate);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(10));
    let mut finished = timeline_finished();
    if let Event::AnalysisIdentityScanned { summary, .. } = &mut finished {
        summary.outputs = 4;
        summary.matches_structure = true;
    }
    let effects = analysis.event(scan.request_id, finished);
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e.command, Command::AnalysisTimelineLocate { .. }))
    );
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(10));
}

#[test]
fn explicit_timeline_navigation_takes_priority_over_a_late_compared_output() {
    use studio_domain::timeline::{
        TimelineClock, TimelineFileBytes, TimelinePage, TimelineSelection, TimelineView,
    };

    let explicit = TimelineTarget::Output { index: 1 };
    for input in [Input::TimelineSelect(explicit), Input::TimelineStep(1)] {
        let (mut analysis, engine) = opened(40);
        let build = analysis.open_output(
            Path::new("/media/clip.obu"),
            Origin::File,
            compared(summary(40).fingerprint),
        );
        let [build] = build.as_slice() else {
            unreachable!("Expected the index build, got {build:?}");
        };
        let scan = build.request_id;
        let range = analysis.input(Input::TimelineRange {
            view: TimelineView::Output,
            first: 1,
            limit: 16,
        });
        let _ = analysis.event(
            range[0].request_id,
            Event::AnalysisTimeline {
                document: 1,
                scan,
                page: Box::new(TimelinePage {
                    decode_selection: studio_domain::layers::LayerDecodeSelection::Default,
                    view: TimelineView::Output,
                    first: 1,
                    total: 2,
                    outputs: 2,
                    complete: false,
                    verified: false,
                    clock: TimelineClock::Unavailable,
                    file_bytes: TimelineFileBytes {
                        file: 360,
                        obu: 0,
                        assigned_obu: 0,
                        unassigned_obu: 0,
                        framing: 0,
                        unclassified: 360,
                    },
                    bytes: None,
                    rate: None,
                    buckets: Vec::new(),
                }),
            },
        );
        let locate = analysis.input(input);
        assert!(matches!(
            commands(&locate)[..],
            [Command::AnalysisTimelineLocate { target, .. }] if *target == explicit
        ));

        let mut finished = timeline_finished();
        if let Event::AnalysisIdentityScanned { summary, .. } = &mut finished {
            summary.outputs = 4;
            summary.matches_structure = true;
        }
        let _ = analysis.event(scan, finished);
        let selection = TimelineSelection {
            coded_ordinal: 2,
            output_ordinal: Some(1),
            coded_offset: 19,
            showing_offset: Some(19),
            time: None,
        };
        let links = analysis.event(locate[0].request_id, timeline_reply(scan, selection));
        engine.settle(&mut analysis, links);
        assert_eq!(doc(&analysis).timeline().selection(), Some(&selection));
    }
}
