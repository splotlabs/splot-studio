// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The answer to one entropy query, with every sum over its symbols.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use studio_domain::blocks::{
    BlockCoverage, BlockEvidence, BlockQuery, EntropyEvidence, EntropyScope, EntropySymbol,
    MICROBITS_PER_BIT,
};

use super::{coding_name, operation};

/// Syntax elements that the bars name. The rest shows as one.
const NAMED: usize = 5;

/// A block can have tens of thousands of symbols. The thread that reads the
/// engine makes the capture, so that the UI thread never walks them to show it.
#[derive(Debug)]
pub struct EntropyCapture {
    evidence: Box<BlockEvidence>,
    /// The evidence is an answer to its own query.
    valid: bool,
    /// The syntax elements that take the most estimated microbits, and the
    /// rest as one.
    pub(crate) costs: Vec<(String, u64)>,
    /// The sum of the estimates of all symbols.
    pub(crate) microbits: u64,
    /// What the symbols cost, in words.
    pub(crate) accounting: String,
    /// The longest ordinal, value and cost, for the widths of their columns.
    pub(crate) widest: [String; 3],
}

impl EntropyCapture {
    pub(crate) fn new(evidence: Box<BlockEvidence>) -> Self {
        let valid = evidence.matches(evidence.query);
        let mut capture = Self {
            valid,
            costs: Vec::new(),
            microbits: 0,
            accounting: String::new(),
            widest: Default::default(),
            evidence,
        };
        if let Some(page) = capture.evidence.entropy.as_ref().filter(|_| valid) {
            let mut costs = BTreeMap::<&str, u64>::new();
            for symbol in &page.symbols {
                *costs.entry(operation(symbol)).or_default() +=
                    u64::from(symbol.estimated_microbits.unwrap_or(0));
            }
            let mut costs: Vec<_> = costs
                .into_iter()
                .map(|(name, cost)| (name.to_owned(), cost))
                .collect();
            capture.microbits = costs.iter().map(|(_, cost)| cost).sum();
            costs.sort_by_key(|(_, cost)| std::cmp::Reverse(*cost));
            if costs.len() > NAMED + 1 {
                let rest = costs.drain(NAMED..).map(|(_, cost)| cost).sum();
                costs.push(("Everything else".to_owned(), rest));
            }
            let whole = capture.evidence.coverage == BlockCoverage::Complete && page.start == 0;
            capture.accounting = totals(page, whole);
            capture.costs = costs;
            let last = page.symbols.last().map_or(0, |symbol| symbol.ordinal);
            let value = page.symbols.iter().map(|symbol| symbol.value).max();
            let cost = page
                .symbols
                .iter()
                .map(|symbol| cost_text(symbol.estimated_microbits))
                .max_by_key(String::len);
            capture.widest = [
                last.to_string(),
                value.unwrap_or(0).to_string(),
                cost.unwrap_or_default(),
            ];
        }
        capture
    }

    /// Whether the capture is a valid answer to `query`.
    pub(super) fn matches(&self, query: BlockQuery) -> bool {
        self.valid && self.evidence.query == query
    }

    pub(crate) fn evidence(&self) -> &BlockEvidence {
        &self.evidence
    }

    pub(crate) fn page(&self) -> Option<&EntropyEvidence> {
        self.evidence.entropy.as_ref()
    }

    pub(crate) fn symbols(&self) -> &[EntropySymbol] {
        self.page().map_or(&[], |page| &page.symbols)
    }
}

pub(crate) fn cost_text(cost: Option<u32>) -> String {
    cost.map_or_else(
        || "Unavailable".to_owned(),
        |cost| format_bits(u64::from(cost)),
    )
}

fn format_bits(microbits: u64) -> String {
    let unit = u64::from(MICROBITS_PER_BIT);
    format!("{}.{:06}", microbits / unit, microbits % unit)
}

pub(crate) const OVERHEAD: &str = "Other shared syntax, headers, termination and wrapper overhead have no cost allocation in this view.";

fn totals(evidence: &EntropyEvidence, complete: bool) -> String {
    let symbols = &evidence.symbols;
    let mut kinds = BTreeMap::<&str, (usize, usize, u64)>::new();
    let mut syntax = BTreeMap::<&str, usize>::new();
    let mut total = 0;
    let mut known = 0;
    let mut shared = 0;
    let mut shared_cost = 0;
    let mut shared_known = 0;
    for row in symbols {
        *syntax
            .entry(row.syntax.as_deref().unwrap_or("Unavailable"))
            .or_default() += 1;
        if matches!(evidence.scope, EntropyScope::Transform(_))
            && row.is_shared_between_transforms()
        {
            shared += 1;
            if let Some(cost) = row.estimated_microbits {
                shared_cost += u64::from(cost);
                shared_known += 1;
            }
            continue;
        }
        let kind = kinds.entry(coding_name(row.coding)).or_default();
        kind.0 += 1;
        if let Some(cost) = row.estimated_microbits {
            kind.1 += 1;
            kind.2 += u64::from(cost);
            total += u64::from(cost);
            known += 1;
        }
    }
    let captured_start = symbols.first().map_or(evidence.start, |row| row.ordinal);
    let captured_end = symbols
        .last()
        .and_then(EntropySymbol::end_ordinal)
        .unwrap_or(captured_start);
    let span = format!(
        "Captured scope ordinals [{captured_start}, {captured_end}). Observed end ordinal {}.",
        evidence.end_ordinal,
    );
    // A stopped capture or a later part holds only some owner symbols. Its sum is a lower bound.
    let owner = if complete {
        "symbols for this owner."
    } else {
        "captured symbols. The capture is partial, so this sum is a lower bound for this owner."
    };
    let mut text = if known == 0 {
        format!("Estimated cost for this owner is unavailable. {span}\n")
    } else {
        format!(
            "{} estimated bits from {known} of {} {owner} {span}\n",
            format_bits(total),
            symbols.len() - shared
        )
    };
    if shared > 0 {
        let cost = if shared_known == 0 {
            "Estimated cost is unavailable.".to_owned()
        } else {
            format!(
                "{} estimated bits from {shared_known} of these symbols.",
                format_bits(shared_cost)
            )
        };
        let _ = writeln!(text, "{shared} shared U/V symbols. {cost}");
    }
    let _ = write!(
        text,
        "Tile payload {} bytes. This exact count covers the whole tile.\nLiteral span unavailable. The tile cursor does not identify symbol bytes.\n{OVERHEAD}",
        evidence.tile_payload_bytes,
    );
    for (kind, (count, known, cost)) in kinds {
        let cost = if known == 0 {
            "cost unavailable".to_owned()
        } else {
            format!(
                "{} estimated bits from the {known} with a known cost",
                format_bits(cost)
            )
        };
        let _ = write!(text, "\n{kind}. {count} captured, {cost}.");
    }
    if !syntax.is_empty() {
        text.push_str(if complete {
            "\nCaptured syntax counts"
        } else {
            "\nCaptured syntax counts. The capture is partial."
        });
        for (name, count) in syntax {
            let _ = write!(text, "\n{name}  {count}");
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use studio_domain::blocks::{BlockId, BlockRect, BlockTree, EntropyCoding};

    use super::*;

    fn symbol(ordinal: u64, estimated_microbits: Option<u32>) -> EntropySymbol {
        EntropySymbol {
            ordinal,
            transform: None,
            syntax: None,
            context: None,
            coding: EntropyCoding::Cdf,
            value: 0,
            bypass_bits: None,
            before: studio_domain::blocks::EntropyState {
                range: 32768,
                value: 0,
                max_bits: 601,
                consumed_bits: 15,
            },
            after: studio_domain::blocks::EntropyState {
                range: 32768,
                value: 0,
                max_bits: 599,
                consumed_bits: 17,
            },
            normalization_bits: 2,
            cdf_after: None,
            cdf: None,
            estimated_microbits,
            range: 32768,
            interval: 16384,
        }
    }

    fn evidence(symbols: Vec<EntropySymbol>) -> EntropyEvidence {
        EntropyEvidence {
            schema: studio_domain::blocks::ENTROPY_SCHEMA,
            spec: "1.0.0".to_owned(),
            codec_revision: "test".to_owned(),
            scope: EntropyScope::Block(BlockId {
                tile: 0,
                tree: BlockTree::Shared,
                coded: BlockRect {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 8,
                },
            }),
            start: 0,
            tile_payload_bytes: 77,
            end_ordinal: 9,
            symbols,
        }
    }

    #[test]
    fn cost_sums_are_exact_in_microbits_and_name_their_coverage() {
        assert_eq!(format_bits(1_500_000), "1.500000");
        assert_eq!(format_bits(999_999), "0.999999");

        // 1 + 0.25 bits. The third symbol has no estimate and adds nothing.
        let capture = evidence(vec![
            symbol(0, Some(1_000_000)),
            symbol(1, Some(250_000)),
            symbol(2, None),
        ]);
        let complete = totals(&capture, true);
        assert!(
            complete.starts_with("1.250000 estimated bits from 2 of 3 symbols for this owner."),
            "{complete}"
        );
        assert!(complete.contains("Captured scope ordinals [0, 3). Observed end ordinal 9."));
        assert!(
            complete.contains("Tile payload 77 bytes. This exact count covers the whole tile.")
        );
        assert!(!complete.contains("partial"));

        let partial = totals(&capture, false);
        assert!(
            partial.starts_with("1.250000 estimated bits from 2 of 3 captured symbols."),
            "{partial}"
        );
        assert!(partial.contains("this sum is a lower bound for this owner"));
        assert!(partial.contains("Captured syntax counts. The capture is partial."));

        let mut later = evidence(vec![symbol(5, Some(1_000_000))]);
        later.start = 5;
        assert!(totals(&later, false).contains("Captured scope ordinals [5, 6)."));
        later.symbols.clear();
        assert!(totals(&later, false).contains("Captured scope ordinals [5, 5)."));
    }
}
