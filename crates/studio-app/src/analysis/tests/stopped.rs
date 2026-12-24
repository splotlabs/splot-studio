// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The answer to a request that Studio stopped. The engine closes a document
//! when it finds that its source changed, also for a stopped request.

use super::held_pick::{pending_pick, picture};
use super::*;

pub(super) fn failure(code: AnalysisFailure) -> Event {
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

/// #387: a stop of an open does not stop its request. The answer that the
/// file changed fails the document and keeps the canonical path of the
/// file that the open read, for the record of changed files.
#[test]
fn a_cancelled_open_that_finds_a_changed_file_keeps_its_file() {
    let file = WirePath::Utf8("/media/real.obu".into());
    let mut analysis = Analysis::new();
    let open = analysis.input(Input::Open(vec![PathBuf::from("/media/link.obu")]));
    let _ = analysis.input(Input::CancelDocument(0));
    assert_eq!(*doc(&analysis).phase(), Phase::Cancelling);
    let _ = analysis.event(
        open[0].request_id,
        Event::AnalysisFailed {
            file: Some(file.clone()),
            document: 1,
            code: AnalysisFailure::SourceChanged,
            message: "The file changed.".into(),
        },
    );
    assert!(doc(&analysis).changed_on_disk());
    assert_eq!(doc(&analysis).file(), Some(&file));
}

pub(super) fn pending_statistics() -> (Analysis, u64) {
    use studio_domain::layers::{LayerDecodeSelection, LayerScope};
    let (mut analysis, _) = opened(40);
    let policy = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    analysis.documents[0].layers.select(policy);
    let scan = analysis.input(Input::TimelineBuild)[0].request_id;
    let mut event = timeline_finished();
    if let Event::AnalysisIdentityScanned { summary, .. } = &mut event {
        summary.selection = policy;
        summary.matches_structure = true;
        summary.digest = Some(studio_domain::analysis::SourceDigest {
            bytes: summary.fingerprint.len,
            sha256: "0".repeat(64),
        });
    }
    let _ = analysis.event(scan, event);
    let effects = analysis.input(Input::Statistics(StatisticsInput::Read(
        studio_domain::statistics::CapturePolicy::default(),
        studio_domain::statistics::BlockFilter::default(),
    )));
    let job = effects[0].request_id;
    (analysis, job)
}

#[test]
fn fatal_statistics_replies_clear_the_query_and_pending_request() {
    for code in [
        AnalysisFailure::SourceChanged,
        AnalysisFailure::UnknownDocument,
    ] {
        let (mut analysis, job) = pending_statistics();
        let _ = analysis.event(job, failure(code));
        let view = &doc(&analysis).timeline.statistics;
        assert!(view.pending.is_none() && view.key.is_none());
        assert!(matches!(doc(&analysis).phase(), Phase::Failed { .. }));
    }
}

#[test]
fn statistics_drop_progress_after_a_policy_change_but_keep_source_failures() {
    let (mut analysis, job) = pending_statistics();
    let progress = || Event::StatisticsProgress {
        frames: 1,
        selected: 9,
    };
    let _ = analysis.event(job, progress());
    assert!(doc(&analysis).timeline.statistics.running());
    assert!(doc(&analysis).timeline.statistics.notice.contains("1 of 9"));
    analysis.documents[0].layers.shown = true;
    let changed_policy = analysis.input(Input::Layer(LayerInput::DecodeDefault));
    assert!(
        changed_policy
            .iter()
            .any(|e| matches!(e.command, Command::StatisticsCancel {job: id,..} if id == job))
    );
    let _ = analysis.event(job, progress());
    assert!(doc(&analysis).timeline.statistics.key.is_none());
    assert_eq!(doc(&analysis).timeline.statistics.notice, "");
    let _ = analysis.event(job, failure(AnalysisFailure::SourceChanged));
    assert!(changed(&analysis));
}

pub(super) fn statistics_reply(analysis: &Analysis, cancelled: bool) -> Event {
    use studio_domain::statistics::{
        Costs, FileAccounting, HitCounts, Statistics, StatisticsEnd, ToolCounts,
    };
    use studio_domain::timeline::TimelineFileBytes;

    let view = &doc(analysis).timeline.statistics;
    let key = view.key.clone().unwrap_or_else(|| unreachable!());
    let file = key.digest.bytes;
    let hits = if cancelled {
        HitCounts::default()
    } else {
        HitCounts {
            examined: 1,
            matched: 1,
            retained: 1,
            unknown: 0,
        }
    };
    Event::StatisticsReady {
        report: Box::new(Statistics {
            key,
            bytes: FileAccounting {
                timeline: TimelineFileBytes {
                    file,
                    obu: file,
                    assigned_obu: file,
                    unassigned_obu: 0,
                    framing: 0,
                    unclassified: 0,
                },
                wrapper: 0,
                prefixes: 0,
                headers: 40,
                payloads: file - 40,
            },
            coded: view.coded,
            outputs: 3,
            frames: Vec::new(),
            shared: ToolCounts::default(),
            luma: ToolCounts::default(),
            chroma: ToolCounts::default(),
            records: hits.examined,
            costs: Costs::default(),
            end: if cancelled {
                StatisticsEnd::Cancelled
            } else {
                StatisticsEnd::CaptureStopped
            },
            hits: Some(hits),
        }),
    }
}

#[test]
fn cancellation_before_the_first_frame_keeps_only_the_partial_report() {
    use studio_domain::statistics::{StatisticsCoverage, StatisticsEnd};
    let (mut analysis, job) = pending_statistics();
    let cancel = analysis.input(Input::Statistics(StatisticsInput::Cancel));
    assert!(
        matches!(cancel[0].command, Command::StatisticsCancel {job: original, ..} if original == job)
    );
    let _ = analysis.event(cancel[0].request_id, Event::CancelRequested);
    let reply = statistics_reply(&analysis, true);
    assert_eq!(analysis.event(job, reply).len(), 0);
    let view = &doc(&analysis).timeline.statistics;
    assert!(!view.stopping && view.pending.is_none() && view.page.is_none());
    let report = view.report.as_ref().unwrap_or_else(|| unreachable!());
    assert_eq!(report.end, StatisticsEnd::Cancelled);
    assert_eq!(report.coverage(), StatisticsCoverage::Partial);
    assert_eq!(report.frames.len(), 0);
    assert_eq!(
        analysis
            .input(Input::Statistics(StatisticsInput::Select(0)))
            .len(),
        0
    );
}

/// #542: the first picture becomes the selection of a new file. It does not
/// take the place of a byte that the user asked for and that has no element.
#[test]
fn a_refused_byte_does_not_select_the_first_picture() {
    let first_picture = |goto: Option<&str>| {
        let (mut analysis, _) = opened(6);
        start_timeline(&mut analysis);
        analysis.documents[0].auto_init = super::document::AutoInit::SelectFirstPicture;
        for effect in goto.map_or_else(Vec::new, |byte| analysis.input(Input::GoTo(byte.into()))) {
            let _ = analysis.event(effect.request_id, failure(AnalysisFailure::InvalidRequest));
        }
        let shown = picture(&analysis, 0, 64);
        let effects = analysis.sync_shown_picture(Some(shown));
        assert!(!doc(&analysis).selection_pending());
        assert_eq!(doc(&analysis).notice().is_some(), goto.is_some());
        commands(&effects)
            .iter()
            .any(|command| matches!(command, Command::AnalysisTimelineLocate { .. }))
    };
    assert!(first_picture(None));
    assert!(!first_picture(Some("20")));
    assert!(!first_picture(Some("not a byte")));
}

/// A request that waited for the scan is answered after the open failed. The
/// document keeps the reason of the open.
#[test]
fn a_late_answer_keeps_why_the_open_failed() {
    let mut analysis = Analysis::new();
    let open = analysis.input(Input::Open(vec![PathBuf::from("/media/long.obu")]));
    let mut partial = summary(4);
    partial.outcome = ScanOutcome::Scanning;
    let _ = analysis.event(
        open[0].request_id,
        Event::AnalysisOpenProgress {
            file: None,
            document: 1,
            summary: Box::new(partial),
        },
    );
    let locate = analysis.input(Input::GoTo("20".into()));
    let _ = analysis.event(open[0].request_id, failure(AnalysisFailure::Io));
    let failed = doc(&analysis).phase().clone();
    assert!(
        matches!(&failed, Phase::Failed { message, .. } if message == "the engine refused the request"),
        "{failed:?}"
    );
    for effect in locate {
        let _ = analysis.event(effect.request_id, failure(AnalysisFailure::UnknownDocument));
    }
    assert_eq!(doc(&analysis).phase(), &failed);
}
