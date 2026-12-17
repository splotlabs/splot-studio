// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the Encoder Decisions inspector into the window's
//! `EncoderDecisions` global, as display strings.

use slint::{ComponentHandle, ModelRc};
use studio_domain::trace::{TraceOutcome, TraceSummary};

use super::model;
use crate::decisions::text::{self, Fact, Row};
use crate::decisions::{Decisions, Listing};
use crate::session::Session;
use crate::ui::{AppWindow, DecisionFact, DecisionRow, EncoderDecisions};

/// The rows that each list shows at once, as the window draws them.
pub const SHOWN_ROWS: [usize; 3] = [7, 7, 9];

/// The rows of `listing` that the list shows: a full window of the page
/// that ends at the selection, or starts at the page when it can.
fn shown<T>(listing: &Listing<T>, shown: usize, row: impl Fn(&T) -> Row) -> Vec<DecisionRow> {
    let at = listing
        .selected
        .and_then(|selected| selected.checked_sub(listing.first))
        .and_then(|at| usize::try_from(at).ok())
        .filter(|at| *at < listing.rows.len());
    let start = at.map_or(0, |at| (at + 1).saturating_sub(shown));
    listing
        .rows
        .iter()
        .enumerate()
        .skip(start)
        .take(shown)
        .map(|(offset, item)| {
            let position = listing.first + offset as u64;
            let Row { label, detail } = row(item);
            DecisionRow {
                label: label.into(),
                detail: detail.into(),
                selected: listing.selected == Some(position),
                position: i32::try_from(position).unwrap_or(i32::MAX),
            }
        })
        .collect()
}

fn facts(facts: Vec<Fact>) -> ModelRc<DecisionFact> {
    model(
        facts
            .into_iter()
            .map(|(label, value)| DecisionFact {
                exact: matches!(label, "Output" | "Identity" | "Cost"),
                label: label.into(),
                value: value.into(),
            })
            .collect(),
    )
}

fn total<T>(listing: &Listing<T>) -> i32 {
    listing
        .total
        .map_or(0, |total| i32::try_from(total).unwrap_or(i32::MAX))
}

/// Pushes the inspector, and whether Encode and Analyze can open it.
///
/// Public so UI tests can show a state.
pub fn render_decisions(window: &AppWindow, session: &Session) {
    let global = window.global::<EncoderDecisions>();
    let decisions: &Decisions = session.decisions();
    let selected_trace = session.state().trace_outcome().map(|(item, _)| item);
    let attached = decisions.attached();
    global.set_can_open(attached.is_some_and(|a| Some(a.item) == selected_trace));
    global.set_trace_anchor(
        session
            .trace_a()
            .map_or_else(String::new, |(id, _)| format!("convert:{id}"))
            .into(),
    );
    global.set_back_to_pair(session.can_return_to_pair());
    global.set_can_open_in_analyze(session.can_open_decisions_in_analyze());
    global.set_block_selected(session.analysis().selected_block().is_some());
    let refusal = session.explain_refusal();
    global.set_can_explain(refusal.is_none());
    global.set_explain_hint(refusal.unwrap_or_default().into());

    global.set_paired(decisions.pair().is_some());
    global.set_shown(decisions.is_open());
    global.set_attached(attached.is_some());
    let (notice, problem) = decisions.notice().unwrap_or_default();
    global.set_notice(notice.into());
    global.set_notice_problem(problem);
    global.set_not_recorded(text::NOT_RECORDED.into());
    if let Some(pair) = decisions.pair() {
        render_pair(&global, decisions, pair);
        return;
    }
    let Some(attached) = attached else {
        clear(&global, decisions.waiting());
        return;
    };
    let summary = &attached.summary;
    global.set_title(format!("Encoder Decisions · {}", text::output_name(summary)).into());
    let (status, problem) = text::status(summary);
    global.set_status(status.into());
    global.set_status_problem(problem);
    let outcome = TraceOutcome::Written {
        summary: summary.clone(),
    };
    // The facts do not depend on a check.
    let facts_only = crate::trace::SourceMatch::SizeOnly;
    global.set_identity(facts(
        crate::trace::result_view(&outcome, None, facts_only).facts,
    ));
    let (located, problem) = decisions
        .located()
        .map_or_default(|location| text::located(location, summary));
    global.set_located(located.into());
    global.set_located_problem(problem);
    lists(&global, decisions);
    selection(&global, decisions, Some(summary));
    let explanation = session.decisions_explanation(env!("CARGO_PKG_VERSION"));
    global.set_explanation(explanation.unwrap_or_default().into());
}

/// The inspector without an attached trace.
fn clear(global: &EncoderDecisions<'_>, waiting: bool) {
    {
        global.set_title("Encoder Decisions".into());
        global.set_status(
            if waiting {
                "Studio checks the trace file, the output and the source…"
            } else {
                "No decision trace is attached."
            }
            .into(),
        );
        global.set_status_problem(false);
        for set in [
            EncoderDecisions::set_codings,
            EncoderDecisions::set_superblocks,
            EncoderDecisions::set_events,
        ] {
            set(global, model(Vec::new()));
        }
        for set in [
            EncoderDecisions::set_identity,
            EncoderDecisions::set_differences,
            EncoderDecisions::set_coding_facts,
            EncoderDecisions::set_superblock_facts,
            EncoderDecisions::set_event_facts,
        ] {
            set(global, model(Vec::new()));
        }
        global.set_located("".into());
        global.set_can_show_bytes(false);
        global.set_can_bookmark(false);
        global.set_can_filter_node(false);
        global.set_explanation("".into());
    }
}

/// The three lists.
fn lists(global: &EncoderDecisions<'_>, decisions: &Decisions) {
    global.set_codings(model(shown(
        &decisions.codings,
        SHOWN_ROWS[0],
        text::coding_row,
    )));
    global.set_codings_range(text::range(&decisions.codings).into());
    global.set_codings_total(total(&decisions.codings));
    global.set_superblocks(model(shown(
        &decisions.superblocks,
        SHOWN_ROWS[1],
        text::superblock_row,
    )));
    global.set_superblocks_range(text::range(&decisions.superblocks).into());
    global.set_superblocks_total(total(&decisions.superblocks));
    global.set_events(model(shown(&decisions.events, SHOWN_ROWS[2], |row| {
        text::event_row(&row.event)
    })));
    global.set_events_range(text::range(&decisions.events).into());
    global.set_events_total(total(&decisions.events));
}

/// The facts of the selection, the filter and the actions.
fn selection(global: &EncoderDecisions<'_>, decisions: &Decisions, summary: Option<&TraceSummary>) {
    let coding = decisions.codings.current();
    let superblock = decisions
        .superblocks
        .current()
        .filter(|_| coding.is_some_and(|c| decisions.superblocks.of == Some(c.index)));
    let event = decisions
        .events
        .current()
        .filter(|_| superblock.is_some_and(|sb| decisions.events.of == Some(sb.index)));
    global.set_coding_facts(facts(coding.map_or_else(Vec::new, |coding| {
        text::coding_facts(
            coding,
            summary.is_some_and(|summary| text::stopped_in(summary, &decisions.codings, coding)),
        )
    })));
    global.set_superblock_facts(facts(
        superblock.map_or_else(Vec::new, text::superblock_facts),
    ));
    global.set_event_facts(facts(event.map_or_else(Vec::new, |row| {
        text::event_facts(
            &row.event,
            coding,
            superblock.map(|sb| sb.search.lambda_q16),
        )
    })));

    let filter = decisions.filter();
    global.set_partition_trials(filter.partition_trials);
    global.set_mode_trials(filter.mode_trials);
    global.set_committed(filter.committed);
    global.set_only_node(filter.block.is_some());
    global.set_node(
        filter
            .block
            .map_or_default(|node| text::block(&node))
            .into(),
    );
    global.set_can_filter_node(
        filter.block.is_some() || event.is_some_and(|row| row.event.block().is_some()),
    );
    global.set_can_show_bytes(coding.is_some_and(|coding| coding.bytes.is_some()));
    global.set_can_bookmark(decisions.place().is_some());
}

fn render_pair(
    global: &EncoderDecisions<'_>,
    decisions: &Decisions,
    pair: &crate::decisions::pair::Browser,
) {
    use studio_domain::trace::pair::Side;
    lists(global, decisions);
    selection(global, decisions, None);
    global.set_attached(true);
    let forward = pair.cursor.side == Side::A;
    let side = if forward { "A" } else { "B" };
    global.set_title(format!("Decision A/B · Browse {side}").into());
    global.set_status("Two complete captures · Verified native Y4M source".into());
    global.set_status_problem(false);
    global.set_located("".into());
    global.set_identity(facts(pair.identity()));
    global.set_differences(facts(pair.facts()));
    global.set_explanation(pair.report().unwrap_or_default().into());
    let rank = pair.cursor.rank;
    let page = pair.page.as_deref();
    let matches = page.map_or(0, |p| p.total);
    let label = if page.is_none() {
        if decisions.notice().is_some() {
            "No selection".to_owned()
        } else {
            "Reading…".to_owned()
        }
    } else if matches == 0 {
        "No match".to_owned()
    } else {
        format!("Match {} of {matches}", rank.saturating_add(1))
    };
    global.set_match_range(label.into());
    global.set_previous_match(rank > 0 && page.is_some());
    global.set_next_match(rank.saturating_add(1) < matches);
    let selected = page.is_some_and(|p| p.coding.bytes.is_some());
    let other = page.is_some_and(|p| p.other.is_some_and(|c| c.bytes.is_some()));
    global.set_can_analyze_a(pair.ready() && if forward { selected } else { other });
    global.set_can_analyze_b(pair.ready() && if forward { other } else { selected });
    global.set_can_compare_pair(pair.ready() && selected && other);
}
