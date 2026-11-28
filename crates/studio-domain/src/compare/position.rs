// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The selected position of a comparison: one row of its [`Mapping`].
//!
//! The rows of a mapping are its matched pairs and the outputs that only
//! one side has, in presentation order. A [`Position`] names a row by the
//! output ordinals it holds, so it stays meaningful when the alignment
//! policy changes the row numbers.

use serde::{Deserialize, Serialize};

use super::{Mapping, Segment, Side};

/// One row of a [`Mapping`]: a matched pair, or an output that only one
/// side has. A row holds at least one ordinal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Position {
    /// The output ordinal of side A. `None` when side A has no output here.
    pub a: Option<u64>,
    /// The output ordinal of side B. `None` when side B has no output here.
    pub b: Option<u64>,
}

impl Position {
    /// The output ordinal of `side` in this row.
    #[must_use]
    pub const fn ordinal(self, side: Side) -> Option<u64> {
        match side {
            Side::A => self.a,
            Side::B => self.b,
        }
    }

    /// Whether the row pairs one output of each side.
    #[must_use]
    pub const fn is_matched(self) -> bool {
        self.a.is_some() && self.b.is_some()
    }
}

impl Segment {
    const fn rows(self) -> u64 {
        match self {
            Self::Matched { count, .. } | Self::OnlyA { count, .. } | Self::OnlyB { count, .. } => {
                count
            }
        }
    }

    /// Row `n` of this segment. `n` is below [`Self::rows`].
    const fn row(self, n: u64) -> Position {
        match self {
            Self::Matched { a, b, .. } => Position {
                a: Some(a + n),
                b: Some(b + n),
            },
            Self::OnlyA { first, .. } => Position {
                a: Some(first + n),
                b: None,
            },
            Self::OnlyB { first, .. } => Position {
                a: None,
                b: Some(first + n),
            },
        }
    }

    /// The row of this segment that is exactly `position`.
    fn find(self, position: Position) -> Option<u64> {
        let first = self.row(0);
        let n = match (position.a, first.a, position.b, first.b) {
            (Some(at), Some(from), _, _) | (None, None, Some(at), Some(from)) => {
                at.checked_sub(from)?
            }
            _ => return None,
        };
        (n < self.rows() && self.row(n) == position).then_some(n)
    }
}

impl Mapping {
    /// The number of rows: the matched pairs and the unmatched outputs of both sides.
    #[must_use]
    pub fn rows(&self) -> u64 {
        self.segments.iter().map(|segment| segment.rows()).sum()
    }

    /// The row at `index` in presentation order.
    #[must_use]
    pub fn row(&self, index: u64) -> Option<Position> {
        let mut left = index;
        for segment in &self.segments {
            if left < segment.rows() {
                return Some(segment.row(left));
            }
            left -= segment.rows();
        }
        None
    }

    /// The index of the row that is exactly `position`.
    #[must_use]
    pub fn index_of(&self, position: Position) -> Option<u64> {
        let mut before = 0;
        for segment in &self.segments {
            if let Some(n) = segment.find(position) {
                return Some(before + n);
            }
            before += segment.rows();
        }
        None
    }

    /// The index of the row that holds output `ordinal` of `side`.
    #[must_use]
    pub fn index_of_output(&self, side: Side, ordinal: u64) -> Option<u64> {
        let mut before = 0;
        for segment in &self.segments {
            if let Some(from) = segment.row(0).ordinal(side)
                && let Some(n) = ordinal.checked_sub(from).filter(|n| *n < segment.rows())
            {
                return Some(before + n);
            }
            before += segment.rows();
        }
        None
    }

    /// The index of the row nearest to a position of another mapping of the
    /// same inputs: the same row, else the row of its side B output, else
    /// the row of its side A output.
    #[must_use]
    pub fn index_near(&self, position: Position) -> Option<u64> {
        self.index_of(position)
            .or_else(|| self.index_of_output(Side::B, position.b?))
            .or_else(|| self.index_of_output(Side::A, position.a?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compare::align_by_offset;

    #[test]
    fn rows_list_matched_and_unmatched_outputs_in_order() {
        // Side A has 4 outputs and side B has 5. Output n of A matches output n + 2 of B.
        let mapping = align_by_offset(4, 5, 2);
        assert_eq!(mapping.rows(), 6);
        let rows: Vec<_> = (0..7).map(|index| mapping.row(index)).collect();
        let row = |a, b| Some(Position { a, b });
        assert_eq!(
            rows,
            [
                row(None, Some(0)),
                row(None, Some(1)),
                row(Some(0), Some(2)),
                row(Some(1), Some(3)),
                row(Some(2), Some(4)),
                row(Some(3), None),
                None,
            ]
        );
        for index in 0..mapping.rows() {
            let position = mapping.row(index);
            assert_eq!(position.and_then(|p| mapping.index_of(p)), Some(index));
        }
        assert_eq!(mapping.matched() + 3, mapping.rows());
    }

    #[test]
    fn a_position_that_is_not_a_row_has_no_index() {
        let mapping = align_by_offset(4, 5, 2);
        let position = |a, b| Position { a, b };
        // The pair exists on neither side as stated.
        assert_eq!(mapping.index_of(position(Some(0), Some(0))), None);
        assert_eq!(mapping.index_of(position(Some(0), None)), None);
        assert_eq!(mapping.index_of(position(None, Some(2))), None);
        assert_eq!(mapping.index_of(position(None, None)), None);
        assert_eq!(mapping.index_of(position(Some(9), Some(11))), None);
        assert_eq!(mapping.index_of_output(Side::A, 3), Some(5));
        assert_eq!(mapping.index_of_output(Side::B, 1), Some(1));
        assert_eq!(mapping.index_of_output(Side::A, 4), None);
        assert_eq!(Mapping::default().rows(), 0);
        assert_eq!(Mapping::default().row(0), None);
    }

    #[test]
    fn a_position_follows_its_outputs_into_another_mapping() {
        let position = Position {
            a: Some(1),
            b: Some(3),
        };
        // A new offset: output 3 of side B is now alone in its row.
        let moved = align_by_offset(4, 5, -3);
        assert_eq!(moved.index_of(position), None);
        assert_eq!(
            moved.index_near(position),
            moved.index_of_output(Side::B, 3)
        );
        assert_eq!(
            moved.row(moved.index_near(position).unwrap_or(u64::MAX)),
            Some(Position {
                a: None,
                b: Some(3)
            })
        );
        // Side B lost the output: the side A output still names a row.
        let shorter = align_by_offset(4, 2, 0);
        assert_eq!(shorter.index_near(position), Some(1));
        assert_eq!(align_by_offset(1, 1, 0).index_near(position), None);
    }
}
