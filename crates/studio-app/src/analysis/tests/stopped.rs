// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The answer to a request that Studio stopped. The engine closes a document
//! when it finds that its source changed, also for a stopped request.

use super::held_pick::pending_pick;
use super::*;

fn failure(code: AnalysisFailure) -> Event {
    Event::AnalysisFailed {
        file: None,
        document: 1,
        code,
        message: "the engine refused the request".into(),
    }
}

/// Whether the document failed as a changed file.
fn changed(analysis: &Analysis) -> bool {
    doc(analysis).changed_on_disk()
        && matches!(
            doc(analysis).phase(),
            Phase::Failed {
                message,
                by: ReadEnd::SourceChanged,
            } if message.contains("changed or was replaced")
        )
}

/// The capture of a pick is pending when the file changes. A stop of the
/// capture does not hide the change that the engine finds for it.
#[test]
fn a_stopped_capture_that_finds_a_changed_file_fails_the_document() {
    let (mut analysis, capture) = pending_pick();
    // A locate that the engine answers after it closed the document.
    let locate = analysis.input(Input::ByteClicked(3));
    let [
        Effect {
            request_id: locate,
            command: Command::AnalysisLocate { .. },
        },
    ] = locate[..]
    else {
        unreachable!("no locate: {locate:?}");
    };
    let stop = analysis.change_overlay(BlockOverlayInput::Stop, None, None, None);
    let [
        Effect {
            request_id: cancel,
            command: Command::AnalysisCancelBlocks { blocks, .. },
        },
    ] = &stop[..]
    else {
        unreachable!("the stop did not cancel the capture: {stop:?}");
    };
    assert_eq!(*blocks, capture);
    let _ = analysis.event(capture, failure(AnalysisFailure::SourceChanged));
    assert!(changed(&analysis), "{:?}", doc(&analysis).phase());
    // The engine closed the document. It does not know the later requests.
    for request in [locate, *cancel] {
        let _ = analysis.event(request, failure(AnalysisFailure::UnknownDocument));
        assert!(changed(&analysis), "{:?}", doc(&analysis).phase());
    }
}

/// Each other answer of a stopped request stays ignored.
#[test]
fn other_answers_of_a_stopped_capture_are_ignored() {
    for code in [
        AnalysisFailure::Cancelled,
        AnalysisFailure::Io,
        AnalysisFailure::UnknownDocument,
    ] {
        let (mut analysis, capture) = pending_pick();
        let _ = analysis.change_overlay(BlockOverlayInput::Stop, None, None, None);
        let _ = analysis.event(capture, failure(code));
        assert!(
            matches!(doc(&analysis).phase(), Phase::Open(_)),
            "{code:?}: {:?}",
            doc(&analysis).phase()
        );
        assert!(doc(&analysis).notice().is_none(), "{code:?}");
        // One answer per request: a second one is not taken as a change.
        let _ = analysis.event(capture, failure(AnalysisFailure::SourceChanged));
        assert!(!doc(&analysis).changed_on_disk(), "{code:?}");
    }
}
