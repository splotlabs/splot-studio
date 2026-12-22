// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Lists and ranges longer than the fixed counts that Studio once had.

use studio_domain::timeline::{TimelineBucket, TimelineView};

use super::super::{Analysis, Effect, Input, Step};
use super::{Command, Event, doc, live_page, load_findings, opened, timeline_finished};

/// The rows and the bars of the one range request in `effects`.
fn asked(effects: &[Effect]) -> (u64, u64, u32) {
    let [
        Effect {
            command:
                Command::AnalysisTimeline {
                    first,
                    limit,
                    buckets,
                    ..
                },
            ..
        },
    ] = effects
    else {
        unreachable!("one range request, not {effects:?}")
    };
    (*first, *limit, *buckets)
}

fn answer(analysis: &mut Analysis, scan: u64, effects: &[Effect]) -> Vec<Effect> {
    let (first, limit, buckets) = asked(effects);
    let mut reply = live_page(scan);
    let Event::AnalysisTimeline { page, .. } = &mut reply else {
        unreachable!()
    };
    page.total = 100_000;
    page.outputs = page.total;
    page.first = first;
    let end = page.total.min(first + limit);
    let width = (end - first).div_ceil(buckets.into());
    page.buckets = (first..end)
        .step_by(usize::try_from(width).unwrap_or(1))
        .map(|first| TimelineBucket {
            first,
            count: width.min(end - first),
            bytes: None,
            entry: None,
        })
        .collect();
    analysis.event(effects[0].request_id, reply)
}

#[test]
fn each_picture_has_a_bar_until_the_graph_is_full() {
    let (mut analysis, _) = opened(40);
    let _ = analysis.input(Input::TimelineBars(400));
    let effects = analysis.input(Input::TimelineBuild);
    let scan = effects[0].request_id;
    let effects = analysis.event(scan, timeline_finished());
    assert_eq!(asked(&effects), (0, 96, 400), "the first range is short");
    assert_eq!(answer(&mut analysis, scan, &effects), []);

    let range = |limit| Input::TimelineRange {
        view: TimelineView::Coded,
        first: 7,
        limit,
    };
    // 384 pictures: a bar for each. 768 pictures: a bar for each second one.
    for (limit, bars, most) in [(384, 384, 1), (768, 384, 2), (99_000, 400, 248)] {
        let effects = analysis.input(range(limit));
        assert_eq!(asked(&effects), (7, limit, 400));
        assert_eq!(answer(&mut analysis, scan, &effects), []);
        let page = doc(&analysis).timeline().page();
        let counts: Vec<_> = page
            .iter()
            .flat_map(|page| page.buckets.iter().map(|bucket| bucket.count))
            .collect();
        assert_eq!((counts.len(), counts.iter().max()), (bars, Some(&most)));
    }
    // A wider window has room for more bars, so the range is read again. A
    // range that already has a bar for each picture is not.
    let effects = analysis.input(Input::TimelineBars(900));
    assert_eq!(asked(&effects), (7, 99_000, 900));
    let _ = answer(&mut analysis, scan, &effects);
    let effects = analysis.input(range(384));
    let _ = answer(&mut analysis, scan, &effects);
    assert_eq!(analysis.input(Input::TimelineBars(1_200)), []);
}

/// The graph has more room, but the engine refuses the new range. The next
/// answer must not send the same request again.
#[test]
fn a_failed_refit_waits_for_another_width() {
    let (mut analysis, _) = opened(40);
    let effects = analysis.input(Input::TimelineBuild);
    let scan = effects[0].request_id;
    let effects = analysis.event(scan, timeline_finished());
    let _ = answer(&mut analysis, scan, &effects);
    let effects = analysis.input(Input::TimelineRange {
        view: TimelineView::Coded,
        first: 0,
        limit: 99_000,
    });
    let _ = answer(&mut analysis, scan, &effects);
    let effects = analysis.input(Input::TimelineBars(400));
    assert_eq!(asked(&effects), (0, 99_000, 400));
    let refused = Event::Error {
        code: studio_domain::protocol::ErrorCode::Busy,
        message: "The inspection queue is full.".into(),
    };
    assert_eq!(analysis.event(effects[0].request_id, refused), []);
    assert_eq!(analysis.input(Input::TimelineBars(400)), []);
    assert_eq!(
        doc(&analysis).timeline().notice(),
        Some("The inspection queue is full.")
    );
    let effects = analysis.input(Input::TimelineBars(500));
    assert_eq!(asked(&effects), (0, 99_000, 500));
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
