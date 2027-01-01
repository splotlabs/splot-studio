// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::path::Path;

use studio_domain::blocks::{BlockRect, BlockTree};
use studio_domain::job::WirePath;
use studio_domain::trace::query::FileRange;
use studio_domain::trace::record::{
    TraceCandidate, TraceChroma, TraceCommitted, TraceCommittedData, TraceCost, TraceFrame,
    TraceFrameOutcome, TraceFrameType, TraceIntra, TraceIntraMode, TraceModeTrial, TracePartition,
    TracePartitionOutcome, TracePartitionTrial, TracePrediction, TraceStage, TraceSuperblock,
    TraceTxPartition,
};
use studio_domain::trace::{
    FileDigest, TraceCounts, TraceKinds, TraceRequest, TraceStatus, TraceStop,
};

use super::*;

fn summary(status: TraceStatus) -> Box<TraceSummary> {
    Box::new(TraceSummary {
        record_digest: None,
        sidecar: WirePath::from_path(Path::new("/private/clips/out.ivf.splot-trace")),
        schema: 1,
        request: TraceRequest {
            kinds: TraceKinds {
                partition_trials: true,
                mode_trials: true,
                committed_blocks: true,
            },
            ..TraceRequest::default()
        },
        status,
        counts: TraceCounts::default(),
        dropped_events: 7,
        bytes: 1000,
        output: FileDigest {
            sha256: "ab".repeat(32),
            bytes: 640,
        },
        codec_revision: "baca5c1b".into(),
    })
}

fn output() -> SourceDigest {
    SourceDigest {
        sha256: "ab".repeat(32),
        bytes: 640,
    }
}

fn node(x: u32) -> BlockId {
    BlockId {
        tile: 0,
        tree: BlockTree::Shared,
        coded: BlockRect {
            x,
            y: 0,
            width: 16,
            height: 16,
        },
    }
}

fn coding(index: u64, outcome: TraceFrameOutcome) -> TraceCoding {
    TraceCoding {
        first_event: index,
        index,
        frame: TraceFrame {
            coding_index: index,
            display_index: index,
            planned_type: TraceFrameType::Inter,
            layer: 1,
            complexity: 10,
            min_complexity: 2,
            qindex_offset: -3,
            bit_depth: 8,
            pts: index,
            attempt: 0,
            qindex: 120,
            bits: 800,
            buffer_room_bits: None,
            outcome,
        },
        events: 4,
        first_superblock: index * 2,
        superblocks: 2,
        bytes: matches!(outcome, TraceFrameOutcome::Committed { .. }).then_some(FileRange {
            offset: 100 * index,
            len: 100,
        }),
    }
}

fn committed() -> TraceFrameOutcome {
    TraceFrameOutcome::Committed {
        frame_type: TraceFrameType::Inter,
        packet: 0,
        offset: 0,
        tip_output: false,
    }
}

fn superblock(index: u64, coding: u64) -> TraceSuperblockRow {
    TraceSuperblockRow {
        index,
        coding,
        search: TraceSuperblock {
            block: BlockId {
                coded: BlockRect {
                    x: 0,
                    y: 0,
                    width: 64,
                    height: 64,
                },
                ..node(0)
            },
            qindex: 120,
            lambda_q16: 3 * 65_536 + 32_768,
            segment: None,
        },
        events: 3,
    }
}

fn mode(outcome: Option<TraceModeOutcome>, stage: TraceStage) -> TraceEvent {
    TraceEvent::Mode(TraceModeTrial {
        block: node(16),
        candidate: TraceCandidate {
            prediction: TracePrediction::Intra(TraceIntra {
                y_mode: TraceIntraMode::Dc,
                angle_delta: 0,
                chroma: TraceChroma::CflDerived,
                mrl_index: 0,
                mrl_secondary: false,
                fsc: false,
                dip: None,
                palette_colors: None,
                dpcm_y: false,
                dpcm_uv: false,
            }),
            tx_partition: TraceTxPartition::None,
            lossless_tx_size: false,
        },
        planes: [true, false, false],
        stage,
        cost: TraceCost {
            rate: 512 + 64,
            distortion: 9,
            cost: 12_345,
        },
        outcome,
    })
}

use studio_domain::trace::record::{TraceEvent, TraceModeOutcome};

fn answer(decisions: &mut Decisions, effect: &Effect, page: TracePage) -> Vec<Effect> {
    let (changed, out) = decisions.event(
        effect.request_id,
        Event::TracePage {
            page: Box::new(page),
        },
    );
    assert!(changed);
    out
}

fn query(effect: &Effect) -> TraceQuery {
    match &effect.command {
        Command::TraceRead { query } => *query,
        other => unreachable!("{other:?}"),
    }
}

/// Opens the inspector on two codings with two superblocks each.
fn opened() -> (Decisions, Vec<Effect>) {
    let mut decisions = Decisions::default();
    assert_eq!(decisions.attach(7, summary(TraceStatus::Complete)).len(), 0);
    let out = decisions.input(Input::Open);
    assert_eq!(
        query(&out[0]),
        TraceQuery::Codings {
            first: 0,
            count: MAX_TRACE_ROWS
        }
    );
    let rows = vec![
        coding(0, committed()),
        coding(1, TraceFrameOutcome::Recoded),
    ];
    let out = answer(
        &mut decisions,
        &out[0],
        TracePage::Codings {
            first: 0,
            total: 2,
            rows,
        },
    );
    (decisions, out)
}

#[test]
fn a_selection_reads_the_list_below_it_and_drops_older_answers() {
    let (mut decisions, out) = opened();
    assert_eq!(decisions.codings.selected, Some(0));
    let first = out[0].clone();
    assert!(matches!(
        query(&first),
        TraceQuery::Superblocks { coding: 0, .. }
    ));
    // The user selects the second coding before the answer comes.
    let out = decisions.input(Input::Move(List::Codings, 1));
    assert!(matches!(
        query(&out[0]),
        TraceQuery::Superblocks { coding: 1, .. }
    ));
    let stale = TracePage::Superblocks {
        coding: 0,
        first: 0,
        total: 2,
        rows: vec![superblock(0, 0), superblock(1, 0)],
    };
    let (changed, _) = decisions.event(
        first.request_id,
        Event::TracePage {
            page: Box::new(stale),
        },
    );
    assert!(!changed);
    assert_eq!(decisions.superblocks.total, None);
    // An answer after the trace was detached is dropped too.
    decisions.detach();
    let (changed, _) = decisions.event(
        out[0].request_id,
        Event::TracePage {
            page: Box::new(TracePage::Superblocks {
                coding: 1,
                first: 0,
                total: 0,
                rows: Vec::new(),
            }),
        },
    );
    assert!(!changed && decisions.attached().is_none() && !decisions.is_open());
}

#[test]
fn moves_page_through_a_long_list_and_keep_its_total() {
    let mut decisions = Decisions::default();
    decisions.attach(7, summary(TraceStatus::Complete));
    let out = decisions.input(Input::Open);
    let rows = (0..u64::from(MAX_TRACE_ROWS))
        .map(|i| coding(i, committed()))
        .collect();
    answer(
        &mut decisions,
        &out[0],
        TracePage::Codings {
            first: 0,
            total: 100,
            rows,
        },
    );
    let out = decisions.input(Input::Select(List::Codings, 40));
    assert_eq!(
        query(&out[0]),
        TraceQuery::Codings {
            first: 32,
            count: MAX_TRACE_ROWS
        }
    );
    assert_eq!(decisions.codings.selected, Some(40));
    assert!(
        decisions.codings.current().is_none(),
        "the page is not here yet"
    );
    let rows = (32..64).map(|i| coding(i, committed())).collect();
    let out = answer(
        &mut decisions,
        &out[0],
        TracePage::Codings {
            first: 32,
            total: 100,
            rows,
        },
    );
    assert_eq!(decisions.codings.current().map(|c| c.index), Some(40));
    assert!(matches!(
        query(&out[0]),
        TraceQuery::Superblocks { coding: 40, .. }
    ));
    // End goes to the last row of the whole list, not of the page.
    let out = decisions.input(Input::Move(List::Codings, i64::MAX));
    assert_eq!(decisions.codings.selected, Some(99));
    assert!(matches!(
        query(&out[0]),
        TraceQuery::Codings { first: 96, .. }
    ));
    assert_eq!(text::position(&decisions.codings), "Row 100 of 100");
}

/// The codings `first` to `first + 31`, or fewer, of 100.
fn codings(first: u64) -> TracePage {
    TracePage::Codings {
        first,
        total: 100,
        rows: (first..100.min(first + u64::from(MAX_TRACE_ROWS)))
            .map(|i| coding(i, committed()))
            .collect(),
    }
}

#[test]
fn a_view_reads_every_row_in_it_and_keeps_the_selection() {
    let mut decisions = Decisions::default();
    decisions.attach(7, summary(TraceStatus::Complete));
    let out = decisions.input(Input::Open);
    answer(&mut decisions, &out[0], codings(0));
    let view = |first, rows| Input::View(List::Codings, View { first, rows });
    let first_of = |effects: &[Effect]| match effects.first().map(query) {
        Some(TraceQuery::Codings { first, .. }) => Some(first),
        _ => None,
    };
    // The rows in view are read already.
    assert_eq!(first_of(&decisions.input(view(4, 20))), None);
    // A tall list needs more than one page. One read runs at a time.
    let out = decisions.input(view(20, 60));
    assert_eq!(first_of(&out), Some(32));
    assert_eq!(first_of(&decisions.input(view(21, 60))), None);
    let out = answer(&mut decisions, &out[0], codings(32));
    assert_eq!(first_of(&out), Some(64));
    let out = answer(&mut decisions, &out[0], codings(64));
    assert_eq!(first_of(&out), None);
    let drawn = decisions.view(List::Codings).drawn(100);
    assert_eq!(drawn, 21..83);
    assert!(
        drawn
            .into_iter()
            .all(|at| decisions.codings.rows.contains_key(&at))
    );
    assert_eq!(decisions.codings.selected, Some(0));
    assert_eq!(decisions.codings.current().map(|c| c.index), Some(0));

    // A page without the rows is an error, not a read without end.
    let out = decisions.input(view(90, 10));
    let short = TracePage::Codings {
        first: 96,
        total: 100,
        rows: Vec::new(),
    };
    assert_eq!(first_of(&out), Some(96));
    assert_eq!(answer(&mut decisions, &out[0], short), []);
    assert!(decisions.notice().is_some_and(|(_, problem)| problem));
}

#[test]
fn a_filter_reads_the_event_list_again_and_keeps_the_other_lists() {
    let (mut decisions, out) = opened();
    let out = answer(
        &mut decisions,
        &out[0],
        TracePage::Superblocks {
            coding: 0,
            first: 0,
            total: 2,
            rows: vec![superblock(0, 0), superblock(1, 0)],
        },
    );
    assert!(matches!(
        query(&out[0]),
        TraceQuery::Events { superblock: 0, .. }
    ));
    let out = decisions.input(Input::Kind("mode_trials".into(), false));
    let TraceQuery::Events { filter, first, .. } = query(&out[0]) else {
        unreachable!()
    };
    assert!(!filter.mode_trials && filter.partition_trials && first == 0);
    assert_eq!(decisions.codings.total, Some(2));
    assert_eq!(decisions.superblocks.total, Some(2));
    assert_eq!(decisions.events.total, None);
    assert_eq!(decisions.input(Input::Kind("other".into(), false)).len(), 0);
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_decoded_block_selects_its_coding_superblock_and_node() {
    let mut decisions = Decisions::default();
    decisions.wait(250, node(16), output());
    assert!(decisions.is_open() && decisions.waiting());
    let out = decisions.attach(7, summary(TraceStatus::Complete));
    assert_eq!(
        query(&out[0]),
        TraceQuery::Locate {
            coded_offset: 250,
            block: node(16)
        }
    );
    let location = TraceLocation {
        coded_offset: 250,
        block: node(16),
        coding: Some(coding(2, committed())),
        superblock: Some(superblock(5, 2)),
        committed: Some(91),
        trials: 1,
    };
    let out = answer(
        &mut decisions,
        &out[0],
        TracePage::Located(Box::new(location)),
    );
    assert!(matches!(
        query(&out[0]),
        TraceQuery::Codings { first: 0, .. }
    ));
    let out = answer(
        &mut decisions,
        &out[0],
        TracePage::Codings {
            first: 0,
            total: 3,
            rows: (0..3).map(|i| coding(i, committed())).collect(),
        },
    );
    assert_eq!(decisions.codings.current().map(|c| c.index), Some(2));
    assert!(matches!(
        query(&out[0]),
        TraceQuery::Superblocks {
            coding: 2,
            first: 0,
            ..
        }
    ));
    let out = answer(
        &mut decisions,
        &out[0],
        TracePage::Superblocks {
            coding: 2,
            first: 0,
            total: 2,
            rows: vec![superblock(4, 2), superblock(5, 2)],
        },
    );
    assert_eq!(decisions.superblocks.selected, Some(1));
    let TraceQuery::Events { filter, .. } = query(&out[0]) else {
        unreachable!()
    };
    assert_eq!(filter.block, Some(node(16)));
    let rows = vec![
        TraceEventRow {
            index: 90,
            event: mode(Some(TraceModeOutcome::Selected), TraceStage::Full),
        },
        TraceEventRow {
            index: 91,
            event: TraceEvent::Committed(TraceCommitted {
                block: node(16),
                data: TraceCommittedData::Partition(TracePartition::Split),
            }),
        },
    ];
    answer(
        &mut decisions,
        &out[0],
        TracePage::Events {
            superblock: 5,
            filter,
            first: 0,
            total: 2,
            rows,
        },
    );
    assert_eq!(decisions.events.current().map(|row| row.index), Some(91));
    assert_eq!(
        decisions.place(),
        Some(Place {
            coding: 2,
            superblock: Some(5),
            event: Some((91, node(16))),
        })
    );
    // The explanation names the output by name only.
    let text = text::explanation(&decisions, "9.9", crate::trace::SourceMatch::SizeAndTime)
        .unwrap_or_default();
    assert!(
        text.contains("The source matched by size and modification time only, not by its content."),
        "{text}"
    );
    // A file system without modification times: the size is all that matched.
    let size_only = text::explanation(&decisions, "9.9", crate::trace::SourceMatch::SizeOnly)
        .unwrap_or_default();
    assert!(
        size_only.contains("The source matched by size only, not by its content.")
            && !size_only.contains("modification"),
        "{size_only}"
    );
    for expected in [
        "Output: out.ivf",
        "Output SHA-256: abab",
        "Superblock search",
        "Event: Committed node: the output codes this node.",
        "Rows 1 to 2 of 2",
        "only node Tile 0, shared tree, 16 × 16 at x 16, y 0",
        "The encoder does not record",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(
        !text.contains("private") && !text.contains("clips"),
        "{text}"
    );
}

#[test]
fn a_refused_check_keeps_the_inspector_open_to_say_why() {
    let mut decisions = Decisions::default();
    decisions.wait(1, node(0), output());
    decisions.refused("Studio did not attach the trace. It changed.".into());
    assert!(decisions.is_open() && !decisions.waiting() && decisions.attached().is_none());
    assert_eq!(
        decisions.notice(),
        Some(("Studio did not attach the trace. It changed.", true))
    );
    assert_eq!(decisions.input(Input::Open).len(), 0);
    decisions.input(Input::Close);
    assert!(!decisions.is_open());
}

#[test]
fn labels_say_what_is_estimated_measured_missing_or_not_comparable() {
    let facts = |event: &TraceEvent| text::event_facts(event, None, Some(3 * 65_536 + 32_768));
    let value = |facts: &[text::Fact], label: &str| {
        facts
            .iter()
            .find(|(name, _)| *name == label)
            .map_or_default(|(_, value)| value.clone())
    };
    let deadzone = facts(&mode(None, TraceStage::Deadzone));
    assert_eq!(
        value(&deadzone, "Outcome"),
        "Not recorded. The encoder did not record what the search did with this trial."
    );
    assert!(value(&deadzone, "Stage").contains("approximate"));
    assert!(
        value(&deadzone, "Rate").starts_with("2.25 bits, estimated by the search. Not measured.")
    );
    assert!(value(&deadzone, "Cost").contains("λ is 3.5000 (Q16 229,376)"));
    assert!(value(&deadzone, "Compare with").contains(
        "deadzone stage and planes Y only. Full-stage and estimated costs are not comparable."
    ));
    let full = facts(&mode(Some(TraceModeOutcome::Pruned), TraceStage::Full));
    assert!(
        value(&full, "Compare with")
            .contains("Deadzone-stage and estimated costs are not comparable.")
    );
    let estimated = mode(Some(TraceModeOutcome::Advanced), TraceStage::Estimated);
    assert!(
        text::event_row(&estimated)
            .detail
            .starts_with("Advanced · estimated Y")
    );
    let estimated = facts(&estimated);
    assert!(value(&estimated, "Stage").contains("without a transform"));
    assert!(
        value(&estimated, "Compare with")
            .contains("Deadzone-stage and full-stage costs are not comparable.")
    );
    let pruned = facts(&TraceEvent::Partition(TracePartitionTrial {
        block: node(0),
        partition: TracePartition::Horz,
        cost: None,
        outcome: TracePartitionOutcome::PrunedEarlyExit,
    }));
    assert_eq!(
        value(&pruned, "Cost"),
        "Not recorded. The search has no cost for this shape."
    );
    assert!(value(&pruned, "Outcome").starts_with("Pruned. Not tried."));
    let node_facts = facts(&TraceEvent::Committed(TraceCommitted {
        block: node(0),
        data: TraceCommittedData::Partition(TracePartition::Split),
    }));
    assert!(value(&node_facts, "Measured bits").starts_with("Not recorded for a block."));
    assert!(value(&node_facts, "Decoder").contains("did not find the bytes"));

    // A coding has measured bits. A missing limit is not zero.
    let coding_facts = text::coding_facts(&coding(0, committed()), false);
    assert!(value(&coding_facts, "Measured bits").starts_with("800 bits: the measured size"));
    assert!(value(&coding_facts, "Most bits allowed").starts_with("Not recorded."));
    assert!(value(&coding_facts, "Outcome").contains("Output bytes 0 to 99."));
    let replaced = text::coding_facts(&coding(1, TraceFrameOutcome::Recoded), true);
    assert!(
        value(&replaced, "Outcome")
            .starts_with("Replaced. The coding took more bits than allowed.")
    );
    assert!(value(&replaced, "Events").contains("The capture stopped in this coding."));
    let mut undershot = coding(1, TraceFrameOutcome::Recoded);
    undershot.frame.bits = 96;
    undershot.frame.buffer_room_bits = Some(309);
    let undershot_facts = text::coding_facts(&undershot, false);
    assert!(
        value(&undershot_facts, "Outcome")
            .starts_with("Replaced. The coding took less than half the allowed bits")
    );

    // A partial trace says so, and its last coding is where it stopped.
    let partial = summary(TraceStatus::Partial(TraceStop::Budget));
    assert!(
        text::status(&partial)
            .0
            .starts_with("Partial. The capture stopped. 7 events")
    );
    let listing = Listing {
        of: None,
        total: Some(2),
        rows: [0, 1].map(|at| (at, coding(at, committed()))).into(),
        selected: Some(0),
    };
    assert!(!text::stopped_in(&partial, &listing, &listing.rows[&0]));
    assert!(text::stopped_in(&partial, &listing, &listing.rows[&1]));
    let complete = summary(TraceStatus::Complete);
    assert!(!text::stopped_in(&complete, &listing, &listing.rows[&1]));
}

#[test]
fn a_waiting_block_of_another_output_is_not_explained() {
    let mut decisions = Decisions::default();
    let mut other = output();
    other.bytes += 1;
    decisions.wait(250, node(16), other);
    assert_eq!(decisions.attach(7, summary(TraceStatus::Complete)).len(), 0);
    assert!(decisions.located().is_none() && decisions.is_open());
    assert!(decisions.notice().is_some_and(|(text, problem)| problem
        && text.starts_with("The trace attached, but its output is not the file")));
}
