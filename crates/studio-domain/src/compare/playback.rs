// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Paired playback scheduling over verified output-event mappings.
//!
//! One presentation clock drives both sides of a comparison along the rows of
//! a [`Mapping`]. The scheduler owns:
//!
//! - **Clock ownership ([`PairClockSource`]):** aligned exact rational
//!   timestamps when available, else one side's exact rational clock, else an
//!   explicit labelled playback-rate assumption ([`ASSUMED_PLAYBACK_RATE`]).
//!   An assumed rate never alters stream metadata.
//! - **Buffering and drop policy ([`PairDropPolicy`]):** the scheduler waits
//!   until every side required by the active row returns its exact mapped
//!   output ordinal. A slow side enters [`PairPlaybackState::Buffering`] and
//!   never causes an unaligned pair such as `A(n)/B(n-1)` to display. When a
//!   completed pair arrives after the next playable row is already due and a
//!   pair was shown within `min_display_interval`, the pair is dropped as an
//!   atomic unit and the scheduler advances to catch up. The first and last
//!   playable rows of a run are never dropped.
//! - **EOF and unmatched-tail policy ([`UnmatchedTailPolicy`]):** `Sides`
//!   views advance across unmatched rows showing only the present side (`None`
//!   for the absent side); `Difference` views stop cleanly before an unmatched
//!   row.
//! - **Bounded buffers:** at most [`MAX_PENDING_REQUESTS_PER_SIDE`] request
//!   and [`MAX_BUFFERED_DECODED_PER_SIDE`] ready output per side. Seeks bump
//!   the generation and reject obsolete responses.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{AlignmentBasis, Clock, Mapping, PairContent, Position, Segment, Side};
use crate::job::Rational;
use crate::preview::{GrainPolicy, PictureBox, PictureSurface, PictureTarget, PictureView};

/// Default playback rate used when neither side provides usable presentation
/// timing: 30 frames per second (`1/30` second per row).
pub const ASSUMED_PLAYBACK_RATE: Rational = Rational { num: 30, den: 1 };

/// Default minimum display cadence while catching up from late decodes: at
/// least one pair every 250 ms even when every decode is late.
pub const DEFAULT_MIN_DISPLAY_INTERVAL_MS: u32 = 250;

/// Largest allowed minimum display interval in [`PairDropPolicy::DropLate`].
pub const MAX_MIN_DISPLAY_INTERVAL_MS: u32 = 5_000;

/// Maximum in-flight decode requests held per side by [`PairScheduler`].
pub const MAX_PENDING_REQUESTS_PER_SIDE: usize = 1;

/// Maximum buffered decoded outputs held per side by [`PairScheduler`].
pub const MAX_BUFFERED_DECODED_PER_SIDE: usize = 1;

/// Maximum queued display pairs between engine and app (single overwrite slot).
pub const MAX_DISPLAY_QUEUE_PAIRS: usize = 1;

/// Which presentation clock governs paired playback timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairClockSource {
    /// Both sides have exact rational timestamps matched by
    /// [`AlignmentBasis::Timestamps`].
    AlignedTimestamps,
    /// One side's exact rational clock governs playback. `fallback_rate` is
    /// `Some` only when unmatched rows without that side require an explicit
    /// rate assumption.
    SideClock {
        /// The side that owns the exact presentation clock.
        side: Side,
        /// Explicit rate used only on rows where `side` has no output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_rate: Option<Rational>,
    },
    /// Neither side carries usable presentation timestamps. Playback uses
    /// `rate` as a visible assumption without changing stream metadata.
    AssumedRate {
        /// The assumed playback rate in rows per second.
        rate: Rational,
    },
}

impl PairClockSource {
    /// Whether any played row relies on an assumed playback rate.
    #[must_use]
    pub const fn uses_assumption(self) -> bool {
        matches!(
            self,
            Self::AssumedRate { .. }
                | Self::SideClock {
                    fallback_rate: Some(_),
                    ..
                }
        )
    }

    /// The assumed playback rate when an assumption is in effect.
    #[must_use]
    pub const fn assumed_rate(self) -> Option<Rational> {
        match self {
            Self::AlignedTimestamps
            | Self::SideClock {
                fallback_rate: None,
                ..
            } => None,
            Self::SideClock {
                fallback_rate: Some(rate),
                ..
            }
            | Self::AssumedRate { rate } => Some(rate),
        }
    }
}

/// How paired playback handles pairs that complete behind the presentation clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairDropPolicy {
    /// Wait for both sides of a row; if the pair completes after the next
    /// playable row is already due and a pair was shown within
    /// `min_display_interval_ms`, drop the pair atomically and advance.
    DropLate {
        /// Minimum cadence in milliseconds (`1..=`[`MAX_MIN_DISPLAY_INTERVAL_MS`]).
        min_display_interval_ms: u32,
    },
}

impl Default for PairDropPolicy {
    fn default() -> Self {
        Self::DropLate {
            min_display_interval_ms: DEFAULT_MIN_DISPLAY_INTERVAL_MS,
        }
    }
}

impl PairDropPolicy {
    /// Whether the policy parameters lie within valid bounds.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        match self {
            Self::DropLate {
                min_display_interval_ms,
            } => {
                min_display_interval_ms >= 1
                    && min_display_interval_ms <= MAX_MIN_DISPLAY_INTERVAL_MS
            }
        }
    }

    /// The minimum display interval as a [`Duration`].
    #[must_use]
    pub const fn min_display_interval(self) -> Duration {
        match self {
            Self::DropLate {
                min_display_interval_ms,
            } => Duration::from_millis(min_display_interval_ms as u64),
        }
    }
}

/// How paired playback behaves when it reaches an unmatched row (`OnlyA` or `OnlyB`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnmatchedTailPolicy {
    /// Continue through unmatched rows showing only the present side (`None`
    /// for the absent side, never a previous picture).
    #[default]
    PlayUnmatchedSides,
    /// Stop cleanly before any unmatched row so views that require both sides
    /// (such as native-plane differences) never display a stale pair.
    StopBeforeUnmatched,
}

/// Explicit paired playback policy sent with a playback request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PairPlaybackPolicy {
    /// How late pairs are buffered or dropped.
    pub drop: PairDropPolicy,
    /// How unmatched rows and tails are handled.
    pub tail: UnmatchedTailPolicy,
}

impl PairPlaybackPolicy {
    /// The canonical playback policy for `content`.
    #[must_use]
    pub const fn for_content(content: PairContent) -> Self {
        Self {
            drop: PairDropPolicy::DropLate {
                min_display_interval_ms: DEFAULT_MIN_DISPLAY_INTERVAL_MS,
            },
            tail: match content {
                PairContent::Sides => UnmatchedTailPolicy::PlayUnmatchedSides,
                PairContent::Difference { .. } => UnmatchedTailPolicy::StopBeforeUnmatched,
            },
        }
    }

    /// Whether every field lies within valid bounds.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.drop.is_valid()
    }
}

/// Which side(s) paired playback is waiting on while buffering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitingSide {
    /// Waiting on side A.
    SideA,
    /// Waiting on side B.
    SideB,
    /// Waiting on both sides.
    Both,
}

impl WaitingSide {
    /// The waiting indicator for one side.
    #[must_use]
    pub const fn of(side: Side) -> Self {
        match side {
            Side::A => Self::SideA,
            Side::B => Self::SideB,
        }
    }
}

/// Observable scheduling state during paired playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PairPlaybackState {
    /// Advancing on schedule.
    Playing,
    /// Waiting past the scheduled presentation time for one or both sides.
    Buffering {
        /// Which side(s) have not yet delivered the active row's output.
        waiting_for: WaitingSide,
    },
}

/// Why a paired playback run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairPlaybackEndReason {
    /// Reached the end of the verified mapping.
    EndOfMapping,
    /// Stopped before an unmatched row under [`UnmatchedTailPolicy::StopBeforeUnmatched`].
    UnmatchedTail,
    /// Stopped on request, seek, mode/surface change, or session close.
    Stopped,
    /// One side could not produce the mapped output at runtime (for example an
    /// unexpected truncation or decode error).
    SideRefused,
}

/// Request parameters for continuous paired playback in the preview process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparePlayRequest {
    /// Chosen by the app and increasing; echoed on every answer.
    pub generation: u64,
    /// Source or stream of side A.
    pub a: PictureTarget,
    /// Source or stream of side B.
    pub b: PictureTarget,
    /// Verified output-event mapping.
    pub mapping: Mapping,
    /// Presentation clock of side A.
    pub clock_a: Clock,
    /// Presentation clock of side B.
    pub clock_b: Clock,
    /// Alignment basis that produced `mapping`.
    pub basis: AlignmentBasis,
    /// Explicit fallback playback rate when stream timing is absent or unusable.
    pub assumed_rate: Rational,
    /// Buffering, drop and unmatched-tail policy.
    pub policy: PairPlaybackPolicy,
    /// First row index in `mapping` to play.
    pub from: u64,
    /// Film grain policy for both sides.
    pub grain: GrainPolicy,
    /// Surface of both sides. A difference needs a native plane.
    pub surface: PictureSurface,
    /// Which pictures to make.
    pub content: PairContent,
    /// Which part of each picture.
    pub view: PictureView,
    /// Largest size of each picture.
    pub size: PictureBox,
}

/// Exact non-negative rational time in seconds, reduced by GCD.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExactTime {
    num: u128,
    den: u128,
}

impl ExactTime {
    const ZERO: Self = Self { num: 0, den: 1 };

    const fn reduced(num: u128, den: u128) -> Self {
        if num == 0 {
            return Self::ZERO;
        }
        let g = gcd(num, den);
        Self {
            num: num / g,
            den: den / g,
        }
    }

    fn from_ticks(tick: Rational, ticks: u64) -> Self {
        let num = u128::from(ticks) * u128::from(tick.num);
        let den = u128::from(tick.den.max(1));
        Self::reduced(num, den)
    }

    fn from_steps(rate: Rational, steps: u64) -> Self {
        let num = u128::from(steps) * u128::from(rate.den);
        let den = u128::from(rate.num.max(1));
        Self::reduced(num, den)
    }

    fn checked_sub(self, earlier: Self) -> Option<Self> {
        let g = gcd(self.den, earlier.den);
        let lhs = self.num.checked_mul(earlier.den / g)?;
        let rhs = earlier.num.checked_mul(self.den / g)?;
        let diff = lhs.checked_sub(rhs)?;
        let den = self.den.checked_mul(earlier.den / g)?;
        Some(Self::reduced(diff, den))
    }

    fn saturating_add(self, other: Self) -> Self {
        let g = gcd(self.den, other.den);
        let scale_self = other.den / g;
        let scale_other = self.den / g;
        if let (Some(a), Some(b), Some(den)) = (
            self.num.checked_mul(scale_self),
            other.num.checked_mul(scale_other),
            self.den.checked_mul(scale_self),
        ) && let Some(sum) = a.checked_add(b)
        {
            return Self::reduced(sum, den);
        }
        // Fallback if mixed denominators exhaust u128: convert both to nanoseconds.
        let sum = self.to_duration().saturating_add(other.to_duration());
        Self::reduced(sum.as_nanos(), 1_000_000_000)
    }

    fn to_duration(self) -> Duration {
        let secs = self.num / self.den;
        let Ok(secs) = u64::try_from(secs) else {
            return Duration::MAX;
        };
        let rem = self.num % self.den;
        let nanos = rem
            .checked_mul(1_000_000_000)
            .map_or_else(
                || {
                    // Scale down denominator when rem * 1e9 overflows u128.
                    let shift = self.den / 1_000_000_000;
                    rem.checked_div(shift).unwrap_or(0)
                },
                |scaled| scaled / self.den,
            )
            .min(999_999_999);
        Duration::new(secs, u32::try_from(nanos).unwrap_or(999_999_999))
    }
}

const fn gcd(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    if a == 0 { 1 } else { a }
}

/// Verified mapping, single presentation clock and explicit playback policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairSchedule {
    mapping: Mapping,
    clock_a: Clock,
    clock_b: Clock,
    assumed_rate: Rational,
    clock_source: PairClockSource,
    policy: PairPlaybackPolicy,
}

impl PairSchedule {
    /// Builds a validated paired playback schedule.
    ///
    /// # Errors
    /// Returns a human-readable reason when the mapping is invalid or empty,
    /// the assumed playback rate or policy is invalid, or timestamp alignment
    /// lacks valid exact clocks.
    pub fn new(
        mapping: Mapping,
        clock_a: Clock,
        clock_b: Clock,
        basis: AlignmentBasis,
        assumed_rate: Rational,
        policy: PairPlaybackPolicy,
    ) -> Result<Self, &'static str> {
        if !mapping.is_valid() {
            return Err("The alignment mapping is invalid.");
        }
        if mapping.rows() == 0 {
            return Err("The comparison has no rows to play.");
        }
        if assumed_rate.num == 0 || assumed_rate.den == 0 {
            return Err("The assumed playback rate must be positive.");
        }
        if !policy.is_valid() {
            return Err("The playback policy is outside its allowed range.");
        }
        let clock_source = resolve_clock_source(&mapping, &clock_a, &clock_b, basis, assumed_rate)?;
        Ok(Self {
            mapping,
            clock_a,
            clock_b,
            assumed_rate,
            clock_source,
            policy,
        })
    }

    /// The verified output-event mapping.
    #[must_use]
    pub const fn mapping(&self) -> &Mapping {
        &self.mapping
    }

    /// Which clock owns playback timing and whether an assumption applies.
    #[must_use]
    pub const fn clock_source(&self) -> PairClockSource {
        self.clock_source
    }

    /// The playback policy.
    #[must_use]
    pub const fn policy(&self) -> PairPlaybackPolicy {
        self.policy
    }

    /// Total rows in the mapping.
    #[must_use]
    pub fn rows(&self) -> u64 {
        self.mapping.rows()
    }

    /// Whether `row` is playable under this schedule's tail policy.
    #[must_use]
    pub fn is_playable(&self, row: u64) -> bool {
        let Some(position) = self.mapping.row(row) else {
            return false;
        };
        match self.policy.tail {
            UnmatchedTailPolicy::PlayUnmatchedSides => true,
            UnmatchedTailPolicy::StopBeforeUnmatched => position.is_matched(),
        }
    }

    /// The next playable row immediately following `row`, if any.
    #[must_use]
    pub fn next_playable_row(&self, row: u64) -> Option<u64> {
        let next = row.checked_add(1)?;
        self.is_playable(next).then_some(next)
    }

    /// Exact rational presentation offset from `from_row` to `row`.
    /// Returns [`Duration::ZERO`] when `row <= from_row`.
    #[must_use]
    pub fn offset(&self, from_row: u64, row: u64) -> Duration {
        if row <= from_row {
            return Duration::ZERO;
        }
        match self.clock_source {
            PairClockSource::AlignedTimestamps => {
                match (
                    self.aligned_timestamp(from_row),
                    self.aligned_timestamp(row),
                ) {
                    (Some(start), Some(end)) => end
                        .checked_sub(start)
                        .unwrap_or(ExactTime::ZERO)
                        .to_duration(),
                    _ => ExactTime::from_steps(self.assumed_rate, row - from_row).to_duration(),
                }
            }
            PairClockSource::AssumedRate { rate } => {
                ExactTime::from_steps(rate, row - from_row).to_duration()
            }
            PairClockSource::SideClock { side, .. } => {
                self.side_clock_offset(side, from_row, row).to_duration()
            }
        }
    }

    fn clock(&self, side: Side) -> &Clock {
        match side {
            Side::A => &self.clock_a,
            Side::B => &self.clock_b,
        }
    }

    fn side_time(&self, side: Side, ordinal: u64) -> Option<ExactTime> {
        let (tick, ticks) = self.clock(side).ticks_at(ordinal)?;
        Some(ExactTime::from_ticks(tick, ticks))
    }

    fn aligned_timestamp(&self, row: u64) -> Option<ExactTime> {
        let position = self.mapping.row(row)?;
        if let Some(a) = position.a {
            self.side_time(Side::A, a)
        } else if let Some(b) = position.b {
            self.side_time(Side::B, b)
        } else {
            None
        }
    }

    fn side_clock_offset(&self, side: Side, from_row: u64, to_row: u64) -> ExactTime {
        let mut total = ExactTime::ZERO;
        let mut seg_start = 0_u64;
        // Last ordinal on `side` reached so far within `[from_row, to_row]`.
        let mut prev_had_row = false;
        let mut prev_side_ordinal: Option<u64> = None;

        for segment in &self.mapping.segments {
            let count = segment_rows(*segment);
            let seg_end = seg_start.saturating_add(count);
            if seg_end <= from_row {
                seg_start = seg_end;
                continue;
            }
            if seg_start > to_row {
                break;
            }
            let lo = from_row.max(seg_start) - seg_start;
            let hi = to_row.min(seg_end - 1) - seg_start;
            let first_ord = segment_side_ordinal(*segment, side, lo);
            let last_ord = segment_side_ordinal(*segment, side, hi);

            if prev_had_row {
                // Transition step from the end of the previous slice into `lo`.
                let transition = match (prev_side_ordinal, first_ord) {
                    (Some(prev), Some(next)) => self
                        .side_time(side, prev)
                        .zip(self.side_time(side, next))
                        .and_then(|(s, e)| e.checked_sub(s))
                        .unwrap_or_else(|| ExactTime::from_steps(self.assumed_rate, 1)),
                    _ => ExactTime::from_steps(self.assumed_rate, 1),
                };
                total = total.saturating_add(transition);
            }

            // Span inside this segment from `lo` to `hi`.
            if hi > lo {
                let span = match (first_ord, last_ord) {
                    (Some(start_ord), Some(end_ord)) => self
                        .side_time(side, start_ord)
                        .zip(self.side_time(side, end_ord))
                        .and_then(|(s, e)| e.checked_sub(s))
                        .unwrap_or_else(|| ExactTime::from_steps(self.assumed_rate, hi - lo)),
                    _ => ExactTime::from_steps(self.assumed_rate, hi - lo),
                };
                total = total.saturating_add(span);
            }

            prev_had_row = true;
            prev_side_ordinal = last_ord;
            seg_start = seg_end;
        }

        total
    }
}

const fn segment_rows(segment: Segment) -> u64 {
    match segment {
        Segment::Matched { count, .. }
        | Segment::OnlyA { count, .. }
        | Segment::OnlyB { count, .. } => count,
    }
}

const fn segment_side_ordinal(segment: Segment, side: Side, offset: u64) -> Option<u64> {
    match (segment, side) {
        (Segment::Matched { a, .. } | Segment::OnlyA { first: a, .. }, Side::A) => Some(a + offset),
        (Segment::Matched { b, .. } | Segment::OnlyB { first: b, .. }, Side::B) => Some(b + offset),
        (Segment::OnlyA { .. }, Side::B) | (Segment::OnlyB { .. }, Side::A) => None,
    }
}

fn mapping_side_outputs(mapping: &Mapping, side: Side) -> u64 {
    mapping
        .segments
        .iter()
        .map(|segment| match (*segment, side) {
            (Segment::Matched { count, .. } | Segment::OnlyA { count, .. }, Side::A)
            | (Segment::Matched { count, .. } | Segment::OnlyB { count, .. }, Side::B) => count,
            (Segment::OnlyA { .. }, Side::B) | (Segment::OnlyB { .. }, Side::A) => 0,
        })
        .sum()
}

fn mapping_has_gaps_for(mapping: &Mapping, side: Side) -> bool {
    mapping
        .segments
        .iter()
        .any(|segment| segment_side_ordinal(*segment, side, 0).is_none())
}

fn resolve_clock_source(
    mapping: &Mapping,
    clock_a: &Clock,
    clock_b: &Clock,
    basis: AlignmentBasis,
    assumed_rate: Rational,
) -> Result<PairClockSource, &'static str> {
    let outputs_a = mapping_side_outputs(mapping, Side::A);
    let outputs_b = mapping_side_outputs(mapping, Side::B);
    let a_covers = outputs_a > 0 && clock_a.covers_outputs(outputs_a);
    let b_covers = outputs_b > 0 && clock_b.covers_outputs(outputs_b);
    match basis {
        AlignmentBasis::Timestamps => {
            let a_ok = outputs_a == 0 || a_covers;
            let b_ok = outputs_b == 0 || b_covers;
            if !a_ok || !b_ok {
                return Err(
                    "Timestamp alignment requires valid exact clocks covering every mapped output.",
                );
            }
            Ok(PairClockSource::AlignedTimestamps)
        }
        AlignmentBasis::Provenance | AlignmentBasis::AssumedOffset { .. } => {
            if a_covers {
                let fallback_rate = mapping_has_gaps_for(mapping, Side::A).then_some(assumed_rate);
                Ok(PairClockSource::SideClock {
                    side: Side::A,
                    fallback_rate,
                })
            } else if b_covers {
                let fallback_rate = mapping_has_gaps_for(mapping, Side::B).then_some(assumed_rate);
                Ok(PairClockSource::SideClock {
                    side: Side::B,
                    fallback_rate,
                })
            } else {
                Ok(PairClockSource::AssumedRate { rate: assumed_rate })
            }
        }
    }
}

/// One bounded fetch request issued by [`PairScheduler`] for one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SideFetch {
    /// Active playback generation.
    pub generation: u64,
    /// Mapping row index.
    pub row: u64,
    /// Which side to decode.
    pub side: Side,
    /// Exact output ordinal in display order for `side`.
    pub ordinal: u64,
}

/// Action returned by [`PairScheduler`] after a side completes, fails, or a
/// clock deadline fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerStep {
    /// One side arrived on time; waiting for the other side of the active row.
    WaitingForPartner,
    /// Past the active row's presentation deadline while waiting for one or
    /// both sides.
    Buffering {
        /// Active row index.
        row: u64,
        /// Which side(s) are still pending.
        waiting_for: WaitingSide,
    },
    /// Both required sides of `row` are ready ahead of `due`. Wait without
    /// busy polling until `due`, then call [`PairScheduler::on_timer`].
    WaitUntil {
        /// Active row index.
        row: u64,
        /// Verified output ordinals of the pair.
        position: Position,
        /// Monotonic clock deadline for presenting this row.
        due: Duration,
    },
    /// Present the aligned pair for `row` immediately.
    Present {
        /// Presented row index.
        row: u64,
        /// Verified output ordinals of the pair.
        position: Position,
    },
    /// Drop `row` atomically because the next playable row is already due and
    /// a pair was shown recently under [`PairDropPolicy`].
    DropLate {
        /// Dropped row index.
        row: u64,
        /// Verified output ordinals of the dropped row.
        position: Position,
        /// Cumulative dropped pairs in this run.
        dropped: u64,
    },
    /// Response belonged to an obsolete generation, unexpected side, or wrong
    /// ordinal and was discarded.
    IgnoredStale,
    /// Playback reached its terminal condition.
    Ended {
        /// Last row presented, if any.
        last_row: Option<u64>,
        /// Terminal reason.
        reason: PairPlaybackEndReason,
        /// Cumulative presented pairs in this run.
        displayed: u64,
        /// Cumulative dropped pairs in this run.
        dropped: u64,
    },
}

/// Deterministic paired-playback state machine over a [`PairSchedule`].
///
/// The scheduler holds no real clock or I/O handle. Callers pass monotonic
/// [`Duration`] timestamps so production code (anchored to `Instant::now()`)
/// and fake-clock harnesses execute the exact same scheduling logic.
#[derive(Debug, Clone)]
pub struct PairScheduler {
    generation: u64,
    schedule: PairSchedule,
    start_row: u64,
    anchor: Duration,
    current_row: u64,
    pending: [Option<u64>; 2],
    ready: [Option<u64>; 2],
    last_shown_row: Option<u64>,
    last_shown_at: Option<Duration>,
    skipped_row: Option<u64>,
    displayed: u64,
    dropped: u64,
    buffering: Option<WaitingSide>,
    ended: Option<PairPlaybackEndReason>,
}

impl PairScheduler {
    /// Creates a new scheduler starting at `from_row` with monotonic time `now`.
    #[must_use]
    pub const fn new(
        generation: u64,
        schedule: PairSchedule,
        from_row: u64,
        now: Duration,
    ) -> Self {
        Self {
            generation,
            schedule,
            start_row: from_row,
            anchor: now,
            current_row: from_row,
            pending: [None, None],
            ready: [None, None],
            last_shown_row: None,
            last_shown_at: None,
            skipped_row: None,
            displayed: 0,
            dropped: 0,
            buffering: None,
            ended: None,
        }
    }

    /// Active playback generation.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Underlying schedule.
    #[must_use]
    pub const fn schedule(&self) -> &PairSchedule {
        &self.schedule
    }

    /// Row currently being assembled or scheduled.
    #[must_use]
    pub const fn current_row(&self) -> u64 {
        self.current_row
    }

    /// Last row that was presented.
    #[must_use]
    pub const fn last_shown_row(&self) -> Option<u64> {
        self.last_shown_row
    }

    /// Most recent row dropped as late, cleared on the next presentation or seek.
    #[must_use]
    pub const fn skipped_row(&self) -> Option<u64> {
        self.skipped_row
    }

    /// Cumulative pairs presented in this run.
    #[must_use]
    pub const fn displayed(&self) -> u64 {
        self.displayed
    }

    /// Cumulative pairs dropped as late in this run.
    #[must_use]
    pub const fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Current playback state (`Playing` or `Buffering`).
    #[must_use]
    pub const fn state(&self) -> PairPlaybackState {
        match self.buffering {
            Some(waiting_for) => PairPlaybackState::Buffering { waiting_for },
            None => PairPlaybackState::Playing,
        }
    }

    /// Terminal reason once playback has ended.
    #[must_use]
    pub const fn ended(&self) -> Option<PairPlaybackEndReason> {
        self.ended
    }

    /// Number of pending fetch requests on `side` (`0` or `1`).
    #[must_use]
    pub const fn pending_count(&self, side: Side) -> usize {
        if self.pending[side as usize].is_some() {
            1
        } else {
            0
        }
    }

    /// Number of buffered ready outputs on `side` (`0` or `1`).
    #[must_use]
    pub const fn ready_count(&self, side: Side) -> usize {
        if self.ready[side as usize].is_some() {
            1
        } else {
            0
        }
    }

    /// Scheduled monotonic presentation deadline for `row`.
    #[must_use]
    pub fn due_for(&self, row: u64) -> Duration {
        self.anchor
            .saturating_add(self.schedule.offset(self.start_row, row))
    }

    /// Coalesces a seek: bumps generation, clears all pending/ready buffers,
    /// resets per-run counters, and re-anchors the presentation clock at
    /// `from_row` and `now`.
    pub const fn seek(&mut self, new_generation: u64, from_row: u64, now: Duration) {
        self.generation = new_generation;
        self.start_row = from_row;
        self.anchor = now;
        self.current_row = from_row;
        self.pending = [None, None];
        self.ready = [None, None];
        self.last_shown_row = None;
        self.last_shown_at = None;
        self.skipped_row = None;
        self.displayed = 0;
        self.dropped = 0;
        self.buffering = None;
        self.ended = None;
    }

    /// Issues bounded fetch requests (at most one per side) for the active row.
    /// When the active row reaches EOF or an unmatched-tail stop boundary,
    /// sets [`Self::ended`] and returns an empty vector.
    pub fn next_fetches(&mut self) -> Vec<SideFetch> {
        if self.ended.is_some() {
            return Vec::new();
        }
        let Some(position) = self.schedule.mapping.row(self.current_row) else {
            self.buffering = None;
            self.ended = Some(PairPlaybackEndReason::EndOfMapping);
            return Vec::new();
        };
        if self.schedule.policy.tail == UnmatchedTailPolicy::StopBeforeUnmatched
            && !position.is_matched()
        {
            self.buffering = None;
            self.ended = Some(PairPlaybackEndReason::UnmatchedTail);
            return Vec::new();
        }
        let mut fetches = Vec::with_capacity(2);
        for (side, ordinal) in [(Side::A, position.a), (Side::B, position.b)] {
            let slot = side as usize;
            if let Some(ordinal) = ordinal
                && self.pending[slot].is_none()
                && self.ready[slot] != Some(ordinal)
            {
                self.pending[slot] = Some(ordinal);
                fetches.push(SideFetch {
                    generation: self.generation,
                    row: self.current_row,
                    side,
                    ordinal,
                });
            }
        }
        fetches
    }

    /// Records that `side` delivered decoded output `ordinal` under `generation`
    /// at monotonic time `now`.
    pub fn on_side_ready(
        &mut self,
        generation: u64,
        side: Side,
        ordinal: u64,
        now: Duration,
    ) -> SchedulerStep {
        if self.ended.is_some() || generation != self.generation {
            return SchedulerStep::IgnoredStale;
        }
        let slot = side as usize;
        if self.pending[slot] != Some(ordinal) {
            return SchedulerStep::IgnoredStale;
        }
        let Some(position) = self.schedule.mapping.row(self.current_row) else {
            return SchedulerStep::IgnoredStale;
        };
        if position.ordinal(side) != Some(ordinal) {
            return SchedulerStep::IgnoredStale;
        }
        self.pending[slot] = None;
        self.ready[slot] = Some(ordinal);

        if self.row_ready(position) {
            self.buffering = None;
            return self.evaluate_ready_row(position, now);
        }

        let waiting_for = match side {
            Side::A => WaitingSide::SideB,
            Side::B => WaitingSide::SideA,
        };
        if now > self.due_for(self.current_row) {
            self.buffering = Some(waiting_for);
            SchedulerStep::Buffering {
                row: self.current_row,
                waiting_for,
            }
        } else {
            SchedulerStep::WaitingForPartner
        }
    }

    /// Checks a deadline or polling tick at monotonic time `now`.
    pub fn on_timer(&mut self, now: Duration) -> SchedulerStep {
        if let Some(reason) = self.ended {
            return SchedulerStep::Ended {
                last_row: self.last_shown_row,
                reason,
                displayed: self.displayed,
                dropped: self.dropped,
            };
        }
        let Some(position) = self.schedule.mapping.row(self.current_row) else {
            self.buffering = None;
            self.ended = Some(PairPlaybackEndReason::EndOfMapping);
            return SchedulerStep::Ended {
                last_row: self.last_shown_row,
                reason: PairPlaybackEndReason::EndOfMapping,
                displayed: self.displayed,
                dropped: self.dropped,
            };
        };
        if self.schedule.policy.tail == UnmatchedTailPolicy::StopBeforeUnmatched
            && !position.is_matched()
        {
            self.buffering = None;
            self.ended = Some(PairPlaybackEndReason::UnmatchedTail);
            return SchedulerStep::Ended {
                last_row: self.last_shown_row,
                reason: PairPlaybackEndReason::UnmatchedTail,
                displayed: self.displayed,
                dropped: self.dropped,
            };
        }
        if self.row_ready(position) {
            self.buffering = None;
            return self.evaluate_ready_row(position, now);
        }
        let need_a = position.a.is_some() && self.ready[0] != position.a;
        let need_b = position.b.is_some() && self.ready[1] != position.b;
        let waiting_for = match (need_a, need_b) {
            (true, true) => WaitingSide::Both,
            (true, false) => WaitingSide::SideA,
            (false, true) => WaitingSide::SideB,
            (false, false) => {
                self.buffering = None;
                return self.evaluate_ready_row(position, now);
            }
        };
        if now > self.due_for(self.current_row) {
            self.buffering = Some(waiting_for);
            SchedulerStep::Buffering {
                row: self.current_row,
                waiting_for,
            }
        } else {
            SchedulerStep::WaitingForPartner
        }
    }

    /// Records that `side` failed to produce `ordinal` at runtime (for example
    /// an unexpected truncation). Rejects stale responses, drops any partial
    /// row state so no mismatched pair can appear, and ends playback cleanly.
    pub fn on_side_refused(&mut self, generation: u64, side: Side, ordinal: u64) -> SchedulerStep {
        if self.ended.is_some() || generation != self.generation {
            return SchedulerStep::IgnoredStale;
        }
        let slot = side as usize;
        if self.pending[slot] != Some(ordinal) {
            return SchedulerStep::IgnoredStale;
        }
        self.pending = [None, None];
        self.ready = [None, None];
        self.buffering = None;
        self.ended = Some(PairPlaybackEndReason::SideRefused);
        SchedulerStep::Ended {
            last_row: self.last_shown_row,
            reason: PairPlaybackEndReason::SideRefused,
            displayed: self.displayed,
            dropped: self.dropped,
        }
    }

    /// Records that a skipped row was flushed right before termination so
    /// counters and `last_shown_row` reflect the final displayed row.
    pub const fn record_flushed_skipped(&mut self, row: u64) {
        self.last_shown_row = Some(row);
        self.displayed += 1;
        self.dropped = self.dropped.saturating_sub(1);
        self.skipped_row = None;
    }

    fn row_ready(&self, position: Position) -> bool {
        self.ready[0] == position.a && self.ready[1] == position.b
    }

    fn evaluate_ready_row(&mut self, position: Position, now: Duration) -> SchedulerStep {
        let row = self.current_row;
        let due = self.due_for(row);
        if now < due {
            return SchedulerStep::WaitUntil { row, position, due };
        }
        let next_due = self
            .schedule
            .next_playable_row(row)
            .map(|next| self.due_for(next));
        let min_interval = self.schedule.policy.drop.min_display_interval();
        let late_for_next = next_due.is_some_and(|nd| now >= nd);
        let shown_recently = self
            .last_shown_at
            .is_some_and(|shown| now.saturating_sub(shown) < min_interval);

        if self.last_shown_row.is_some() && late_for_next && shown_recently {
            self.dropped += 1;
            self.skipped_row = Some(row);
            self.ready = [None, None];
            self.current_row = row.saturating_add(1);
            SchedulerStep::DropLate {
                row,
                position,
                dropped: self.dropped,
            }
        } else {
            self.last_shown_row = Some(row);
            self.last_shown_at = Some(now);
            self.displayed += 1;
            self.skipped_row = None;
            self.ready = [None, None];
            self.current_row = row.saturating_add(1);
            SchedulerStep::Present { row, position }
        }
    }
}

#[cfg(test)]
mod tests;
