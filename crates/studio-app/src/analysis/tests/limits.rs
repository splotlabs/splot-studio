// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Lists and ranges longer than the fixed counts that Studio once had.

use studio_domain::timeline::{
    TimelineBucket, TimelineEntry, TimelineQuantizer, TimelineSelection, TimelineView,
};

use super::super::{Analysis, ChartInput, Effect, Input, StatisticsInput, Step};
use super::{Command, Event, doc, live_page, load_findings, opened, timeline_finished};

/// The order and the first frame of the one request for frames in `effects`.
fn asked(effects: &[Effect]) -> (TimelineView, u64) {
    let [
        Effect {
            command:
                Command::AnalysisTimeline {
                    view,
                    first,
                    limit,
                    buckets,
                    ..
                },
            ..
        },
    ] = effects
    else {
        unreachable!("one request for frames, not {effects:?}")
    };
    // Each bucket is one frame.
    assert_eq!(*limit, u64::from(*buckets));
    (*view, *first)
}

/// Answers the request in `effects` from a stream of `total` frames.
fn answer(analysis: &mut Analysis, scan: u64, effects: &[Effect], total: u64) -> Vec<Effect> {
    let (view, first) = asked(effects);
    let mut reply = live_page(scan);
    let Event::AnalysisTimeline { page, .. } = &mut reply else {
        unreachable!()
    };
    (page.view, page.first) = (view, first);
    (page.total, page.outputs) = (total, total);
    page.buckets = (first..total.min(first + 4096))
        .map(|ordinal| TimelineBucket {
            first: ordinal,
            count: 1,
            bytes: None,
            entry: Some(TimelineEntry {
                ordinal,
                coded_offset: ordinal,
                showing_offset: Some(ordinal),
                sequence_offset: 0,
                coded_ordinal: ordinal,
                output_ordinal: Some(ordinal),
                bytes: 9,
                time: None,
                interval: None,
                random_access: false,
                quantizer: TimelineQuantizer::Unavailable,
            }),
        })
        .collect();
    analysis.event(effects[0].request_id, reply)
}

/// The order, the number and the last ordinal of the frames on screen.
fn on_screen(analysis: &Analysis) -> (Option<TimelineView>, usize, Option<u64>) {
    let timeline = doc(analysis).timeline();
    let frames = timeline.frames();
    (
        timeline.page().map(|page| page.view),
        frames.len(),
        frames.last().map(|frame| frame.ordinal),
    )
}

#[test]
fn all_frames_are_here_before_the_user_scrolls_or_zooms() {
    let (mut analysis, _) = opened(40);
    let scan = analysis.input(Input::TimelineBuild)[0].request_id;
    let mut effects = analysis.event(scan, timeline_finished());
    for first in [0, 4096, 8192] {
        assert_eq!(asked(&effects), (TimelineView::Coded, first));
        effects = answer(&mut analysis, scan, &effects, 10_000);
    }
    assert_eq!(effects, []);
    assert_eq!(
        on_screen(&analysis),
        (Some(TimelineView::Coded), 10_000, Some(9_999))
    );
    for input in [
        ChartInput::Zoom {
            factor: 50.0,
            at: Some(0.5),
        },
        ChartInput::Scroll(3.0),
        ChartInput::ScrollTo(1.0),
        ChartInput::All,
    ] {
        assert_eq!(analysis.input(Input::Chart(input)), []);
    }
}

#[test]
fn the_frames_stay_on_screen_until_all_of_the_new_order_are_here() {
    let (mut analysis, _) = opened(40);
    let scan = analysis.input(Input::TimelineBuild)[0].request_id;
    let effects = analysis.event(scan, timeline_finished());
    let effects = answer(&mut analysis, scan, &effects, 5_000);
    assert_eq!(answer(&mut analysis, scan, &effects, 5_000), []);
    let coded = (Some(TimelineView::Coded), 5_000, Some(4_999));
    assert_eq!(on_screen(&analysis), coded);

    let output = Input::TimelineOrder(TimelineView::Output);
    let effects = analysis.input(output.clone());
    assert_eq!(asked(&effects), (TimelineView::Output, 0));
    let effects = answer(&mut analysis, scan, &effects, 5_000);
    assert_eq!(asked(&effects), (TimelineView::Output, 4096));
    assert_eq!(on_screen(&analysis), coded);
    // A refused part keeps the frames and shows their order again.
    let refused = Event::Error {
        code: studio_domain::protocol::ErrorCode::Busy,
        message: "The inspection queue is full.".into(),
    };
    assert_eq!(analysis.event(effects[0].request_id, refused), []);
    let timeline = doc(&analysis).timeline();
    assert_eq!(timeline.notice(), Some("The inspection queue is full."));
    assert_eq!(timeline.order(), TimelineView::Coded);
    assert_eq!(on_screen(&analysis), coded);

    let effects = analysis.input(output);
    let effects = answer(&mut analysis, scan, &effects, 5_000);
    assert_eq!(answer(&mut analysis, scan, &effects, 5_000), []);
    assert_eq!(
        on_screen(&analysis),
        (Some(TimelineView::Output), 5_000, Some(4_999))
    );
}

#[test]
fn a_refresh_during_the_scan_reads_only_the_last_frames() {
    let (mut analysis, _) = opened(40);
    let scan = analysis.input(Input::TimelineBuild)[0].request_id;
    let effects = analysis.input(Input::TimelineRefresh);
    assert_eq!(asked(&effects), (TimelineView::Coded, 0));
    assert_eq!(answer(&mut analysis, scan, &effects, 3_000), []);
    let effects = analysis.input(Input::TimelineRefresh);
    assert_eq!(asked(&effects), (TimelineView::Coded, 3_000 - 256));
    assert_eq!(answer(&mut analysis, scan, &effects, 3_400), []);
    assert_eq!(
        on_screen(&analysis),
        (Some(TimelineView::Coded), 3_400, Some(3_399))
    );
}

/// A part that was asked for before the order changed twice does not follow
/// the frames of the new read.
#[test]
fn a_late_part_after_two_order_changes_starts_the_read_again() {
    let (mut analysis, _) = opened(40);
    let scan = analysis.input(Input::TimelineBuild)[0].request_id;
    let effects = analysis.event(scan, timeline_finished());
    let late = answer(&mut analysis, scan, &effects, 5_000);
    assert_eq!(asked(&late), (TimelineView::Coded, 4096));
    for view in [TimelineView::Output, TimelineView::Coded] {
        assert_eq!(analysis.input(Input::TimelineOrder(view)), []);
    }
    let effects = answer(&mut analysis, scan, &late, 5_000);
    assert_eq!(asked(&effects), (TimelineView::Coded, 0));
    // A typed number has no meaning until the rows are in the chosen order.
    assert_eq!(analysis.input(Input::TimelineGoTo("7".into())), []);
    assert!(
        doc(&analysis)
            .timeline()
            .notice()
            .is_some_and(|notice| notice.contains("still reads"))
    );
    let effects = answer(&mut analysis, scan, &effects, 5_000);
    assert_eq!(answer(&mut analysis, scan, &effects, 5_000), []);
    assert_eq!(doc(&analysis).timeline().notice(), None);
    let frames = doc(&analysis).timeline().frames();
    assert_eq!(frames.len(), 5_000);
    assert!(
        frames
            .iter()
            .enumerate()
            .all(|(row, frame)| frame.ordinal == row as u64 && frames[row] == *frame)
    );
}

#[test]
fn a_refresh_leaves_the_chart_where_the_user_put_it() {
    let (mut analysis, _) = opened(40);
    let scan = analysis.input(Input::TimelineBuild)[0].request_id;
    let effects = analysis.input(Input::TimelineRefresh);
    assert_eq!(answer(&mut analysis, scan, &effects, 3_000), []);
    let shown = doc(&analysis).timeline().frames()[0];
    analysis.documents[0].timeline.restore_selection(Some((
        scan,
        TimelineSelection {
            coded_offset: shown.coded_offset,
            showing_offset: shown.showing_offset,
            coded_ordinal: shown.coded_ordinal,
            output_ordinal: shown.output_ordinal,
            time: None,
        },
    )));
    assert_eq!(doc(&analysis).timeline().selected(), Some(0));
    for input in [
        ChartInput::Zoom {
            factor: 50.0,
            at: Some(0.5),
        },
        ChartInput::ScrollTo(1.0),
    ] {
        assert_eq!(analysis.input(Input::Chart(input)), []);
    }
    let chart = doc(&analysis).timeline().chart();
    assert!(chart.first(3_000) > 2_000.0);
    let effects = analysis.input(Input::TimelineRefresh);
    assert_eq!(answer(&mut analysis, scan, &effects, 3_400), []);
    assert_eq!(doc(&analysis).timeline().chart(), chart);
}

/// The engine reads the stream from its start for each element, so a fast walk
/// through the elements gives two requests: the first and the last.
#[test]
fn only_one_syntax_request_is_open_and_the_newest_element_follows() {
    let (mut analysis, engine) = opened(8);
    let effects = analysis.input(Input::RowClicked(0));
    engine.settle(&mut analysis, effects);
    let syntax = |effects: &[Effect]| {
        effects
            .iter()
            .filter_map(|effect| match effect.command {
                Command::AnalysisSyntax { element, .. } => Some((effect.request_id, element)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let open = syntax(&analysis.input(Input::EvidenceView(1)));
    assert_eq!(open.len(), 1);
    let mut later = Vec::new();
    for row in 1..5 {
        later.extend(syntax(&analysis.input(Input::RowClicked(row))));
    }
    assert_eq!(later, []);
    let refused = Event::Error {
        code: studio_domain::protocol::ErrorCode::Busy,
        message: "The inspection queue is full.".into(),
    };
    let next = syntax(&analysis.event(open[0].0, refused.clone()));
    let newest = doc(&analysis).selected.as_ref().map(|row| row.row.index);
    assert_eq!(
        next.iter()
            .map(|(_, element)| Some(*element))
            .collect::<Vec<_>>(),
        [newest]
    );
    let evidence = &doc(&analysis).evidence;
    assert!(evidence.syntax_loading && evidence.syntax_error.is_none());
    // The answer for the element in view counts.
    assert_eq!(syntax(&analysis.event(next[0].0, refused)), []);
    let evidence = &doc(&analysis).evidence;
    assert!(!evidence.syntax_loading && evidence.syntax_error.is_some());
}

/// The list reads the matches in view with one request at a time, and the
/// selected match stays.
#[test]
fn a_scroll_reads_the_matches_in_view_and_keeps_the_selection() {
    let (mut analysis, _) = super::stopped::pending_statistics();
    let Event::StatisticsReady { mut report } = super::stopped::statistics_reply(&analysis, false)
    else {
        unreachable!()
    };
    if let Some(hits) = &mut report.hits {
        (hits.examined, hits.matched, hits.retained) = (900, 900, 900);
    }
    let view = &mut analysis.documents[0].timeline.statistics;
    (view.pending, view.job) = (None, view.capture);
    view.report = Some(std::sync::Arc::from(report));
    let scroll = |first| Input::Statistics(StatisticsInput::View { first, rows: 20 });
    let first = analysis.input(scroll(300));
    assert!(matches!(
        first[0].command,
        Command::StatisticsPage {
            first: 280,
            count: 60,
            ..
        }
    ));
    let view = &doc(&analysis).timeline().statistics;
    assert_eq!((view.selected, view.pending), (0, None));
    assert_eq!(analysis.input(scroll(700)), []);
    // A failed read does not repeat by itself. The next scroll reads again.
    let refused = Event::Error {
        code: studio_domain::protocol::ErrorCode::Busy,
        message: "The inspection queue is full.".into(),
    };
    assert_eq!(analysis.event(first[0].request_id, refused), []);
    let next = analysis.input(scroll(890));
    assert!(matches!(
        next[0].command,
        Command::StatisticsPage {
            first: 870,
            count: 60,
            ..
        }
    ));
}

#[test]
fn every_finding_of_a_long_report_can_be_read_and_filtered() {
    let (mut analysis, engine) = opened(4);
    load_findings(&mut analysis, 10_000);
    let _ = analysis.input(Input::EvidenceView(2));
    assert_eq!(doc(&analysis).evidence.matching().len(), 10_000);
    let last = analysis.input(Input::EvidenceMove(Step::End));
    engine.settle(&mut analysis, last);
    assert_eq!(doc(&analysis).evidence.selected_index(), Some(9_999));
    let _ = analysis.input(Input::EvidenceSearch("fixture/rule".into()));
    assert_eq!(doc(&analysis).evidence.matching().len(), 10_000);
    let _ = analysis.input(Input::EvidenceSearch("nothing has this".into()));
    assert_eq!(doc(&analysis).evidence.matching().len(), 0);
}

#[test]
fn a_full_list_gives_the_reason_and_a_way_to_continue() {
    let (mut analysis, _) = opened(4);
    load_findings(&mut analysis, 3);
    let evidence = &mut analysis.documents[0].evidence;
    if let Some((_, report)) = &mut evidence.validation {
        report.omitted = 7;
    }
    let text = crate::render::evidence::findings_status(evidence);
    assert!(text.contains("omits 7 findings to limit memory"), "{text}");
    assert!(text.contains("check a clip that starts later"), "{text}");

    let (analysis, _) = super::stopped::pending_statistics();
    let Event::StatisticsReady { mut report } = super::stopped::statistics_reply(&analysis, false)
    else {
        unreachable!()
    };
    if let Some(hits) = &mut report.hits {
        (hits.examined, hits.matched) = (9, 9);
    }
    let text = crate::render::statistics::matches_line(&report);
    assert!(
        text.contains("stops at 1 matches to limit memory"),
        "{text}"
    );
    assert!(
        text.contains("select a later frame and read from it"),
        "{text}"
    );

    let (mut analysis, engine) = opened(4);
    let selected = analysis.input(Input::RowClicked(0));
    engine.settle(&mut analysis, selected);
    let read = analysis.input(Input::EvidenceView(3));
    let mut reply = super::layers::ready(1, 0, 1);
    if let Event::AnalysisLayersReady { evidence, .. } = &mut reply {
        evidence.catalog_limited = true;
    }
    let _ = analysis.event(super::layers::layer_request(&read, 0), reply);
    let text = crate::render::layers::status(&doc(&analysis).layers);
    assert!(
        text.contains("later declarations to limit memory"),
        "{text}"
    );
    assert!(text.contains("select its OBU and open Syntax"), "{text}");
}
