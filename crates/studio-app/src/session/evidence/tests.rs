// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Session tests of the record of changed files: each writer hides every
//! reader's evidence of the file, and only a later read clears it.

use std::sync::Arc;
use std::time::Instant;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::MetricEnd;
use studio_domain::compare::scan::{SCAN_SCHEMA, ScanEnd, ScanOutcome, ScanRequest, ScanResult};
use studio_domain::compare::{AlignmentBasis, EvidenceIdentity};
use studio_domain::preview::{GrainPolicy, PictureFailure};
use studio_domain::protocol::{Command, Event};

use super::super::Session;
use crate::compare::pictures::{self, Effect as PictureEffect, Input as PictureInput};
use crate::compare::tests::{
    begin_import_again, finish_encode_read, finish_import_again, import_again, import_reference_as,
    imported_reference_pair, layered_pair, read_layered_pair_again, replace_b_as, select_b_point,
    start_encode_read,
};
use crate::compare::{Compare, Input, Status};
use crate::metrics::tests::{compared, measured, row};
use crate::metrics::{Effect as MetricsEffect, SavedMetrics};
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

/// Measures all `pairs` of the shown pair to the end. Gives the ended
/// measurement.
fn measure_to_the_end(session: &mut Session, pairs: u64) -> Option<SavedMetrics> {
    let rows: Vec<_> = (0..pairs).map(|n| row(n, [n, 0, 0])).collect();
    session.metrics = measured(&session.compare, &rows, Some(MetricEnd::Complete));
    session.metrics.saved().cloned()
}

/// Starts a measurement of the shown pair as the session does. Gives its id.
fn start_measurement(session: &mut Session) -> u64 {
    let since = session.changed_files.start();
    let Status::Ready(pair) = session.compare.status() else {
        unreachable!("the pair is ready");
    };
    match session.metrics.measure(Some(pair), since).as_slice() {
        [MetricsEffect::Start(id, _)] => *id,
        other => unreachable!("{other:?}"),
    }
}

/// The engine ends measurement `id`: an input changed.
fn input_changed(session: &mut Session, id: u64) {
    let _ = session.metrics_event(
        id,
        Event::CompareMeasured {
            measured: 0,
            end: MetricEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                message: "Side B: The document changed.".into(),
            },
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
    let effects = area.unavailable(generation, PictureFailure::SourceChanged, "changed");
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
    let _ = session.finish_difference(ScanEnd::Verified {
        result: Box::new(result.clone()),
    });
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
