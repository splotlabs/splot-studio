// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Identity by content: a view and a bookmark apply to a file with the same
//! digest wherever it is, and to no other file. The documents of an opened
//! investigation replace the open ones.

use std::path::Path;

use studio_domain::analysis::SourceDigest;

use crate::recovery::{Disk, Kind, RestoredView};

use super::*;

/// A disk where every path is a file with this size and modification time.
struct Stat(SourceFingerprint);

impl Disk for Stat {
    fn kind(&self, _: &std::path::Path) -> Kind {
        Kind::File
    }

    fn fingerprint(&self, _: &std::path::Path) -> Option<SourceFingerprint> {
        Some(self.0)
    }
}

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
    let effects = analysis.read_shown(&Stat(summary.fingerprint));
    let [open] = &effects[..] else {
        unreachable!("one open, not {effects:?}")
    };
    let Command::AnalysisOpenProgressive { document, .. } = open.command else {
        unreachable!("{open:?}")
    };
    let effects = analysis.event(open.request_id, Event::AnalysisOpened { document, summary });
    engine.settle(analysis, effects);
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

    // Another size cannot be the same content: no read is needed to know.
    let mut analysis = restored(moved());
    assert_eq!(analysis.read_shown(&Stat(summary(120).fingerprint)), []);
    assert!(matches!(doc(&analysis).phase(), Phase::Changed { .. }));

    // Without a recorded digest, a new modification time is a change.
    let mut old = moved();
    if let Some(restore) = &mut old.restore {
        restore.digest = None;
    }
    let mut analysis = restored(old);
    assert_eq!(analysis.read_shown(&Stat(summary(200).fingerprint)), []);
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
    let effects = analysis.read_shown(&Stat(summary(200).fingerprint));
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
            document: 1,
            summary: read(100, digest("ab", 1800)),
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
            .is_some_and(|n| n.contains("output 5") && n.contains("Build the timeline")),
        "{:?}",
        doc(&analysis).notice()
    );

    // A byte that the file does not have selects nothing.
    let effects = analysis.go_to_place(1800, None);
    assert_eq!(effects, []);
    assert_eq!(selected(&analysis).map(|s| s.0), Some(10));
    assert!(doc(&analysis).notice().is_some());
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

#[test]
fn a_compared_output_of_a_changed_file_is_not_selected() {
    let (mut analysis, _) = opened(40);
    let changed = SourceFingerprint {
        modified: Some((9, 0)),
        ..summary(40).fingerprint
    };
    let effects = analysis.open_output(
        Path::new("/media/clip.obu"),
        Origin::File,
        compared(changed),
    );
    assert_eq!(effects, []);
    assert!(
        doc(&analysis)
            .notice()
            .is_some_and(|n| n.contains("changed after Compare read it")),
        "{:?}",
        doc(&analysis).notice()
    );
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
