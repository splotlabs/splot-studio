// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! One requested page or region on the selected comparison row.

mod read;

use std::time::Instant;

use studio_domain::blocks::BlockRect;
use studio_domain::compare::headers::{
    FieldFact, HeaderEvidence, HeaderField, HeaderMatch, HeaderReport, HeaderRole,
};
use studio_domain::compare::regions::{CoefficientComparison, RegionKind, RegionReport};
use studio_domain::compare::{EvidenceIdentity, Reference, Side};
use studio_domain::preview::SamplePoint;

use self::read::{Failure, Reader};
use super::{Delivery, Outcome, Role, Route, Session, Workspace, ending_text};
use crate::analysis::{Origin, OutputTarget};
use crate::compare::pictures::sample_scale;
use crate::compare::semantic::{Action, Area, Selection};
use crate::compare::{SavedComparison, Status};

#[derive(Default)]
pub(super) struct Inspector {
    restored: Option<(EvidenceIdentity, Selection)>,
    identity: Option<EvidenceIdentity>,
    selection: Option<Selection>,
    reader: Option<Reader>,
    result: Option<Evidence>,
    notice: String,
    pub(super) returning: Option<Side>,
    since: u64,
}

pub(crate) struct Evidence {
    pub headers: HeaderReport,
    pub regions: Option<RegionReport>,
    pub cells: Option<CoefficientComparison>,
}

impl Evidence {
    pub fn fields(&self) -> &[HeaderField] {
        match &self.headers.result {
            HeaderMatch::Matched { fields, .. } => fields,
            _ => &[],
        }
    }

    pub fn total(&self) -> u32 {
        if let Some(map) = &self.regions {
            return u32::try_from(map.regions().len()).unwrap_or_default();
        }
        match &self.headers.result {
            HeaderMatch::Matched { total, .. } => *total,
            _ => 0,
        }
    }

    pub fn header(&self, side: Side) -> Option<&HeaderEvidence> {
        match side {
            Side::A => self.headers.a.as_ref(),
            Side::B => self.headers.b.as_ref(),
        }
    }

    pub fn byte(&self, side: Side, row: usize) -> Option<u64> {
        let header = self.header(side)?;
        if self.regions.is_none()
            && let Some(field) = self.fields().get(row)
        {
            let fact = match side {
                Side::A => &field.a,
                Side::B => &field.b,
            };
            if let Some(FieldFact::Signaled(_, _, Some(span))) = fact {
                return Some(span.start.file_bit / 8);
            }
        }
        Some(header.obu.header.offset)
    }
}

impl Session {
    /// The generation of the active semantic inspector, if any.
    #[must_use]
    pub fn semantic_worker(&self) -> Option<u64> {
        self.semantic_worker
            .as_ref()
            .filter(|_| self.semantic.result.is_none())
            .map(|(id, _)| *id)
    }

    pub(crate) fn semantic_available(&self) -> bool {
        matches!(self.compare.status(),Status::Ready(s) if matches!(s.setup.a,Reference::Stream(_)))
            && self.compare_position().is_some()
            && !self.compare_pictures.is_playing()
            && !self.shown_pair_changed()
    }

    pub(crate) fn semantic_notice(&self) -> &str {
        &self.semantic.notice
    }

    pub(crate) fn semantic_evidence(&self) -> Option<(Selection, &Evidence)> {
        let selection = self.semantic.selection?;
        let Status::Ready(pair) = self.compare.status() else {
            return None;
        };
        if self.compare_position() != Some(selection.position)
            || self.shown_pair_changed()
            || self.semantic.identity.as_ref() != pair.identity().as_ref()
        {
            return None;
        }
        Some((selection, self.semantic.result.as_ref()?))
    }

    pub(super) fn saved_semantic(&self, pair: Option<&SavedComparison>) -> Option<Selection> {
        let pair = pair?;
        let (identity, selection) = match &self.semantic.restored {
            Some((id, selection)) => (id, *selection),
            None => (self.semantic.identity.as_ref()?, self.semantic.selection?),
        };
        (pair.identity.as_ref() == Some(identity)
            && pair.position == Some(selection.position)
            && !self.shown_pair_changed())
        .then_some(selection)
    }

    pub(crate) const fn semantic_return(&self) -> Option<Side> {
        self.semantic.returning
    }

    fn clear_semantic(&mut self, notice: String) {
        // Closing the private process input cancels the queued and active operations.
        self.semantic_worker = None;
        self.semantic = Inspector {
            notice,
            ..Inspector::default()
        };
    }

    pub(super) fn restore_semantic(
        &mut self,
        selection: Option<Selection>,
        pair: Option<&SavedComparison>,
    ) {
        self.clear_semantic(String::new());
        if let Some(selection) = selection {
            self.semantic.restored = pair
                .and_then(|p| p.identity.clone())
                .map(|identity| (identity, selection));
            self.semantic.notice =
                "Studio must verify the saved comparison before it can show the evidence.".into();
        }
    }

    pub(super) fn sync_semantic(&mut self) -> bool {
        if self.semantic.restored.is_some()
            && self.state.workspace() == Workspace::Compare
            && let Status::Ready(pair) = self.compare.status()
            && let Some((identity, selection)) = self.semantic.restored.take()
        {
            if pair.identity().as_ref() == Some(&identity)
                && self.compare_position() == Some(selection.position)
                && self.semantic_available()
            {
                self.begin_semantic(selection);
            } else {
                self.clear_semantic(
                    "The saved evidence does not apply to this comparison. Inspect the pair again."
                        .into(),
                );
            }
            return true;
        }
        if let Some(selection) = self.semantic.selection
            && (!self.semantic_available()
                || self.compare_position() != Some(selection.position)
                || !matches!(self.compare.status(),Status::Ready(pair) if pair.identity()==self.semantic.identity)
                || (self.semantic_worker().is_some()
                    && self.state.workspace() != Workspace::Compare))
        {
            let returning = self.semantic.returning.filter(|_| {
                self.state.workspace() == Workspace::Analyze
                    && self.compare_position() == Some(selection.position)
                    && matches!(self.compare.status(), Status::Ready(pair) if pair.identity() == self.semantic.identity)
            });
            self.clear_semantic("The view changed. Inspect the selected output again.".into());
            self.semantic.returning = returning;
            return true;
        }
        false
    }

    fn begin_semantic(&mut self, selection: Selection) {
        self.clear_semantic(String::new());
        let Status::Ready(pair) = self.compare.status() else {
            return;
        };
        if !selection.valid()
            || !self.semantic_available()
            || self.compare_position() != Some(selection.position)
        {
            return;
        }
        self.semantic_generation += 1;
        let generation = self.semantic_generation;
        self.semantic.since = self.changed_files.start();
        let start = self
            .spawn_as(Role::Inspect, Route::Semantic(generation))
            .and_then(|mut worker| {
                let reader = Reader::start(&mut worker, pair, selection)?;
                Ok((worker, reader))
            });
        match start {
            Ok((worker, reader)) => {
                self.semantic.identity = pair.identity();
                self.semantic.selection = Some(selection);
                self.semantic.reader = Some(reader);
                self.semantic_worker = Some((generation, worker));
                self.semantic.notice =
                    "Studio checks both files and reads the selected evidence.".into();
            }
            Err(why) => self.clear_semantic(why),
        }
    }

    pub(super) fn deliver_semantic(&mut self, generation: u64, delivery: Delivery) -> Outcome {
        if self.semantic_worker.as_ref().map(|(id, _)| *id) != Some(generation) {
            return Outcome::nothing();
        }
        if self.semantic.result.is_some() {
            if matches!(delivery, Delivery::Ended(_)) {
                self.semantic_worker = None;
                self.semantic.reader = None;
            }
            return Outcome::nothing();
        }
        if self.sync_semantic() {
            return changed();
        }
        let (Some((_, worker)), Some(reader), Status::Ready(pair)) = (
            &mut self.semantic_worker,
            &mut self.semantic.reader,
            self.compare.status(),
        ) else {
            return Outcome::nothing();
        };
        let result = match delivery {
            Delivery::Event(event) => reader.accept(worker, pair, event),
            Delivery::Ended(end) => Err(Failure::Failed(ending_text(&end))),
            _ => return Outcome::nothing(),
        };
        match result {
            Ok(None) => return Outcome::nothing(),
            Ok(Some(evidence)) => {
                let row = reader.selection.row as usize;
                let count = evidence
                    .regions
                    .as_ref()
                    .map_or_else(|| evidence.fields().len(), |r| r.regions().len());
                if row >= count.max(1) || (count == 0 && evidence.total() != 0) {
                    self.clear_semantic(
                        "The saved selection is unavailable. Inspect the output again.".into(),
                    );
                } else {
                    if evidence.regions.is_some()
                        || evidence.fields().len() >= evidence.total() as usize
                    {
                        self.semantic_worker = None;
                        self.semantic.reader = None;
                    }
                    self.semantic.result = Some(evidence);
                    self.semantic.notice.clear();
                }
            }
            Err(Failure::Changed(side, observed)) => {
                for current in [Side::A, Side::B] {
                    if side.is_none_or(|value| value == current)
                        && let Ok(input) = pair.setup.describe(current)
                    {
                        let file = pair.facts(current).file.as_ref();
                        self.changed_files.observe(
                            input.path(),
                            observed.as_ref(),
                            file,
                            self.semantic.since,
                        );
                    }
                }
                self.clear_semantic("The source changed. Read the comparison again.".into());
            }
            Err(Failure::Failed(message)) => self.clear_semantic(message),
        }
        changed()
    }

    fn inspection_area(&self, kind: RegionKind, point_only: bool) -> Option<Area> {
        let Status::Ready(pair) = self.compare.status() else {
            return None;
        };
        let domain = pair.a.domain?;
        let point = self.compare_pictures.inspection_point();
        let (sx, sy) = sample_scale(domain, point.plane)?;
        let x = point.x.checked_mul(sx)?;
        let y = point.y.checked_mul(sy)?;
        let edge = if point_only { 1 } else { 64 };
        let rect = BlockRect {
            x,
            y,
            width: domain.width.checked_sub(x)?.min(edge),
            height: domain.height.checked_sub(y)?.min(edge),
        };
        Some(Area {
            rect,
            plane: point.plane,
            transforms: kind == RegionKind::Transforms,
            point_only,
        })
    }

    pub(super) fn semantic_input(&mut self, action: Action, now: Instant) -> Outcome {
        if action == Action::Stop && self.semantic_worker().is_some() {
            self.clear_semantic("Inspection stopped.".into());
            return changed();
        }
        if self.state.workspace() != Workspace::Compare
            || !self.semantic_available()
            || self.semantic_worker().is_some()
        {
            return Outcome::nothing();
        }
        let Some(position) = self.compare_position() else {
            return Outcome::nothing();
        };
        match action {
            Action::Stop => return Outcome::nothing(),
            Action::Header(role) => self.begin_semantic(Selection::new(position, role, None)),
            Action::Region(kind, point_only) => {
                let Some(area) = self
                    .inspection_area(kind, point_only)
                    .filter(|_| position.is_matched())
                else {
                    self.clear_semantic("Select a matched output with a known sample grid.".into());
                    return changed();
                };
                self.begin_semantic(Selection::new(position, HeaderRole::Coded, Some(area)));
            }
            Action::Step(forward) => self.step_semantic(forward),
            Action::Cells => {
                if let Some((mut selection, evidence)) = self.semantic_evidence()
                    && evidence
                        .regions
                        .as_ref()
                        .is_some_and(|map| map.coefficients(selection.row as usize).is_ok())
                {
                    selection.cells = true;
                    self.begin_semantic(selection);
                }
            }
            Action::Locate => {
                if let Some((selection, evidence)) = self.semantic_evidence()
                    && let Some(point) = self.region_point(selection, evidence)
                {
                    return self.select_mismatch_sample(selection.position, point, true);
                }
            }
            Action::Analyze(side, picture) => return self.open_semantic(side, picture, now),
        }
        changed()
    }

    fn step_semantic(&mut self, forward: bool) {
        let Some((mut selection, evidence)) = self.semantic_evidence() else {
            return;
        };
        let index = selection.first + selection.row;
        let Some(target) = index
            .checked_add_signed(if forward { 1 } else { -1 })
            .filter(|n| *n < evidence.total())
        else {
            return;
        };
        selection.cells = false;
        if evidence.regions.is_some()
            || target
                .checked_sub(selection.first)
                .is_some_and(|n| (n as usize) < evidence.fields().len())
        {
            selection.row = target - selection.first;
            self.semantic.selection = Some(selection);
            if let Some(data) = &mut self.semantic.result {
                data.cells = None;
            }
        } else {
            selection.first = target;
            selection.row = 0;
            if let (Some((_, worker)), Some(reader)) =
                (&mut self.semantic_worker, &mut self.semantic.reader)
            {
                if let Err(message) = reader.page(worker, selection) {
                    self.clear_semantic(message);
                    return;
                }
                self.semantic.result = None;
                self.semantic.selection = Some(selection);
                self.semantic.notice = "Studio checks the next field page.".into();
            } else {
                self.begin_semantic(selection);
            }
        }
    }

    fn region_point(&self, selection: Selection, evidence: &Evidence) -> Option<SamplePoint> {
        let Status::Ready(pair) = self.compare.status() else {
            return None;
        };
        let plane = selection.area?.plane;
        let rect = evidence
            .regions
            .as_ref()?
            .regions()
            .get(selection.row as usize)?
            .rect;
        let (sx, sy) = sample_scale(pair.a.domain?, plane)?;
        Some(SamplePoint {
            plane,
            x: rect.x / sx,
            y: rect.y / sy,
        })
    }

    fn open_semantic(&mut self, side: Side, picture: bool, now: Instant) -> Outcome {
        let Some((selection, evidence)) = self.semantic_evidence() else {
            return Outcome::nothing();
        };
        let (Some(output), Some(byte), Some(input), Status::Ready(pair)) = (
            selection.position.ordinal(side),
            evidence.byte(side, selection.row as usize),
            self.compared_stream(side),
            self.compare.status(),
        ) else {
            return Outcome::nothing();
        };
        let Ok(path) = input.path.to_path_buf() else {
            return Outcome::nothing();
        };
        let facts = pair.facts(side);
        let mut target = OutputTarget::new(
            output,
            input.selection,
            facts.fingerprint,
            facts.digest.clone(),
        );
        target.refresh_path = true;
        let sample = self
            .region_point(selection, evidence)
            .map(|p| super::difference::NativeRead::Sample(p, pair.setup.grain));
        if picture {
            target.set_sample_view(
                pair.setup.grain,
                studio_domain::preview::PictureSurface::Rgb,
            );
        } else {
            target.set_syntax_byte(byte);
        }
        self.semantic.returning = Some(side);
        let mut outcome = self.analyze_output(
            &path,
            Origin::File,
            target,
            if picture { sample } else { None },
            now,
        );
        outcome.compare = true;
        outcome
    }
}

fn changed() -> Outcome {
    Outcome {
        compare: true,
        ..Outcome::nothing()
    }
}
