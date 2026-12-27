// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Display values for the rows in view of the Analyze evidence list.

use std::fmt::Write as _;

use studio_domain::syntax::{SyntaxEvent, SyntaxSpan, SyntaxStatus, SyntaxValue};
use studio_domain::validation::{Finding, Severity, ValidationCompletion};

use super::{model, refill};
use crate::analysis::evidence::Evidence;
use crate::present::analysis::plural;
use studio_ui::{Analysis, EvidenceRow};

pub(super) fn render(
    global: &Analysis<'_>,
    evidence: &Evidence,
    selection_pending: bool,
    drawn: usize,
) {
    global.set_evidence_tab(evidence.tab);
    global.set_evidence_query(evidence.query().into());
    global.set_evidence_rule_query(evidence.rule_query.as_str().into());
    global.set_severity_index(evidence.severity);
    global.set_finding_layer_index(evidence.layer);
    global.set_finding_layers(model(
        std::iter::once("All layers".into())
            .chain((0..32).map(|layer| format!("Extended layer {layer}").into()))
            .chain(std::iter::once("Layer unavailable".into()))
            .collect(),
    ));
    global.set_validation_running(evidence.running.is_some());
    global.set_syntax_status(syntax_status(evidence).into());
    global.set_findings_status(findings_status(evidence).into());

    let matching = (evidence.tab != 0).then(|| evidence.matching());
    let indices = matching.as_deref().map_or(&[][..], Vec::as_slice);
    let selected = evidence.selected_index();
    let selected_position = selected.and_then(|index| indices.binary_search(&index).ok());
    let start = evidence.first.min(indices.len());
    let end = (start + drawn).min(indices.len());
    let number = |row: usize| i32::try_from(row).unwrap_or(i32::MAX);
    global.set_evidence_total(number(indices.len()));
    global.set_evidence_first(number(start));
    global.set_evidence_selected(selected_position.map_or(-1, number));
    global.set_finding_can_prev(
        !selection_pending && evidence.tab == 2 && selected_position.is_some_and(|p| p > 0),
    );
    global.set_finding_can_next(
        !selection_pending
            && evidence.tab == 2
            && selected_position.map_or(!indices.is_empty(), |p| p + 1 < indices.len()),
    );
    let all = match evidence.tab {
        0 => 0,
        2 => evidence.findings.len(),
        _ => evidence.events.len(),
    };
    let count = match (indices.len(), all) {
        (_, 0) => String::new(),
        (0, _) => "No matching rows.".to_owned(),
        (shown, all) if shown == all => plural(all as u64, "row", "rows"),
        (shown, all) => format!("{shown} of {}", plural(all as u64, "row", "rows")),
    };
    global.set_evidence_count(count.into());
    let rows = indices[start..end]
        .iter()
        .map(|&index| {
            let (depth, label, detail) = if evidence.tab == 2 {
                let finding = &evidence.findings[index];
                (
                    0,
                    format!("{} · {}", severity(finding.severity), finding.rule_id),
                    finding.message.clone(),
                )
            } else {
                let (depth, event) = &evidence.events[index];
                let (label, detail) = syntax_row(event);
                (*depth, label, detail)
            };
            EvidenceRow {
                depth,
                accessible: format!("{label}. {detail}").into(),
                label: label.into(),
                detail: detail.into(),
            }
        })
        .collect();
    if let Some(rows) = refill(&global.get_evidence_rows(), rows) {
        global.set_evidence_rows(rows);
    }
    let (detail, note) = selected.map_or_else(
        || (String::new(), String::new()),
        |index| {
            let hidden = selected_position
                .is_none()
                .then_some("The current filters hide this selection.");
            if evidence.tab == 2 {
                finding_detail(&evidence.findings[index], evidence, hidden)
            } else {
                let (_, event) = &evidence.events[index];
                let (name, value) = syntax_row(event);
                let location = evidence.exact_span().map_or_else(
                    || "No signaled span is available for this row.".to_owned(),
                    span_text,
                );
                (format!("{name}\n{value}"), append_note(&location, hidden))
            }
        },
    );
    let copy = if note.is_empty() {
        detail.clone()
    } else {
        format!("{detail}\n{note}")
    };
    global.set_evidence_detail(detail.into());
    global.set_evidence_note(note.into());
    global.set_evidence_copy(copy.into());
}

fn append_note(note: &str, extra: Option<&str>) -> String {
    extra.map_or_else(|| note.to_owned(), |extra| format!("{note}\n{extra}"))
}

fn syntax_status(evidence: &Evidence) -> String {
    if let Some(error) = &evidence.syntax_error {
        return format!("Syntax read failed. {error}");
    }
    let Some((_, summary)) = &evidence.syntax else {
        return if evidence.syntax_loading {
            "Reading OBU syntax…"
        } else {
            "Select an OBU to inspect its syntax."
        }
        .to_owned();
    };
    let has_tile_data = evidence.events.iter().any(
        |(_, event)| matches!(event, SyntaxEvent::Structure { name, .. } if name == "tile_group_obu"),
    );
    let mut status = match &summary.status {
        SyntaxStatus::Parsed if has_tile_data => "The codec parsed the header. Tile data follows it. To see the blocks, open Blocks or Entropy in Inspect.".to_owned(),
        SyntaxStatus::Parsed => "The codec parsed the modeled syntax.".to_owned(),
        SyntaxStatus::Prefix { blocked_on, .. } => {
            format!("The codec parsed a prefix. The remainder requires {blocked_on}.")
        }
        SyntaxStatus::Opaque => "The payload is opaque. Header fields remain available.".to_owned(),
        SyntaxStatus::Unsupported { feature } => format!("The codec does not support {feature}."),
        SyntaxStatus::UnknownExtension => {
            "The codec could not interpret the OBU extension.".to_owned()
        }
        SyntaxStatus::ResourceLimited => {
            "This OBU exceeds the syntax read limit. Header fields remain available.".to_owned()
        }
        SyntaxStatus::Malformed => {
            "A syntax error stopped parsing. Earlier fields remain available.".to_owned()
        }
    };
    if summary.elements_truncated || summary.depth_truncated {
        status.push_str(" The trace omits some observations.");
    }
    if evidence.syntax_loading {
        status.push_str(" Reading more rows…");
    }
    if let Some(error) = &summary.error {
        status.push(' ');
        status.push_str(&error.message);
    }
    status
}

pub(crate) fn findings_status(evidence: &Evidence) -> String {
    if evidence.running.is_some() {
        return if evidence.cancelling {
            "Stopping validation…"
        } else {
            "Waiting for the validation result…"
        }
        .to_owned();
    }
    let Some((_, report)) = &evidence.validation else {
        return evidence.findings_error.as_ref().map_or_else(
            || "Studio checks the stream when it has read the whole file.".to_owned(),
            |error| format!("Validation failed. {error}"),
        );
    };
    let status = match &report.completion {
        ValidationCompletion::EndOfInput if report.buffer.is_some() => if report.policy_failed() {
            "The checks failed the requested policy."
        } else if report.complete() {
            "The requested checks finished."
        } else {
            "The requested checks are incomplete."
        }
        .to_owned(),
        ValidationCompletion::EndOfInput if report.malformed_units != 0 => {
            "Validation finished with incomplete framing coverage.".to_owned()
        }
        ValidationCompletion::EndOfInput if report.errors > 0 => {
            "Validation completed with errors.".to_owned()
        }
        ValidationCompletion::EndOfInput if report.warnings > 0 => {
            "Validation completed with warnings.".to_owned()
        }
        ValidationCompletion::EndOfInput => "No errors found in the completed checks.".to_owned(),
        ValidationCompletion::MalformedInput => "Malformed framing stopped validation.".to_owned(),
        ValidationCompletion::Cancelled => "Validation stopped at your request.".to_owned(),
        ValidationCompletion::Io { message } => {
            format!("A read error stopped validation. {message}")
        }
        ValidationCompletion::UnitTooLarge { offset, .. } => {
            format!("A unit at byte {offset} exceeded the size limit.")
        }
        ValidationCompletion::ObuLimit { max_obus } => {
            format!(
                "Validation reached the limit of {}.",
                plural(*max_obus, "OBU", "OBUs")
            )
        }
        ValidationCompletion::Unsupported => {
            "The engine returned an unsupported completion state.".to_owned()
        }
    };
    let end = if report.finalized {
        "End checks ran."
    } else {
        "End checks did not run."
    };
    let mut text = format!(
        "{status} {}, {}, {}. {} checked. {end} {}",
        plural(report.errors, "error", "errors"),
        plural(report.warnings, "warning", "warnings"),
        plural(
            report.info,
            "informational finding",
            "informational findings"
        ),
        plural(report.checked_obus, "OBU", "OBUs"),
        report.scope
    );
    if let Some(check) = &report.buffer {
        let _ = write!(text, " {}", check.description());
    }
    if report.strict && report.warnings > 0 {
        text.push_str(" Strict policy treats warnings as a failure.");
    }
    text.push_str(&crate::present::jobs::omitted_findings(report));
    if evidence.findings_loading {
        text.push_str(" Reading more rows…");
    }
    if let Some(error) = &evidence.findings_error {
        let _ = write!(
            text,
            " The engine could not supply all retained findings. {error}"
        );
    }
    text
}

fn severity(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "Error",
        Severity::Warning => "Warning",
        Severity::Info => "Info",
    }
}

fn finding_detail(
    finding: &Finding,
    evidence: &Evidence,
    hidden: Option<&str>,
) -> (String, String) {
    let spec = evidence
        .validation
        .as_ref()
        .map_or("AV2", |(_, report)| report.spec_revision.as_str());
    let reference = finding.spec_section.as_ref().map_or_else(
        || spec.to_owned(),
        |section| format!("{spec} § {}", section.trim_start_matches('§').trim()),
    );
    let detail = format!(
        "{} · {}\n{}\n{reference}",
        severity(finding.severity),
        finding.rule_id,
        finding.message
    );
    let mut location = match (finding.file_offset, finding.bit_offset) {
        (Some(byte), Some(bit)) => format!("File byte {byte}, bit {bit}."),
        (Some(byte), None) => format!("File byte {byte}. Field-level evidence is unavailable."),
        (None, _) => "The validator supplied no location.".to_owned(),
    };
    if let Some(stream) = finding.stream_offset {
        if let Some(bit) = finding.bit_offset {
            let _ = write!(location, " Stream byte {stream}, bit {bit}.");
        } else {
            let _ = write!(location, " Stream byte {stream}.");
        }
    }
    let location = if let Some((name, span)) = evidence.matched_field() {
        if finding.file_offset == Some(span.start.file_bit / 8)
            && finding.bit_offset.map(u64::from) == Some(span.start.file_bit % 8)
        {
            format!("{name}. {}", span_text(span))
        } else {
            format!("{location}\n{name}. {}", span_text(span))
        }
    } else if finding.file_offset.is_some() && finding.bit_offset.is_some() {
        let status = if evidence.syntax_loading {
            "Reading field evidence…"
        } else {
            "Field-level evidence is unavailable."
        };
        format!("{location} {status}")
    } else {
        location
    };
    (detail, append_note(&location, hidden))
}

fn span_text(span: SyntaxSpan) -> String {
    format!(
        "File byte {}, bit {}. Stream byte {}, bit {}. Length {} {}.",
        span.start.file_bit / 8,
        span.start.file_bit % 8,
        span.start.stream_bit / 8,
        span.start.stream_bit % 8,
        span.bit_len,
        if span.bit_len == 1 { "bit" } else { "bits" }
    )
}

fn syntax_row(event: &SyntaxEvent) -> (String, String) {
    match event {
        SyntaxEvent::Structure { name, spec_section } => (
            name.clone(),
            spec_section
                .as_ref()
                .map_or_else(String::new, |spec| format!("AV2 § {spec}")),
        ),
        SyntaxEvent::LoopItem { name, index } => {
            (format!("{name}[{index}]"), "Loop item".to_owned())
        }
        SyntaxEvent::Condition { condition, taken } => (
            condition.clone(),
            if *taken {
                "Branch taken"
            } else {
                "Branch not taken"
            }
            .to_owned(),
        ),
        SyntaxEvent::Signaled {
            name,
            descriptor,
            value,
            ..
        } => (
            name.clone(),
            format!("{} · {descriptor}", value_text(*value)),
        ),
        SyntaxEvent::Absent {
            name,
            condition,
            inferred,
        } => (
            name.clone(),
            inferred.map_or_else(
                || format!("Absent. {condition}"),
                |value| format!("Inferred {}. {condition}", value_text(value)),
            ),
        ),
        _ => ("Syntax unavailable".to_owned(), String::new()),
    }
}

pub(super) fn value_text(value: SyntaxValue) -> String {
    match value {
        SyntaxValue::Bool(value) => format!("{} ({value})", u8::from(value)),
        SyntaxValue::Unsigned(value) => value.to_string(),
        SyntaxValue::Signed(value) => value.to_string(),
        SyntaxValue::Bytes(len) => format!("{len} opaque bytes"),
        SyntaxValue::Unavailable => "Value unavailable".to_owned(),
    }
}
