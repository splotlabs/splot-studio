// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pushes the Analyze workspace into the window's `Analysis` global: only
//! the visible rows and the one byte window, as display strings.

use slint::{ComponentHandle, SharedString};
use studio_domain::analysis::{DocumentSummary, Element, ScanOutcome, Span};
use studio_domain::syntax::SyntaxSpan;

use super::{model, refill};
use crate::analysis::{Analysis, Bytes, Document, LINE_BYTES, Phase, Selected, extent};
use crate::present::analysis::{self as text, Property as PropertyText};
use crate::present::file_name;
use studio_ui::{
    Analysis as Global, AnalysisState, AppWindow, ByteCell, ByteLine, ByteRegion, Legend, NavRow,
    Property,
};

/// Pushes the whole Analyze workspace.
///
/// Public so renderer snapshots and UI tests can show a state.
pub fn render_analysis(window: &AppWindow, analysis: &Analysis) {
    let overlay = analysis.overlay();
    // The outlines and their panel change together with the picture.
    if !overlay.kept {
        super::block_overlay::render(&window.global::<studio_ui::BlockOverlay>(), overlay);
        super::coefficients::render(window, overlay);
    }
    super::timeline::render(window, analysis);
    super::stages::render(window, analysis);
    super::block_motion::render(window, analysis);
    super::entropy::render(window, analysis);
    super::blocks::render_document(&window.global::<studio_ui::Blocks>(), analysis.shown());
    super::layers::render(window, analysis.shown());
    let global = window.global::<Global>();
    render_workbench(&global, analysis.workbench());
    super::references::render_document(&window.global::<studio_ui::References>(), analysis.shown());
    let documents: Vec<SharedString> = analysis
        .documents()
        .iter()
        .map(|d| file_name(d.path()).into())
        .collect();
    if let Some(documents) = refill(&global.get_documents(), documents) {
        global.set_documents(documents);
    }
    global.set_document_index(int(analysis.shown_index() as u64));
    global.set_document_id(int(analysis.shown().map_or(0, Document::id)));
    let notice = analysis.notice_line().unwrap_or_default();
    global.set_notice(notice.into());
    global.set_clearing_cache(analysis.clearing_cache());
    global.set_restoring_picture(analysis.shown().is_some_and(Document::restoring_picture));
    global.set_can_playback(
        analysis
            .shown()
            .and_then(Document::summary)
            .is_some_and(|summary| summary.digest.is_some()),
    );
    global.set_can_cancel_read(matches!(
        analysis.shown().map(Document::phase),
        Some(Phase::Opening)
    ));
    global.set_reading(matches!(
        analysis.shown().map(Document::phase),
        Some(Phase::Opening | Phase::Cancelling)
    ));
    let Some(doc) = analysis.shown() else {
        global.set_state(AnalysisState::Empty);
        global.set_message(
            "IVF and Annex B (.obu) files. Studio reads their OBU envelopes and headers and \
             never changes the file."
                .into(),
        );
        clear(&global);
        return;
    };
    global.set_can_read_again(analysis.can_read_again());
    let summary = render_phase(&global, doc);
    let Some(summary) = summary else {
        clear(&global);
        return;
    };
    global.set_summary_line(text::summary_line(summary).into());
    let (outcome, problem) = text::outcome(summary);
    global.set_outcome_line(if matches!(doc.phase(), Phase::Cancelling) {
        "Stopping the scan. The index shows the part read so far.".into()
    } else {
        outcome.into()
    });
    global.set_outcome_problem(problem);

    let filter = doc.filter();
    let kinds = analysis.type_choices();
    global.set_type_labels(model(
        kinds
            .iter()
            .map(|k| text::kind_label(*k, Some(summary)).into())
            .collect(),
    ));
    global.set_type_index(index_of(&kinds, &filter.kind));
    let layers = analysis.layer_choices();
    global.set_layer_labels(model(
        layers
            .iter()
            .map(|l| text::layer_label(*l, Some(summary)).into())
            .collect(),
    ));
    global.set_layer_index(index_of(&layers, &filter.layer));
    global.set_filtered(!filter.is_all());
    let elements = (!matches!(summary.outcome, ScanOutcome::Scanning)).then_some(summary.elements);
    global.set_rows_line(text::rows_line(filter, doc.total(), elements).into());
    global.set_hidden_note(text::hidden_note(doc.selected()).into());
    render_rows(&global, doc, analysis);
    global.set_can_back(doc.can_go_back());
    global.set_can_forward(doc.can_go_forward());

    super::evidence::render(
        &global,
        &doc.evidence,
        doc.selection_pending(),
        analysis.evidence_rows() + 2,
    );
    render_inspector(&global, doc, summary, analysis);
}

fn render_rows(global: &Global<'_>, doc: &Document, analysis: &Analysis) {
    if let Some(rows) = refill(&global.get_rows(), rows(doc, analysis.visible_rows() + 2)) {
        global.set_rows(rows);
    }
    // A loading row stands for the rows until their number is known.
    global.set_total_rows(int(doc.total().unwrap_or(1)));
    global.set_top_row(int(doc.top()));
    global.set_selected_row(
        doc.selected()
            .and_then(|selected| selected.position.row())
            .map_or(-1, int),
    );
}

fn render_workbench(global: &Global<'_>, wb: crate::analysis::WorkbenchLayout) {
    global.set_task(wb.task.as_index());
    global.set_inspect_detail(wb.inspect_detail.as_index());
    global.set_navigator_open(wb.navigator_open);
    global.set_inspector_open(wb.inspector_open);
    global.set_dock_open(wb.dock_open);
    global.set_navigator_width(i32::from(wb.navigator_width));
    global.set_inspector_width(i32::from(wb.inspector_width));
    global.set_dock_height(i32::from(wb.dock_height));
    global.set_focus_viewer(wb.focus_viewer);
}

fn render_inspector(
    global: &Global<'_>,
    doc: &Document,
    summary: &DocumentSummary,
    analysis: &Analysis,
) {
    let wb = analysis.workbench();
    let (title, properties) = text::properties(summary, doc.origin(), doc.path(), doc.selected());
    global.set_inspector_title(title.into());
    let properties = properties.into_iter().map(property).collect();
    if let Some(properties) = refill(&global.get_properties(), properties) {
        global.set_properties(properties);
    }
    let selected = doc.selected();
    global.set_selected_line(
        selected
            .map_or_else(String::new, |s| text::row_line(&s.row))
            .into(),
    );
    global.set_selected_offset(
        selected
            .map_or_else(String::new, |s| extent(&s.row.element).0.to_string())
            .into(),
    );
    let bytes_shown = match wb.task {
        crate::analysis::AnalyzeTask::Inspect => wb.inspect_bytes_open,
        crate::analysis::AnalyzeTask::Bitstream | crate::analysis::AnalyzeTask::Findings => {
            doc.bytes().shown
        }
        crate::analysis::AnalyzeTask::Statistics => false,
    };
    render_bytes(
        global,
        doc.bytes(),
        analysis.byte_lines(),
        bytes_shown,
        summary.fingerprint.len,
        selected,
        doc.evidence.exact_span(),
    );
}

/// Sets the state card for the shown document's phase; the summary when
/// it is open.
fn render_phase<'a>(global: &Global<'_>, doc: &'a Document) -> Option<&'a DocumentSummary> {
    let name = file_name(doc.path());
    if let Some(summary) = doc.summary() {
        global.set_state(AnalysisState::Open);
        return Some(summary);
    }
    match doc.phase() {
        Phase::Unread => {
            global.set_state(AnalysisState::Opening);
            global.set_message(format!("{name} is not read yet.").into());
            None
        }
        Phase::Opening => {
            global.set_state(AnalysisState::Opening);
            global.set_message(format!("Reading {name}. Nothing is decoded.").into());
            None
        }
        Phase::Changed { now, .. } => {
            let view = doc.restore();
            let was = view.as_ref().map(|r| r.fingerprint.len);
            let hashed = view.is_some_and(|r| r.digest.is_some());
            global.set_state(AnalysisState::Attention);
            global.set_heading("This file changed".into());
            global.set_message(text::changed(&name, doc.path(), was, now.len, hashed).into());
            global.set_action("Read as New".into());
            global.set_action_description(
                "Read the file as it is now; the earlier selection and filters are dropped".into(),
            );
            None
        }
        Phase::Missing => {
            global.set_state(AnalysisState::Attention);
            global.set_heading("This file is missing".into());
            global.set_message(text::missing(&name, doc.path()).into());
            global.set_action("Locate…".into());
            global.set_action_description(
                "Choose where the file is now; it is checked before anything is shown".into(),
            );
            None
        }
        Phase::Cancelling => {
            global.set_state(AnalysisState::Opening);
            global.set_message(format!("Stopping the read of {name}…").into());
            None
        }
        Phase::Failed { message, .. } => {
            global.set_state(AnalysisState::Failed);
            global.set_message(format!("{name}: {message}").into());
            None
        }
        Phase::Open(_) => None,
    }
}

/// Empties what only an open document has.
fn clear(global: &Global<'_>) {
    global.set_summary_line(SharedString::new());
    global.set_outcome_line(SharedString::new());
    global.set_rows(model(Vec::new()));
    global.set_total_rows(0);
    global.set_top_row(0);
    global.set_selected_row(-1);
    global.set_properties(model(Vec::new()));
    global.set_byte_lines(model(Vec::new()));
    global.set_total_byte_lines(0);
    global.set_selected_line(SharedString::new());
    global.set_selected_offset(SharedString::new());
    global.set_hidden_note(SharedString::new());
}

/// A number of lines for the scrollbar, which needs no exact count.
#[allow(clippy::cast_precision_loss)]
const fn approximate(lines: u64) -> f32 {
    lines as f32
}

fn int(value: u64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

fn index_of<T: PartialEq>(all: &[T], value: &T) -> i32 {
    all.iter()
        .position(|v| v == value)
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(0)
}

fn property(p: PropertyText) -> Property {
    Property {
        label: p.label.into(),
        value: p.value.into(),
        note: p.note.into(),
    }
}

/// The drawn rows: those that arrived, and a loading row for each that has
/// not.
fn rows(doc: &Document, drawn: u64) -> Vec<NavRow> {
    let top = doc.top();
    let end = doc
        .total()
        .map_or(top.saturating_add(1), |t| t.min(top.saturating_add(drawn)));
    (top..end)
        .map(|position| match doc.row(position) {
            Some(row) => NavRow {
                loaded: true,
                depth: i32::from(row.parent.is_some()),
                title: text::row_title(row).into(),
                detail: text::row_detail(row).into(),
                offset: text::row_offset(row).into(),
                accessible: text::row_line(row).into(),
            },
            None => NavRow {
                loaded: false,
                depth: 0,
                title: SharedString::new(),
                detail: SharedString::new(),
                offset: SharedString::new(),
                accessible: "Loading".into(),
            },
        })
        .collect()
}

/// Which part of the selected element `offset` is in, from its spans.
fn region(element: Option<&Element>, offset: u64) -> ByteRegion {
    let inside = |span: Span| (span.offset..span.offset.saturating_add(span.len)).contains(&offset);
    match element {
        Some(Element::IvfHeader { span }) if inside(*span) => ByteRegion::FileHeader,
        Some(Element::Packet { packet }) if inside(packet.header) => ByteRegion::RecordHeader,
        Some(Element::Packet { packet }) if inside(packet.payload) => ByteRegion::Payload,
        Some(Element::Obu { obu }) if inside(obu.length_prefix) => ByteRegion::Prefix,
        Some(Element::Obu { obu }) if inside(obu.header) => ByteRegion::Header,
        Some(Element::Obu { obu }) if inside(obu.payload) => ByteRegion::Payload,
        Some(Element::Unparsed { span, .. }) if inside(*span) => ByteRegion::Unparsed,
        _ => ByteRegion::Outside,
    }
}

/// The legend for the selected element: its parts, each with where its
/// span came from.
fn legend(element: Option<&Element>) -> Vec<Legend> {
    let item = |label: &str, span: Span, region| Legend {
        label: format!("{label} ({})", text::provenance_word(span.provenance)).into(),
        region,
    };
    match element {
        None => Vec::new(),
        Some(Element::IvfHeader { span }) => {
            vec![item("IVF file header", *span, ByteRegion::FileHeader)]
        }
        Some(Element::Packet { packet }) => vec![
            item("Record header", packet.header, ByteRegion::RecordHeader),
            item("Payload", packet.payload, ByteRegion::Payload),
        ],
        Some(Element::Obu { obu }) => vec![
            item("Length prefix", obu.length_prefix, ByteRegion::Prefix),
            item("Header", obu.header, ByteRegion::Header),
            item("Payload", obu.payload, ByteRegion::Payload),
        ],
        Some(Element::Unparsed { span, .. }) => {
            vec![item("Unparsed", *span, ByteRegion::Unparsed)]
        }
    }
}

const fn region_name(region: ByteRegion) -> &'static str {
    match region {
        ByteRegion::Outside => "outside the selection",
        ByteRegion::Prefix => "in the selection's length prefix",
        ByteRegion::Header => "in the selection's header",
        ByteRegion::Payload => "in the selection's payload",
        ByteRegion::RecordHeader => "in the selection's record header",
        ByteRegion::FileHeader => "in the IVF file header",
        ByteRegion::Unparsed => "in the selected unparsed region",
    }
}

fn render_bytes(
    global: &Global<'_>,
    bytes: &Bytes,
    lines: u64,
    shown: bool,
    len: u64,
    selected: Option<&Selected>,
    evidence: Option<SyntaxSpan>,
) {
    let element = selected.map(|s| &s.row.element);
    global.set_bytes_shown(shown);
    global.set_cursor_column(int(bytes.cursor % LINE_BYTES));
    let total = len.div_ceil(LINE_BYTES);
    let counted = bytes.counted_lines(len);
    let cursor = bytes.cursor / LINE_BYTES;
    global.set_cursor_row(if counted.contains(&cursor) {
        int(cursor - counted.start)
    } else {
        -1
    });
    global.set_byte_lines_before(approximate(counted.start));
    global.set_byte_lines_after(approximate(total - counted.end));
    global.set_total_byte_lines(int(counted.end - counted.start));
    global.set_first_byte_line(int(bytes.offset / LINE_BYTES - counted.start));
    if let Some(legend) = refill(&global.get_legend(), legend(element)) {
        global.set_legend(legend);
    }
    let end = |lines: u64| bytes.offset.saturating_add(lines * LINE_BYTES).min(len);
    global.set_bytes_title(
        if len == 0 {
            "The file is empty.".to_owned()
        } else if bytes.get(bytes.offset).is_none() {
            "Reading bytes…".to_owned()
        } else {
            format!(
                "0x{:X} to 0x{:X} of {}",
                bytes.offset,
                end(lines).saturating_sub(1),
                text::byte_count(len)
            )
        }
        .into(),
    );
    global.set_cursor_line(
        match bytes.get(bytes.cursor) {
            Some(value) => format!(
                "Byte {} is 0x{value:02X}, {}.",
                text::offset(bytes.cursor),
                region_name(region(element, bytes.cursor))
            ),
            None => format!("Byte {}.", text::offset(bytes.cursor)),
        }
        .into(),
    );
    let marked = |at: u64| {
        evidence.is_some_and(|span| {
            let start = at.saturating_mul(8);
            start < span.start.file_bit.saturating_add(span.bit_len)
                && start.saturating_add(8) > span.start.file_bit
                && span.bit_len > 0
        })
    };
    // The lines in view, and a cut line at each edge.
    let first = bytes.offset / LINE_BYTES;
    let lines = (first..end(lines + 2).div_ceil(LINE_BYTES))
        .map(|line| {
            let start = line * LINE_BYTES;
            let read = (start..start.saturating_add(LINE_BYTES))
                .map_while(|at| Some((at, bytes.get(at)?)));
            ByteLine {
                offset: format!("{start:08X}").into(),
                cells: model(
                    read.clone()
                        .map(|(at, value)| ByteCell {
                            text: format!("{value:02X}").into(),
                            region: region(element, at),
                            cursor: at == bytes.cursor,
                            evidence: marked(at),
                        })
                        .collect(),
                ),
                ascii: read
                    .map(|(_, value)| match value {
                        b' '..=b'~' => char::from(value),
                        _ => '.',
                    })
                    .collect::<String>()
                    .into(),
            }
        })
        .collect();
    global.set_byte_lines(model(lines));
}
