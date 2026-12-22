// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Per-document layer inspection and decoder request state.

use std::sync::Arc;

use studio_domain::analysis::{Element, MAX_PAGE_ELEMENTS, ScanOutcome};
use studio_domain::layers::{
    LayerDecodeSelection, LayerDecodeStatus, LayerEvidence, LayerFact, LayerRow, LayerScope,
};

use super::{Analysis, Asked, Command, Document, Effect, Event, Input};

mod details;
pub(crate) use details::{Detail, detail_rows, selection_name};

pub(super) const TAB: i32 = 3;

/// Controls in the layer inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerInput {
    /// Select a record.
    Select(i32),
    /// Move the selection by a number of records.
    Move(i32),
    /// Show the source OBU of a record.
    Origin(i32),
    /// Open validation findings for metadata in this document.
    MetadataFindings,
    /// Display a verified layout from the records.
    Canvas(i32),
    /// Request the operating point of a declaration.
    Decode(i32),
    /// Request the default operating point.
    DecodeDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Anchor {
    element: u64,
    offset: u64,
    selection: LayerDecodeSelection,
    scanning: bool,
}

impl Anchor {
    fn same_target(self, other: Self) -> bool {
        self.element == other.element
            && self.offset == other.offset
            && self.selection == other.selection
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Request {
    Inspect(Anchor),
    Page { inspection: u64, first: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inspection {
    id: u64,
    pub evidence: Box<LayerEvidence>,
    pub total: u64,
    /// The facts that were read, until all are here.
    facts: Vec<LayerRow>,
    /// The records of all facts.
    pub rows: Arc<[Detail]>,
    pub has_hdr: bool,
    /// The picture layers in the stream.
    pub present: usize,
}

impl Inspection {
    fn finish(&mut self) {
        let mut facts = std::mem::take(&mut self.facts);
        self.has_hdr = facts
            .iter()
            .any(|row| matches!(row.fact, LayerFact::Hdr { .. }));
        self.present = facts
            .iter()
            .filter(|row| {
                row.scope != LayerScope::Global && matches!(row.fact, LayerFact::Presence { .. })
            })
            .count();
        // Put the effective state first.
        facts.sort_by_key(|row| {
            !matches!(
                row.fact,
                LayerFact::ContentInterpretation { .. } | LayerFact::Hdr { .. }
            )
        });
        self.rows = facts.into_iter().flat_map(details::detail_rows).collect();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LayerInspector {
    pub shown: bool,
    pub selection: LayerDecodeSelection,
    pub decode: Option<LayerDecodeStatus>,
    pub current: Option<Inspection>,
    /// The selected record. It can be past the end while Studio reads.
    pub record: usize,
    /// The label and the origin of the selected record, for the next read.
    resume: Option<(String, Option<u64>)>,
    pub error: Option<String>,
    key: Option<Anchor>,
    pending: Option<(u64, Request)>,
    cancelling: bool,
    destination: Option<(u64, crate::preview::HistoryView, Option<bool>)>,
}

impl LayerInspector {
    pub(crate) const fn loading(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn fail(&mut self, request_id: u64, request: Request, message: String) {
        if self
            .pending
            .is_some_and(|(pending, _)| pending == request_id)
        {
            self.pending = None;
            self.cancelling = false;
            if self.accepts(request) {
                self.error = Some(message);
            }
        }
    }

    /// Selects the record that was selected before the read. Another request
    /// can add, remove and move records.
    fn resume_record(&mut self) {
        let Some(page) = &self.current else {
            return;
        };
        let was = self.record;
        let same = self.resume.take().and_then(|(label, origin)| {
            (0..page.rows.len())
                .filter(|&at| page.rows[at].label == label && page.rows[at].origin == origin)
                .min_by_key(|at| at.abs_diff(was))
        });
        self.record = same.unwrap_or(was.min(page.rows.len().saturating_sub(1)));
    }

    fn accepts(&self, request: Request) -> bool {
        match request {
            Request::Inspect(key) => self.key == Some(key),
            Request::Page { inspection, .. } => self
                .current
                .as_ref()
                .is_some_and(|current| current.id == inspection),
        }
    }

    pub(super) fn select(&mut self, selection: LayerDecodeSelection) -> bool {
        if selection == self.selection {
            return false;
        }
        self.destination = None;
        self.selection = selection;
        self.decode = None;
        true
    }
}

fn anchor(document: &Document) -> Option<Anchor> {
    if !document.layers.shown {
        return None;
    }
    let summary = document.summary()?;
    let selected = document.selected()?;
    let Element::Obu { obu } = &selected.row.element else {
        return None;
    };
    Some(Anchor {
        element: selected.row.index,
        offset: obu.header.offset,
        selection: document.layers.selection,
        scanning: matches!(summary.outcome, ScanOutcome::Scanning),
    })
}

impl Analysis {
    /// Accepts playback feedback for the current source read and requested operating point.
    pub fn update_layer_decode_status(
        &mut self,
        document: u64,
        selection: LayerDecodeSelection,
        status: LayerDecodeStatus,
    ) {
        if let Some(at) = self.index_of(document) {
            let state = &mut self.documents[at].layers;
            if state.selection == selection && state.decode.as_ref() != Some(&status) {
                state.decode = Some(status);
                self.dirty = true;
            }
        }
    }

    pub(super) fn layer_input(&mut self, at: usize, input: LayerInput, out: &mut Vec<Effect>) {
        let state = &mut self.documents[at].layers;
        match input {
            LayerInput::Canvas(index)
                if state.shown && !state.loading() && state.error.is_none() =>
            {
                if let Some(page) = &state.current
                    && let Some(row) = find_row(state, index)
                    && let (Some(id), Some(layout)) = (row.canvas, row.origin)
                    && page.evidence.selection == state.selection
                    && let (Ok(layout), Ok(offset)) =
                        (u32::try_from(layout), u32::try_from(page.evidence.offset))
                {
                    let key = studio_domain::preview::CanvasKey { id, layout, offset };
                    self.choose_inspect_detail(super::workbench::InspectDetail::Summary, out);
                    self.visit_canvas(crate::preview::HistoryView::canvas(key));
                }
            }
            LayerInput::Origin(index) if state.shown => {
                let origin = find_row(state, index).and_then(|row| row.origin);
                if let Some(origin) = origin {
                    state.shown = false;
                    self.cancel_timeline_location(at);
                    self.evidence_input(at, Input::EvidenceView(1), out);
                    self.go_to(at, &origin.to_string(), out);
                }
            }
            LayerInput::MetadataFindings
                if state.shown
                    && !state.loading()
                    && state.error.is_none()
                    && state.current.as_ref().is_some_and(|p| p.has_hdr) =>
            {
                self.cancel_timeline_location(at);
                self.apply_evidence_tab(at, 2, true, out);
                let evidence = &mut self.documents[at].evidence;
                evidence.finding_query.clear();
                evidence.rule_query = "metadata/".into();
                evidence.severity = 0;
                evidence.layer = 0;
                evidence.first = 0;
                if evidence.validation.is_none() && evidence.running.is_none() {
                    self.evidence_input(at, Input::Validate, out);
                }
            }
            LayerInput::Decode(index) if state.shown => {
                if let Some(selection) = find_row(state, index).and_then(|row| row.request)
                    && state.select(selection)
                {
                    self.invalidate_timeline_policy(at, out);
                }
            }
            LayerInput::DecodeDefault
                if state.shown && state.select(LayerDecodeSelection::Default) =>
            {
                self.invalidate_timeline_policy(at, out);
            }
            LayerInput::Select(index) => {
                if find_row(state, index).is_some() {
                    state.record = usize::try_from(index).unwrap_or(0);
                }
            }
            LayerInput::Move(step) => {
                let last = state
                    .current
                    .as_ref()
                    .map_or(0, |page| page.rows.len().saturating_sub(1));
                state.record = state
                    .record
                    .min(last)
                    .saturating_add_signed(isize::try_from(step).unwrap_or(0))
                    .min(last);
            }
            _ => {}
        }
    }

    pub(crate) fn restore_canvas(
        &mut self,
        selection: LayerDecodeSelection,
        key: studio_domain::preview::CanvasKey,
        view: crate::preview::HistoryView,
        input: Option<bool>,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        let at = self.shown;
        if self.documents[at].layers.select(selection) {
            self.invalidate_timeline_policy(at, &mut out);
        }
        self.choose_inspect_detail(super::workbench::InspectDetail::Summary, &mut out);
        out.extend(self.go_to_place(u64::from(key.offset), None));
        let doc = &mut self.documents[at];
        doc.layers.destination = doc.locating.map(|id| (id, view, input));
        out
    }

    // Commit the canvas and its source to history only after the selected
    // OBU has arrived. Back must restore the canvas at that exact byte.
    pub(super) fn finish_canvas_link(&mut self, at: usize, id: u64) {
        let doc = &mut self.documents[at];
        let Some((request, view, input)) = doc.layers.destination else {
            return;
        };
        if request != id {
            return;
        }
        doc.layers.destination = None;
        if self.shown != at {
            return;
        }
        self.visit_canvas(view);
        if let Some(next) = input.and_then(|mask| view.contributor(mask)) {
            self.visit_canvas(next);
        }
    }

    pub(crate) fn visit_canvas(&mut self, view: crate::preview::HistoryView) {
        let Some(doc) = self.documents.get_mut(self.shown) else {
            return;
        };
        let document = doc.id;
        let selection = doc.layers.selection;
        let filter = doc.filter;
        if let Some(place) = doc.history.get_mut(doc.at) {
            place.reference = Some(super::references::History {
                view: place.view,
                selection,
                filter,
            });
        }
        doc.remember_selection();
        if let Some(place) = doc.history.get_mut(doc.at) {
            place.reference = Some(super::references::History {
                view: Some(view),
                selection,
                filter,
            });
            place.view = Some(view);
        }
        self.set_document_playback_open(document, true);
        self.reference_view = Some((document, view));
        self.dirty = true;
    }

    pub(super) fn ensure_layers(&mut self, out: &mut Vec<Effect>) {
        let at = self.shown;
        let Some(doc) = self.documents.get_mut(at) else {
            return;
        };
        let wanted = anchor(doc);
        let document = doc.id;
        let state = &mut doc.layers;
        let refresh = match (wanted, state.key) {
            (Some(wanted), Some(key)) => {
                !wanted.same_target(key)
                    || (state.error.is_some() && key.scanning && !wanted.scanning)
            }
            (None, None) => false,
            _ => true,
        };
        if refresh {
            if wanted.map(|wanted| wanted.element) != state.key.map(|key| key.element) {
                state.record = 0;
                state.resume = None;
            } else if let Some(row) = i32::try_from(state.record)
                .ok()
                .and_then(|at| find_row(state, at))
            {
                state.resume = Some((row.label.clone(), row.origin));
            }
            state.key = None;
            state.current = None;
            state.error = None;
        }
        if let Some((inspection, Request::Inspect(_))) = state.pending
            && state.key.is_none()
            && !state.cancelling
        {
            state.cancelling = true;
            self.send(document, Asked::CancelLayers, out, |document| {
                Command::AnalysisCancelLayers {
                    document,
                    inspection,
                }
            });
            return;
        }
        let Some(wanted) = wanted.filter(|_| !state.loading() && state.key.is_none()) else {
            return;
        };
        let selection = wanted.selection;
        let element = wanted.element;
        state.key = Some(wanted);
        let asked = Request::Inspect(wanted);
        let request = self.send(document, Asked::Layers(asked), out, |document| {
            Command::AnalysisLayers {
                document,
                element,
                selection,
            }
        });
        self.documents[at].layers.pending = Some((request, asked));
    }

    pub(super) fn layer_event(
        &mut self,
        at: usize,
        request_id: u64,
        asked: Request,
        event: Event,
        out: &mut Vec<Effect>,
    ) {
        let doc = &mut self.documents[at];
        let selected = anchor(doc);
        let state = &mut doc.layers;
        if state.pending != Some((request_id, asked)) {
            return;
        }
        state.pending = None;
        state.cancelling = false;
        if !selected
            .zip(state.key)
            .is_some_and(|(selected, key)| selected.same_target(key))
            || !state.accepts(asked)
        {
            return;
        }
        match (asked, event) {
            (
                Request::Inspect(key),
                Event::AnalysisLayersReady {
                    evidence, total, ..
                },
            ) if evidence.element == key.element
                && evidence.offset == key.offset
                && evidence.selection == key.selection =>
            {
                state.current = Some(Inspection {
                    id: request_id,
                    evidence,
                    total,
                    facts: Vec::new(),
                    rows: Arc::default(),
                    has_hdr: false,
                    present: 0,
                });
                if total != 0 {
                    self.request_layer_page(at, 0, out);
                }
            }
            (
                Request::Page { inspection, first },
                Event::AnalysisLayerPage {
                    inspection: answered_inspection,
                    first: answered_first,
                    total,
                    rows,
                    ..
                },
            ) if inspection == answered_inspection && first == answered_first => {
                if let Some(page) = &mut state.current
                    && total == page.total
                    && first == page.facts.len() as u64
                    && valid_page(first, total, &rows)
                {
                    page.facts.extend(rows);
                    let next = page.facts.len() as u64;
                    if next < total {
                        self.request_layer_page(at, next, out);
                    } else {
                        page.finish();
                        state.resume_record();
                    }
                } else {
                    state.error =
                        Some("The engine returned an incorrect page of layer records.".into());
                }
            }
            _ => state.error = Some("The engine returned mismatched layer evidence.".into()),
        }
    }

    fn request_layer_page(&mut self, at: usize, first: u64, out: &mut Vec<Effect>) {
        let doc = &self.documents[at];
        let Some(inspection) = doc.layers.current.as_ref().map(|page| page.id) else {
            return;
        };
        let asked = Request::Page { inspection, first };
        let request = self.send(doc.id, Asked::Layers(asked), out, |document| {
            Command::AnalysisLayerPage {
                document,
                inspection,
                first,
                count: MAX_PAGE_ELEMENTS,
            }
        });
        let state = &mut self.documents[at].layers;
        state.pending = Some((request, asked));
        state.error = None;
    }
}

fn find_row(state: &LayerInspector, index: i32) -> Option<&Detail> {
    let index = usize::try_from(index).ok()?;
    state.current.as_ref()?.rows.get(index)
}

fn valid_page(first: u64, total: u64, rows: &[LayerRow]) -> bool {
    let len = rows.len() as u64;
    len > 0
        && len
            <= total
                .saturating_sub(first)
                .min(u64::from(MAX_PAGE_ELEMENTS))
}
