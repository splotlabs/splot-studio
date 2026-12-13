// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Session tests of the record of changed files: each writer hides every
//! reader's evidence of the file, and only a later read clears it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::metrics::MetricEnd;
use studio_domain::compare::scan::{SCAN_SCHEMA, ScanEnd, ScanOutcome, ScanRequest, ScanResult};
use studio_domain::compare::{AlignmentBasis, EvidenceIdentity, SideFiles};
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, PictureBox, PictureFailure};
use studio_domain::protocol::{Command, Event};

use super::super::Session;
use crate::analysis::Input as AnalysisInput;
use crate::compare::pictures::{self, Effect as PictureEffect, Input as PictureInput};
use crate::compare::tests::{
    begin_import_again, fail_import_again, finish_encode_read, finish_import_again, import_again,
    import_again_retargeted, import_reference_as, imported_reference_pair, layered_pair,
    read_layered_pair_again, replace_b_as, select_b_point, start_encode_read,
};
use crate::compare::{Compare, Input, Status};
use crate::metrics::tests::{compared, measured, row};
use crate::metrics::{Effect as MetricsEffect, SavedMetrics};
use crate::preview::{Input as PreviewInput, Scene, Subject};
use crate::state::AppState;

/// A session that shows `compare`. Compare is not the shown workspace, so
/// the picture area asks for no process that this test cannot start.
fn session_with(compare: Compare) -> Session {
    let mut session = Session::new(
        AppState::default(),
        Err("No engine in this test.".into()),
        Arc::new(|_, _| {}),
        None,
    );
    session.compare = compare;
    session
}

fn identity(session: &Session) -> EvidenceIdentity {
    match session.compare.status() {
        Status::Ready(pair) => pair
            .identity()
            .unwrap_or_else(|| unreachable!("no identity")),
        other => unreachable!("{other:?}"),
    }
}

/// The canonical paths of the files of the shown pair: the files that a
/// read of the engine opens.
fn read_files(session: &Session) -> SideFiles {
    match session.compare.status() {
        Status::Ready(pair) => pair.files(),
        other => unreachable!("{other:?}"),
    }
}

/// Measures all `pairs` of the shown pair to the end. Gives the ended
/// measurement.
fn measure_to_the_end(session: &mut Session, pairs: u64) -> Option<SavedMetrics> {
    let rows: Vec<_> = (0..pairs).map(|n| row(n, [n, 0, 0])).collect();
    session.metrics = measured(&session.compare, &rows, Some(MetricEnd::Complete));
    session.metrics.saved().cloned()
}

/// Starts a measurement of the shown pair as the session does. Gives its id.
fn start_measurement(session: &mut Session) -> u64 {
    let Status::Ready(pair) = session.compare.status() else {
        unreachable!("the pair is ready");
    };
    match session
        .metrics
        .measure(Some(pair), &mut session.changed_files)
        .as_slice()
    {
        [MetricsEffect::Start(id, _)] => *id,
        other => unreachable!("{other:?}"),
    }
}

/// The engine ends measurement `id`: an input changed.
fn input_changed(session: &mut Session, id: u64) {
    let files = read_files(session);
    let _ = session.metrics_event(
        id,
        Event::CompareMeasured {
            files,
            measured: 0,
            end: MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                message: "Side B: The document changed.".into(),
            },
            vmaf_runtime: None,
        },
    );
}

/// The picture views ask for the first picture of the shown pair, and the
/// engine answers that a file changed. The answer takes the path of a
/// delivery.
fn picture_finds_a_change(session: &mut Session) {
    let Status::Ready(pair) = session.compare.status() else {
        unreachable!("the pair is ready");
    };
    let area = &mut session.compare_pictures;
    let mut asked = area.input(PictureInput::Resized {
        width: 716,
        height: 403,
        gap: 4,
    });
    asked.extend(area.sync(Some(pair), true, &session.changed_files));
    let generation = asked
        .iter()
        .find_map(|effect| match effect {
            PictureEffect::Send(_, Command::ComparePictures { generation, .. }) => {
                Some(*generation)
            }
            PictureEffect::Send(..) | PictureEffect::Release => None,
        })
        .unwrap_or_else(|| unreachable!("no picture request"));
    let effects = area.unavailable(
        generation,
        PictureFailure::SourceChanged,
        "changed",
        (None, None),
    );
    let _ = session.picture_answer(effects);
    assert!(session.compare_pictures.changed());
}

/// No evidence of the shown pair applies: no scores, no export and no
/// picture.
fn unavailable(session: &Session, what: &str) {
    assert!(session.metrics.saved().is_none(), "{what}");
    assert!(session.metrics.measurement().is_none(), "{what}");
    assert!(!session.metrics.can_export(), "{what}");
    assert!(session.compare_pictures.changed(), "{what}");
    let shown = pictures::view(&session.compare_pictures);
    assert!(
        shown.message.starts_with("A file changed"),
        "{what}: {}",
        shown.message
    );
}

/// A verified scan of the shown pair that found no difference.
fn verified_scan(session: &Session) -> ScanResult {
    let Status::Ready(pair) = session.compare.status() else {
        unreachable!("the pair is ready");
    };
    let ScanRequest { metrics, .. } =
        ScanRequest::of(pair).unwrap_or_else(|why| unreachable!("{why}"));
    let pairs = metrics.coverage.pairs;
    ScanResult {
        schema: SCAN_SCHEMA,
        format: metrics.format,
        coverage: metrics.coverage,
        scanned_pairs: pairs,
        scanned_samples: pairs * metrics.format.plane_samples().iter().sum::<u64>(),
        identity: metrics.identity,
        outcome: ScanOutcome::NoMismatch,
    }
}

/// A change report, then a policy edit and back. The policy is no part of
/// a file, so the scores and the pictures of the measured pair stay
/// unavailable until a read that started after the report verifies the files.
#[test]
fn a_policy_edit_and_back_keeps_the_evidence_of_a_changed_file_unavailable() {
    let mut session = session_with(imported_reference_pair());
    session.compare.set_grain(GrainPolicy::Apply);
    session
        .compare
        .set_basis(AlignmentBasis::AssumedOffset { offset: 0 });
    let kept = measure_to_the_end(&mut session, 5);
    picture_finds_a_change(&mut session);
    unavailable(&session, "the report");
    for (edit, back) in [
        (Input::Grain(false), Input::Grain(true)),
        (Input::Offset(1), Input::Offset(0)),
    ] {
        let (edited, restored) = (format!("{edit:?}"), format!("{back:?}"));
        session.compare_input(edit, Instant::now());
        unavailable(&session, &edited);
        session.compare_input(back, Instant::now());
        unavailable(&session, &restored);
    }
    // An import of the same files that starts after the report verifies them.
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert!(!session.compare_pictures.changed());
    assert_eq!(session.metrics.saved().cloned(), kept);
    assert_eq!(session.metrics.notice(), None);
}

/// A change report, then another operating point of side B and back. The
/// reads verify side B again but not side A, so the scores of the measured
/// point stay unavailable until both files are read again.
#[test]
fn an_operating_point_change_and_back_keeps_the_evidence_of_a_changed_file_unavailable() {
    let mut session = session_with(layered_pair());
    let ticket = session.changed_files.start();
    let effects = select_b_point(&mut session.compare, 0, ticket);
    let _ = session.perform_compare(effects);
    let measured_identity = identity(&session);
    let kept = measure_to_the_end(&mut session, 12);
    picture_finds_a_change(&mut session);
    unavailable(&session, "the report");
    for index in [1, 0] {
        let ticket = session.changed_files.start();
        let effects = select_b_point(&mut session.compare, index, ticket);
        let _ = session.perform_compare(effects);
        unavailable(&session, &format!("point {index}"));
    }
    assert_eq!(identity(&session), measured_identity);
    let ticket = session.changed_files.start();
    let effects = read_layered_pair_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert_eq!(identity(&session), measured_identity);
    assert!(!session.compare_pictures.changed());
    assert_eq!(session.metrics.saved().cloned(), kept);
}

/// A measurement finds a changed input while an import of the same files
/// runs. The import read the files, but the report came during its read:
/// the evidence of the files stays unavailable, also the earlier scores of
/// another policy.
#[test]
fn a_measurement_that_finds_a_change_during_an_import_keeps_the_evidence_unavailable() {
    let mut session = session_with(imported_reference_pair());
    session
        .compare
        .set_basis(AlignmentBasis::AssumedOffset { offset: 0 });
    let kept = measure_to_the_end(&mut session, 5);
    session.compare_input(Input::Offset(1), Instant::now());
    assert!(session.metrics.saved().is_none(), "another policy");
    let id = start_measurement(&mut session);
    let ticket = session.changed_files.start();
    let second = begin_import_again(&mut session.compare, ticket);
    input_changed(&mut session, id);
    let effects = finish_import_again(&mut session.compare, &second);
    let _ = session.perform_compare(effects);
    // The record tells the picture area: no picture view had to find it.
    unavailable(&session, "the import");
    session.compare_input(Input::Offset(0), Instant::now());
    unavailable(&session, "the measured policy");
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert!(!session.compare_pictures.changed());
    assert_eq!(session.metrics.saved().cloned(), kept);
}

/// An import that Studio refuses because side B does not match its accepted
/// digest, and a side B replacement refused because side A does not: the
/// refusal names a file of the accepted pair, so the scores, the export and
/// the pictures of the pair are unavailable. A later read gives them back.
#[test]
fn a_refused_read_that_finds_a_changed_accepted_file_hides_its_evidence() {
    for what in ["import", "side B"] {
        let mut session = session_with(imported_reference_pair());
        let accepted = session.compare.saved();
        let kept = measure_to_the_end(&mut session, 5);
        assert!(session.metrics.can_export(), "{what}");
        let effects = if what == "import" {
            import_reference_as(&mut session.compare, "other.y4m", "cc", "zz", 0)
        } else {
            replace_b_as(&mut session.compare, "new.obu", "dd", "zz", 0)
        };
        let _ = session.perform_compare(effects);
        assert_eq!(session.compare.saved(), accepted, "{what}");
        unavailable(&session, what);
        let ticket = session.changed_files.start();
        let effects = import_again(&mut session.compare, ticket);
        let _ = session.perform_compare(effects);
        assert!(!session.compare_pictures.changed(), "{what}");
        assert_eq!(session.metrics.saved().cloned(), kept, "{what}");
    }
}

/// A check that verified both files while a report came does not say that
/// the files did not change, and the evidence stays unavailable. A check
/// that starts after the report gives it back.
#[test]
fn a_report_during_a_check_keeps_the_evidence_unavailable() {
    let mut compare = Compare::default();
    let first = start_encode_read(&mut compare, 0);
    let _ = finish_encode_read(&mut compare, first);
    let mut session = session_with(compare);
    let kept = measure_to_the_end(&mut session, 5);
    let ticket = session.changed_files.start();
    let check = start_encode_read(&mut session.compare, ticket);
    picture_finds_a_change(&mut session);
    let effects = finish_encode_read(&mut session.compare, check);
    let _ = session.perform_compare(effects);
    unavailable(&session, "the check");
    assert_eq!(session.compare.notice(), None);
    assert!(
        session
            .compare
            .outcome()
            .is_some_and(|outcome| outcome.contains("changed while Studio checked them")),
        "{:?}",
        session.compare.outcome()
    );
    let ticket = session.changed_files.start();
    let check = start_encode_read(&mut session.compare, ticket);
    let effects = finish_encode_read(&mut session.compare, check);
    let _ = session.perform_compare(effects);
    assert!(!session.compare_pictures.changed());
    assert_eq!(session.metrics.saved().cloned(), kept);
    assert_eq!(
        session.compare.notice(),
        Some("Studio read both files again. They did not change.")
    );
}

/// A report before a scan does not hold the scan back: the scan reads the
/// files after the report, and its verification clears the report. The
/// result stays when the readers sync again. A report after the scan, here
/// a measurement that finds a changed input, drops the result.
#[test]
fn a_verified_scan_clears_only_the_reports_before_it() {
    let mut session = session_with(compared((4, 10), (4, 10)));
    picture_finds_a_change(&mut session);
    let _ = session.find_first_difference();
    let result = verified_scan(&session);
    let _ = session.finish_difference(
        ScanEnd::Verified {
            result: Box::new(result.clone()),
        },
        &read_files(&session),
    );
    assert_eq!(session.first_difference(), Some(&result));
    assert!(!session.compare_pictures.changed());
    let _ = session.sync_comparison();
    assert_eq!(session.first_difference(), Some(&result));

    let id = start_measurement(&mut session);
    input_changed(&mut session, id);
    assert_eq!(session.first_difference(), None);
    assert_eq!(session.investigation_snapshot().first_difference, None);
    assert!(session.compare_pictures.changed());
}

/// The engine sends the rows of pairs `0..rows` of measurement `id` and
/// then its end, as the session receives them.
fn end_measurement(session: &mut Session, id: u64, rows: u64, end: MetricEnd) {
    for n in 0..rows {
        let _ = session.metrics_event(
            id,
            Event::CompareMetricRows {
                first: n,
                rows: vec![row(n, [n, 0, 0])],
            },
        );
    }
    let files = read_files(session);
    let _ = session.metrics_event(
        id,
        Event::CompareMeasured {
            files,
            measured: rows,
            end,
            vmaf_runtime: None,
        },
    );
}

/// The engine keeps rows only after it checked both digests to the end of
/// the files. A measurement that kept rows verified its files, whatever its
/// end: a report before its start goes, and its scores stay when the
/// readers sync again.
#[test]
fn a_measurement_that_kept_rows_verified_its_files_however_it_ended() {
    let ends = [
        (5, MetricEnd::Complete),
        (2, MetricEnd::Cancelled),
        (
            2,
            MetricEnd::Failed {
                code: AnalysisFailure::Unsupported,
                message: "Side B: Cannot decode.".into(),
            },
        ),
    ];
    for (rows, end) in ends {
        let what = format!("{end:?}");
        let mut session = session_with(imported_reference_pair());
        picture_finds_a_change(&mut session);
        let id = start_measurement(&mut session);
        end_measurement(&mut session, id, rows, end);
        assert!(!session.compare_pictures.changed(), "{what}");
        let saved = session.metrics.saved().cloned();
        assert!(saved.is_some(), "{what}");
        assert!(session.metrics.can_export(), "{what}");
        let _ = session.sync_comparison();
        assert_eq!(session.metrics.saved().cloned(), saved, "{what}");
    }
}

/// A stop before the first row checked no file. The report stays, and the
/// ended measurement goes at once: nothing shows, exports or is saved.
#[test]
fn a_measurement_that_ended_without_rows_verified_nothing() {
    let mut session = session_with(imported_reference_pair());
    picture_finds_a_change(&mut session);
    let id = start_measurement(&mut session);
    end_measurement(&mut session, id, 0, MetricEnd::Cancelled);
    unavailable(&session, "a stop without rows");
}

/// A scan or a Compare read that the engine ends with a changed input is a
/// report about the files of the pair.
#[test]
fn a_scan_or_a_read_that_finds_a_changed_input_hides_the_evidence() {
    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    let _ = session.find_first_difference();
    let _ = session.finish_difference(
        ScanEnd::Failed {
            code: AnalysisFailure::SourceChanged,
            message: "Side B: The file changed.".into(),
        },
        &read_files(&session),
    );
    unavailable(&session, "the scan");

    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    let ticket = session.changed_files.start();
    let effects = fail_import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    unavailable(&session, "the read");
}

/// The notice that a check found the files unchanged goes when a later
/// report says that a file changed.
#[test]
fn a_report_after_a_check_takes_its_notice_back() {
    let mut compare = Compare::default();
    let first = start_encode_read(&mut compare, 0);
    let _ = finish_encode_read(&mut compare, first);
    let mut session = session_with(compare);
    let ticket = session.changed_files.start();
    let check = start_encode_read(&mut session.compare, ticket);
    let effects = finish_encode_read(&mut session.compare, check);
    let _ = session.perform_compare(effects);
    assert_eq!(
        session.compare.notice(),
        Some("Studio read both files again. They did not change.")
    );
    picture_finds_a_change(&mut session);
    assert_eq!(session.compare.notice(), None);
}

/// A kept measurement of the shown policy that a report holds back says why,
/// also when the section showed nothing before.
#[test]
fn a_kept_measurement_that_a_report_holds_back_says_why() {
    let mut session = session_with(imported_reference_pair());
    session
        .compare
        .set_basis(AlignmentBasis::AssumedOffset { offset: 0 });
    let _ = measure_to_the_end(&mut session, 5);
    session.compare_input(Input::Offset(1), Instant::now());
    picture_finds_a_change(&mut session);
    session.compare_input(Input::Offset(0), Instant::now());
    unavailable(&session, "the measured policy");
    assert!(
        session
            .metrics
            .notice()
            .is_some_and(|notice| notice.starts_with("A file changed after Studio read it.")),
        "{:?}",
        session.metrics.notice()
    );
}

/// The investigation report does not call a pair with a changed file
/// verified, and it gives no metrics of it.
#[test]
fn the_report_does_not_call_a_changed_pair_verified() {
    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    assert!(
        session
            .investigation_report()
            .contains("Read and verified in this session.")
    );
    picture_finds_a_change(&mut session);
    let text = session.investigation_report();
    assert!(!text.contains("Read and verified"), "{text}");
    assert!(
        text.contains("Not verified. A file changed after Studio read it. Read the pair again."),
        "{text}"
    );
}

/// The picture view of an Analyze document finds that its file changed.
/// The file is side B of the pair, so the evidence of the pair goes.
#[test]
fn a_changed_analyze_picture_of_a_file_of_the_pair_hides_its_evidence() {
    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    let size = PictureBox::clamped(640, 360);
    let mut asked = session.preview.sync(Scene {
        stage: Some(Subject::Document {
            document: 7,
            path: WirePath::Utf8("/media/old.obu".into()),
            fingerprint: SourceFingerprint {
                len: 600,
                modified: None,
            },
            selection: LayerDecodeSelection::Default,
            digest: Box::new(SourceDigest {
                sha256: "bb".repeat(32),
                bytes: 600,
            }),
        }),
        thumbs: Vec::new(),
    });
    asked.extend(session.preview.input(PreviewInput::Resized {
        stage: size,
        thumb: size,
    }));
    let [open] = asked.as_slice() else {
        unreachable!("{asked:?}");
    };
    let effects = session.preview.unavailable(
        open.request_id,
        PictureFailure::SourceChanged,
        "changed",
        None,
    );
    let _ = session.preview_answer(effects);
    unavailable(&session, "the Analyze picture");
}

/// #387: a picture answer that finds the file of an Analyze document
/// changed reports that file only when the picture read opened the file
/// that the document read. A path that names another file now is no
/// report on that other file.
#[test]
fn a_changed_analyze_picture_reports_only_the_file_that_the_document_read() {
    let read = WirePath::Utf8("/media/a.obu".into());
    let picture_opens = |opened: &WirePath| {
        let mut session = session_with(imported_reference_pair());
        let effects = session
            .analysis
            .input(AnalysisInput::Open(vec![PathBuf::from("/media/link.obu")]));
        let (request, document) = effects
            .iter()
            .find_map(|effect| match effect.command {
                Command::AnalysisOpenProgressive { document, .. } => {
                    Some((effect.request_id, document))
                }
                _ => None,
            })
            .unwrap_or_else(|| unreachable!("{effects:?}"));
        let summary = crate::analysis::tests::summary(4);
        let fingerprint = summary.fingerprint;
        analyze_answer(
            &mut session,
            request,
            Event::AnalysisOpened {
                file: Some(read.clone()),
                document,
                summary: Box::new(summary),
            },
        );
        assert_eq!(session.analysis.documents()[0].file(), Some(&read));
        let size = PictureBox::clamped(640, 360);
        let mut asked = session.preview.sync(Scene {
            stage: Some(Subject::Document {
                document,
                path: WirePath::Utf8("/media/link.obu".into()),
                fingerprint,
                selection: LayerDecodeSelection::Default,
                digest: Box::new(SourceDigest {
                    sha256: "aa".repeat(32),
                    bytes: fingerprint.len,
                }),
            }),
            thumbs: Vec::new(),
        });
        asked.extend(session.preview.input(PreviewInput::Resized {
            stage: size,
            thumb: size,
        }));
        let [open] = asked.as_slice() else {
            unreachable!("{asked:?}");
        };
        let effects = session.preview.unavailable(
            open.request_id,
            PictureFailure::SourceChanged,
            "changed",
            Some(opened.clone()),
        );
        let _ = session.preview_answer(effects);
        session
    };
    let session = picture_opens(&read);
    assert!(
        session.changed_files.reported(&read),
        "the file of the document"
    );
    let other = WirePath::Utf8("/media/b.obu".into());
    let session = picture_opens(&other);
    assert!(!session.changed_files.reported(&other), "another file");
    assert!(
        !session.changed_files.reported(&read),
        "no read of the file"
    );
}

/// Opens `/media/old.obu` in Analyze. Gives the request and the document of
/// the read.
fn open_in_analyze(session: &mut Session) -> (u64, u64) {
    let effects = session
        .analysis
        .input(AnalysisInput::Open(vec![PathBuf::from("/media/old.obu")]));
    effects
        .iter()
        .find_map(|effect| match effect.command {
            Command::AnalysisOpenProgressive { document, .. } => {
                Some((effect.request_id, document))
            }
            _ => None,
        })
        .unwrap_or_else(|| unreachable!("{effects:?}"))
}

/// The engine answers request `request` of Analyze. The session gives what
/// the documents found to the record, as it does for each delivery.
fn analyze_answer(session: &mut Session, request: u64, event: Event) {
    let before = session.analyze_findings();
    let _ = session.analysis.event(request, event);
    let _ = session.analyze_found(&before);
}

/// An Analyze document that holds another file than it expects compares
/// the file with its own baseline, not with the read of Compare. The
/// evidence of the pair stays.
#[test]
fn an_analyze_document_of_another_file_than_it_expects_is_no_report() {
    let mut session = session_with(imported_reference_pair());
    let kept = measure_to_the_end(&mut session, 5);
    let (request, document) = open_in_analyze(&mut session);
    analyze_answer(
        &mut session,
        request,
        Event::AnalysisChanged {
            file: None,
            document,
            found: SourceFingerprint {
                len: 600,
                modified: None,
            },
        },
    );
    assert!(session.analysis.documents()[0].source_changed());
    assert_eq!(session.metrics.saved().cloned(), kept);
    assert!(!session.compare_pictures.changed());
}

/// #387: an Analyze open that finds another file than it expects names
/// the file at the path. The path of side B names another file now, so the
/// evidence of the pair goes. The same file keeps it.
#[test]
fn an_analyze_document_of_another_file_records_which_file_the_path_names() {
    let answer = |file: &str| {
        let mut session = session_with(imported_reference_pair());
        let kept = measure_to_the_end(&mut session, 5);
        let (request, document) = open_in_analyze(&mut session);
        analyze_answer(
            &mut session,
            request,
            Event::AnalysisChanged {
                file: Some(WirePath::Utf8(file.into())),
                document,
                found: SourceFingerprint {
                    len: 600,
                    modified: None,
                },
            },
        );
        assert_eq!(
            session.analysis.documents()[0].file(),
            Some(&WirePath::Utf8(file.into()))
        );
        (session, kept)
    };
    let (session, kept) = answer("/media/old.obu");
    assert_eq!(session.metrics.saved().cloned(), kept, "the same file");
    let (session, _) = answer("/media/other.obu");
    unavailable(&session, "another file at the path of side B");
    let other = WirePath::Utf8("/media/other.obu".into());
    assert!(
        !session.changed_files.reported(&other),
        "no change of its bytes"
    );
}

/// An Analyze read of the whole file found another digest than the read of
/// Compare, or the engine found that the file changed during its read.
/// Both hide the evidence of the pair.
#[test]
fn an_analyze_read_that_finds_other_bytes_hides_the_evidence() {
    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    let (request, document) = open_in_analyze(&mut session);
    let mut summary = crate::analysis::tests::summary(4);
    summary.fingerprint.len = 600;
    summary.digest = Some(Box::new(SourceDigest {
        sha256: "ff".repeat(32),
        bytes: 600,
    }));
    analyze_answer(
        &mut session,
        request,
        Event::AnalysisOpened {
            file: None,
            document,
            summary: Box::new(summary),
        },
    );
    unavailable(&session, "another digest");

    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    let (request, document) = open_in_analyze(&mut session);
    analyze_answer(
        &mut session,
        request,
        Event::AnalysisFailed {
            file: None,
            document,
            code: AnalysisFailure::SourceChanged,
            message: "The file changed.".into(),
        },
    );
    unavailable(&session, "a change during the read");
}

/// A new read of a file that the engine finds changed is a new report, also
/// when an older failed document of the same path found a change before.
#[test]
fn a_new_analyze_read_that_finds_a_change_reports_it_again() {
    let mut session = session_with(imported_reference_pair());
    let kept = measure_to_the_end(&mut session, 5);
    let changed = |document| Event::AnalysisFailed {
        file: None,
        document,
        code: AnalysisFailure::SourceChanged,
        message: "The file changed.".into(),
    };
    let (request, document) = open_in_analyze(&mut session);
    analyze_answer(&mut session, request, changed(document));
    unavailable(&session, "the first read");
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert_eq!(session.metrics.saved().cloned(), kept);
    let (request, document) = open_in_analyze(&mut session);
    analyze_answer(&mut session, request, changed(document));
    assert_eq!(session.analysis.documents().len(), 2);
    unavailable(&session, "the second read");
}

/// A retry after a report that stops before its first row verified
/// nothing. It does not take the place of the kept scores of the same
/// pair, which come back after a read verifies the files.
#[test]
fn a_retry_that_verified_nothing_keeps_the_earlier_scores() {
    let mut session = session_with(imported_reference_pair());
    let kept = measure_to_the_end(&mut session, 5);
    picture_finds_a_change(&mut session);
    let id = start_measurement(&mut session);
    end_measurement(&mut session, id, 0, MetricEnd::Cancelled);
    unavailable(&session, "the retry");
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert_eq!(session.metrics.saved().cloned(), kept);
}

/// Item 13 of #383: a changed file hides the first-difference result and
/// does not drop it. A read that verifies the same bytes gives it back with
/// its text. Another comparison drops it.
#[test]
fn a_first_difference_that_a_changed_file_hid_comes_back_after_a_verifying_read() {
    let scanned = || {
        let mut session = session_with(imported_reference_pair());
        let _ = session.find_first_difference();
        let result = verified_scan(&session);
        let _ = session.finish_difference(
            ScanEnd::Verified {
                result: Box::new(result.clone()),
            },
            &read_files(&session),
        );
        assert_eq!(session.first_difference(), Some(&result));
        (session, result)
    };
    let (mut session, result) = scanned();
    let said = session.difference_message().to_owned();
    picture_finds_a_change(&mut session);
    assert_eq!(session.first_difference(), None);
    assert_eq!(session.investigation_snapshot().first_difference, None);
    assert!(session.difference_message().starts_with("A file changed"));
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert_eq!(session.first_difference(), Some(&result));
    assert_eq!(session.difference_message(), said);

    // Another policy is another comparison: the hidden result goes.
    let (mut session, _) = scanned();
    picture_finds_a_change(&mut session);
    session.compare_input(Input::Grain(true), Instant::now());
    session.compare_input(Input::Grain(false), Instant::now());
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert_eq!(session.first_difference(), None);
    assert_eq!(
        session.difference_message(),
        "The comparison changed. Scan again."
    );
}

/// #387: a first-difference result checks the files that its scan read.
/// A read that finds the path of side B naming a copy of the same bytes
/// hides the result, also when the copy has no report.
#[test]
fn a_first_difference_checks_the_files_that_its_scan_read() {
    let mut session = session_with(imported_reference_pair());
    let _ = session.find_first_difference();
    let result = verified_scan(&session);
    let _ = session.finish_difference(
        ScanEnd::Verified {
            result: Box::new(result.clone()),
        },
        &read_files(&session),
    );
    assert_eq!(session.first_difference(), Some(&result));
    let ticket = session.changed_files.start();
    let effects = import_again_retargeted(&mut session.compare, "/media/copy.obu", ticket);
    let _ = session.perform_compare(effects);
    assert_eq!(
        read_files(&session)[1],
        Some(WirePath::Utf8("/media/copy.obu".into()))
    );
    assert_eq!(session.first_difference(), None);

    // A running scan stops when the path of side B names the copy.
    let mut session = session_with(imported_reference_pair());
    let _ = session.find_first_difference();
    let ticket = session.changed_files.start();
    let effects = import_again_retargeted(&mut session.compare, "/media/copy.obu", ticket);
    let _ = session.perform_compare(effects);
    assert!(
        session.difference_message().starts_with("A file changed"),
        "{}",
        session.difference_message()
    );
}

/// #387: a scan that read another file than the comparison, because a
/// path moved before the scan read it, ends as a failure that says so. Its
/// result is not shown.
#[test]
fn a_scan_of_another_file_than_the_comparison_fails() {
    let mut session = session_with(imported_reference_pair());
    let _ = session.find_first_difference();
    let result = verified_scan(&session);
    let [a, _] = read_files(&session);
    let _ = session.finish_difference(
        ScanEnd::Verified {
            result: Box::new(result),
        },
        &[a, Some(WirePath::Utf8("/media/copy.obu".into()))],
    );
    assert_eq!(session.first_difference(), None);
    assert!(
        session
            .difference_message()
            .starts_with("A file of the comparison is not the file that the scan read."),
        "{}",
        session.difference_message()
    );
}

/// Item 15 of #383: a verified end of a scan that comes after the user
/// stopped the scan still verified the files.
#[test]
fn a_verified_scan_end_after_a_stop_verifies_its_files() {
    let mut session = session_with(imported_reference_pair());
    let kept = measure_to_the_end(&mut session, 5);
    picture_finds_a_change(&mut session);
    unavailable(&session, "the report");
    let _ = session.find_first_difference();
    let result = verified_scan(&session);
    session.set_difference_state(
        crate::jobs::State::Cancelling,
        "Studio stops the scan.".into(),
    );
    let _ = session.finish_difference(
        ScanEnd::Verified {
            result: Box::new(result),
        },
        &read_files(&session),
    );
    assert_eq!(session.difference_message(), "The scan stopped.");
    assert_eq!(session.first_difference(), None);
    assert!(!session.compare_pictures.changed());
    assert_eq!(session.metrics.saved().cloned(), kept);
}

/// Item 17 of #383 and its review: each Analyze read has the tick at which
/// the session sent it. The engine can queue it, so other bytes that it
/// found count as a change at its end, also against a read that verified
/// the files while it waited.
#[test]
fn an_analyze_read_counts_over_the_whole_time_of_its_read() {
    let other_digest = |document| {
        let mut summary = crate::analysis::tests::summary(4);
        summary.fingerprint.len = 600;
        summary.digest = Some(Box::new(SourceDigest {
            sha256: "ff".repeat(32),
            bytes: 600,
        }));
        Event::AnalysisOpened {
            file: None,
            document,
            summary: Box::new(summary),
        }
    };

    // The session takes the tick when it sends the read to the engine.
    let mut session = session_with(imported_reference_pair());
    let effects = session
        .analysis
        .input(AnalysisInput::Open(vec![PathBuf::from("/media/old.obu")]));
    let before = session.changed_files.start();
    session.send_inspect(effects);
    let [(_, tick)] = session.analyze_reads[..] else {
        unreachable!("{:?}", session.analyze_reads);
    };
    assert_eq!(tick, before + 1);

    // A read that the engine queued before the import that verified the
    // files, and that read the file after a change: it ends with other bytes.
    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    let (request, document) = open_in_analyze(&mut session);
    let started = session.changed_files.start();
    session.analyze_reads.push((document, started));
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    analyze_answer(&mut session, request, other_digest(document));
    assert_eq!(session.analyze_reads, [(document, started)]);
    unavailable(&session, "a queued read with other bytes");

    // A read that started after the last read that verified the files.
    let mut session = session_with(imported_reference_pair());
    let _ = measure_to_the_end(&mut session, 5);
    let (request, document) = open_in_analyze(&mut session);
    let started = session.changed_files.start();
    session.analyze_reads.push((document, started));
    analyze_answer(&mut session, request, other_digest(document));
    unavailable(&session, "a later read");
}

/// Review of #383: Analyze shows a mismatch of the scanned pair and a
/// changed file hides the result. When the result comes back for the same
/// pair, Back to Compare stays. When the comparison changed and the result
/// goes, the way back goes too: it would open the other pair.
#[test]
fn a_dropped_first_difference_takes_the_way_back_from_analyze() {
    use studio_domain::compare::Side;
    use studio_domain::compare::scan::Mismatch;
    use studio_domain::preview::{SamplePlane, SamplePoint};

    let jumped = || {
        let mut session = session_with(imported_reference_pair());
        let _ = session.find_first_difference();
        let mut result = verified_scan(&session);
        // The first sample of the first pair differs.
        result.scanned_pairs = 0;
        result.scanned_samples = 1;
        result.outcome = ScanOutcome::FirstMismatch {
            sample: Mismatch {
                output_a: 0,
                output_b: 0,
                point: SamplePoint {
                    plane: SamplePlane::Y,
                    x: 0,
                    y: 0,
                },
                a: 10,
                b: 11,
                delta: 1,
            },
        };
        let _ = session.finish_difference(
            ScanEnd::Verified {
                result: Box::new(result),
            },
            &read_files(&session),
        );
        let _ = session.analyze_mismatch(Side::B, Instant::now());
        assert!(session.can_return_to_comparison());
        picture_finds_a_change(&mut session);
        session
    };
    // The same pair again: the result and the way back stay.
    let mut session = jumped();
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert!(session.first_difference().is_some());
    assert!(session.can_return_to_comparison());

    // Another comparison: the result and the way back go.
    let mut session = jumped();
    session.compare_input(Input::Grain(true), Instant::now());
    session.compare_input(Input::Grain(false), Instant::now());
    let ticket = session.changed_files.start();
    let effects = import_again(&mut session.compare, ticket);
    let _ = session.perform_compare(effects);
    assert_eq!(session.first_difference(), None);
    assert!(!session.can_return_to_comparison());
}

/// #387: the record keys a file by the canonical path that a read opened.
/// A report under another spelling of a file of the pair hides the
/// evidence of the pair. A report on another file hides nothing, also when
/// it comes under a spelling of a file of the pair: that path names another
/// file now, and that hides the evidence of that path only.
#[test]
fn a_report_under_another_spelling_of_a_file_hides_its_evidence() {
    let fresh = || {
        let mut session = session_with(imported_reference_pair());
        // The reads of the pair verified its files, as in a session.
        let (identity, files) = (identity(&session), read_files(&session));
        let since = session.changed_files.start();
        session
            .changed_files
            .verify_identity(&identity, &files, since);
        let kept = measure_to_the_end(&mut session, 5);
        let _ = session.sync_evidence();
        assert!(session.metrics.saved().is_some());
        (session, kept)
    };
    let [_, b] = read_files(&fresh().0);
    let b = b.unwrap_or_else(|| unreachable!("the read named side B"));
    let spelled = WirePath::Utf8("/media/folder/../old.obu".into());
    assert_ne!(spelled, b, "another spelling of the file of side B");

    // Another spelling, the same file: the evidence goes.
    let (mut session, _) = fresh();
    let _ = session.file_changed(0, &spelled, Some(&b));
    unavailable(&session, "another spelling");

    // Another file at a path that the pair does not use: nothing goes.
    let (mut session, kept) = fresh();
    let other = WirePath::Utf8("/media/other.obu".into());
    let _ = session.file_changed(0, &other, Some(&other));
    assert_eq!(session.metrics.saved().cloned(), kept, "another file");

    // The path of side B, but another file there: the record reports no
    // file. The path of side B names another file, so its evidence goes.
    let (mut session, _) = fresh();
    let identity = identity(&session);
    let _ = session.file_changed(0, identity.b.input.path(), Some(&other));
    assert!(!session.changed_files.reported(&b), "no report on side B");
    assert!(
        !session.changed_files.reported(&other),
        "no report on the other file"
    );
    unavailable(&session, "a moved path");
}
