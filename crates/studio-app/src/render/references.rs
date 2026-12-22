// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Frame-level reference evidence as a bounded text table.

use std::fmt::Write as _;

use studio_domain::references::{
    ReferenceEvidence, ReferenceFrame, ReferenceOrigin, ReferenceSlotState,
};

use super::model;
use crate::analysis::{Document, references::follow_offset};
use crate::present::number;
use crate::ui::{ReferenceLinkRow, ReferenceSlotRow, References};

pub(super) fn render_document(view: &References<'_>, document: Option<&Document>) {
    let Some(document) =
        document.filter(|doc| doc.evidence.tab == crate::analysis::references::TAB)
    else {
        view.set_can_inspect(false);
        extraction(view, None);
        render(view, None, "", false, "");
        view.set_title("".into());
        view.set_summary("".into());
        return;
    };
    let ready = document.coded_offset().is_some()
        && !document.selection_pending()
        && !document.timeline().selection_pending();
    extraction(view, document.extraction_offset().map(|_| document));
    let references = &document.references;
    let busy = references.busy();
    let evidence = document.reference_evidence().filter(|_| ready);
    view.set_can_inspect(ready && !busy && evidence.is_none() && references.notice().is_some());
    let status = references.notice().unwrap_or_else(|| {
        if references.extracting() {
            "Checking the independent start…"
        } else if busy {
            "Reading reference state…"
        } else if !ready {
            "Select a coded-frame OBU to inspect its references."
        } else {
            ""
        }
    });
    let output = evidence.map_or_else(String::new, |evidence| {
        output_text(document, evidence.frame.coded_offset)
    });
    render(view, evidence, status, busy, &output);
    let (title, summary) = headline(
        document,
        evidence,
        busy || document.timeline().resolving(),
        ready,
    );
    view.set_title(title.into());
    view.set_summary(summary.into());
    if let Some(evidence) = evidence {
        view.set_links(model(links(document, evidence)));
    }
}

/// `Picture 12` for the coded frame at `offset`, when the loaded timeline
/// knows its output.
fn picture_name(document: &Document, offset: u64) -> Option<String> {
    let output = super::picture::entry(document, offset)?.output_ordinal?;
    Some(format!("Picture {}", number(output)))
}

/// The answer in plain words: what this frame needs, and what it leaves for
/// later frames.
fn headline(
    document: &Document,
    evidence: Option<&ReferenceEvidence>,
    busy: bool,
    ready: bool,
) -> (String, String) {
    let Some(evidence) = evidence else {
        let title = if busy && !document.references.extracting() {
            "Reading references…"
        } else if ready {
            "The references are not read"
        } else {
            "No picture selected"
        };
        return (title.to_owned(), String::new());
    };
    let mut sources: Vec<_> = (0..evidence.dependencies.len())
        .map(|index| follow_offset(evidence, index).ok_or(index))
        .collect();
    sources.sort_unstable();
    sources.dedup();
    let title = match sources.len() {
        0 => "Uses no other picture".to_owned(),
        1 => "Predicts from 1 picture".to_owned(),
        count => format!("Predicts from {count} pictures"),
    };
    let kept = match evidence.refresh_mask.count_ones() {
        0 => "Later pictures cannot use it.",
        _ => "It is kept so that later pictures can use it.",
    };
    let summary = if sources.is_empty() {
        kept.to_owned()
    } else {
        format!("{kept} Single blocks can use fewer references.")
    };
    (title, summary)
}

pub(super) fn output_text(document: &Document, coded_offset: u64) -> String {
    let Some(selection) = document
        .coded_timeline()
        .filter(|frame| frame.coded_offset == coded_offset)
    else {
        return "Indexed output identity is unavailable.".to_owned();
    };
    match (selection.output_ordinal, selection.showing_offset) {
        (Some(output), Some(offset)) => format!(
            "Coded frame {}. Output {} was requested by the OBU at byte {offset}.",
            number(selection.coded_ordinal),
            number(output)
        ),
        (Some(output), None) => format!(
            "Coded frame {}. Output {}.",
            number(selection.coded_ordinal),
            number(output)
        ),
        _ if document
            .timeline()
            .has_verified_index(document.layer_decode_selection()) =>
        {
            format!(
                "Coded frame {}. The complete timeline records no output.",
                number(selection.coded_ordinal)
            )
        }
        _ => format!(
            "Coded frame {}. Output information is incomplete.",
            number(selection.coded_ordinal)
        ),
    }
}

fn render(
    view: &References<'_>,
    evidence: Option<&ReferenceEvidence>,
    status: &str,
    busy: bool,
    output: &str,
) {
    view.set_status(status.into());
    view.set_busy(busy);
    view.set_output(output.into());
    let Some(evidence) = evidence else {
        view.set_frame("".into());
        view.set_context("".into());
        view.set_links(model(Vec::new()));
        view.set_slots(model(Vec::new()));
        return;
    };
    view.set_frame(format!("Coded frame at byte {}", evidence.frame.coded_offset).into());
    view.set_context(context(evidence).into());
    view.set_slots(model(
        evidence
            .slots
            .iter()
            .map(|slot| ReferenceSlotRow {
                slot: slot.slot.to_string().into(),
                before: slot_text(slot.before).into(),
                after: slot_text(slot.after).into(),
                changed: slot.before != slot.after,
            })
            .collect(),
    ));
}

fn links(document: &Document, evidence: &ReferenceEvidence) -> Vec<ReferenceLinkRow> {
    evidence
        .dependencies
        .iter()
        .enumerate()
        .map(|(index, link)| {
            let kind = match link.origin {
                ReferenceOrigin::Signaled => "Signaled",
                ReferenceOrigin::Derived => "Derived",
                ReferenceOrigin::Bridge => "Bridge source",
            };
            let role = link.index.map_or_else(
                || format!("{kind} · slot {}", link.slot),
                |index| format!("{kind} reference {index} · slot {}", link.slot),
            );
            let source = follow_offset(evidence, index);
            let slot = evidence.slots.iter().find(|slot| slot.slot == link.slot);
            let (label, detail) = match (source, slot.map(|slot| slot.before)) {
                (Some(offset), Some(ReferenceSlotState::Retained { frame, .. })) => {
                    let scale = if link.scaled { ", scaled" } else { "" };
                    let place = format!("Coded frame at byte {offset}");
                    let size = format!("{} × {} luma samples{scale}", frame.width, frame.height);
                    picture_name(document, offset).map_or_else(
                        || (place.clone(), format!("{size}\n{role}")),
                        |name| (name, format!("{size}\n{place} · {role}")),
                    )
                }
                (_, slot) => {
                    let state =
                        slot.map_or_else(|| "Source slot unavailable".to_owned(), slot_text);
                    (role.clone(), format!("{state}. Scale unavailable."))
                }
            };
            ReferenceLinkRow {
                label: label.into(),
                detail: detail.into(),
                available: source.is_some(),
            }
        })
        .collect()
}

fn context(evidence: &ReferenceEvidence) -> String {
    let mut text = format!(
        "{}. OBU type {}. Refreshed slots {}.",
        frame_context(evidence.frame),
        evidence.frame_obu_type,
        slot_list(evidence.refresh_mask),
    );
    if evidence.resets_sequence {
        text.push_str(" The frame starts a coded video sequence.");
    }
    if let Some(mask) = evidence.allowed_input_slots {
        let _ = write!(text, " Allowed input slots {}.", slot_list(mask));
    }
    if !evidence.required_long_term_ids.is_empty() {
        let ids = labels(evidence.required_long_term_ids.iter());
        let _ = write!(text, " Required long-term IDs {ids}.");
    }
    text
}

fn slot_list(mask: u32) -> String {
    if mask == 0 {
        return "none".to_owned();
    }
    labels((0..u32::BITS).filter(|index| mask & (1 << index) != 0))
}

fn labels(values: impl IntoIterator<Item = impl ToString>) -> String {
    values
        .into_iter()
        .map(|value| value.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn frame_context(frame: ReferenceFrame) -> String {
    format!(
        "Sequence header at byte {}. Layers x{}, m{}, t{}. {} × {} luma samples",
        frame.sequence_offset,
        frame.layers.extended,
        frame.layers.embedded,
        frame.layers.temporal,
        frame.width,
        frame.height,
    )
}

fn slot_text(state: ReferenceSlotState) -> String {
    match state {
        ReferenceSlotState::Absent => "Slot absent".to_owned(),
        ReferenceSlotState::Empty => "Empty".to_owned(),
        ReferenceSlotState::Invalid => "Invalid".to_owned(),
        ReferenceSlotState::Unavailable => "Retained frame identity unavailable".to_owned(),
        ReferenceSlotState::Retained {
            frame,
            long_term_id,
            restricted_order_hint,
        } => {
            let mut text = format!(
                "Coded frame at byte {}. {}",
                frame.coded_offset,
                frame_context(frame)
            );
            if let Some(id) = long_term_id {
                let _ = write!(text, ". Long-term ID {id}");
            }
            if restricted_order_hint {
                text.push_str(". Restricted order hint");
            }
            text
        }
    }
}

fn extraction(view: &References<'_>, document: Option<&Document>) {
    view.set_can_preview(document.is_some());
    let Some((plan, index)) = document.and_then(Document::extraction) else {
        view.set_range("".into());
        view.set_unit("".into());
        view.set_policy("".into());
        view.set_detail("".into());
        view.set_previous(false);
        view.set_next(false);
        return;
    };
    let last = plan.units.len() - 1;
    let target = plan.first + last as u64;
    let unit = &plan.units[index];
    view.set_range(
        format!(
            "Picture #{} · Keep unit indices {}–{target}",
            u128::from(target) + 1,
            plan.first
        )
        .into(),
    );
    view.set_previous(index > 0);
    view.set_next(index < last);
    let role = if index == last {
        "Requested output"
    } else if index == 0 {
        "Independent start"
    } else {
        "Retained context"
    };
    let ordinal = plan.first + index as u64;
    let picture = number(ordinal);
    view.set_unit(format!("{role} · Unit index {ordinal}").into());
    let mut detail = format!(
        "Payload bytes {}–{} inclusive. Coded frame {picture} and output {picture} share the OBU at byte {}.",
        unit.payload.start,
        unit.payload.end - 1,
        unit.coded
    );
    if let (Some(pts), Some((n, d))) = (unit.pts, plan.ivf_tick) {
        let _ = write!(detail, " IVF timestamp {pts} at {n}/{d} s per tick.");
    } else {
        detail.push_str(" Annex B has no container timestamp.");
    }
    if unit.candidates.is_empty() {
        detail.push_str(" No reference candidates.");
    } else {
        let _ = write!(
            detail,
            " Reference candidates at coded bytes {}. Blocks can use fewer inputs.",
            labels(&unit.candidates)
        );
    }
    view.set_detail(detail.into());
    let mut policy = format!(
        "Source output {} becomes output {} in the range. Keep all units for decoder state and metadata. Unit index {} supplies the sequence header at byte {}.",
        number(target),
        plan.units.len(),
        plan.first,
        plan.sequence
    );
    if let Some(ci) = plan.interpretation {
        let _ = write!(policy, " Content interpretation starts at byte {ci}.");
    }
    if let Some(timing) = plan.timing {
        let (n, d) = timing.tick;
        let _ = write!(policy, " Display tick {n}/{d} s.");
        if let Some(interval) = timing.ticks_per_picture {
            let label = if interval == 1 { "tick" } else { "ticks" };
            let _ = write!(policy, " {interval} {label} per picture.");
        }
    } else {
        policy.push_str(" No display timing declaration.");
    }
    let _ = write!(
        policy,
        " Layer 0 · Default operating point · No film grain. Source SHA-256 {:.12}… · Splot {:.12}…",
        plan.source.sha256, plan.codec_revision
    );
    view.set_policy(policy.into());
}
