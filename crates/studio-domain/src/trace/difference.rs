// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Observed differences. Subtract the selected record from its counterpart.
//! Keep search estimates separate from measured output sizes.

use serde::{Deserialize, Serialize};

use super::record::{
    TraceCost, TraceEvent, TraceFrame, TraceModeOutcome, TracePartitionOutcome, TraceSuperblock,
    decimal,
};

/// An exact signed difference, including the full range of unsigned Q24 costs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    /// The second value is smaller.
    Decrease(#[serde(with = "decimal")] u128),
    /// The values are equal.
    Same,
    /// The second value is larger.
    Increase(#[serde(with = "decimal")] u128),
}

impl Change {
    fn between<T: Into<u128>>(a: T, b: T) -> Self {
        let (a, b) = (a.into(), b.into());
        match b.cmp(&a) {
            std::cmp::Ordering::Less => Self::Decrease(a - b),
            std::cmp::Ordering::Equal => Self::Same,
            std::cmp::Ordering::Greater => Self::Increase(b - a),
        }
    }
}

/// Changes between final codings of one source frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Allocation {
    /// Measured coding size in bits.
    pub bits: Change,
    /// Available buffer bits when both rate controls use a buffer.
    pub buffer_room_bits: Option<Change>,
    /// Base quantizer index.
    pub qindex: Change,
    /// Number of attempts replaced before commit.
    pub recodes: Change,
}

impl Allocation {
    /// Compare the committed frames after source verification.
    #[must_use]
    pub fn between(a: &TraceFrame, b: &TraceFrame) -> Self {
        Self {
            bits: Change::between(a.bits, b.bits),
            buffer_room_bits: a
                .buffer_room_bits
                .zip(b.buffer_room_bits)
                .map(|(x, y)| Change::between(x, y)),
            qindex: Change::between(a.qindex, b.qindex),
            recodes: Change::between(a.attempt, b.attempt),
        }
    }
}

/// The status at this search step. The original record retains the exact reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// A comparison chose the candidate.
    Selected,
    /// The comparison rejected the candidate.
    Rejected,
    /// The search stopped an evaluation or dropped a ranked mode.
    Pruned,
    /// A partition rule prevented the evaluation.
    NotTried,
    /// A mode advanced to full search.
    Advanced,
    /// The search coded an earlier choice again.
    Replayed,
    /// The encoder did not record the outcome of this trial.
    Unknown,
    /// A final output record.
    Committed,
    /// A superblock has no trial outcome.
    Search,
    /// The encoder replaced this attempt.
    Recoded,
}

impl TraceEvent {
    /// Classify only an event that was actually captured.
    #[must_use]
    pub fn status(&self) -> Status {
        use TraceModeOutcome as M;
        use TracePartitionOutcome as P;
        match self {
            Self::Mode(m) => match m.outcome {
                None => Status::Unknown,
                Some(M::Selected) => Status::Selected,
                Some(M::Rejected) => Status::Rejected,
                Some(M::Advanced) => Status::Advanced,
                Some(M::Pruned) => Status::Pruned,
            },
            Self::Partition(p) => match p.outcome {
                P::Selected => Status::Selected,
                P::Rejected => Status::Rejected,
                P::OverBound => Status::Pruned,
                P::Replayed => Status::Replayed,
                P::PrunedExtendedMargin | P::PrunedEarlyExit | P::PrunedNoneBreakout => {
                    Status::NotTried
                }
            },
            Self::Superblock(_) => Status::Search,
            Self::Frame(f) if f.outcome == super::record::TraceFrameOutcome::Recoded => {
                Status::Recoded
            }
            Self::Frame(_) | Self::Committed(_) => Status::Committed,
        }
    }
}

/// The cost domain of the two trials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Costs {
    /// No two numerical observations.
    Unavailable,
    /// A different or uncertain distortion definition, stage or plane set.
    Incompatible,
    /// Estimated cost changes within one domain.
    Comparable {
        /// Estimated rate in 1/256 bit.
        rate: Change,
        /// Squared error, including any shared luma energy penalty.
        distortion: Change,
        /// Recorded total in Q24 squared sample units.
        total: Change,
    },
}

impl Costs {
    fn compare(a: TraceCost, b: TraceCost) -> Self {
        Self::Comparable {
            rate: Change::between(a.rate, b.rate),
            distortion: Change::between(a.distortion, b.distortion),
            total: Change::between(a.cost, b.cost),
        }
    }
}

/// Comparison of two observations at a corresponding node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Difference {
    /// Change to the recorded candidate fields, partition shape or final decision.
    pub choice_changed: Option<bool>,
    /// Selected side first. Original events retain reasons and geometry.
    pub status: [Status; 2],
    /// Quantizer index change for the superblocks containing the observations.
    pub qindex: Option<Change>,
    /// Change in squared sample units per bit, Q16.
    pub lambda_q16: Option<Change>,
    /// Changes to trial estimates only.
    pub costs: Costs,
}

impl Difference {
    /// Compare a checked pair in the same frame and cost schema.
    #[must_use]
    pub fn between(
        a: &TraceEvent,
        b: &TraceEvent,
        searches: Option<[TraceSuperblock; 2]>,
        psy_rd: [Option<u8>; 2],
    ) -> Self {
        use TraceEvent::{Committed, Mode, Partition, Superblock};
        let compatible = psy_rd[0].is_some() && psy_rd[0] == psy_rd[1] && searches.is_some();
        let (choice_changed, costs) = match (a, b) {
            (Mode(x), Mode(y)) => (
                Some(x.candidate != y.candidate),
                if compatible && x.stage == y.stage && x.planes == y.planes {
                    Costs::compare(x.cost, y.cost)
                } else {
                    Costs::Incompatible
                },
            ),
            (Partition(x), Partition(y)) => (
                Some(x.partition != y.partition),
                match (x.cost, y.cost) {
                    (Some(left), Some(right)) if compatible => Costs::compare(left, right),
                    (Some(_), Some(_)) => Costs::Incompatible,
                    _ => Costs::Unavailable,
                },
            ),
            (Committed(x), Committed(y)) => (Some(x.data != y.data), Costs::Unavailable),
            _ => (None, Costs::Unavailable),
        };
        let same_domain = compatible
            && (matches!(costs, Costs::Comparable { .. })
                || matches!((a, b), (Superblock(_), Superblock(_))));
        Self {
            choice_changed,
            status: [a.status(), b.status()],
            qindex: searches.map(|[x, y]| Change::between(x.qindex, y.qindex)),
            lambda_q16: searches
                .filter(|_| same_domain)
                .map(|[x, y]| Change::between(x.lambda_q16, y.lambda_q16)),
            costs,
        }
    }
}
