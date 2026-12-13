// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;
use crate::compare::{ClockBuilder, ClockRun, Track, align_by_offset, align_by_timestamps};

const FPS_30: Rational = Rational { num: 30, den: 1 };

fn exact_clock(tick: Rational, pts: impl IntoIterator<Item = u64>) -> Clock {
    let mut builder = ClockBuilder::new(tick);
    for value in pts {
        builder.push(value);
    }
    builder.finish()
}

fn ramp_10_clock() -> Clock {
    exact_clock(Rational { num: 1, den: 30 }, 0..10)
}

fn aligned_schedule(count_a: u64, count_b: u64, policy: PairPlaybackPolicy) -> PairSchedule {
    let clock_a = exact_clock(Rational { num: 1, den: 30 }, 0..count_a);
    let clock_b = exact_clock(Rational { num: 1, den: 30 }, 0..count_b);
    let mapping = align_by_timestamps(
        Track {
            outputs: count_a,
            clock: &clock_a,
        },
        Track {
            outputs: count_b,
            clock: &clock_b,
        },
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    PairSchedule::new(
        mapping,
        clock_a,
        clock_b,
        AlignmentBasis::Timestamps,
        ASSUMED_PLAYBACK_RATE,
        policy,
    )
    .unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn exact_rational_offsets_have_zero_cumulative_drift() {
    let schedule = aligned_schedule(10, 10, PairPlaybackPolicy::default());
    assert_eq!(schedule.clock_source(), PairClockSource::AlignedTimestamps);
    assert!(!schedule.clock_source().uses_assumption());
    assert_eq!(schedule.offset(0, 0), Duration::ZERO);
    assert_eq!(schedule.offset(0, 1), Duration::from_nanos(33_333_333));
    assert_eq!(schedule.offset(0, 3), Duration::from_millis(100));
    assert_eq!(schedule.offset(0, 6), Duration::from_millis(200));
    assert_eq!(schedule.offset(0, 9), Duration::from_millis(300));
    assert_eq!(schedule.offset(3, 6), Duration::from_millis(100));
}

#[test]
fn mapping_rejects_gaps_and_nonzero_starts() {
    let gapped = Mapping {
        segments: vec![
            Segment::Matched {
                a: 0,
                b: 0,
                count: 2,
            },
            Segment::Matched {
                a: 3,
                b: 2,
                count: 2,
            },
        ],
    };
    assert!(!gapped.is_valid());
    let nonzero = Mapping {
        segments: vec![Segment::Matched {
            a: 1,
            b: 0,
            count: 2,
        }],
    };
    assert!(!nonzero.is_valid());
    assert!(
        PairSchedule::new(
            gapped,
            Clock::Absent,
            Clock::Absent,
            AlignmentBasis::AssumedOffset { offset: 0 },
            FPS_30,
            PairPlaybackPolicy::default(),
        )
        .is_err()
    );
}

#[test]
fn clock_coverage_validates_zero_step_final_run_against_mapped_outputs() {
    let single_frame_clock = Clock::Exact {
        tick: Rational { num: 1, den: 30 },
        runs: vec![ClockRun {
            first: 0,
            start: 0,
            step: 0,
        }],
    };
    assert!(single_frame_clock.covers_outputs(1));
    assert!(!single_frame_clock.covers_outputs(2));

    // A 1-row mapping accepts the zero-step single-output clock.
    let one_row = align_by_offset(1, 1, 0);
    let ok = PairSchedule::new(
        one_row,
        single_frame_clock.clone(),
        single_frame_clock.clone(),
        AlignmentBasis::Timestamps,
        FPS_30,
        PairPlaybackPolicy::default(),
    );
    assert!(ok.is_ok());

    // A 2-row mapping refuses the zero-step clock for timestamp alignment,
    // and falls back to AssumedRate under AssumedOffset.
    let two_rows = align_by_offset(2, 2, 0);
    assert!(
        PairSchedule::new(
            two_rows.clone(),
            single_frame_clock.clone(),
            single_frame_clock.clone(),
            AlignmentBasis::Timestamps,
            FPS_30,
            PairPlaybackPolicy::default(),
        )
        .is_err()
    );
    let fallback = PairSchedule::new(
        two_rows,
        single_frame_clock.clone(),
        single_frame_clock,
        AlignmentBasis::AssumedOffset { offset: 0 },
        FPS_30,
        PairPlaybackPolicy::default(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        fallback.clock_source(),
        PairClockSource::AssumedRate { rate: FPS_30 }
    );
}

#[test]
fn unknown_timing_reports_explicit_assumption_without_mutating_clocks() {
    let mapping = align_by_offset(10, 10, 0);
    let schedule = PairSchedule::new(
        mapping,
        Clock::Absent,
        Clock::Absent,
        AlignmentBasis::AssumedOffset { offset: 0 },
        FPS_30,
        PairPlaybackPolicy::default(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        schedule.clock_source(),
        PairClockSource::AssumedRate { rate: FPS_30 }
    );
    assert!(schedule.clock_source().uses_assumption());
    assert_eq!(schedule.clock_source().assumed_rate(), Some(FPS_30));
    assert_eq!(schedule.offset(0, 3), Duration::from_millis(100));
    assert_eq!(schedule.offset(0, 9), Duration::from_millis(300));
}

#[test]
fn provenance_uses_exact_side_clock_and_marks_unmatched_fallback() {
    let clock_a = ramp_10_clock();
    // Side B starts 2 outputs ahead (OnlyB rows 0..2), then Matched 0..8.
    let mapping = align_by_offset(10, 10, 2);
    let schedule = PairSchedule::new(
        mapping,
        clock_a,
        Clock::Absent,
        AlignmentBasis::AssumedOffset { offset: 2 },
        FPS_30,
        PairPlaybackPolicy::default(),
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        schedule.clock_source(),
        PairClockSource::SideClock {
            side: Side::A,
            fallback_rate: Some(FPS_30),
        }
    );
    assert!(schedule.clock_source().uses_assumption());
    // Row 0 -> Row 2 crosses 2 OnlyB rows at 1/30 s each, then Row 2 -> Row 5 is 3 exact A steps.
    assert_eq!(schedule.offset(0, 5), Duration::from_nanos(166_666_666));
    assert_eq!(schedule.offset(0, 6), Duration::from_millis(200));
}

/// Required vector `c05-paired-clock` (fake-clock harness):
/// 10 outputs at 1/30 s, side B delayed at outputs 3 and 7, reordered
/// responses across sides and obsolete generations, and truncated tail on B.
#[test]
#[allow(clippy::too_many_lines)]
fn paired_clock_delays_reorders_and_truncated_tail_preserve_exact_identity() {
    let schedule = aligned_schedule(10, 8, PairPlaybackPolicy::for_content(PairContent::Sides));
    let mut sched = PairScheduler::new(1, schedule, 0, Duration::ZERO);
    let mut clock = Duration::ZERO;
    let mut displayed: Vec<(u64, Position)> = Vec::new();
    let mut dropped: Vec<u64> = Vec::new();
    let mut buffered_events: Vec<(u64, WaitingSide)> = Vec::new();

    loop {
        let fetches = sched.next_fetches();
        assert!(sched.pending_count(Side::A) <= MAX_PENDING_REQUESTS_PER_SIDE);
        assert!(sched.pending_count(Side::B) <= MAX_PENDING_REQUESTS_PER_SIDE);
        if fetches.is_empty() {
            assert_eq!(sched.ended(), Some(PairPlaybackEndReason::EndOfMapping));
            break;
        }
        let row = fetches[0].row;

        // Inject obsolete generation and wrong-ordinal reordered noise: must be ignored.
        assert_eq!(
            sched.on_side_ready(0, Side::B, 0, clock),
            SchedulerStep::IgnoredStale
        );
        if row > 0 {
            assert_eq!(
                sched.on_side_ready(1, Side::B, row - 1, clock),
                SchedulerStep::IgnoredStale
            );
        }

        // Reorder across sides on even rows: deliver B before A.
        let ordered: Vec<SideFetch> = if row.is_multiple_of(2) && fetches.len() == 2 {
            vec![fetches[1], fetches[0]]
        } else {
            fetches
        };

        let mut step = SchedulerStep::WaitingForPartner;
        for fetch in ordered {
            // Inject delay on side B at outputs 3 (55 ms: past row 4's due time -> drop)
            // and 7 (20 ms: past row 7's due time, before row 8 -> buffer then display).
            let delay = match (fetch.side, fetch.ordinal) {
                (Side::B, 3) => Duration::from_millis(55),
                (Side::B, 7) => Duration::from_millis(20),
                _ => Duration::from_millis(2),
            };
            if fetch.side == Side::B && matches!(fetch.ordinal, 3 | 7) {
                // Advance past due time while B is still decoding: must enter Buffering.
                let mid = sched.due_for(row) + Duration::from_millis(5);
                if mid > clock {
                    clock = mid;
                    if let SchedulerStep::Buffering {
                        row: buf_row,
                        waiting_for,
                    } = sched.on_timer(clock)
                    {
                        buffered_events.push((buf_row, waiting_for));
                    }
                }
            }
            clock += delay;
            step = sched.on_side_ready(fetch.generation, fetch.side, fetch.ordinal, clock);
            assert!(sched.ready_count(Side::A) <= MAX_BUFFERED_DECODED_PER_SIDE);
            assert!(sched.ready_count(Side::B) <= MAX_BUFFERED_DECODED_PER_SIDE);
        }

        if let SchedulerStep::WaitUntil { due, .. } = step {
            clock = due;
            step = sched.on_timer(clock);
        }

        match step {
            SchedulerStep::Present { row, position } => {
                // Never display mismatched ordinals A(n)/B(n-1).
                if let (Some(a), Some(b)) = (position.a, position.b) {
                    assert_eq!(a, b);
                }
                displayed.push((row, position));
            }
            SchedulerStep::DropLate { row, .. } => {
                dropped.push(row);
            }
            other => unreachable!("unexpected step {other:?} at row {row}"),
        }
    }

    // B delayed at outputs 3 and 7 triggered explicit buffering waiting on SideB.
    assert!(buffered_events.contains(&(3, WaitingSide::SideB)));
    assert!(buffered_events.contains(&(7, WaitingSide::SideB)));
    // Output 3 arrived after output 4 was due -> dropped atomically, never A(3)/B(2).
    assert_eq!(dropped, vec![3]);
    // Matched outputs 0..8 (minus dropped 3) plus unmatched tail 8, 9 with b = None.
    let expected: Vec<(u64, Position)> = vec![
        (
            0,
            Position {
                a: Some(0),
                b: Some(0),
            },
        ),
        (
            1,
            Position {
                a: Some(1),
                b: Some(1),
            },
        ),
        (
            2,
            Position {
                a: Some(2),
                b: Some(2),
            },
        ),
        (
            4,
            Position {
                a: Some(4),
                b: Some(4),
            },
        ),
        (
            5,
            Position {
                a: Some(5),
                b: Some(5),
            },
        ),
        (
            6,
            Position {
                a: Some(6),
                b: Some(6),
            },
        ),
        (
            7,
            Position {
                a: Some(7),
                b: Some(7),
            },
        ),
        (
            8,
            Position {
                a: Some(8),
                b: None,
            },
        ),
        (
            9,
            Position {
                a: Some(9),
                b: None,
            },
        ),
    ];
    assert_eq!(displayed, expected);
    assert_eq!(sched.displayed(), 9);
    assert_eq!(sched.dropped(), 1);
}

#[test]
fn difference_tail_policy_stops_before_unmatched_tail_in_both_fetches_and_timer() {
    let policy = PairPlaybackPolicy::for_content(PairContent::Difference {
        display: crate::compare::DifferenceDisplay {
            signed: true,
            gain: 1,
        },
    });
    let schedule = aligned_schedule(10, 8, policy);
    let mut sched = PairScheduler::new(1, schedule, 7, Duration::ZERO);
    let _ = sched.next_fetches();
    assert_eq!(
        sched.on_side_ready(1, Side::A, 7, Duration::ZERO),
        SchedulerStep::WaitingForPartner
    );
    assert_eq!(
        sched.on_side_ready(1, Side::B, 7, Duration::ZERO),
        SchedulerStep::Present {
            row: 7,
            position: Position {
                a: Some(7),
                b: Some(7),
            },
        }
    );
    // Calling `on_timer` before `next_fetches` at unmatched row 8 must end
    // with UnmatchedTail rather than Buffering.
    assert_eq!(
        sched.on_timer(Duration::from_millis(100)),
        SchedulerStep::Ended {
            last_row: Some(7),
            reason: PairPlaybackEndReason::UnmatchedTail,
            displayed: 1,
            dropped: 0,
        }
    );
    assert_eq!(sched.ended(), Some(PairPlaybackEndReason::UnmatchedTail));
}

#[test]
fn rapid_seek_coalesces_resets_counters_and_rejects_obsolete_generations() {
    let schedule = aligned_schedule(10, 10, PairPlaybackPolicy::default());
    let mut sched = PairScheduler::new(1, schedule, 0, Duration::ZERO);
    let fetches_1 = sched.next_fetches();
    assert_eq!(fetches_1.len(), 2);
    assert_eq!(
        sched.on_side_ready(1, Side::A, 0, Duration::ZERO),
        SchedulerStep::WaitingForPartner
    );
    assert_eq!(
        sched.on_side_ready(1, Side::B, 0, Duration::ZERO),
        SchedulerStep::Present {
            row: 0,
            position: Position {
                a: Some(0),
                b: Some(0),
            },
        }
    );
    assert_eq!(sched.displayed(), 1);
    let _ = sched.next_fetches();
    assert_eq!(
        sched.on_side_ready(1, Side::A, 1, Duration::from_millis(40)),
        SchedulerStep::Buffering {
            row: 1,
            waiting_for: WaitingSide::SideB,
        }
    );
    sched.seek(2, 3, Duration::from_millis(45));
    sched.seek(3, 6, Duration::from_millis(47));
    sched.seek(4, 5, Duration::from_millis(50));
    assert_eq!(sched.displayed(), 0);
    assert_eq!(sched.dropped(), 0);
    assert_eq!(sched.pending_count(Side::A), 0);
    assert_eq!(sched.ready_count(Side::A), 0);
    // Late response from gen 1 is rejected.
    assert_eq!(
        sched.on_side_ready(1, Side::B, 1, Duration::from_millis(52)),
        SchedulerStep::IgnoredStale
    );
    // Gen 4 fetches row 5 and presents it immediately on arrival.
    let fetches_4 = sched.next_fetches();
    assert_eq!(
        fetches_4,
        vec![
            SideFetch {
                generation: 4,
                row: 5,
                side: Side::A,
                ordinal: 5,
            },
            SideFetch {
                generation: 4,
                row: 5,
                side: Side::B,
                ordinal: 5,
            },
        ]
    );
    assert_eq!(
        sched.on_side_ready(4, Side::A, 5, Duration::from_millis(50)),
        SchedulerStep::WaitingForPartner
    );
    assert_eq!(
        sched.on_side_ready(4, Side::B, 5, Duration::from_millis(52)),
        SchedulerStep::Present {
            row: 5,
            position: Position {
                a: Some(5),
                b: Some(5),
            },
        }
    );
    assert_eq!(sched.displayed(), 1);
    assert_eq!(sched.dropped(), 0);
}

#[test]
fn runtime_side_refusal_clears_partial_pair_and_ends_cleanly() {
    let schedule = aligned_schedule(10, 10, PairPlaybackPolicy::default());
    let mut sched = PairScheduler::new(1, schedule, 7, Duration::ZERO);
    let _ = sched.next_fetches();
    assert_eq!(
        sched.on_side_ready(1, Side::A, 7, Duration::ZERO),
        SchedulerStep::WaitingForPartner
    );
    assert_eq!(
        sched.on_side_ready(1, Side::B, 7, Duration::from_millis(2)),
        SchedulerStep::Present {
            row: 7,
            position: Position {
                a: Some(7),
                b: Some(7),
            },
        }
    );
    // Row 8: A succeeds before due(8) = 33.3 ms, B unexpectedly truncates ->
    // no mismatched pair, ends SideRefused.
    let _ = sched.next_fetches();
    assert_eq!(
        sched.on_side_ready(1, Side::A, 8, Duration::from_millis(20)),
        SchedulerStep::WaitingForPartner
    );
    assert_eq!(
        sched.on_side_refused(1, Side::B, 8),
        SchedulerStep::Ended {
            last_row: Some(7),
            reason: PairPlaybackEndReason::SideRefused,
            displayed: 1,
            dropped: 0,
        }
    );
    assert_eq!(sched.ready_count(Side::A), 0);
    assert_eq!(sched.ready_count(Side::B), 0);
    assert_eq!(sched.next_fetches(), []);
}

#[test]
fn minimum_display_interval_guarantees_progress_under_sustained_slowdown() {
    let schedule = aligned_schedule(
        10,
        10,
        PairPlaybackPolicy {
            drop: PairDropPolicy::DropLate {
                min_display_interval_ms: 250,
            },
            tail: UnmatchedTailPolicy::PlayUnmatchedSides,
        },
    );
    let mut sched = PairScheduler::new(1, schedule, 0, Duration::ZERO);
    let mut clock = Duration::ZERO;
    let mut shown = Vec::new();
    let mut dropped = Vec::new();
    // Every frame takes 100 ms to decode (3x slower than 30 fps).
    loop {
        let fetches = sched.next_fetches();
        if fetches.is_empty() {
            break;
        }
        let mut step = SchedulerStep::WaitingForPartner;
        for fetch in fetches {
            clock += Duration::from_millis(50);
            step = sched.on_side_ready(fetch.generation, fetch.side, fetch.ordinal, clock);
        }
        match step {
            SchedulerStep::Present { row, .. } => shown.push(row),
            SchedulerStep::DropLate { row, .. } => dropped.push(row),
            other => unreachable!("unexpected {other:?}"),
        }
    }
    // First row (0) and last row (9) are always shown, plus periodic rows every >= 250 ms.
    assert_eq!(shown.first().copied(), Some(0));
    assert_eq!(shown.last().copied(), Some(9));
    assert!(shown.len() >= 4, "expected progress cadence, got {shown:?}");
    assert_ne!(dropped, [] as [u64; 0]);
}
