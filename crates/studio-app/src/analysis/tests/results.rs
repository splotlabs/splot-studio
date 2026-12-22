// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! What happens to the results of a document when a read continues, fails, or
//! has no room in memory.

use studio_domain::statistics::{HitPage, Statistics};

use super::super::evidence::{Pick, Source};
use super::super::memory::{FINDING_BYTES, MAX_RESULT_BYTES};
use super::super::statistics::{History, Query, View};
use super::stopped::{failure, pending_statistics, statistics_reply};
use super::*;

fn view(analysis: &Analysis) -> &View {
    &analysis.documents[0].timeline.statistics
}

fn report(view: &View) -> &Statistics {
    view.report
        .as_deref()
        .unwrap_or_else(|| unreachable!("a report is on screen"))
}

/// A stopped capture with one match, and the request of its page.
fn stopped() -> (Analysis, u64, u64) {
    let (mut analysis, job) = pending_statistics();
    let reply = statistics_reply(&analysis, false);
    let page = analysis.event(job, reply)[0].request_id;
    (analysis, job, page)
}

/// Back to match `selected` of `query`.
fn back(analysis: &mut Analysis, query: Option<Query>, selected: u64) -> Vec<Effect> {
    let mut out = Vec::new();
    let place = query.map(|query| History::Query {
        query,
        selected,
        playback: false,
    });
    analysis.restore_statistics(0, place, &mut out);
    out
}

/// Continues the stopped capture. Returns its query and the new job.
fn continued() -> (Analysis, Option<Query>, u64) {
    let (mut analysis, _, page) = stopped();
    let _ = analysis.event(page, failure(AnalysisFailure::Io));
    let query = view(&analysis).query();
    let effects = analysis.input(Input::Statistics(StatisticsInput::Continue));
    (analysis, query, effects[0].request_id)
}

#[test]
fn a_failed_hit_page_keeps_the_report_and_can_be_read_again() {
    for code in [
        AnalysisFailure::LimitReached,
        AnalysisFailure::Io,
        AnalysisFailure::InvalidRequest,
    ] {
        let (mut analysis, job, page) = stopped();
        let _ = analysis.event(page, failure(code));
        let view = view(&analysis);
        assert_eq!((view.job, view.pending), (Some(job), None));
        assert!(
            view.notice
                .ends_with("the request. Select Retry to read the matches."),
            "{}",
            view.notice
        );
        assert_eq!(report(view).bytes.timeline.file, 360);
        let retry = analysis.input(Input::Statistics(StatisticsInput::Select(0)));
        assert!(
            matches!(retry[0].command, Command::StatisticsPage { job: original, first: 0, .. } if original == job)
        );
        let _ = analysis.event(retry[0].request_id, failure(AnalysisFailure::SourceChanged));
        assert!(doc(&analysis).changed_on_disk());
        assert!(doc(&analysis).timeline.statistics.report.is_none());
    }
    // A page of another query is no reason to lose the report either.
    let (mut analysis, job, page) = stopped();
    let report = report(view(&analysis));
    let other = HitPage {
        job: job + 100,
        key: report.key.clone(),
        coverage: report.hit_coverage(),
        counts: report.hits.unwrap_or_default(),
        first: 0,
        hits: Vec::new(),
    };
    let _ = analysis.event(
        page,
        Event::StatisticsPage {
            page: Box::new(other),
        },
    );
    assert!(view(&analysis).report.is_some());
    assert!(view(&analysis).notice.contains("Select Retry"));
}

/// The engine keeps no results after a failed capture.
#[test]
fn a_failed_continue_offers_only_a_new_run() {
    let (mut analysis, _, job) = continued();
    let _ = analysis.event(job, failure(AnalysisFailure::Io));
    let shown = view(&analysis);
    assert!(shown.report.is_none() && shown.page.is_none());
    assert_eq!((shown.job, shown.pending), (None, None));
    assert!(
        shown
            .notice
            .ends_with("The earlier results are lost. Select Run Again to read them."),
        "{}",
        shown.notice
    );
    assert_eq!(
        analysis.input(Input::Statistics(StatisticsInput::Continue)),
        []
    );
    let key = view(&analysis).key.clone();
    let (policy, filter) = key
        .and_then(|key| Some((key.policy, key.filter?)))
        .unwrap_or_else(|| unreachable!("a query"));
    let again = analysis.input(Input::Statistics(StatisticsInput::Read(policy, filter)));
    assert!(matches!(
        again[0].command,
        Command::Statistics { resume: None, .. }
    ));
}

#[test]
fn back_during_a_continued_capture_leaves_it_running() {
    let (mut analysis, query, job) = continued();
    analysis.documents[0].timeline.statistics.visible = false;
    assert_eq!(back(&mut analysis, query, 0), []);
    assert!(view(&analysis).visible && view(&analysis).running());
    // The user can still stop it.
    let stop = analysis.input(Input::Statistics(StatisticsInput::Cancel));
    assert!(
        matches!(stop[0].command, Command::StatisticsCancel { job: running, .. } if running == job)
    );
}

#[test]
fn back_after_a_continued_capture_finds_the_same_query() {
    let (mut analysis, query, job) = continued();
    let reply = statistics_reply(&analysis, false);
    let _ = analysis.event(job, reply);
    let effects = back(&mut analysis, query, 0);
    assert!(
        matches!(commands(&effects)[..], [Command::StatisticsPage { job: read, .. }] if *read == job),
        "{effects:?}"
    );
    assert!(view(&analysis).visible);
    assert_eq!(doc(&analysis).notice(), None);
}

#[test]
fn a_shorter_list_selects_its_last_match() {
    let (mut analysis, query, job) = continued();
    let _ = back(&mut analysis, query, 500);
    let reply = statistics_reply(&analysis, false);
    let effects = analysis.event(job, reply);
    assert!(
        matches!(
            commands(&effects)[..],
            [Command::StatisticsPage { first: 0, .. }]
        ),
        "{effects:?}"
    );
    assert_eq!(view(&analysis).selected, 0);
}

#[test]
fn a_part_of_the_first_frame_is_progress() {
    let (mut analysis, job) = pending_statistics();
    let _ = analysis.event(
        job,
        Event::StatisticsProgress {
            frames: 0,
            selected: 4,
            pages: 50,
            records: 50,
            frame_records: 100,
        },
    );
    let part = view(&analysis).fraction();
    assert!((part - 0.125).abs() < 0.001, "{part}");
}

/// Opens a second document, which hides the first one.
fn hide(analysis: &mut Analysis) -> Vec<Effect> {
    let effects = analysis.input(Input::Open(vec![PathBuf::from("/media/other.obu")]));
    Engine { rows: stream(4) }.settle(analysis, effects);
    let mut out = Vec::new();
    analysis.trim_results(0, &mut out);
    out
}

fn show_first(analysis: &mut Analysis) -> Vec<Effect> {
    let mut out = analysis.input(Input::Show(0));
    analysis.load_shown_detail(&mut out);
    out
}

fn releases(effects: &[Effect]) -> usize {
    commands(effects)
        .iter()
        .filter(|command| matches!(command, Command::AnalysisRelease { document: 1 }))
        .count()
}

#[test]
fn hidden_statistics_without_room_are_freed_and_read_again() {
    use studio_domain::statistics::StatisticsEnd;

    let (mut analysis, _, page) = stopped();
    let _ = analysis.event(page, failure(AnalysisFailure::Io));
    if let Some(report) = &mut analysis.documents[0].timeline.statistics.report {
        std::sync::Arc::make_mut(report).end = StatisticsEnd::EndOfStream;
    }
    analysis.workbench.task = AnalyzeTask::Statistics;
    let key = view(&analysis).key.clone();
    let mut none = Vec::new();
    analysis.trim_results(0, &mut none);
    assert_eq!(none, [], "the shown document keeps its results");

    let effects = hide(&mut analysis);
    assert_eq!(releases(&effects), 1);
    assert!(view(&analysis).report.is_none());
    // Other choices on screen do not change what is read again.
    analysis.documents[0].timeline.statistics.frames = FrameRange::Selected;
    let effects = show_first(&mut analysis);
    let reads: Vec<_> = commands(&effects)
        .into_iter()
        .filter_map(|command| match command {
            Command::Statistics { query, resume } => Some((Some(query.key.clone()), *resume)),
            _ => None,
        })
        .collect();
    assert_eq!(reads, [(key, None)]);

    // The user stopped this one, so it waits for the user.
    let (mut analysis, _, page) = stopped();
    let _ = analysis.event(page, failure(AnalysisFailure::Io));
    analysis.workbench.task = AnalyzeTask::Statistics;
    assert_eq!(releases(&hide(&mut analysis)), 1);
    let effects = show_first(&mut analysis);
    assert!(
        !commands(&effects)
            .iter()
            .any(|command| matches!(command, Command::Statistics { .. }))
    );
    assert!(
        view(&analysis)
            .notice
            .contains("to limit memory. Select Run Again")
    );
}

#[test]
fn a_hidden_capture_without_room_stops_and_continues_when_it_is_shown() {
    let (mut analysis, job) = pending_statistics();
    analysis.workbench.task = AnalyzeTask::Statistics;
    let reply = statistics_reply(&analysis, true);
    let effects = hide(&mut analysis);
    assert!(
        matches!(commands(&effects)[..], [Command::StatisticsCancel { job: stopped, .. }] if *stopped == job),
        "{effects:?}"
    );
    let _ = analysis.event(job, reply);
    // What it read fits the real budget, so the document keeps it.
    assert!(view(&analysis).report.is_some());
    let effects = show_first(&mut analysis);
    assert!(
        commands(&effects)
            .iter()
            .any(|command| matches!(command, Command::Statistics { resume: Some(from), .. } if *from == job)),
        "{effects:?}"
    );
    assert!(view(&analysis).running());
}

/// An open file with its digest, so that Findings can read by itself.
fn identified() -> (Analysis, Engine) {
    let (mut analysis, engine) = opened(4);
    if let Phase::Open(summary) = &mut analysis.documents[0].phase {
        summary.digest = Some(Box::new(studio_domain::analysis::SourceDigest {
            bytes: summary.fingerprint.len,
            sha256: "0".repeat(64),
        }));
    }
    (analysis, engine)
}

/// The request that reads the freed findings again.
fn validation(effects: &[Effect]) -> Effect {
    effects
        .iter()
        .find(|effect| matches!(effect.command, Command::AnalysisValidate { .. }))
        .cloned()
        .unwrap_or_else(|| unreachable!("the findings are read again: {effects:?}"))
}

#[test]
fn hidden_findings_without_room_are_freed_and_keep_the_selection() {
    let (mut analysis, engine) = identified();
    load_findings(&mut analysis, 3);
    let pick = analysis.input(Input::EvidencePick(1));
    engine.settle(&mut analysis, pick);
    let _ = analysis.input(Input::ChooseTask(AnalyzeTask::Findings.as_index()));

    let effects = hide(&mut analysis);
    assert_eq!(releases(&effects), 1);
    let evidence = &analysis.documents[0].evidence;
    assert_eq!(evidence.findings.len(), 0);
    assert!(evidence.validation.is_some(), "the summary is small");

    let effects = show_first(&mut analysis);
    answer_findings(&mut analysis, &validation(&effects), 3);
    let _ = analysis.input(Input::EvidenceView(2));
    assert_eq!(doc(&analysis).evidence.selected_index(), Some(1));

    // Studio cannot read a report from Jobs again.
    analysis.documents[0].evidence.source = Source::Attached;
    let _ = hide(&mut analysis);
    assert_eq!(analysis.documents[0].evidence.findings.len(), 3);
}

/// The answer to the freed page arrives late, or not at all.
#[test]
fn findings_freed_between_two_pages_are_read_again() {
    let total = 3 * studio_domain::analysis::MAX_PAGE_ELEMENTS;
    for pages in [0, 1] {
        let (mut analysis, _) = identified();
        let validate = analysis.input(Input::Validate)[0].clone();
        let mut page = analysis.event(validate.request_id, validation_reply(total));
        for _ in 0..pages {
            page = analysis.event(page[0].request_id, findings_reply(&page[0], total));
        }
        let _ = analysis.input(Input::ChooseTask(AnalyzeTask::Findings.as_index()));
        assert!(doc(&analysis).evidence.findings_loading);

        assert_eq!(releases(&hide(&mut analysis)), 1);
        let late = analysis.event(page[0].request_id, findings_reply(&page[0], total));
        assert_eq!(late, [], "nothing waits for it");
        let evidence = &analysis.documents[0].evidence;
        assert_eq!(evidence.findings_error, None);
        assert_eq!(
            (evidence.findings.len(), evidence.findings_loading),
            (0, false)
        );

        let effects = show_first(&mut analysis);
        answer_findings(&mut analysis, &validation(&effects), total);
        let evidence = &doc(&analysis).evidence;
        assert_eq!(evidence.findings.len(), total as usize);
        assert_eq!(evidence.findings_error, None);
    }
}

/// The engine has the whole report before the first page arrives here.
#[test]
fn results_count_until_the_engine_confirms_their_release() {
    let (mut analysis, _) = identified();
    let validate = analysis.input(Input::Validate)[0].clone();
    let page = analysis.event(validate.request_id, validation_reply(3));
    let _ = analysis.event(page[0].request_id, failure(AnalysisFailure::Io));
    assert!(doc(&analysis).evidence.findings_error.is_some());
    assert_eq!(doc(&analysis).evidence.findings.len(), 0);

    let trim = |analysis: &mut Analysis| {
        let mut out = Vec::new();
        analysis.trim_results(0, &mut out);
        out
    };
    let release = hide(&mut analysis);
    assert_eq!(releases(&release), 1);
    assert_eq!(trim(&mut analysis), [], "one release at a time");
    // The queue of the engine is full.
    let _ = analysis.event(
        release[0].request_id,
        failure(AnalysisFailure::LimitReached),
    );
    let again = trim(&mut analysis);
    assert_eq!(releases(&again), 1);
    let _ = analysis.event(again[0].request_id, Event::AnalysisReleased { document: 1 });
    assert_eq!(trim(&mut analysis), []);
    // The failed page does not stop a new read.
    let _ = analysis.input(Input::ChooseTask(AnalyzeTask::Findings.as_index()));
    let effects = show_first(&mut analysis);
    answer_findings(&mut analysis, &validation(&effects), 3);
    assert_eq!(doc(&analysis).evidence.findings.len(), 3);
}

#[test]
fn reports_from_jobs_open_only_while_the_budget_has_room() {
    use studio_domain::validation::{Finding, Severity};

    let finding = Finding {
        rule_id: String::new(),
        severity: Severity::Error,
        message: String::new(),
        spec_section: None,
        file_offset: None,
        stream_offset: None,
        bit_offset: None,
        extended_layer_id: None,
    };
    let (mut analysis, _) = opened(4);
    analysis.documents[0].evidence.source = Source::Attached;
    analysis.documents[0].evidence.findings =
        vec![finding.clone(); MAX_RESULT_BYTES / FINDING_BYTES];
    let mut report = super::bookmark::batch_report(PathBuf::from("/media/other.obu"));
    report.findings = vec![finding];

    assert_eq!(analysis.open_batch_result(report.clone()), []);
    assert_eq!(analysis.documents.len(), 1);
    assert!(
        analysis
            .notice_line()
            .is_some_and(|why| why.contains("Close a file"))
    );
    let _ = analysis.input(Input::Close);
    assert_ne!(analysis.open_batch_result(report), []);
    assert_eq!(analysis.documents.len(), 1);
}

#[test]
fn a_selected_finding_stays_while_its_report_is_read_again() {
    let (mut analysis, engine) = identified();
    load_findings(&mut analysis, 3);
    for row in [1, 2] {
        let pick = analysis.input(Input::EvidencePick(row));
        engine.settle(&mut analysis, pick);
    }
    let picture = studio_domain::timeline::TimelineSelection {
        coded_ordinal: 0,
        coded_offset: 0,
        output_ordinal: None,
        showing_offset: None,
        time: None,
    };
    let keeps = |analysis: &mut Analysis, state: &str| {
        for (forward, row) in [(false, 1), (true, 2)] {
            analysis.travel(0, forward, &mut Vec::new());
            analysis.documents[0]
                .timeline
                .restore_selection(Some((1, picture)));
            analysis.timeline_input(0, &Input::TimelineLinkFindings, &mut Vec::new());
            let selected = analysis.documents[0].evidence.selected;
            assert!(
                matches!(selected, Some(Pick::Finding { index, .. }) if index == row),
                "{state}: {selected:?}"
            );
        }
    };

    let _ = hide(&mut analysis);
    keeps(&mut analysis, "freed");
    let validate = validation(&show_first(&mut analysis));
    keeps(&mut analysis, "check");
    let page = analysis.event(validate.request_id, validation_reply(3));
    keeps(&mut analysis, "pages");
    let _ = analysis.event(page[0].request_id, findings_reply(&page[0], 3));
    assert_eq!(doc(&analysis).evidence.selected_index(), Some(2));
}

/// Each running capture can fill a list of matches. The budget has room for
/// two lists, so the third document stops the one shown the longest ago.
#[test]
fn a_switch_applies_the_budget_of_all_documents() {
    let list = usize::try_from(studio_domain::statistics::MAX_STATISTICS_HITS)
        .unwrap_or(usize::MAX)
        * size_of::<studio_domain::statistics::BlockHit>();
    assert!((2 * list..3 * list).contains(&MAX_RESULT_BYTES), "{list}");

    let (mut analysis, job) = pending_statistics();
    let files = ["b", "c"].map(|name| PathBuf::from(format!("/media/{name}.obu")));
    let effects = analysis.input(Input::Open(files.into()));
    Engine { rows: stream(4) }.settle(&mut analysis, effects);
    let running = view(&analysis).clone();
    for at in [1, 2] {
        analysis.documents[at].timeline.statistics = running.clone();
    }
    let effects = analysis.input(Input::Show(1));
    let stopped: Vec<_> = commands(&effects)
        .into_iter()
        .filter(|command| matches!(command, Command::StatisticsCancel { .. }))
        .collect();
    assert_eq!(stopped, [&Command::StatisticsCancel { document: 1, job }]);
}
