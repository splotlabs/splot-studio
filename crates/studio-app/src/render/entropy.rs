// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Presents entropy observations without converting them into file-byte claims.

use std::any::Any;
use std::fmt::Write as _;
use std::sync::Arc;

use slint::{ComponentHandle, Model, ModelRc, ModelTracker};
use studio_domain::blocks::{
    BlockCoverage, BlockData, BlockEvidence, BlockPrediction, BlockRect, EntropyCoding,
    EntropyEvidence, EntropyScope, EntropySymbol, IntraPredictor, MICROBITS_PER_BIT,
};

use super::{blocks::rect, model};
use crate::analysis::block_overlay::Mode;
use crate::analysis::entropy::{
    Entropy, EntropyCapture, EntropyInput, OVERHEAD, coding_name as coding, cost_text, operation,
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
    let capture = state.and_then(|state| state.capture.as_ref());
    let report = capture.map(|capture| capture.evidence());
    let entropy = capture.and_then(|capture| capture.page());
    let selection_scope = selection.map(|selection| selection.scope);
    let scope = state.and_then(|state| state.scope).or(selection_scope);
    let busy = state.is_some_and(Entropy::busy);
    let stopping = state.is_some_and(|state| state.stopping);
    let symbol = state.and_then(Entropy::selected_symbol);
    let overlay = analysis.overlay();
    let tool_stats = selection
        .filter(|selection| overlay.map().and_then(|map| map.frame()) == Some(selection.frame))
        .and_then(|_| prediction_stats(overlay))
        .unwrap_or_else(|| {
            "Choose a coding block in the Tool Use overlay to see captured prediction counts."
                .to_owned()
        });
    let status = if let Some(report) = report {
        report_status(report, symbol.is_none())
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
    let (title, mut summary) = headline(capture.map(|c| &**c), scope, busy, &status);
    if capture.is_none() && scope.is_none() && !busy && overlay.mode == Mode::Off {
        "Turn on Partitions above the picture, then click a block.".clone_into(&mut summary);
    }
    view.set_title(title.into());
    view.set_summary(summary.into());
    view.set_status(status.into());
    view.set_scope(scope.map_or_else(String::new, scope_text).into());
    view.set_accounting(capture.map_or("", |capture| &capture.accounting).into());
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
    set_clipboard(&view, capture, symbol, digest, tool_stats);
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
    show_rows(&view, state);
}

/// Gives the list its symbols. They change only with the capture or a filter.
fn show_rows(view: &EntropyView<'_>, state: Option<&Entropy>) {
    let next = state.and_then(|state| {
        Some(Rows {
            capture: state.capture.clone()?,
            symbols: state.rows.clone(),
        })
    });
    let shown = view.get_rows();
    let shown = shown.as_any().downcast_ref::<Rows>();
    let unchanged = match (shown, &next) {
        (Some(shown), Some(next)) => {
            Arc::ptr_eq(&shown.capture, &next.capture) && Arc::ptr_eq(&shown.symbols, &next.symbols)
        }
        (shown, next) => shown.is_none() && next.is_none(),
    };
    if !unchanged {
        view.set_shares(model(
            next.as_ref().map_or_default(|rows| shares(&rows.capture)),
        ));
        let [ordinal, value, cost] = next
            .as_ref()
            .map_or_default(|rows| rows.capture.widest.clone());
        view.set_widest_ordinal(ordinal.into());
        view.set_widest_value(value.into());
        view.set_widest_cost(cost.into());
        view.set_matches(state.map_or_default(matches).into());
        view.set_rows(next.map_or_default(ModelRc::new));
    }
    view.set_selected(state.map_or(0, |state| i32::try_from(state.selected).unwrap_or_default()));
    view.set_reveal(state.map_or(0, |state| state.reveal));
}

/// How many symbols a filter keeps.
fn matches(state: &Entropy) -> String {
    if state.capture.is_none() || (state.kind == 0 && state.search.trim().is_empty()) {
        return String::new();
    }
    match state.rows.len() {
        // The status says so.
        0 => String::new(),
        1 => "1 symbol matches the filters.".to_owned(),
        count => format!(
            "{} symbols match the filters.",
            present::count(count as u64)
        ),
    }
}

/// One row for each listed symbol. A block can have tens of thousands, so a row
/// gets its text when the list shows it.
struct Rows {
    capture: Arc<EntropyCapture>,
    symbols: Arc<[u32]>,
}

impl Model for Rows {
    type Data = EntropyTableRow;

    fn row_count(&self) -> usize {
        self.symbols.len()
    }

    fn row_data(&self, index: usize) -> Option<EntropyTableRow> {
        let at = *self.symbols.get(index)? as usize;
        self.capture.symbols().get(at).map(symbol_row)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        // The symbols never change. Another capture or filter replaces them.
        &()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn shares(capture: &EntropyCapture) -> Vec<Share> {
    let costs: Vec<_> = capture
        .costs
        .iter()
        .map(|(name, cost)| (name.as_str(), *cost))
        .collect();
    super::shares(&costs, |cost, _| whole_bits(cost))
}

/// The answer in plain words. Problems replace it with their own text.
fn headline(
    capture: Option<&EntropyCapture>,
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
    let Some((capture, entropy)) = capture.and_then(|c| Some((c, c.page()?))) else {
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
    let mut title = format!("{} {noun}", present::count(count as u64));
    if capture.microbits > 0 {
        let _ = write!(title, ", about {}", whole_bits(capture.microbits));
    }
    let coverage = capture.evidence().coverage;
    if coverage == BlockCoverage::Truncated && entropy.start == 0 {
        return (
            title,
            format!("{place}. These are the first symbols. Read Next Symbols shows more."),
        );
    }
    if coverage != BlockCoverage::Complete || entropy.start > 0 {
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
    let report = state.capture.as_deref()?.evidence();
    let Some(capture) = report.entropy.as_ref() else {
        return Some(report_status(report, false));
    };
    let mut text = copy_header(report, capture, None);
    if let Some(symbol) = state.selected_symbol() {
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

fn symbol_row(symbol: &EntropySymbol) -> EntropyTableRow {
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

const STATE_NOTE: &str = "Logical state at the operation boundaries. Negative bits left indicate padding. Implementation registers are unavailable.";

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
    capture: Option<&Arc<EntropyCapture>>,
    symbol: Option<&EntropySymbol>,
    digest: Option<&str>,
    statistics: String,
) {
    let Some((capture, page)) = capture.and_then(|capture| Some((capture, capture.page()?))) else {
        view.set_has_capture(false);
        view.on_capture_text(slint::SharedString::default);
        view.set_copied_symbol("".into());
        return;
    };
    let header = copy_header(capture.evidence(), page, digest);
    view.set_copied_symbol(
        symbol
            .map_or_else(String::new, |symbol| {
                format!("{header}{}\n", symbol_tsv(symbol))
            })
            .into(),
    );
    view.set_has_capture(true);
    // The text of all symbols can be large, so only a copy makes it.
    let (capture, comparison) = (Arc::clone(capture), view.get_comparison());
    view.on_capture_text(move || {
        let mut text = header.clone();
        for symbol in capture.symbols() {
            let _ = writeln!(text, "{}", symbol_tsv(symbol));
        }
        if !comparison.is_empty() {
            let _ = writeln!(text, "\nEntropy trace comparison\n{comparison}");
        }
        let _ = writeln!(text, "\nCapture accounting\n{}", capture.accounting);
        let _ = writeln!(text, "\nCaptured tool statistics\n{statistics}");
        text.into()
    });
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
    use super::*;

    #[test]
    fn the_status_of_a_later_part_names_its_start() {
        assert_eq!(
            coverage_status(BlockCoverage::Complete, 3, 96),
            "Symbols from ordinal 96. 3 captured symbols to the end of this scope."
        );
        assert_eq!(
            coverage_status(BlockCoverage::Complete, 3, 0),
            "3 captured symbols in this scope."
        );
    }
}
