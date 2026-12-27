// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Display and export the same checked observations.

use super::pair::Browser;
use super::text::{self, Fact};
use studio_domain::trace::difference::{Change, Costs, Status};
use studio_domain::trace::pair::{Correspondence, MatchPage, Side};
use studio_domain::trace::query::TraceEventRow;
use studio_domain::trace::record::{TraceCommittedData, TraceEvent, TraceStage};

/// The change from A to B. The engine gives it from the selected side.
fn delta(value: Change, selected: Side) -> String {
    match (value, selected) {
        (Change::Same, _) => "0".into(),
        (Change::Increase(n), Side::A) | (Change::Decrease(n), Side::B) => format!("+{n}"),
        (Change::Decrease(n), Side::A) | (Change::Increase(n), Side::B) => format!("−{n}"),
    }
}

/// A change recorded in units of `1 / 2^bits`, and its exact integer.
fn scaled(value: Change, selected: Side, bits: u32) -> String {
    let (Change::Increase(n) | Change::Decrease(n)) = value else {
        return "0".into();
    };
    let whole = n >> bits;
    let fraction = ((n - (whole << bits)) * 100) >> bits;
    let exact = delta(value, selected);
    let sign = if exact.starts_with('+') { "+" } else { "−" };
    format!("{sign}{whole}.{fraction:02} ({exact} in units of 2^-{bits})")
}

fn status(s: Status) -> &'static str {
    match s {
        Status::Selected => "Selected",
        Status::Rejected => "Rejected",
        Status::Pruned => "Pruned",
        Status::NotTried => "Not tried",
        Status::Advanced => "Advanced",
        Status::Replayed => "Replayed",
        Status::Unknown => "Outcome unknown",
        Status::Committed => "Committed",
        Status::Search => "Search",
        Status::Recoded => "Replaced",
    }
}

fn decision(row: TraceEventRow) -> String {
    let choice = match row.event {
        TraceEvent::Frame(f) => format!(
            "Frame {} · attempt {}",
            crate::present::number(f.display_index),
            f.attempt
        ),
        TraceEvent::Superblock(s) => text::block(&s.block),
        TraceEvent::Mode(m) => format!(
            "{} · {}",
            text::candidate(&m.candidate),
            text::block(&m.block)
        ),
        TraceEvent::Partition(p) => format!("{} · {}", p.partition.name(), text::block(&p.block)),
        TraceEvent::Committed(node) => {
            let value = match node.data {
                TraceCommittedData::Block(c) => text::candidate(&c),
                TraceCommittedData::Partition(shape) => shape.name().to_owned(),
            };
            format!("{value} · {}", text::block(&node.block))
        }
    };
    format!("Event {} · {choice}", row.index)
}

fn estimates(page: &MatchPage, facts: &mut Vec<Fact>) {
    if let TraceEvent::Mode(m) = page.selected.event {
        let stage = match m.stage {
            TraceStage::Deadzone => "Approximate deadzone",
            TraceStage::Full => "Full search",
            TraceStage::Estimated => "Estimate without a transform",
        };
        let planes = ["Y", "U", "V"]
            .into_iter()
            .zip(m.planes)
            .filter_map(|(name, on)| on.then_some(name))
            .collect::<Vec<_>>()
            .join(", ");
        facts.push(("Stage", format!("{stage} · {planes}")));
    }
    let Some(hit) = page.matches.first() else {
        return;
    };
    let d = hit.difference;
    let delta = |value| delta(value, page.query.side);
    let [a, b] = match (page.query.side, d.status) {
        (Side::A, status) => status,
        (Side::B, [b, a]) => [a, b],
    };
    let label = match d.choice_changed {
        Some(true) => "Different recorded choices",
        Some(false) => "Same recorded choice",
        None => "Frame or superblock",
    };
    facts.push((
        "Decision",
        format!("{} → {} · {label}", status(a), status(b)),
    ));
    match d.costs {
        Costs::Incompatible => facts.push((
            "Estimates",
            "Incompatible cost domains. No cost or lambda differences.".into(),
        )),
        Costs::Unavailable => facts.push(("Estimates", "No pair of recorded trial costs.".into())),
        Costs::Comparable {
            rate,
            distortion,
            total,
        } => {
            facts.push((
                "Rate change",
                format!("{} bits, estimated", scaled(rate, page.query.side, 8)),
            ));
            facts.push((
                "Distortion",
                format!("{} squared sample errors, estimated", delta(distortion)),
            ));
            facts.push((
                "Total cost",
                format!("{}, estimated", scaled(total, page.query.side, 24)),
            ));
        }
    }
    if let Some(lambda) = d.lambda_q16 {
        facts.push((
            "Lambda",
            format!(
                "{} squared sample errors per bit",
                scaled(lambda, page.query.side, 16)
            ),
        ));
    }
    if let Some(q) = d.qindex {
        facts.push(("Block qindex", delta(q)));
    }
}

fn observations(page: &MatchPage, facts: &mut Vec<Fact>) {
    let (a, b, leaf_a, leaf_b) = if page.query.side == Side::A {
        ("A", "B", "Final A", "Final B")
    } else {
        ("B", "A", "Final B", "Final A")
    };
    facts.push((a, decision(page.selected)));
    let peer = page.matches.first().map(|hit| (b, hit.row));
    for (name, row) in std::iter::once((a, page.selected)).chain(peer) {
        if let Some((_, why)) = text::event_facts(&row.event, None, None)
            .into_iter()
            .find(|(k, _)| *k == "Outcome")
        {
            facts.push((name, why));
        }
    }
    let Some(hit) = page.matches.first() else {
        return;
    };
    facts.push((b, decision(hit.row)));
    if let Some(area) = hit.overlap {
        facts.push((
            "Common area",
            format!(
                "{} × {} at x {}, y {}. Final blocks contain the top left sample of this area.",
                area.width, area.height, area.x, area.y
            ),
        ));
        for (label, leaf) in [leaf_a, leaf_b].into_iter().zip(hit.leaves) {
            facts.push((
                label,
                leaf.map_or_else(
                    || "No committed leaf recorded in this tree.".into(),
                    decision,
                ),
            ));
        }
    }
}

fn output_facts(pair: &Browser, page: &MatchPage, facts: &mut Vec<Fact>) {
    let codings = if page.query.side == Side::A {
        [Some(page.coding), page.other]
    } else {
        [page.other, Some(page.coding)]
    };
    for (i, (label, coding)) in ["Output A", "Output B"]
        .into_iter()
        .zip(codings)
        .enumerate()
    {
        if let Some(c) = coding {
            let range = c.bytes.map_or_else(
                || "no output bytes".into(),
                |r| format!("{} bytes at offset {}", r.len, r.offset),
            );
            facts.push((
                label,
                format!(
                    "Frame {} · attempt {} · {range}",
                    crate::present::number(c.frame.display_index),
                    c.frame.attempt
                ),
            ));
        }
        if let Some(h) = &pair.history[i] {
            for c in &h.rows {
                let room = c
                    .frame
                    .buffer_room_bits
                    .map_or_else(|| "unknown".into(), |n| format!("{n} bits"));
                let state = if c.bytes.is_some() {
                    "committed"
                } else {
                    "replaced"
                };
                facts.push((
                    label,
                    format!(
                        "Attempt {} · {state} · qindex {} · {} measured bits · most bits allowed {room}",
                        c.frame.attempt, c.frame.qindex, c.frame.bits
                    ),
                ));
            }
            if h.total > h.rows.len() as u64 {
                facts.push((
                    label,
                    format!(
                        "Showing {} of {} attempts. Browse this side for all attempts.",
                        h.rows.len(),
                        h.total
                    ),
                ));
            }
        }
    }
}

pub(crate) fn differences(pair: &Browser) -> Vec<Fact> {
    let Some(page) = &pair.page else {
        return Vec::new();
    };
    let mut facts = Vec::new();
    let kind = match page.correspondence {
        Correspondence::Matched => {
            "Matched by source frame and recorded stage. Block trials require the same tree and node. Final blocks can overlap."
        }
        Correspondence::NotCaptured => "Not captured in the other trace.",
        Correspondence::Unmatched => {
            "No matching observation in the other trace. The reason is unknown."
        }
        Correspondence::Recoded => {
            "Replaced attempt. No committed bytes or block evidence for this attempt."
        }
    };
    facts.push(("Basis", format!("B − A · {kind}")));
    estimates(page, &mut facts);
    if page.incompatible_modes > 0 {
        facts.push((
            "Excluded",
            format!(
                "{} modes at this node have an incompatible stage or plane set.",
                page.incompatible_modes
            ),
        ));
    }
    observations(page, &mut facts);
    if let Some(d) = page.allocation {
        let delta = |value| delta(value, page.query.side);
        facts.push((
            "Frame change",
            format!(
                "{} measured bits · base qindex {} · recodes {}",
                delta(d.bits),
                delta(d.qindex),
                delta(d.recodes)
            ),
        ));
        if let Some(room) = d.buffer_room_bits {
            facts.push(("Limit change", format!("{} bits", delta(room))));
        }
    }
    output_facts(pair, page, &mut facts);
    facts.push((
        "Limit",
        "A recorded change cannot establish the cause of a quality difference.".into(),
    ));
    facts
}
