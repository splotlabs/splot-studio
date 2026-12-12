// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::{RegionError, RegionKind, RegionRequest};
use crate::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockPrediction, BlockRecord, BlockRect,
    BlockReference, BlockTree, IntraPredictor,
};
use crate::preview::SamplePlane;

const _: () = assert!(crate::blocks::MAX_BLOCK_RECORDS <= u64::BITS);

/// The observations differ only if both contain the requested fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    /// Equal reported values. This says nothing about decoded picture equality.
    Same,
    /// Two different reported values.
    Changed,
    /// At least one value was unavailable.
    Unknown,
}

fn relation<T: PartialEq + Copy>(a: T, b: T) -> Relation {
    if a == b {
        Relation::Same
    } else {
        Relation::Changed
    }
}

/// Observed facts for two unique records. The captures retain all native values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Facts {
    /// Split at the same coded node.
    Partition(Relation),
    /// Coding facts on the selected plane.
    Coding {
        /// Mode and its plane-specific intra parameters, or inter mode name.
        mode: Relation,
        /// Reported reference list and slot facts in predictor order.
        /// Equal slots do not prove equal reference pictures.
        references: Relation,
        /// Effective quantizer index.
        qindex: Relation,
        /// Segment index.
        segment: Relation,
    },
    /// Resolved motion record.
    Motion(Relation),
    /// Transform geometry only.
    Transform,
}

fn intra(a: &IntraPredictor, b: &IntraPredictor, plane: SamplePlane) -> Relation {
    use IntraPredictor::ChromaFromLuma;
    let (
        ChromaFromLuma {
            mode: left,
            alpha: alpha_a,
        },
        ChromaFromLuma {
            mode: right,
            alpha: alpha_b,
        },
    ) = (a, b)
    else {
        return relation(a, b);
    };
    if plane == SamplePlane::Y {
        return Relation::Unknown;
    }
    if left != right {
        return Relation::Changed;
    }
    let component = usize::from(plane == SamplePlane::V);
    match (alpha_a, alpha_b) {
        (Some(first), Some(second)) => relation(first[component], second[component]),
        (None, None) if left != "Explicit" => Relation::Same,
        _ => Relation::Unknown,
    }
}

fn references(a: [Option<BlockReference>; 2], b: [Option<BlockReference>; 2]) -> Relation {
    use BlockReference::Frame;
    use Relation::{Changed, Same, Unknown};
    let mut result = Same;
    for (index, (left, right)) in a.into_iter().zip(b).enumerate() {
        match (left, right) {
            (
                Some(Frame {
                    list_index: list_a,
                    slot: slot_a,
                    scaled: scaled_a,
                }),
                Some(Frame {
                    list_index: list_b,
                    slot: slot_b,
                    scaled: scaled_b,
                }),
            ) => {
                if (list_a, slot_a) != (list_b, slot_b)
                    || matches!((scaled_a,scaled_b),(Some(u),Some(v)) if u != v)
                {
                    return Changed;
                }
                if scaled_a.is_none() || scaled_b.is_none() {
                    result = Unknown;
                }
            }
            (Some(BlockReference::Tip), Some(BlockReference::Tip)) => {}
            (None, None) if index == 1 => {}
            (None, _) | (_, None) if index == 0 => result = Unknown,
            _ => return Changed,
        }
    }
    result
}

fn prediction(
    a: Option<&BlockPrediction>,
    b: Option<&BlockPrediction>,
    plane: SamplePlane,
) -> (Relation, Relation) {
    use BlockPrediction::{Inter, Intra};
    use Relation::{Changed, Same, Unknown};
    match (a, b) {
        (None, _) | (_, None) => (Unknown, Unknown),
        (
            Some(Intra {
                luma: la,
                chroma: ca,
            }),
            Some(Intra {
                luma: lb,
                chroma: cb,
            }),
        ) => {
            let pair = if plane == SamplePlane::Y {
                (la, lb)
            } else {
                (ca, cb)
            };
            (
                match pair {
                    (Some(x), Some(y)) => intra(x, y, plane),
                    _ => Unknown,
                },
                Unknown,
            )
        }
        (
            Some(Inter {
                mode: x,
                references: ra,
                ..
            }),
            Some(Inter {
                mode: y,
                references: rb,
                ..
            }),
        ) => (relation(x, y), references(*ra, *rb)),
        (Some(BlockPrediction::IntraBlockCopy), Some(BlockPrediction::IntraBlockCopy)) => {
            (Same, Unknown)
        }
        _ => (Changed, Unknown),
    }
}

/// A relation applies to this rectangle only. One record can occur in many regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Correspondence {
    /// Both sides have one observation.
    Paired {
        /// Native coded and visible extents, including the owning block.
        geometry: Relation,
        /// The tile and partition tree used to code each block.
        owner: Relation,
        /// Differences between the observations.
        facts: Facts,
    },
    /// Only A has this structure in two complete captures.
    OnlyA,
    /// Only B has this structure in two complete captures.
    OnlyB,
    /// Multiple owners overlap or the two layer identities differ.
    Ambiguous,
    /// Missing coverage or no observations.
    Unknown,
}

/// One visible rectangle and its unique record indices where available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    /// Luma coordinates.
    pub rect: BlockRect,
    /// Index in A's capture.
    pub a: Option<usize>,
    /// Index in B's capture.
    pub b: Option<usize>,
    /// What this rectangle establishes.
    pub correspondence: Correspondence,
}

fn pair(a: &BlockRecord, b: &BlockRecord, plane: SamplePlane) -> Correspondence {
    use BlockData::{Coding, Motion, Partition, Transform};
    let mut same = a.id.coded == b.id.coded && a.visible == b.visible;
    let facts = match (&a.data, &b.data) {
        (Partition { split: x }, Partition { split: y }) => Facts::Partition(relation(x, y)),
        (
            Coding {
                prediction: x,
                qindex: qa,
                segment: sa,
                ..
            },
            Coding {
                prediction: y,
                qindex: qb,
                segment: sb,
                ..
            },
        ) => {
            let (mode, references) = prediction(x.as_ref(), y.as_ref(), plane);
            Facts::Coding {
                mode,
                references,
                qindex: relation(qa, qb),
                segment: relation(sa, sb),
            }
        }
        (Motion { motion: x }, Motion { motion: y }) => Facts::Motion(relation(x, y)),
        (Transform { transform: x }, Transform { transform: y }) => {
            same &= x.id.coded == y.id.coded && x.luma_coded == y.luma_coded;
            Facts::Transform
        }
        _ => return Correspondence::Ambiguous,
    };
    Correspondence::Paired {
        geometry: if same {
            Relation::Same
        } else {
            Relation::Changed
        },
        owner: relation((a.id.tile, a.id.tree), (b.id.tile, b.id.tree)),
        facts,
    }
}

fn clip(a: BlockRect, b: BlockRect) -> Option<BlockRect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let width = (a.x + a.width).min(b.x + b.width).checked_sub(x)?;
    let height = (a.y + a.height).min(b.y + b.height).checked_sub(y)?;
    (width != 0 && height != 0).then_some(BlockRect {
        x,
        y,
        width,
        height,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    // Match partition decisions by the complete node, never by overlap with a child.
    Node(BlockRect),
    Coding,
    Motion,
    Transform,
}

struct Hit {
    group: Group,
    side: usize,
    index: usize,
    rect: BlockRect,
}

fn group(record: &BlockRecord, plane: SamplePlane) -> Option<Group> {
    match (plane, record.id.tree) {
        (SamplePlane::Y, BlockTree::Chroma)
        | (SamplePlane::U | SamplePlane::V, BlockTree::Luma) => return None,
        _ => {}
    }
    match &record.data {
        BlockData::Partition { .. } => Some(Group::Node(record.id.coded)),
        BlockData::Coding { has_chroma, .. } => {
            (plane == SamplePlane::Y || *has_chroma).then_some(Group::Coding)
        }
        BlockData::Motion { .. } => Some(Group::Motion),
        BlockData::Transform { transform } => {
            (transform.id.plane == plane).then_some(Group::Transform)
        }
    }
}

pub(super) fn map(
    request: &RegionRequest,
    captures: &[Box<BlockEvidence>; 2],
    stop: &dyn Fn() -> bool,
) -> Result<Vec<Region>, RegionError> {
    let mut hits = Vec::new();
    let primary = match request.kind {
        RegionKind::Blocks => Group::Coding,
        RegionKind::Transforms => Group::Transform,
    };
    let mut groups = vec![primary];
    for (side, capture) in captures.iter().enumerate() {
        for (index, record) in capture.records.iter().enumerate() {
            if let Some(group) = group(record, request.plane)
                && let Some(rect) = record.visible.and_then(|v| clip(v, request.region))
            {
                if !groups.contains(&group) {
                    groups.push(group);
                }
                hits.push(Hit {
                    group,
                    side,
                    index,
                    rect,
                });
            }
        }
    }
    let complete = captures
        .iter()
        .all(|c| c.coverage == BlockCoverage::Complete);
    let mut regions = Vec::new();
    for group in groups {
        let bounds = match group {
            Group::Node(coded) => clip(coded, request.region).ok_or(RegionError::Geometry)?,
            _ => request.region,
        };
        let members: Vec<_> = hits.iter().filter(|h| h.group == group).collect();
        // Each side has at most 64 records. Sweep their edges, never individual pixels.
        let mut ys = vec![bounds.y, bounds.y + bounds.height];
        for hit in &members {
            ys.extend([hit.rect.y, hit.rect.y + hit.rect.height]);
        }
        ys.sort_unstable();
        ys.dedup();
        for row in ys.windows(2) {
            if stop() {
                return Err(RegionError::Cancelled);
            }
            let y = row[0];
            let mut edges = vec![(bounds.x, 0, 0), (bounds.x + bounds.width, 0, 0)];
            for hit in &members {
                let r = hit.rect;
                if r.y <= y && y < r.y + r.height {
                    let bit = 1_u64 << hit.index;
                    edges.extend([(r.x, hit.side, bit), (r.x + r.width, hit.side, bit)]);
                }
            }
            edges.sort_unstable();
            let mut active = [0_u64; 2];
            for edge in edges.windows(2) {
                let (x, side, bit) = edge[0];
                active[side] ^= bit;
                let width = edge[1].0 - x;
                if width == 0 || (active == [0, 0] && group != primary) {
                    continue;
                }
                let [a, b] = active.map(|bits| {
                    bits.is_power_of_two()
                        .then_some(bits.trailing_zeros() as usize)
                });
                let correspondence = if !complete {
                    Correspondence::Unknown
                } else if active.iter().any(|bits| bits.count_ones() > 1)
                    || request.frames[0].layers != request.frames[1].layers
                {
                    Correspondence::Ambiguous
                } else {
                    match (a, b) {
                        (Some(left), Some(right)) => pair(
                            &captures[0].records[left],
                            &captures[1].records[right],
                            request.plane,
                        ),
                        (Some(_), None) => Correspondence::OnlyA,
                        (None, Some(_)) => Correspondence::OnlyB,
                        _ => Correspondence::Unknown,
                    }
                };
                regions.push(Region {
                    rect: BlockRect {
                        x,
                        y,
                        width,
                        height: row[1] - y,
                    },
                    a,
                    b,
                    correspondence,
                });
            }
        }
    }
    Ok(regions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_chroma_modes_compare_only_the_selected_component() {
        let cfl = |alpha| IntraPredictor::ChromaFromLuma {
            mode: "Explicit".into(),
            alpha,
        };
        let left = cfl(Some([2, 3]));
        let right = cfl(Some([2, 4]));
        assert_eq!(intra(&left, &right, SamplePlane::U), Relation::Same);
        assert_eq!(intra(&left, &right, SamplePlane::V), Relation::Changed);
        assert_eq!(intra(&left, &cfl(None), SamplePlane::U), Relation::Unknown);
    }

    #[test]
    fn known_reference_changes_take_priority_over_unknown_scaling() {
        let frame = |slot, scaled| {
            Some(BlockReference::Frame {
                list_index: 0,
                slot,
                scaled,
            })
        };
        let known = frame(0, Some(false));
        let unknown = frame(0, None);
        assert_eq!(
            references([known, None], [unknown, None]),
            Relation::Unknown
        );
        assert_eq!(
            references([unknown, None], [unknown, None]),
            Relation::Unknown
        );
        assert_eq!(
            references([known, known], [unknown, frame(1, None)]),
            Relation::Changed
        );
        assert_eq!(
            references([known, None], [frame(0, Some(true)), None]),
            Relation::Changed
        );
    }
}
