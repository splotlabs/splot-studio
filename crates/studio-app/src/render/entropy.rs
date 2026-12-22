// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Presents entropy observations without converting them into file-byte claims.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use slint::ComponentHandle;
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockPrediction, BlockRect, EntropyCoding,
    EntropyEvidence, EntropyScope, EntropySymbol, IntraPredictor, MICROBITS_PER_BIT,
};

use super::{blocks::rect, model};
use crate::analysis::entropy::{
    Entropy, EntropyInput, PAGE_ROWS, coding_name as coding, operation,
};
use crate::analysis::{Analysis, Input};
use crate::present;
use crate::ui::{AppWindow, EntropyStateRow, EntropyTableRow, EntropyView, Share};

pub(crate) fn bind(window: &AppWindow, send: impl Fn(Input) + Clone + 'static) {
    let view = window.global::<EntropyView>();
    let action = |input: EntropyInput| {
        let send = send.clone();
        move || send(Input::Entropy(input.clone()))
    };
    view.on_read(action(EntropyInput::Read));
    view.on_read_next(action(EntropyInput::ReadNext));
    view.on_read_block(action(EntropyInput::ReadBlock));
    view.on_read_transform(action(EntropyInput::ReadTransform));
    view.on_stop(action(EntropyInput::Stop));
    view.on_save_trace(action(EntropyInput::SaveTrace));
    view.on_compare_trace(action(EntropyInput::CompareTrace));
    view.on_cancel_trace(action(EntropyInput::CancelTrace));
    view.on_show_difference(action(EntropyInput::ShowDifference));
    let integer = |input: fn(i32) -> EntropyInput| {
        let send = send.clone();
        move |value| send(Input::Entropy(input(value)))
    };
    view.on_filter(integer(EntropyInput::Kind));
    view.on_pick(integer(EntropyInput::Pick));
    view.on_move(integer(EntropyInput::Move));
    view.on_search(move |value| send(Input::Entropy(EntropyInput::Search(value.to_string()))));
}

pub(super) fn render(window: &AppWindow, analysis: &Analysis) {
    let view = window.global::<EntropyView>();
    let selection = analysis.entropy_selection();
    let state = selection.and_then(|selection| analysis.entropy_for(selection));
    let report = state.and_then(|state| state.evidence.as_deref());
    let entropy = report.and_then(|report| report.entropy.as_ref());
    let selection_scope = selection.map(|selection| selection.scope);
    let scope = state.and_then(|state| state.scope).or(selection_scope);
    let busy = state.is_some_and(Entropy::busy);
    let stopping = state.is_some_and(|state| state.stopping);
    let filtered = state.map_or_else(Vec::new, |state| state.filtered());
    let selected = state.map_or(0, |state| state.selected);
    let first = state.map_or(0, Entropy::first);
    let symbol = filtered.get(selected).copied();
    let overlay = analysis.overlay();
    let tool_stats = selection
        .filter(|selection| overlay.map().and_then(|map| map.frame()) == Some(selection.frame))
        .and_then(|_| prediction_stats(overlay))
        .unwrap_or_else(|| {
            "Choose a coding block in the Tool Use overlay to see captured prediction counts."
                .to_owned()
        });
    let status = if let Some(report) = report {
        report_status(report, filtered.is_empty())
    } else if let Some(notice) = state.and_then(|state| state.notice.as_deref()) {
        notice.to_owned()
    } else if stopping {
        "Stopping entropy capture…".to_owned()
    } else if busy {
        "Decoding the selected frame and its prerequisites…".to_owned()
    } else if selection.is_some() {
        String::new()
    } else {
        "Select a coding block or transform in the picture overlay.".to_owned()
    };
    let (title, summary) = headline(report, scope, busy, &status);
    view.set_title(title.into());
    view.set_summary(summary.into());
    view.set_shares(model(entropy.map_or_else(Vec::new, bit_shares)));
    view.set_status(status.into());
    view.set_scope(scope.map_or_else(String::new, scope_text).into());
    view.set_accounting(
        report
            .zip(entropy)
            .map_or_else(String::new, |(report, entropy)| {
                totals(
                    entropy,
                    report.coverage == BlockCoverage::Complete && entropy.start == 0,
                )
            })
            .into(),
    );
    view.set_statistics(
        if scope.is_some() {
            tool_stats.as_str()
        } else {
            ""
        }
        .into(),
    );
    view.set_provenance(report.map_or_else(String::new, provenance).into());
    view.set_detail(symbol.map_or_else(String::new, symbol_detail).into());
    view.set_transition(model(symbol.map_or_else(Vec::new, transition)));
    let digest = analysis
        .shown()
        .and_then(crate::analysis::Document::digest)
        .map(|digest| digest.sha256.as_str());

    let showing_transform = matches!(scope, Some(EntropyScope::Transform(_)));
    view.set_busy(busy);
    let file_busy = trace_controls(&view, analysis, state);
    let busy = busy || file_busy;
    set_clipboard(&view, report, symbol, digest, &tool_stats);
    let selected_transform = matches!(selection_scope, Some(EntropyScope::Transform(_)));
    // The first page of the selection is already on screen unless the user
    // moved on, or the read stopped or failed.
    let first_page = scope == selection_scope
        && report.is_some_and(|report| {
            !matches!(
                report.coverage,
                BlockCoverage::Cancelled
                    | BlockCoverage::DecodeFailed
                    | BlockCoverage::AllocationFailed
            )
        })
        && entropy.is_none_or(|entropy| entropy.start == 0);
    view.set_can_read(
        selection.is_some() && !busy && !first_page && (!showing_transform || selected_transform),
    );
    view.set_can_read_block((showing_transform || selected_transform) && !busy);
    view.set_can_read_next(!busy && state.and_then(Entropy::next_start).is_some());
    view.set_read_label(
        if selected_transform {
            "Read Selected Transform"
        } else {
            "Read Symbols"
        }
        .into(),
    );
    view.set_can_read_transform(
        !busy
            && matches!(scope, Some(EntropyScope::Block(_)))
            && symbol.is_some_and(|symbol| symbol.transform.is_some()),
    );
    view.set_stopping(stopping);
    view.set_query(state.map_or("", |state| state.search.as_str()).into());
    view.set_kind(state.map_or(0, |state| state.kind));
    view.set_first(i32::try_from(first).unwrap_or_default());
    view.set_count(i32::try_from(filtered.len()).unwrap_or_default());
    view.set_page_size(i32::try_from(PAGE_ROWS).unwrap_or_default());
    view.set_rows(model(
        filtered
            .into_iter()
            .enumerate()
            .skip(first)
            .take(PAGE_ROWS)
            .map(|(index, symbol)| symbol_row(symbol, index == selected))
            .collect(),
    ));
}

/// The answer in plain words. Problems replace it with their own text.
fn headline(
    report: Option<&BlockEvidence>,
    scope: Option<EntropyScope>,
    busy: bool,
    status: &str,
) -> (String, String) {
    let at = |rect: BlockRect| {
        format!(
            "{} × {} at ({}, {})",
            rect.width, rect.height, rect.x, rect.y
        )
    };
    let place = scope.map_or_else(String::new, |scope| match scope {
        EntropyScope::Block(id) => format!("In the coding block {}", at(id.coded)),
        EntropyScope::Transform(id) => {
            let plane = super::block_overlay::plane_name(id.plane);
            format!("In the {plane} transform {}", at(id.coded))
        }
    });
    let Some(entropy) = report.and_then(|report| report.entropy.as_ref()) else {
        return if busy {
            ("Reading symbols…".to_owned(), place)
        } else if scope.is_none() {
            (
                "Choose a block".to_owned(),
                "Click a block in the picture to see the symbols that code it.".to_owned(),
            )
        } else {
            ("The symbols are not read".to_owned(), status.to_owned())
        };
    };
    let count = entropy.symbols.len();
    let noun = if count == 1 { "symbol" } else { "symbols" };
    let bits: u64 = entropy
        .symbols
        .iter()
        .filter_map(|symbol| symbol.estimated_microbits)
        .map(u64::from)
        .sum();
    let mut title = format!("{} {noun}", present::count(count as u64));
    if bits > 0 {
        let _ = write!(title, ", about {}", whole_bits(bits));
    }
    let coverage = report.map(|report| report.coverage);
    if coverage == Some(BlockCoverage::Truncated) && entropy.start == 0 {
        return (
            title,
            format!("{place}. These are the first symbols. Read Next Symbols shows more."),
        );
    }
    if coverage != Some(BlockCoverage::Complete) || entropy.start > 0 {
        return (title, format!("{place}. {status}"));
    }
    (title, place)
}

fn whole_bits(microbits: u64) -> String {
    match (microbits + u64::from(MICROBITS_PER_BIT) / 2) / u64::from(MICROBITS_PER_BIT) {
        0 => "under 1 bit".to_owned(),
        1 => "1 bit".to_owned(),
        bits => format!("{} bits", present::count(bits)),
    }
}

/// The syntax elements that take the most estimated bits, and the rest as one.
fn bit_shares(entropy: &EntropyEvidence) -> Vec<Share> {
    const NAMED: usize = 5;
    let mut costs = BTreeMap::<&str, u64>::new();
    for symbol in &entropy.symbols {
        *costs
            .entry(crate::analysis::entropy::operation(symbol))
            .or_default() += u64::from(symbol.estimated_microbits.unwrap_or(0));
    }
    let mut costs: Vec<_> = costs.into_iter().collect();
    costs.sort_by_key(|(_, cost)| std::cmp::Reverse(*cost));
    if costs.len() > NAMED + 1 {
        let rest = costs.drain(NAMED..).map(|(_, cost)| cost).sum();
        costs.push(("Everything else", rest));
    }
    super::shares(&costs, |cost, _| whole_bits(cost))
}

fn trace_controls(view: &EntropyView<'_>, analysis: &Analysis, state: Option<&Entropy>) -> bool {
    let busy = state.is_some_and(Entropy::file_busy);
    let available = analysis.trace_available();
    view.set_trace_busy(busy);
    view.set_can_trace(!busy && available);
    view.set_file_notice(state.map_or("", |state| state.file_notice.as_str()).into());
    let current = state.filter(|_| available);
    view.set_comparison(current.map_or("", |state| state.comparison.as_str()).into());
    view.set_has_difference(current.is_some_and(|state| state.difference.is_some()));
    busy
}

/// The same scope, coverage, units and selected symbol as the inspector.
pub(crate) fn report_selection(analysis: &Analysis) -> Option<String> {
    let state = analysis.entropy_for(analysis.entropy_selection()?)?;
    let report = state.evidence.as_deref()?;
    let Some(capture) = report.entropy.as_ref() else {
        return Some(report_status(report, false));
    };
    let mut text = copy_header(report, capture, None);
    if let Some(symbol) = state.filtered().get(state.selected) {
        text.push_str(&symbol_tsv(symbol));
    }
    if !state.comparison.is_empty() && analysis.trace_available() {
        let _ = write!(text, "\n\nEntropy trace comparison\n{}", state.comparison);
        if let Some(read) = state
            .difference
            .and_then(|index| capture.symbols.get(index))
        {
            let _ = write!(
                text,
                "\nCurrent operation at the first difference\n{}",
                symbol_tsv(read)
            );
        }
    }
    Some(text)
}

fn provenance(report: &BlockEvidence) -> String {
    let Some(evidence) = &report.entropy else {
        return String::new();
    };
    let mut text = format!("Schema {}. AV2 {}.", evidence.schema, evidence.spec);
    if let Some(frame) = report.frame {
        let _ = write!(
            text,
            "\nCoded OBU at byte {}. Sequence at byte {}.\nLayers X/M/T {}/{}/{}.",
            frame.coded_offset,
            frame.sequence_offset,
            frame.layers.extended,
            frame.layers.embedded,
            frame.layers.temporal
        );
    }
    let _ = write!(text, "\nCodec {}", evidence.codec_revision);
    text
}

fn report_status(report: &BlockEvidence, nothing_shown: bool) -> String {
    let entropy = report.entropy.as_ref();
    let count = entropy.map_or(0, |entropy| entropy.symbols.len());
    let start = entropy.map_or(0, |entropy| entropy.start);
    let mut status = coverage_status(report.coverage, count, start);
    if count > 0 && nothing_shown {
        status.push_str(" No symbols match the filters.");
    }
    status
}

fn symbol_row(symbol: &EntropySymbol, selected: bool) -> EntropyTableRow {
    let operation = operation(symbol);
    let cost = cost_text(symbol.estimated_microbits);
    EntropyTableRow {
        ordinal: symbol.ordinal.to_string().into(),
        operation: operation.into(),
        value: symbol.value.to_string().into(),
        accessible: format!(
            "Ordinal {}. {}. Value {}. Estimated bits {cost}.",
            symbol.ordinal, operation, symbol.value,
        )
        .into(),
        cost: cost.into(),
        selected,
    }
}

fn scope_text(scope: EntropyScope) -> String {
    let block = scope.block();
    let tree = match block.tree {
        studio_domain::blocks::BlockTree::Shared => "Shared",
        studio_domain::blocks::BlockTree::Luma => "Luma",
        studio_domain::blocks::BlockTree::Chroma => "Chroma",
    };
    let block = format!(
        "Tile {}. {tree} tree. Coding block {}.",
        block.tile,
        rect(block.coded)
    );
    match scope {
        EntropyScope::Block(_) => block,
        EntropyScope::Transform(id) => {
            format!("{block} {:?} transform {}.", id.plane, rect(id.coded))
        }
    }
}

/// States the coverage of the shown part. A part that starts after ordinal 0
/// names its start, so that its count does not read as the count of the scope.
fn coverage_status(coverage: BlockCoverage, count: usize, start: u64) -> String {
    if start > 0 {
        let part = match coverage {
            BlockCoverage::Complete => {
                format!("{count} captured symbols to the end of this scope.")
            }
            _ => coverage_status(coverage, count, 0),
        };
        return format!("Symbols from ordinal {start}. {part}");
    }
    match coverage {
        BlockCoverage::Complete => format!("{count} captured symbols in this scope."),
        BlockCoverage::Truncated => {
            format!("Partial capture. A limit stopped capture after {count} symbols.")
        }
        BlockCoverage::Cancelled => {
            format!("Capture stopped. {count} partial symbols are available.")
        }
        BlockCoverage::FrameNotFound => "The decoder did not find the selected frame.".to_owned(),
        BlockCoverage::Unavailable => {
            "The decoder could not provide entropy evidence for this scope.".to_owned()
        }
        BlockCoverage::DecodeFailed => {
            format!("The decoder failed during capture. {count} partial symbols are available.")
        }
        BlockCoverage::AllocationFailed => format!(
            "There was insufficient space for capture. {count} partial symbols are available."
        ),
    }
}

fn cost_text(cost: Option<u32>) -> String {
    cost.map_or_else(
        || "Unavailable".to_owned(),
        |cost| format_bits(u64::from(cost)),
    )
}

fn format_bits(microbits: u64) -> String {
    let unit = u64::from(MICROBITS_PER_BIT);
    format!("{}.{:06}", microbits / unit, microbits % unit)
}

const STATE_NOTE: &str = "Logical state at the operation boundaries. Negative bits left indicate padding. Implementation registers are unavailable.";
const OVERHEAD: &str = "Other shared syntax, headers, termination and wrapper overhead have no cost allocation in this view.";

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
        let kind = kinds.entry(coding(row.coding)).or_default();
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

fn symbol_detail(symbol: &EntropySymbol) -> String {
    let kind = coding(symbol.coding);
    let syntax = symbol.syntax.as_deref().unwrap_or("Unavailable");
    let mut detail = format!(
        "{kind} symbol {}. Syntax {syntax}. Decoded value {}. Estimated bits {}.",
        symbol.ordinal,
        symbol.value,
        cost_text(symbol.estimated_microbits)
    );
    if let Some(id) = symbol.transform {
        let _ = write!(detail, " {:?} transform {}.", id.plane, rect(id.coded));
    } else if symbol.is_shared_between_transforms() {
        detail.push_str(" Joint U/V syntax. The parent block owns this cost.");
    }

    if let Some(context) = &symbol.context {
        for (name, value) in context.names.split(',').zip(context.values) {
            let _ = write!(detail, " {name} = {value}.");
        }
    } else if symbol.coding == EntropyCoding::Cdf {
        detail.push_str(" The decoder supplied no context selectors for this read.");
    }
    if let Some(bits) = symbol.bypass_bits {
        let _ = write!(
            detail,
            " {bits} equiprobable bits. CDF and normalization do not apply."
        );
    } else {
        let _ = write!(
            detail,
            " Interval {} before normalization. Shift {} bits. Cost is log₂(range / interval).",
            symbol.interval, symbol.normalization_bits
        );
    }
    if let Some(cdf) = &symbol.cdf {
        detail.push_str(if cdf.updates {
            " The decoder applied the CDF update. Cutoffs use Q15 units."
        } else {
            " The decoder kept the CDF unchanged. Cutoffs use Q15 units."
        });
    } else if symbol.coding == EntropyCoding::Cdf {
        detail.push_str(" CDF before the read is unavailable.");
    }
    let _ = write!(detail, "\n{STATE_NOTE}");
    detail
}

fn transition(symbol: &EntropySymbol) -> Vec<EntropyStateRow> {
    fn row<T: Copy + ToString>(label: &str, before: T, after: T) -> EntropyStateRow {
        EntropyStateRow {
            label: label.into(),
            before: before.to_string().into(),
            after: after.to_string().into(),
        }
    }

    let (a, b) = (symbol.before, symbol.after);
    let mut rows = vec![
        row("Range", a.range, b.range),
        row("Window value", a.value, b.value),
        row("Bits left", a.max_bits, b.max_bits),
        row("Tile cursor (bits)", a.consumed_bits, b.consumed_bits),
    ];
    if let Some((a, b)) = symbol.cdf.as_ref().zip(symbol.cdf_after.as_ref()) {
        for (index, (left, right)) in a.cutoffs_q15.iter().zip(&b.cutoffs_q15).enumerate() {
            rows.push(row(&format!("CDF Q15 [{index}]"), left, right));
        }
        rows.push(row(
            "Adaptation count",
            a.adaptation_count,
            b.adaptation_count,
        ));
        rows.push(row("Rate index", a.rate_index, b.rate_index));
    }
    rows
}

fn copy_header(report: &BlockEvidence, evidence: &EntropyEvidence, digest: Option<&str>) -> String {
    let mut text = format!(
        "Entropy capture TSV 3\nSchema\t{}\nAV2 specification\t{}\nCodec revision\t{}\nScope\t{}\nStart ordinal\t{}\nCoverage\t{}\n",
        evidence.schema,
        evidence.spec,
        evidence.codec_revision,
        scope_text(evidence.scope),
        evidence.start,
        coverage_status(report.coverage, evidence.symbols.len(), evidence.start),
    );
    if let Some(digest) = digest {
        let _ = writeln!(text, "Source SHA-256\t{digest}");
    }
    let _ = writeln!(text, "Decode selection\t{:?}", report.query.selection);
    if let Some(frame) = report.frame {
        let _ = writeln!(
            text,
            "Coded offset\t{}\nSequence offset\t{}\nLayers (X/M/T)\t{}/{}/{}",
            frame.coded_offset,
            frame.sequence_offset,
            frame.layers.extended,
            frame.layers.embedded,
            frame.layers.temporal
        );
    }
    let _ = writeln!(
        text,
        "Tile payload bytes\t{}\nObserved end ordinal\t{}",
        evidence.tile_payload_bytes, evidence.end_ordinal
    );
    let _ = writeln!(
        text,
        "State\t{STATE_NOTE}\nLiteral span\tUnavailable\nOverhead\t{OVERHEAD}"
    );
    text.push_str(concat!(
        "Ordinal\tSyntax\tContext\tTransform\tCoding\tDecoded value\tEstimated bits\tBypass bits",
        "\tInterval before normalization\tNormalization bits",
        "\tRange before\tRange after\tWindow value before\tWindow value after",
        "\tBits left before\tBits left after\tTile cursor bits before\tTile cursor bits after",
        "\tCDF Q15 cutoffs before\tCDF Q15 cutoffs after\tAdaptation count before\tAdaptation count after",
        "\tRate index before\tRate index after\tUpdates\n"
    ));
    text
}

fn symbol_tsv(symbol: &EntropySymbol) -> String {
    let context = symbol.context.as_ref().map_or_else(String::new, |context| {
        context
            .names
            .split(',')
            .zip(context.values)
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join(",")
    });
    let transform = if symbol.is_shared_between_transforms() {
        "Shared U/V".to_owned()
    } else {
        symbol.transform.map_or_else(String::new, |id| {
            format!("{:?} {}", id.plane, rect(id.coded))
        })
    };
    let (a, b) = (symbol.before, symbol.after);
    let widths = symbol.bypass_bits.map_or_else(
        || format!("N/A\t{}\t{}", symbol.interval, symbol.normalization_bits),
        |bits| format!("{bits}\tN/A\tN/A"),
    );
    let mut text = format!(
        "{}\t{}\t{context}\t{transform}\t{}\t{}\t{}\t{widths}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        symbol.ordinal,
        symbol.syntax.as_deref().unwrap_or_default(),
        coding(symbol.coding),
        symbol.value,
        cost_text(symbol.estimated_microbits),
        a.range,
        b.range,
        a.value,
        b.value,
        a.max_bits,
        b.max_bits,
        a.consumed_bits,
        b.consumed_bits,
    );
    if let Some((a, b)) = symbol.cdf.as_ref().zip(symbol.cdf_after.as_ref()) {
        let _ = write!(
            text,
            "\t{:?}\t{:?}\t{}\t{}\t{}\t{}\t{}",
            a.cutoffs_q15,
            b.cutoffs_q15,
            a.adaptation_count,
            b.adaptation_count,
            a.rate_index,
            b.rate_index,
            a.updates
        );
    } else {
        text.push_str("\tN/A\tN/A\tN/A\tN/A\tN/A\tN/A\tN/A");
    }
    text
}

fn set_clipboard(
    view: &EntropyView<'_>,
    report: Option<&BlockEvidence>,
    symbol: Option<&EntropySymbol>,
    digest: Option<&str>,
    statistics: &str,
) {
    let Some((report, evidence)) =
        report.and_then(|report| Some((report, report.entropy.as_ref()?)))
    else {
        view.set_copied_capture("".into());
        view.set_copied_symbol("".into());
        return;
    };
    let mut text = copy_header(report, evidence, digest);
    view.set_copied_symbol(
        symbol
            .map_or_else(String::new, |symbol| {
                format!("{text}{}\n", symbol_tsv(symbol))
            })
            .into(),
    );
    for symbol in &evidence.symbols {
        let _ = writeln!(text, "{}", symbol_tsv(symbol));
    }
    if !view.get_comparison().is_empty() {
        let _ = writeln!(
            text,
            "\nEntropy trace comparison\n{}",
            view.get_comparison()
        );
    }
    let _ = writeln!(text, "\nCapture accounting\n{}", view.get_accounting());
    let _ = writeln!(text, "\nCaptured tool statistics\n{statistics}");
    view.set_copied_capture(text.into());
}

fn prediction_stats(overlay: &crate::analysis::block_overlay::Overlay) -> Option<String> {
    let viewport_rect = overlay.picture.and_then(|p| p.viewport.region()).map(|r| {
        studio_domain::blocks::BlockRect {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
    });
    let mut count = 0;
    let mut unknown = 0;
    let mut tools = [0; 7];
    let map = overlay.map()?;
    for record in map.records() {
        if let Some(vp) = viewport_rect
            && record.id.coded.intersection(vp).is_none()
        {
            continue;
        }
        let BlockData::Coding {
            prediction,
            has_chroma,
            ..
        } = &record.data
        else {
            continue;
        };
        count += 1;
        let Some(prediction) = prediction else {
            unknown += 1;
            continue;
        };
        match prediction {
            BlockPrediction::Intra { luma, chroma } => {
                let predictors = [luma, chroma].into_iter().flatten();
                for (index, used) in [
                    predictors
                        .clone()
                        .any(|p| matches!(p, IntraPredictor::Palette { .. })),
                    predictors
                        .clone()
                        .any(|p| matches!(p, IntraPredictor::Dip { .. })),
                    predictors
                        .clone()
                        .any(|p| matches!(p, IntraPredictor::ChromaFromLuma { .. })),
                ]
                .into_iter()
                .enumerate()
                {
                    tools[index] += usize::from(used);
                }
                if (record.id.tree != studio_domain::blocks::BlockTree::Chroma && luma.is_none())
                    || (*has_chroma && chroma.is_none())
                {
                    unknown += 1;
                }
            }
            BlockPrediction::IntraBlockCopy => tools[3] += 1,
            BlockPrediction::Inter {
                inter_intra,
                bawp,
                adaptive_mvd,
                ..
            } => {
                tools[4] += usize::from(inter_intra.is_some());
                tools[5] += usize::from(*bawp);
                tools[6] += usize::from(*adaptive_mvd);
            }
        }
    }
    if count == 0 {
        return None;
    }
    let coverage = if map.coverage() == BlockCoverage::Complete {
        "Complete"
    } else {
        "Partial"
    };
    let region = overlay
        .picture
        .and_then(|picture| picture.viewport.region())
        .map_or_else(
            || "Frame".to_owned(),
            |r| {
                rect(studio_domain::blocks::BlockRect {
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                })
            },
        );
    Some(format!(
        "{coverage} overlay capture for {region}. Observed prediction tools in {count} captured blocks. Some prediction details are unavailable for {unknown} of those blocks.\nPalette {}. Data-driven intra {}. Chroma from luma {}. Intra block copy {}. Inter-intra {}. Block-adaptive weighted prediction {}. Adaptive motion-vector differences {}.",
        tools[0], tools[1], tools[2], tools[3], tools[4], tools[5], tools[6],
    ))
}

#[cfg(test)]
mod tests {
    use studio_domain::blocks::{BlockId, BlockRect, BlockTree};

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

        // The count of a later part must not read as the count of the scope.
        assert_eq!(
            coverage_status(BlockCoverage::Complete, 3, 96),
            "Symbols from ordinal 96. 3 captured symbols to the end of this scope."
        );
        assert_eq!(
            coverage_status(BlockCoverage::Complete, 3, 0),
            "3 captured symbols in this scope."
        );

        let mut later = evidence(vec![symbol(5, Some(1_000_000))]);
        later.start = 5;
        assert!(totals(&later, false).contains("Captured scope ordinals [5, 6)."));
        later.symbols.clear();
        assert!(totals(&later, false).contains("Captured scope ordinals [5, 5)."));
    }
}
