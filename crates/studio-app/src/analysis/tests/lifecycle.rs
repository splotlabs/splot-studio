// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Documents across reads: restored from the journal, read again only for
//! the same file, kept with their view when a read is cancelled, fails or
//! loses its engine.

use studio_domain::analysis::{ExpectedFile, Problem, SourceDigest};

use crate::recovery::RestoredView;

use super::*;

const PATH: &str = "/media/clip.obu";

/// The Analyze documents a journal restored.
fn restored(documents: Vec<Saved>, shown: usize, dropped: usize) -> Analysis {
    Analysis::restored(RestoredView {
        documents,
        shown,
        dropped,
        ..RestoredView::default()
    })
}

/// The fingerprint the scripted engine reports for `n` OBUs.
fn fingerprint(n: u64) -> SourceFingerprint {
    summary(n).fingerprint
}

fn restore(n: u64, selected: Option<u64>, filter: RowFilter) -> Restore {
    Restore {
        digest: None,
        fingerprint: fingerprint(n),
        selected,
        filter,
        bytes_shown: false,
        tab: 0,
        layer: studio_domain::layers::LayerDecodeSelection::Default,
        grain: studio_domain::preview::GrainPolicy::Apply,
        surface: studio_domain::preview::PictureSurface::Rgb,
        zoom: 0,
    }
}

fn saved(restore: Option<Restore>) -> Saved {
    Saved {
        path: PathBuf::from(PATH),
        origin: Origin::File,
        restore,
    }
}

fn type_7() -> RowFilter {
    RowFilter {
        kind: KindFilter::Obu { obu_type: 7 },
        layer: None,
    }
}

fn opens(effects: &[Effect]) -> Vec<u64> {
    commands(effects)
        .iter()
        .filter_map(|c| match c {
            Command::AnalysisOpenProgressive { document, .. } => Some(*document),
            _ => None,
        })
        .collect()
}

#[test]
fn a_restored_document_shows_nothing_until_it_is_read_again_from_the_same_file() {
    let engine = Engine { rows: stream(200) };
    let mut analysis = restored(vec![saved(Some(restore(200, Some(151), type_7())))], 0, 0);
    assert_eq!(*doc(&analysis).phase(), Phase::Unread);
    assert!(doc(&analysis).summary().is_none());
    assert!(!analysis.needs_engine());
    // Saving again before the read keeps the record as it was.
    assert_eq!(
        analysis.saved().0,
        [saved(Some(restore(200, Some(151), type_7())))]
    );

    let effects = analysis.read_shown();
    assert_eq!(opens(&effects), [1]);
    assert!(analysis.needs_engine());
    engine.settle(&mut analysis, effects);
    let doc = doc(&analysis);
    assert!(doc.summary().is_some());
    assert_eq!(doc.filter(), type_7());
    assert!(!doc.bytes().shown);
    // OBU 151 is type 7, row 75 of the type-7 rows.
    assert_eq!(selected(&analysis), Some((151, Position::Row(75))));
    // Read once: a second call reads nothing.
    assert_eq!(analysis.read_shown().len(), 0);
}

#[test]
fn a_changed_file_waits_until_it_is_read_as_new() {
    let engine = Engine { rows: stream(200) };
    // The same size and time, but the content of the view differs: only a
    // scan can tell.
    let old = Restore {
        digest: Some(SourceDigest {
            sha256: "0".repeat(64),
            bytes: fingerprint(200).len,
        }),
        ..restore(200, Some(3), type_7())
    };
    let changed = DocumentSummary {
        digest: Some(Box::new(SourceDigest {
            sha256: "1".repeat(64),
            bytes: fingerprint(200).len,
        })),
        ..summary(200)
    };
    let mut analysis = restored(vec![saved(Some(old.clone()))], 0, 0);
    let effects = analysis.read_shown();
    let after_open = analysis.event(
        effects[0].request_id,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(changed),
        },
    );
    // Nothing of the new read is asked for or shown: the engine gives it
    // back.
    assert!(
        matches!(
            commands(&after_open)[..],
            [Command::AnalysisClose { document: 1 }]
        ),
        "{after_open:?}"
    );
    assert_eq!(
        *doc(&analysis).phase(),
        Phase::Changed {
            now: fingerprint(200)
        }
    );
    assert!(doc(&analysis).summary().is_none());
    assert!(doc(&analysis).selected().is_none());
    assert!(!analysis.needs_engine());
    // The journal keeps the old view, and Jobs has no read of it.
    assert_eq!(analysis.saved().0, [saved(Some(old.clone()))]);
    let state = crate::state::AppState::default();
    assert!(crate::jobs::list(&state, &analysis).is_empty());
    engine.settle(&mut analysis, after_open);

    let effects = analysis.input(Input::Resolve);
    engine.settle(&mut analysis, effects);
    assert!(doc(&analysis).summary().is_some());
    assert_eq!(doc(&analysis).filter(), RowFilter::default());
    assert!(doc(&analysis).selected().is_none());
    assert_eq!(
        analysis.saved().0[0].restore.clone().map(|r| r.fingerprint),
        Some(fingerprint(200))
    );
}

/// The open of a restored view sends the file that the view expects. A size
/// or modification time that already differs is a change that the engine
/// answers before it scans; Read as New then reads the file.
#[test]
fn a_changed_size_or_time_waits_without_a_scan() {
    let engine = Engine { rows: stream(200) };
    let earlier = SourceFingerprint {
        modified: Some((1, 0)),
        ..fingerprint(200)
    };
    for then in [fingerprint(120), earlier] {
        let old = Restore {
            fingerprint: then,
            ..restore(200, Some(3), type_7())
        };
        let mut analysis = restored(vec![saved(Some(old.clone()))], 0, 0);
        let effects = analysis.read_shown();
        assert!(
            matches!(
                commands(&effects)[..],
                [Command::AnalysisOpenProgressive {
                    expected: Some(ExpectedFile::Same { fingerprint }),
                    ..
                }] if *fingerprint == then
            ),
            "{effects:?}"
        );
        assert_eq!(engine.answer(&mut analysis, effects), []);
        let now = fingerprint(200);
        assert_eq!(*doc(&analysis).phase(), Phase::Changed { now });
        assert!(!analysis.needs_engine());
        assert_eq!(analysis.saved().0, [saved(Some(old.clone()))]);
        // Closing it has no read to close.
        let mut closed = restored(vec![saved(Some(old.clone()))], 0, 0);
        let effects = closed.read_shown();
        engine.settle(&mut closed, effects);
        assert_eq!(closed.input(Input::Close), []);

        let effects = analysis.input(Input::Resolve);
        assert!(
            matches!(
                commands(&effects)[..],
                [Command::AnalysisOpenProgressive { expected: None, .. }]
            ),
            "{effects:?}"
        );
        engine.settle(&mut analysis, effects);
        assert!(doc(&analysis).summary().is_some());
        assert_eq!(doc(&analysis).filter(), RowFilter::default());
        assert!(doc(&analysis).selected().is_none());
    }
    // The same size and time: it is read, and the engine's reading decides.
    let mut analysis = restored(vec![saved(Some(restore(200, Some(3), type_7())))], 0, 0);
    let effects = analysis.read_shown();
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(3));
}

/// A view with a digest expects only its size before the scan: the content
/// decides after it.
#[test]
fn a_view_with_a_digest_expects_only_its_size() {
    let view = Restore {
        digest: Some(SourceDigest {
            sha256: "0".repeat(64),
            bytes: fingerprint(200).len,
        }),
        ..restore(200, None, RowFilter::default())
    };
    assert_eq!(
        view.expected(),
        ExpectedFile::Size {
            len: fingerprint(200).len
        }
    );
    let mut analysis = restored(vec![saved(Some(view))], 0, 0);
    let effects = analysis.read_shown();
    assert!(
        matches!(
            commands(&effects)[..],
            [Command::AnalysisOpenProgressive {
                expected: Some(ExpectedFile::Size { len }),
                ..
            }] if *len == fingerprint(200).len
        ),
        "{effects:?}"
    );
}

/// The window thread decides nothing from the disk: a restored document
/// at a path that does not exist on this computer is sent to the engine,
/// which reads the metadata.
#[test]
fn a_restored_read_reads_no_metadata_on_the_window_thread() {
    let mut analysis = restored(
        vec![Saved {
            path: PathBuf::from("/no such folder/r86 clip.obu"),
            ..saved(Some(restore(200, Some(3), type_7())))
        }],
        0,
        0,
    );
    let effects = analysis.read_shown();
    assert_eq!(opens(&effects), [1]);
    assert_eq!(*doc(&analysis).phase(), Phase::Opening);
}

/// Only the shown document is read; another one is read when it is shown,
/// so a long read of a document not shown never delays the shown one.
#[test]
fn only_the_shown_document_is_read() {
    let engine = Engine { rows: stream(20) };
    let at = |name: &str| Saved {
        path: PathBuf::from(name),
        ..saved(Some(restore(20, Some(2), RowFilter::default())))
    };
    let mut analysis = restored(vec![at("/a"), at("/b"), at("/c")], 1, 0);
    let effects = analysis.read_shown();
    assert_eq!(opens(&effects), [1]);
    let phases: Vec<_> = analysis.documents().iter().map(Document::phase).collect();
    assert_eq!(phases, [&Phase::Unread, &Phase::Opening, &Phase::Unread]);
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(2));
    // Reading again reads nothing.
    assert_eq!(analysis.read_shown(), []);
    // Shown: read.
    analysis.input(Input::Show(2));
    let effects = analysis.read_shown();
    assert_eq!(opens(&effects), [2]);
    assert_eq!(*analysis.documents()[0].phase(), Phase::Unread);
}

/// Closing the shown document shows the next one; when it is not read yet,
/// it is read.
#[test]
fn closing_the_shown_document_reads_the_next_one() {
    let engine = Engine { rows: stream(20) };
    let at = |name: &str| Saved {
        path: PathBuf::from(name),
        ..saved(None)
    };
    let mut analysis = restored(vec![at("/a"), at("/b"), at("/c")], 0, 0);
    let effects = analysis.read_shown();
    engine.settle(&mut analysis, effects);
    analysis.input(Input::Close);
    assert_eq!(doc(&analysis).path(), std::path::Path::new("/b"));
    let effects = analysis.read_shown();
    assert_eq!(opens(&effects), [2]);
    assert_eq!(*analysis.documents()[1].phase(), Phase::Unread);
}

/// The engine stops while one document is read and another one waits as
/// changed: only the read in the engine ends, as interrupted.
#[test]
fn an_engine_stop_ends_only_the_reads_it_held() {
    use crate::jobs::{self, State};
    let engine = Engine { rows: stream(10) };
    let changed = saved(Some(restore(99, None, type_7())));
    let mut analysis = restored(vec![changed.clone()], 0, 0);
    let effects = analysis.read_shown();
    engine.settle(&mut analysis, effects);
    // Closing it has no read to close.
    let mut closed = restored(vec![changed], 0, 0);
    let effects = closed.read_shown();
    engine.settle(&mut closed, effects);
    assert_eq!(closed.input(Input::Close), []);

    analysis.input(Input::Open(vec![PathBuf::from("/media/b.obu")]));
    let state = crate::state::AppState::default();
    let states = |analysis: &Analysis| -> Vec<State> {
        jobs::list(&state, analysis)
            .iter()
            .map(|j| j.state)
            .collect()
    };
    assert_eq!(states(&analysis), [State::Running]);
    analysis.process_ended("signal: 9");
    assert_eq!(states(&analysis), [State::Interrupted]);
    assert!(matches!(
        analysis.documents()[0].phase(),
        Phase::Changed { .. }
    ));
}

#[test]
fn no_modification_time_is_never_the_same_file() {
    let with = |modified| SourceFingerprint { len: 9, modified };
    assert!(same_file(with(Some((1, 2))), with(Some((1, 2)))));
    assert!(!same_file(with(Some((1, 2))), with(Some((1, 3)))));
    assert!(!same_file(with(None), with(None)));
    assert!(!same_file(
        with(Some((1, 2))),
        SourceFingerprint {
            len: 10,
            modified: Some((1, 2))
        }
    ));
}

#[test]
fn a_missing_file_waits_for_its_new_place_and_is_checked_there() {
    let engine = Engine { rows: stream(200) };
    let mut analysis = restored(vec![saved(Some(restore(200, Some(8), type_7())))], 0, 0);
    // Nothing at the path: the engine says so, and nothing is read.
    let effects = analysis.read_shown();
    assert_eq!(opens(&effects), [1]);
    let next = analysis.event(
        effects[0].request_id,
        Event::AnalysisFailed {
            file: None,
            document: 1,
            code: AnalysisFailure::Missing,
            message: "nothing is at the path".into(),
        },
    );
    assert_eq!(next, []);
    assert_eq!(*doc(&analysis).phase(), Phase::Missing);
    assert!(!analysis.needs_engine());
    assert_eq!(
        analysis.saved().0,
        [saved(Some(restore(200, Some(8), type_7())))]
    );
    // The file located there is checked as a restored one is.
    let effects = analysis.input(Input::Relink {
        missing: PathBuf::from(PATH),
        to: PathBuf::from("/moved/clip.obu"),
    });
    assert_eq!(effects.len(), 0);
    let effects = analysis.read_shown();
    assert_eq!(opens(&effects), [2]);
    engine.settle(&mut analysis, effects);
    assert_eq!(
        doc(&analysis).path(),
        std::path::Path::new("/moved/clip.obu")
    );
    // The same file: its view is back (OBU 8 is type 2, so the type-7
    // filter hides it).
    assert_eq!(selected(&analysis), Some((8, Position::Hidden)));
    assert_eq!(doc(&analysis).filter(), type_7());
}

/// The scripted engine's summary of `n` OBUs, stopped by a cancel after
/// `kept` of them.
fn cancelled_after(n: u64, kept: u64) -> DocumentSummary {
    DocumentSummary {
        elements: kept + 1,
        obus: kept,
        unparsed: 1,
        outcome: ScanOutcome::Stopped {
            problem: Problem {
                kind: ProblemKind::Cancelled,
                offset: kept * 9,
                message: "reading was cancelled".into(),
            },
        },
        ..summary(n)
    }
}

#[test]
fn a_cancelled_read_keeps_the_document_and_what_it_read() {
    let engine = Engine { rows: stream(40) };
    let mut analysis = Analysis::new();
    let open = analysis.input(Input::Open(vec![PathBuf::from(PATH)]));
    let cancel = analysis.input(Input::CancelDocument(0));
    assert!(matches!(
        commands(&cancel)[..],
        [Command::AnalysisCancel { document: 1 }]
    ));
    assert_eq!(*doc(&analysis).phase(), Phase::Cancelling);
    let next = analysis.event(
        open[0].request_id,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(cancelled_after(40, 20)),
        },
    );
    engine.settle(&mut analysis, next);
    assert_eq!(analysis.documents().len(), 1);
    assert_eq!(doc(&analysis).summary().map(|s| s.elements), Some(21));
    assert!(analysis.can_read_again());
    let effects = analysis.input(Input::RowClicked(10));
    engine.settle(&mut analysis, effects);

    // Read Again cancels validation of the part read and closes it first.
    // The new read restores the selection.
    let validating = analysis.input(Input::Validate);
    let validation = validating[0].request_id;
    let effects = analysis.input(Input::Reopen);
    assert!(matches!(
        commands(&effects)[..],
        [
            Command::AnalysisCancelValidation { document: 1, validation: id },
            Command::AnalysisClose { document: 1 },
            Command::AnalysisOpenProgressive { document: 2, .. }
        ] if *id == validation
    ));
    engine.settle(&mut analysis, effects);
    assert_eq!(doc(&analysis).summary().map(|s| s.elements), Some(40));
    assert!(!analysis.can_read_again());
    assert_eq!(selected(&analysis), Some((10, Position::Row(10))));
}

#[test]
fn a_cancel_before_anything_is_read_keeps_the_document_to_reopen() {
    let engine = Engine { rows: stream(40) };
    let mut analysis = Analysis::new();
    let open = analysis.input(Input::Open(vec![PathBuf::from(PATH)]));
    analysis.input(Input::Cancel);
    analysis.event(
        open[0].request_id,
        Event::AnalysisFailed {
            file: None,
            document: 1,
            code: AnalysisFailure::Cancelled,
            message: "the open was cancelled".into(),
        },
    );
    assert!(matches!(
        doc(&analysis).phase(),
        Phase::Failed {
            by: ReadEnd::Cancel,
            ..
        }
    ));
    assert!(!analysis.needs_engine());
    let effects = analysis.input(Input::Reopen);
    engine.settle(&mut analysis, effects);
    assert!(doc(&analysis).summary().is_some());
}

#[test]
fn only_a_changed_file_ends_a_read_as_a_source_change() {
    for (code, changed) in [
        (AnalysisFailure::SourceChanged, true),
        (AnalysisFailure::Io, false),
        (AnalysisFailure::UnknownDocument, false),
    ] {
        let mut analysis = Analysis::new();
        let open = analysis.input(Input::Open(vec![PathBuf::from(PATH)]));
        analysis.event(
            open[0].request_id,
            Event::AnalysisFailed {
                file: None,
                document: 1,
                code,
                message: "the engine refused the file".into(),
            },
        );
        assert_eq!(doc(&analysis).source_changed(), changed, "{code:?}");
    }
}

#[test]
fn a_dead_engine_keeps_the_view_for_the_next_read() {
    let (mut analysis, engine) = opened(200);
    let effects = analysis.input(Input::TypeFilter(2));
    engine.settle(&mut analysis, effects);
    let effects = analysis.input(Input::RowClicked(4));
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(9));
    analysis.process_ended("signal: 9");
    assert!(matches!(
        doc(&analysis).phase(),
        Phase::Failed {
            by: ReadEnd::EngineStopped,
            ..
        }
    ));
    assert!(!analysis.needs_engine());
    let kept = analysis.saved().0[0].restore.clone();
    assert_eq!(
        kept.map(|r| (r.selected, r.filter)),
        Some((Some(9), type_7()))
    );
    let effects = analysis.input(Input::Reopen);
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis), Some((9, Position::Row(4))));
    assert_eq!(doc(&analysis).filter(), type_7());
}

#[test]
fn a_restored_view_the_file_does_not_offer_is_not_applied() {
    let engine = Engine { rows: stream(20) };
    let odd = RowFilter {
        kind: KindFilter::Obu { obu_type: 30 },
        layer: None,
    };
    let mut analysis = restored(vec![saved(Some(restore(20, Some(20), odd)))], 0, 0);
    let effects = analysis.read_shown();
    let next = engine.answer(&mut analysis, effects);
    // No locate for an element past the end.
    assert!(
        !commands(&next)
            .iter()
            .any(|c| matches!(c, Command::AnalysisLocate { .. })),
        "{next:?}"
    );
    engine.settle(&mut analysis, next);
    assert_eq!(doc(&analysis).filter(), RowFilter::default());
    assert!(doc(&analysis).selected().is_none());
}

#[test]
fn each_document_is_restored_once() {
    let at = |name: &str| Saved {
        path: PathBuf::from(name),
        origin: Origin::File,
        restore: None,
    };
    let analysis = restored(
        vec![at("/a"), at("/a"), at("/b"), at("/c"), at("/d"), at("/e")],
        9,
        2,
    );
    let paths: Vec<_> = analysis.documents().iter().map(Document::path).collect();
    assert_eq!(
        paths,
        ["/a", "/b", "/c", "/d", "/e"].map(std::path::Path::new)
    );
    // Past the end: the first.
    assert_eq!(analysis.shown_index(), 0);
    // The shown one stays shown when a twin before it is dropped.
    let twins = restored(vec![at("/a"), at("/a"), at("/b")], 2, 0);
    assert_eq!(doc(&twins).path(), std::path::Path::new("/b"));
    // Every document not restored is counted: the 2 foreign paths of the
    // journal and the twin.
    assert!(
        analysis
            .notice_line()
            .is_some_and(|n| n.starts_with("3 documents")),
        "{:?}",
        analysis.notice_line()
    );
    assert!(
        twins
            .notice_line()
            .is_some_and(|n| n.starts_with("1 document of")),
        "{:?}",
        twins.notice_line()
    );
}

#[test]
fn the_engine_is_needed_only_while_a_document_is_in_it() {
    let (mut analysis, engine) = opened(30);
    assert!(analysis.needs_engine());
    let pending = analysis.input(Input::ByteClicked(3));
    assert!(analysis.waiting());
    let effects = analysis.input(Input::Close);
    assert!(!analysis.needs_engine());
    analysis.engine_released();
    assert!(!analysis.waiting());
    // Answers of the released process reach nobody.
    assert_eq!(engine.answer(&mut analysis, pending).len(), 0);
    assert_eq!(engine.answer(&mut analysis, effects).len(), 0);
}

#[test]
fn storage_problems_are_noticed_until_they_clear() {
    let mut analysis = Analysis::new();
    analysis.set_storage_problem(Some("read-only".into()));
    assert_eq!(analysis.notice_line(), Some("read-only"));
    analysis.set_storage_problem(None);
    assert_eq!(analysis.notice_line(), None);
}

/// Jobs shows each document's read: the engine reads one file at a time,
/// so the first pending read runs and later ones are queued. A document
/// with no read (not read yet, missing) has no job.
#[test]
fn jobs_list_each_read_with_its_own_state() {
    use crate::jobs::{self, State};
    let states = |analysis: &Analysis| -> Vec<State> {
        jobs::list(&crate::state::AppState::default(), analysis)
            .iter()
            .map(|j| j.state)
            .collect()
    };
    let mut analysis = restored(
        vec![
            saved(None),
            Saved {
                path: PathBuf::from("/media/gone.obu"),
                ..saved(None)
            },
        ],
        0,
        0,
    );
    assert_eq!(states(&analysis), []);
    analysis.documents[1].phase = Phase::Missing;
    let first = analysis.read_shown();
    let second = analysis.input(Input::Open(vec![PathBuf::from("/media/b.obu")]));
    let third = analysis.input(Input::Open(vec![PathBuf::from("/media/c.obu")]));
    assert_eq!(
        states(&analysis),
        [State::Running, State::Queued, State::Queued]
    );
    analysis.input(Input::CancelDocument(3));
    assert_eq!(
        states(&analysis),
        [State::Running, State::Queued, State::Cancelling]
    );
    // The first ends with a read failure part way; the third is cancelled
    // with what it read; then the engine dies, and every document it held
    // is interrupted.
    let stopped = |kind| DocumentSummary {
        outcome: ScanOutcome::Stopped {
            problem: Problem {
                kind,
                offset: 9,
                message: "stopped".into(),
            },
        },
        ..summary(3)
    };
    analysis.event(
        first[0].request_id,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(stopped(ProblemKind::Io)),
        },
    );
    analysis.event(
        third[0].request_id,
        Event::AnalysisOpened {
            file: None,
            document: 3,
            summary: Box::new(stopped(ProblemKind::Cancelled)),
        },
    );
    assert_eq!(
        states(&analysis),
        [State::Failed, State::Running, State::Cancelled]
    );
    drop(second);
    analysis.process_ended("signal: 9");
    assert_eq!(
        states(&analysis),
        [State::Interrupted, State::Interrupted, State::Interrupted]
    );
    // A whole read is complete; one that stopped where the file does not
    // parse is not, and says so in words as well as in its tone.
    let (analysis, _) = opened(3);
    assert_eq!(states(&analysis), [State::Completed]);
    for kind in [ProblemKind::Malformed, ProblemKind::Unsupported] {
        let mut analysis = Analysis::new();
        let open = analysis.input(Input::Open(vec![PathBuf::from(PATH)]));
        analysis.event(
            open[0].request_id,
            Event::AnalysisOpened {
                file: None,
                document: 1,
                summary: Box::new(stopped(kind)),
            },
        );
        assert_eq!(states(&analysis), [State::Stopped]);
        let state = crate::state::AppState::default();
        let line = crate::present::jobs::line(&jobs::list(&state, &analysis)[0]);
        assert_eq!(line.state, "Stopped");
        assert_eq!(line.tone, crate::present::Tone::Warning);
        assert!(line.detail.contains("stopped at byte 9"), "{}", line.detail);
    }
}

/// A read again that stops before the restored selection keeps the whole
/// restored view for the journal and the next read, until the user
/// chooses a selection of their own.
#[test]
fn a_read_that_stops_early_keeps_the_restored_view() {
    let engine = Engine { rows: stream(200) };
    let old = restore(200, Some(151), type_7());
    let mut analysis = restored(vec![saved(Some(old.clone()))], 0, 0);
    let open = analysis.read_shown();
    // The read is cancelled after 20 OBUs, long before OBU 151.
    let next = analysis.event(
        open[0].request_id,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(cancelled_after(200, 20)),
        },
    );
    engine.settle(&mut analysis, next);
    assert!(doc(&analysis).selected().is_none());
    assert_eq!(doc(&analysis).filter(), type_7());
    assert_eq!(analysis.saved().0, [saved(Some(old.clone()))]);
    // Read Again reads the whole file, and the selection comes back.
    let effects = analysis.input(Input::Reopen);
    engine.settle(&mut analysis, effects);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(151));
    // A choice of the user's own replaces the restored view.
    let mut analysis = restored(vec![saved(Some(old.clone()))], 0, 0);
    let open = analysis.read_shown();
    let next = analysis.event(
        open[0].request_id,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(cancelled_after(200, 20)),
        },
    );
    engine.settle(&mut analysis, next);
    let effects = analysis.input(Input::RowClicked(2));
    engine.settle(&mut analysis, effects);
    let now = analysis.saved().0[0]
        .restore
        .clone()
        .and_then(|r| r.selected);
    assert_eq!(now, selected(&analysis).map(|s| s.0));
    assert!(now.is_some_and(|i| i < 20), "{now:?}");
}

/// Input that changes neither selection nor filter keeps a restored view
/// the read could not apply; a selection by byte, answered later, replaces
/// it.
#[test]
fn only_a_real_choice_replaces_the_kept_view() {
    let engine = Engine { rows: stream(200) };
    let old = restore(200, Some(151), type_7());
    let mut analysis = restored(vec![saved(Some(old.clone()))], 0, 0);
    let open = analysis.read_shown();
    let next = analysis.event(
        open[0].request_id,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(cancelled_after(200, 20)),
        },
    );
    engine.settle(&mut analysis, next);
    let applied = analysis
        .type_choices()
        .iter()
        .position(|k| *k == type_7().kind)
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(-1);
    for input in [
        Input::Back,
        Input::Forward,
        Input::GoTo("not an offset".into()),
        Input::RowClicked(99),
        Input::TypeFilter(applied),
        Input::NavigatorView { first: 3, rows: 8 },
        Input::ToggleBytes,
    ] {
        let effects = analysis.input(input.clone());
        engine.settle(&mut analysis, effects);
        let kept = analysis.saved().0[0].restore.clone();
        assert_eq!(
            kept.as_ref().and_then(|r| r.selected),
            Some(151),
            "{input:?}"
        );
        assert_eq!(kept.map(|r| r.filter), Some(type_7()), "{input:?}");
    }
    // A byte selects asynchronously, through a locate: that is a choice.
    let effects = analysis.input(Input::ByteClicked(20));
    engine.settle(&mut analysis, effects);
    let kept = analysis.saved().0[0]
        .restore
        .clone()
        .and_then(|r| r.selected);
    assert_eq!(kept, selected(&analysis).map(|s| s.0));
    assert!(kept.is_some_and(|i| i != 151), "{kept:?}");
}

#[test]
fn the_tab_operating_point_grain_surface_and_zoom_apply_again_only_to_the_same_file() {
    use studio_domain::layers::{LayerDecodeSelection, LayerScope};
    use studio_domain::preview::{GrainPolicy, PictureSurface};
    let engine = Engine { rows: stream(200) };
    let point = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    let view = |n| Restore {
        tab: 5,
        layer: point,
        grain: GrainPolicy::Skip,
        surface: PictureSurface::U,
        zoom: 4,
        ..restore(n, None, RowFilter::default())
    };
    let kept = |analysis: &Analysis| {
        analysis.saved().0[0]
            .restore
            .clone()
            .map(|r| (r.tab, r.layer, r.grain, r.surface, r.zoom))
    };
    let skip_u4 = (GrainPolicy::Skip, PictureSurface::U, 4);
    let mut analysis = restored(vec![saved(Some(view(200)))], 0, 0);
    // Before the read nothing applies, and the record stays.
    assert_eq!(doc(&analysis).tab(), 0);
    assert_eq!(doc(&analysis).picture_view(), (PictureSurface::Rgb, 0));
    assert_eq!(
        kept(&analysis),
        Some((5, point, skip_u4.0, skip_u4.1, skip_u4.2))
    );
    let effects = analysis.read_shown();
    engine.settle(&mut analysis, effects);
    let shown = doc(&analysis);
    assert!(shown.summary().is_some());
    assert_eq!(
        (shown.tab(), shown.layer_decode_selection(), shown.grain()),
        (5, point, GrainPolicy::Skip)
    );
    assert_eq!(shown.picture_view(), (PictureSurface::U, 4));
    assert_eq!(
        kept(&analysis),
        Some((5, point, skip_u4.0, skip_u4.1, skip_u4.2))
    );
    // The layers tab and another picture view are saved as they change.
    let effects = analysis.input(Input::EvidenceView(3));
    engine.settle(&mut analysis, effects);
    let id = doc(&analysis).id();
    assert!(analysis.set_picture_view(id, GrainPolicy::Apply, PictureSurface::Y, 16));
    assert!(!analysis.set_picture_view(id, GrainPolicy::Apply, PictureSurface::Y, 16));
    assert_eq!(
        kept(&analysis),
        Some((3, point, GrainPolicy::Apply, PictureSurface::Y, 16))
    );

    // Another file at the path: nothing of the view applies. Read as New
    // starts from the defaults.
    let mut analysis = restored(vec![saved(Some(view(120)))], 0, 0);
    let effects = analysis.read_shown();
    let after_open = engine.answer(&mut analysis, effects);
    engine.settle(&mut analysis, after_open);
    assert!(matches!(doc(&analysis).phase(), Phase::Changed { .. }));
    assert_eq!(
        kept(&analysis),
        Some((5, point, skip_u4.0, skip_u4.1, skip_u4.2))
    );
    let effects = analysis.input(Input::Resolve);
    engine.settle(&mut analysis, effects);
    let shown = doc(&analysis);
    assert!(shown.summary().is_some());
    assert_eq!(
        (shown.tab(), shown.layer_decode_selection(), shown.grain()),
        (0, LayerDecodeSelection::Default, GrainPolicy::Apply)
    );
    assert_eq!(shown.picture_view(), (PictureSurface::Rgb, 0));
}

/// #542: the scan reaches the byte that the user asked for after the last
/// page. The element is in view, although the list did not have its row.
#[test]
fn an_element_found_during_the_scan_is_in_view() {
    let engine = Engine { rows: stream(200) };
    let mut analysis = Analysis::new();
    let open = analysis.input(Input::Open(vec![PathBuf::from(PATH)]))[0].request_id;
    let mut partial = summary(40);
    partial.fingerprint = fingerprint(200);
    partial.outcome = ScanOutcome::Scanning;
    let pages = analysis.event(
        open,
        Event::AnalysisOpenProgress {
            file: None,
            document: 1,
            summary: Box::new(partial),
        },
    );
    // The engine has 40 rows, and it reads bytes of the whole file.
    for effect in pages {
        let page = matches!(effect.command, Command::AnalysisPage { .. });
        let rows = stream(if page { 40 } else { 200 });
        Engine { rows }.settle(&mut analysis, vec![effect]);
    }
    assert_eq!(doc(&analysis).total(), Some(40));

    let goto = analysis.input(Input::GoTo((150 * 9).to_string()));
    engine.settle(&mut analysis, goto);
    let in_view = |analysis: &Analysis| {
        assert_eq!(selected(analysis), Some((150, Position::Row(150))));
        let top = doc(analysis).top();
        assert!(
            (top..top + analysis.visible_rows()).contains(&150),
            "the list starts at {top}"
        );
        assert!(doc(analysis).row(150).is_some());
    };
    in_view(&analysis);
    let opened = analysis.event(
        open,
        Event::AnalysisOpened {
            file: None,
            document: 1,
            summary: Box::new(summary(200)),
        },
    );
    engine.settle(&mut analysis, opened);
    in_view(&analysis);
}

/// #542: a byte that waits for the scan can have its answer after the answer
/// to a later choice. The later choice stays selected.
#[test]
fn a_late_byte_does_not_replace_a_later_choice() {
    for (choice, index) in [
        (Input::GoTo("0".into()), 0),
        (Input::RowClicked(2), 2),
        (Input::Move(Step::End), 199),
    ] {
        let (mut analysis, engine) = opened(200);
        let waiting = analysis.input(Input::GoTo((150 * 9).to_string()));
        let effects = analysis.input(choice);
        engine.settle(&mut analysis, effects);
        let chosen = selected(&analysis);
        assert_eq!(chosen.map(|(at, _)| at), Some(index));
        engine.settle(&mut analysis, waiting);
        assert_eq!(selected(&analysis), chosen);
    }
}
