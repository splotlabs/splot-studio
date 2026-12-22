// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A single pair of explicitly chosen canvases, separate from ordinal alignment.

use std::time::Instant;

use studio_domain::compare::{
    Compatibility, Side,
    canvas::{CanvasReading, CanvasRequest},
    compare_sample_domains,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{
    CanvasInputs, GrainPolicy, PictureFailure, PictureTarget, SamplePoint,
};
use studio_domain::protocol::{Command, Event};

use super::{
    Delivery, Intent, Outcome, Role, Route, Session, Worker, Workspace, document_subject,
    ending_text,
};
use crate::analysis::{Document, Phase};
use crate::investigation::{CanvasLocation, CanvasPair};
use crate::preview::HistoryView;

#[derive(Default)]
pub(super) struct Canvases {
    anchor: Option<(u64, CanvasLocation, SamplePoint)>,
    pair: Option<Box<Pair>>,
    sequence: u64,
    started: u64,
    pub(super) worker: Option<Worker>,
    message: String,
}

struct Pair {
    recipe: CanvasPair,
    documents: [u64; 2],
    // A saved recipe can request a policy different from the one visible in Analyze.
    live: [Option<LayerDecodeSelection>; 2],
    reopening: bool,
    attempted: Vec<u64>,
    readings: Option<Box<[CanvasReading; 2]>>,
}

const CHANGED: &str = "A canvas source changed or closed. Open both original streams in Analyze and check the bookmark again.";

fn update() -> Outcome {
    Outcome {
        compare: true,
        ..Outcome::nothing()
    }
}

impl Session {
    fn canvas_document(&self, id: u64) -> Option<&Document> {
        self.analysis.documents().iter().find(|doc| doc.id() == id)
    }

    fn accepts_canvas(&self, id: u64, location: &CanvasLocation) -> bool {
        self.canvas_document(id).is_some_and(|doc| {
            matches!(doc.phase(), Phase::Open(_))
                && doc.digest() == Some(&location.digest)
                && !doc.changed_on_disk()
                && doc.file().is_some_and(|file| {
                    !self.changed_files.document_changed(
                        &super::WirePath::from_path(doc.path()),
                        file,
                        &location.digest,
                        self.analyze_read_tick(id),
                    )
                })
        })
    }

    fn shown_canvas(&self) -> Option<(u64, CanvasLocation, Option<SamplePoint>)> {
        if self.shut_down || self.state.workspace() != Workspace::Analyze {
            return None;
        }
        let doc = self.analysis.shown()?;
        let (key, point) = self.preview.current_canvas(doc.id())?;
        let location = CanvasLocation {
            digest: doc.digest()?.clone(),
            selection: doc.layer_decode_selection(),
            key,
        };
        self.accepts_canvas(doc.id(), &location)
            .then_some((doc.id(), location, point))
    }

    pub(crate) fn canvas_actions(&self) -> (bool, bool, String) {
        let Some((_, _, point)) = self.shown_canvas() else {
            return (false, false, String::new());
        };
        let label = self.canvases.anchor.as_ref().map_or_else(
            || {
                if point.is_some() {
                    "Use Set A to keep this sample for comparison.".to_owned()
                } else {
                    "Select a sample for A. If its source opens, use Back.".to_owned()
                }
            },
            |(_, a, p)| format!("A · Atlas {} · {:?} ({}, {})", a.key.id, p.plane, p.x, p.y),
        );
        (point.is_some(), self.canvases.anchor.is_some(), label)
    }

    /// Use the current sample as A, or compare the current canvas at the position of A.
    pub fn set_canvas(&mut self, second: bool, now: Instant) -> Outcome {
        let Some((id, location, point)) = self.shown_canvas() else {
            return Outcome::nothing();
        };
        if !second {
            if let Some(point) = point {
                self.clear_canvases();
                self.canvases.anchor = Some((id, location, point));
            }
            return update();
        }
        let Some((first, a, point)) = self.canvases.anchor.clone() else {
            return Outcome::nothing();
        };
        let Some(codec) = self.codec_revision().map(str::to_owned) else {
            return Outcome::nothing();
        };
        self.begin_canvases(
            CanvasPair {
                codec,
                sides: [a, location],
                point,
            },
            [first, id],
            false,
            now,
        )
    }

    fn canvas_candidate(&self, side: &CanvasLocation, attempted: &[u64]) -> Option<usize> {
        let documents = self.analysis.documents();
        documents
            .iter()
            .position(|doc| {
                matches!(doc.phase(), Phase::Open(_))
                    && !attempted.contains(&doc.id())
                    && self.accepts_canvas(doc.id(), side)
            })
            .or_else(|| {
                documents.iter().position(|doc| {
                    matches!(doc.phase(), Phase::Unread | Phase::Opening)
                        && !attempted.contains(&doc.id())
                        && doc.restore().and_then(|r| r.digest).as_ref() == Some(&side.digest)
                })
            })
    }

    pub(super) fn reopen_canvases(&mut self, recipe: CanvasPair, now: Instant) -> Outcome {
        let indices = recipe
            .sides
            .each_ref()
            .map(|side| self.canvas_candidate(side, &[]));
        let [Some(a), Some(b)] = indices else {
            self.refuse_canvases(CHANGED);
            let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now);
            outcome.compare = true;
            return outcome;
        };
        for index in [a, b] {
            let effects = self.analysis.read_if_unread(index);
            self.send_inspect(effects);
        }
        let ids = [a, b].map(|i| self.analysis.documents()[i].id());
        self.begin_canvases(recipe, ids, true, now)
    }

    fn begin_canvases(
        &mut self,
        recipe: CanvasPair,
        documents: [u64; 2],
        reopening: bool,
        now: Instant,
    ) -> Outcome {
        self.clear_canvases();
        let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now);
        self.canvases.pair = Some(Box::new(Pair {
            recipe,
            documents,
            live: [None; 2],
            reopening,
            attempted: Vec::new(),
            readings: None,
        }));
        self.canvases.message = "Checking both canvas sources…".into();
        self.sync_canvases();
        outcome.compare = true;
        outcome
    }

    pub(super) fn canvas_policy(&self) -> Option<(u64, LayerDecodeSelection)> {
        let d = self.analysis.shown()?;
        self.canvases
            .pair
            .as_ref()?
            .documents
            .contains(&d.id())
            .then_some((d.id(), d.layer_decode_selection()))
    }

    pub(super) fn update_canvases(&mut self, policy: Option<(u64, LayerDecodeSelection)>) -> bool {
        if let (Some((id, old)), Some((now, current))) = (policy, self.canvas_policy())
            && id == now
            && old != current
        {
            self.refuse_canvases("The decoder selection changed. Select the canvases again.");
            return true;
        }
        self.sync_canvases()
    }

    /// Stop the canvas check and remove its results. Keep bookmarks and notes.
    pub fn clear_canvases(&mut self) -> Outcome {
        self.canvases.worker = None;
        self.canvases.pair = None;
        self.canvases.message.clear();
        self.canvases.anchor = None;
        update()
    }

    fn refuse_canvases(&mut self, why: impl Into<String>) {
        self.clear_canvases();
        self.canvases.message = why.into();
    }

    fn canvas_request(&self, id: u64, location: &CanvasLocation) -> Option<CanvasRequest> {
        let doc = self.canvas_document(id)?;
        let mut target = document_subject(doc)?.target()?;
        let PictureTarget::Document { selection, .. } = &mut target else {
            return None;
        };
        *selection = location.selection;
        Some(CanvasRequest {
            target,
            file: doc.file()?.clone(),
            key: location.key,
        })
    }

    // A bookmark names content. Another open copy can still supply it.
    fn retry_canvas(&mut self, failed: u64) -> bool {
        let Some(pair) = &self.canvases.pair else {
            return false;
        };
        if !pair.reopening
            || pair.readings.is_some()
            || pair.attempted.len() >= self.analysis.documents().len()
        {
            return false;
        }
        let Some(index) = pair.documents.iter().position(|&id| id == failed) else {
            return false;
        };
        let mut skipped = pair.attempted.clone();
        skipped.push(failed);
        let Some(at) = self.canvas_candidate(&pair.recipe.sides[index], &skipped) else {
            return false;
        };
        self.canvases.worker = None;
        let effects = self.analysis.read_if_unread(at);
        self.send_inspect(effects);
        let id = self.analysis.documents()[at].id();
        if let Some(pair) = &mut self.canvases.pair {
            pair.attempted = skipped;
            for (document, policy) in pair.documents.iter_mut().zip(&mut pair.live) {
                if *document == failed {
                    *document = id;
                    *policy = None;
                }
            }
        }
        self.sync_canvases();
        true
    }

    pub(super) fn sync_canvases(&mut self) -> bool {
        if self.shut_down {
            return false;
        }
        if let Some((id, location, _)) = &self.canvases.anchor
            && !self.accepts_canvas(*id, location)
        {
            self.canvases.anchor = None;
            return true;
        }
        let Some(pair) = &self.canvases.pair else {
            return false;
        };
        if self.codec_revision() != Some(&pair.recipe.codec) || !pair.recipe.valid() {
            self.refuse_canvases(
                "The canvas bookmark requires the original codec and valid layout offsets.",
            );
            return true;
        }
        let mut waiting = false;
        let mut live = pair.live;
        for (i, (&id, location)) in pair.documents.iter().zip(&pair.recipe.sides).enumerate() {
            let Some(doc) = self.canvas_document(id) else {
                self.refuse_canvases(CHANGED);
                return true;
            };
            if matches!(doc.phase(), Phase::Opening) {
                waiting = true;
                continue;
            }
            if !self.accepts_canvas(id, location) {
                if matches!(
                    doc.phase(),
                    Phase::Open(_)
                        | Phase::Missing
                        | Phase::Changed { .. }
                        | Phase::Failed {
                            by: crate::analysis::ReadEnd::SourceChanged
                                | crate::analysis::ReadEnd::Failure,
                            ..
                        }
                ) && self.retry_canvas(id)
                {
                    return true;
                }
                self.refuse_canvases(CHANGED);
                return true;
            }
            let selection = doc.layer_decode_selection();
            if pair.readings.is_none() && *live[i].get_or_insert(selection) != selection {
                self.refuse_canvases("The decoder selection changed. Select the canvases again.");
                return true;
            }
        }
        let Some(pair) = self.canvases.pair.as_mut() else {
            return false;
        };
        pair.live = live;
        if waiting || self.canvases.worker.is_some() || pair.readings.is_some() {
            return false;
        }
        self.start_canvas_worker()
    }

    fn start_canvas_worker(&mut self) -> bool {
        let Some(pair) = &self.canvases.pair else {
            return false;
        };
        let [Some(a), Some(b)] =
            [0, 1].map(|i| self.canvas_request(pair.documents[i], &pair.recipe.sides[i]))
        else {
            self.refuse_canvases(CHANGED);
            return true;
        };
        self.canvases.sequence = self.canvases.sequence.wrapping_add(1);
        self.canvases.started = self.changed_files.start();
        let generation = self.canvases.sequence;
        let command = Command::CompareCanvases {
            generation,
            sides: Box::new([a, b]),
            point: pair.recipe.point,
        };
        match self.spawn_as(Role::Preview, Route::Canvases(generation)) {
            Ok(mut worker) => match worker.send(generation, command) {
                Ok(()) => self.canvases.worker = Some(worker),
                Err(e) => self.refuse_canvases(e.to_string()),
            },
            Err(why) => self.refuse_canvases(why),
        }
        true
    }

    pub(super) fn deliver_canvases(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        if self.canvases.worker.is_none() || spawn != self.canvases.sequence {
            return Outcome::nothing();
        }
        if self.sync_canvases() {
            return update();
        }
        let Some(pair) = self.canvases.pair.as_mut() else {
            return Outcome::nothing();
        };
        match delivery {
            Delivery::Ended(end) => self.refuse_canvases(ending_text(&end)),
            Delivery::Event(event) if event.request_id == spawn => match event.body {
                Event::ComparedCanvases {
                    generation,
                    point,
                    readings,
                } if generation == spawn
                    && point == pair.recipe.point
                    && valid(&pair.recipe, &readings) =>
                {
                    pair.readings = Some(readings);
                    self.canvases.worker = None;
                    self.canvases.message.clear();
                }
                Event::PictureUnavailable {
                    generation,
                    message,
                    side,
                    code,
                    file,
                } if generation == spawn => {
                    if let Some(id) = side.map(|s| pair.documents[s as usize])
                        && matches!(
                            code,
                            PictureFailure::SourceChanged | PictureFailure::Unreadable
                        )
                    {
                        if code == PictureFailure::SourceChanged
                            && let Some(doc) = self.canvas_document(id)
                            && let Some(expected) = doc.file().cloned()
                        {
                            let path = super::WirePath::from_path(doc.path());
                            self.changed_files.canvas_changed(
                                &path,
                                &expected,
                                file.as_ref(),
                                self.canvases.started,
                            );
                        }
                        if self.retry_canvas(id) {
                            return update();
                        }
                    }
                    self.refuse_canvases(
                        side.map_or_else(|| message.clone(), |s| format!("Canvas {s} · {message}")),
                    );
                }
                Event::PictureProgress { .. } => return Outcome::nothing(),
                Event::Error { message, .. } => self.refuse_canvases(message),
                _ => self.refuse_canvases("The engine returned an invalid canvas comparison."),
            },
            _ => return Outcome::nothing(),
        }
        update()
    }

    pub(crate) fn canvas_message(&self) -> &str {
        &self.canvases.message
    }

    /// Generation of the active canvas worker, if both documents are ready.
    #[must_use]
    pub fn canvas_generation(&self) -> Option<u64> {
        self.canvases
            .worker
            .as_ref()
            .map(|_| self.canvases.sequence)
    }
    /// Whether a comparison is waiting for document verification or native sampling.
    #[must_use]
    pub fn canvas_pending(&self) -> bool {
        self.canvases
            .pair
            .as_ref()
            .is_some_and(|p| p.readings.is_none())
    }
    pub(crate) fn canvas_active(&self) -> bool {
        self.canvases.pair.is_some() || !self.canvases.message.is_empty()
    }
    /// The verified selection and its native samples in A and B order.
    #[must_use]
    pub fn canvas_result(&self) -> Option<(&CanvasPair, &[CanvasReading; 2])> {
        let pair = self.canvases.pair.as_deref()?;
        Some((&pair.recipe, pair.readings.as_deref()?))
    }

    /// Return to the native sample on one side of the verified comparison.
    pub fn show_compared_canvas(
        &mut self,
        side: Side,
        input: Option<bool>,
        now: Instant,
    ) -> Outcome {
        let i = side as usize;
        let Some((recipe, readings)) = self.canvas_result() else {
            return Outcome::nothing();
        };
        let view = HistoryView::compared(&readings[i], recipe.point);
        let location = &recipe.sides[i];
        let (selection, key) = (location.selection, location.key);
        let Some(pair) = &self.canvases.pair else {
            return Outcome::nothing();
        };
        let id = pair.documents[i];
        let Some(at) = self
            .analysis
            .documents()
            .iter()
            .position(|doc| doc.id() == id)
        else {
            return Outcome::nothing();
        };
        let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now);
        outcome.merge(self.show_in_analyze(at, now, |analysis| {
            analysis.restore_canvas(selection, key, view, input)
        }));
        outcome
    }
}

fn valid(recipe: &CanvasPair, readings: &[CanvasReading; 2]) -> bool {
    let [a, b] = readings;
    matches!(
        compare_sample_domains(Some(a.domain), Some(b.domain), GrainPolicy::Skip),
        Compatibility::Exact { .. }
    ) && recipe.sides.iter().zip(readings).all(|(side, r)| {
        let d = r.domain;
        let source = |s: studio_domain::preview::CanvasSource| {
            r.layers.iter().any(|l| {
                l.output == s.output
                    && l.coded == s.coded
                    && l.display == s.display
                    && l.layers == s.layers
            })
        };
        side.key == r.key
            && matches!(d.bit_depth, 8 | 10)
            && !d.film_grain
            && HistoryView::valid_canvas_reading(r, recipe.point)
            && crate::compare::pictures::sample_scale(d, recipe.point.plane).is_some_and(
                |(x, y)| {
                    recipe.point.x < d.width.div_ceil(x) && recipe.point.y < d.height.div_ceil(y)
                },
            )
            && (1..=32).contains(&r.layers.len())
            && r.layers.iter().all(|l| {
                [l.coded, l.display, l.sequence]
                    .into_iter()
                    .all(|offset| offset < side.digest.bytes)
                    && l.configuration.is_none_or(|o| o < side.digest.bytes)
            })
            && match r.inputs {
                CanvasInputs::Background => true,
                CanvasInputs::Single { source: s } => source(s),
                CanvasInputs::Blend { texture, mask, .. } => source(texture) && source(mask),
            }
    })
}
