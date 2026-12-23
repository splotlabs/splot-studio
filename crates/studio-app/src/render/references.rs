// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The pictures that the selected one is built from, and what the decoder
//! keeps for later ones.

use std::fmt::Write as _;

use studio_domain::references::{
    ReferenceEvidence, ReferenceFrame, ReferenceOrigin, ReferenceSlotState,
};

use super::model;
use crate::analysis::{Document, references::retained_frame};
use crate::present::number;
use studio_ui::{ReferenceLinkRow, ReferenceNode, ReferenceSlotRow, References};

/// More pictures than this have no room side by side.
const MAP_PICTURES: usize = 8;

pub(super) fn render_document(view: &References<'_>, document: Option<&Document>) {
    let shown = document.filter(|doc| doc.evidence.tab == crate::analysis::references::TAB);
    if shown.is_none() {
        view.set_can_inspect(false);
        extraction(view, None);
        view.set_status("".into());
        view.set_busy(false);
        if document.is_some_and(|doc| view.get_document() == doc.id().to_string().as_str()) {
            // The next look at the panel starts with these facts.
            return;
        }
    }
    let Some(document) = shown else {
        show(view, &[], None);
        view.set_document("".into());
        view.set_title("".into());
        view.set_summary("".into());
        return;
    };
    let ready = document.coded_offset().is_some()
        && !document.selection_pending()
        && !document.timeline().selection_pending();
    let references = &document.references;
    let busy = references.busy();
    let evidence = document.reference_evidence().filter(|_| ready);
    let id = document.id().to_string();
    let coming = busy
        || document.selection_pending()
        || document.timeline().selection_pending()
        || document.timeline().resolving();
    if evidence.is_none() && coming && view.get_document() == id.as_str() {
        // The facts of the previous picture stay until the next ones arrive,
        // so a step does not blank the panel. The top bar says when it is late.
        return;
    }
    view.set_document(
        if evidence.is_some() {
            id
        } else {
            String::new()
        }
        .into(),
    );
    extraction(view, document.extraction_offset().map(|_| document));
    view.set_can_inspect(ready && !busy && evidence.is_none() && references.notice().is_some());
    let status = references.notice().unwrap_or(if references.extracting() {
        "Checking the independent start…"
    } else if ready || busy {
        ""
    } else {
        "Select a coded-frame OBU to inspect its references."
    });
    view.set_status(status.into());
    view.set_busy(references.extracting());
    let sources = evidence.map_or_default(|evidence| sources(document, evidence));
    let (title, summary) = headline(evidence, sources.len(), coming, ready);
    view.set_title(title.into());
    view.set_summary(summary.into());
    show(
        view,
        &sources,
        evidence.map(|evidence| (document, evidence)),
    );
}

fn show(
    view: &References<'_>,
    sources: &[Source],
    evidence: Option<(&Document, &ReferenceEvidence)>,
) {
    let current = evidence
        .and_then(|(document, evidence)| Shown::of(document, evidence.frame.coded_offset).output());
    view.set_links(model(
        sources.iter().map(|source| source.row(current)).collect(),
    ));
    let nodes = nodes(sources, current);
    let selected = nodes.iter().position(|node| node.index < 0);
    view.set_current_node(selected.and_then(|at| i32::try_from(at).ok()).unwrap_or(-1));
    view.set_nodes(model(nodes));
    let Some((document, evidence)) = evidence else {
        view.set_frame("".into());
        view.set_context("".into());
        view.set_output("".into());
        view.set_technical("".into());
        view.set_slots(model(Vec::new()));
        return;
    };
    view.set_frame(format!("Coded frame at byte {}", evidence.frame.coded_offset).into());
    view.set_context(context(evidence).into());
    view.set_output(output_text(document, evidence.frame.coded_offset).into());
    view.set_technical(technical(evidence).into());
    view.set_slots(model(
        evidence
            .slots
            .iter()
            .map(|slot| ReferenceSlotRow {
                slot: slot.slot.to_string().into(),
                before: slot_name(document, slot.before).into(),
                after: slot_name(document, slot.after).into(),
                changed: slot.before != slot.after,
            })
            .collect(),
    ));
}

/// Where the user finds a coded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// The zero-based output.
    Output(u64),
    /// The stream never shows it. Other pictures use it.
    Never,
    /// The loaded part of the timeline does not have it.
    Unknown(u64),
}

impl Shown {
    fn of(document: &Document, offset: u64) -> Self {
        let selected = document
            .coded_timeline()
            .filter(|frame| frame.coded_offset == offset)
            .map(|frame| frame.output_ordinal);
        let output = selected
            .or_else(|| super::picture::entry(document, offset).map(|entry| entry.output_ordinal));
        let complete = document
            .timeline()
            .has_verified_index(document.layer_decode_selection());
        match output {
            Some(Some(output)) => Self::Output(output),
            Some(None) if complete => Self::Never,
            _ => Self::Unknown(offset),
        }
    }

    const fn output(self) -> Option<u64> {
        match self {
            Self::Output(output) => Some(output),
            Self::Never | Self::Unknown(_) => None,
        }
    }

    fn name(self) -> String {
        match self {
            Self::Output(output) => format!("Picture {}", number(output)),
            Self::Never => "Hidden picture".to_owned(),
            Self::Unknown(offset) => format!("Frame at byte {offset}"),
        }
    }
}

/// One picture that the selected one can be built from.
#[derive(Debug, PartialEq, Eq)]
struct Source {
    /// Its first place in the reference list. "Show" goes there.
    index: usize,
    /// `None` when the decoder has no picture in that place.
    shown: Option<Shown>,
    /// Its size when it is not the size of the selected picture.
    size: Option<(u32, u32)>,
}

impl Source {
    fn row(&self, current: Option<u64>) -> ReferenceLinkRow {
        let (label, mut detail) = match self.shown {
            Some(shown) => (shown.name(), place(shown, current)),
            None => (
                "Missing picture".to_owned(),
                "The decoder has no picture in this place.".to_owned(),
            ),
        };
        if let Some((width, height)) = self.size {
            let _ = write!(detail, " · {width} × {height}, scaled to fit");
        }
        ReferenceLinkRow {
            index: i32::try_from(self.index).unwrap_or(-1),
            label: label.into(),
            detail: detail.into(),
            available: self.shown.is_some(),
        }
    }
}

/// Where `shown` is on the way from the selected picture.
fn place(shown: Shown, current: Option<u64>) -> String {
    match (shown, current) {
        (Shown::Output(output), Some(current)) if output != current => {
            let pictures = match output.abs_diff(current) {
                1 => "1 picture".to_owned(),
                count => format!("{} pictures", crate::present::count(count)),
            };
            let side = if output < current { "earlier" } else { "later" };
            format!("{pictures} {side}")
        }
        (Shown::Output(_), _) => "A part of the video".to_owned(),
        (Shown::Never, _) => "Never on screen".to_owned(),
        (Shown::Unknown(_), _) => "Its picture number is not known yet".to_owned(),
    }
}

/// Each picture once, in the order of the reference list, which can name one
/// picture many times.
fn sources(document: &Document, evidence: &ReferenceEvidence) -> Vec<Source> {
    let mut seen = Vec::new();
    let mut sources = Vec::new();
    for (index, link) in evidence.dependencies.iter().enumerate() {
        let frame = retained_frame(evidence, link.slot);
        let key = frame.map_or(Err(link.slot), |frame| Ok(frame.coded_offset));
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let size = frame.map(|frame| (frame.width, frame.height));
        sources.push(Source {
            index,
            shown: frame.map(|frame| Shown::of(document, frame.coded_offset)),
            size: size.filter(|&size| size != (evidence.frame.width, evidence.frame.height)),
        });
    }
    // The same order as in the map.
    sources.sort_by_key(|source| match source.shown {
        Some(Shown::Never) => (0, 0),
        Some(Shown::Output(output)) => (1, output),
        Some(Shown::Unknown(offset)) => (2, offset),
        None => (3, 0),
    });
    sources
}

/// The sources and the selected picture side by side, in the order on screen.
/// Hidden pictures come first. Without a place for each one there is no map.
fn nodes(sources: &[Source], current: Option<u64>) -> Vec<ReferenceNode> {
    let Some(current) = current.filter(|_| !sources.is_empty() && sources.len() < MAP_PICTURES)
    else {
        return Vec::new();
    };
    let mut places = vec![(Some(current), -1)];
    for source in sources {
        let place = match source.shown {
            Some(Shown::Output(output)) if output != current => Some(output),
            Some(Shown::Never) => None,
            _ => return Vec::new(),
        };
        places.push((place, i32::try_from(source.index).unwrap_or(-1)));
    }
    places.sort_unstable();
    places
        .into_iter()
        .map(|(output, index)| ReferenceNode {
            label: output
                .map_or_else(String::new, |output| number(output).to_string())
                .into(),
            index,
        })
        .collect()
}

/// The answer in plain words: what this picture needs, and what it leaves for
/// later ones.
fn headline(
    evidence: Option<&ReferenceEvidence>,
    sources: usize,
    coming: bool,
    ready: bool,
) -> (String, String) {
    let Some(evidence) = evidence else {
        let title = if coming {
            "Reading references…"
        } else if ready {
            "The references are not read"
        } else {
            "No picture selected"
        };
        return (title.to_owned(), String::new());
    };
    let title = match sources {
        0 => "Uses no other picture".to_owned(),
        1 => "Built from 1 picture".to_owned(),
        count => format!("Built from up to {count} pictures"),
    };
    let kept = match evidence.refresh_mask {
        0 => "Later pictures cannot use this one.",
        _ => "Later pictures can use this one too.",
    };
    let summary = if sources == 0 {
        kept.to_owned()
    } else {
        format!("Blocks of this picture copy from them. {kept}")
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

/// The exact role of each entry in the reference list, and the full state of
/// each slot.
fn technical(evidence: &ReferenceEvidence) -> String {
    let mut lines = Vec::new();
    for link in &evidence.dependencies {
        let kind = match link.origin {
            ReferenceOrigin::Signaled => "Signaled",
            ReferenceOrigin::Derived => "Derived",
            ReferenceOrigin::Bridge => "Bridge source",
        };
        let role = link.index.map_or_else(
            || format!("{kind} · slot {}", link.slot),
            |index| format!("{kind} reference {index} · slot {}", link.slot),
        );
        lines.push(match retained_frame(evidence, link.slot) {
            Some(frame) => format!(
                "{role} · Coded frame at byte {} · {} × {} luma samples{}",
                frame.coded_offset,
                frame.width,
                frame.height,
                if link.scaled { ", scaled" } else { "" }
            ),
            None => format!("{role} · No picture. Scale unavailable."),
        });
    }
    for slot in &evidence.slots {
        let before = slot_text(slot.before);
        lines.push(if slot.before == slot.after {
            format!("Slot {} · {before}. No change.", slot.slot)
        } else {
            format!(
                "Slot {} · Before: {before}. After: {}.",
                slot.slot,
                slot_text(slot.after)
            )
        });
    }
    lines.join("\n")
}

fn slot_name(document: &Document, state: ReferenceSlotState) -> String {
    match state {
        ReferenceSlotState::Retained { frame, .. } => {
            Shown::of(document, frame.coded_offset).name()
        }
        ReferenceSlotState::Absent => "Not in this stream".to_owned(),
        ReferenceSlotState::Empty | ReferenceSlotState::Invalid => "Empty".to_owned(),
        ReferenceSlotState::Unavailable => "Unknown".to_owned(),
    }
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
