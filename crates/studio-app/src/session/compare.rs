// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Owns the inspect process that reads the two sides of a comparison. It
//! runs only while a pair is read. Letting it go closes its input, which
//! stops its read.

use std::path::PathBuf;
use std::time::Instant;

use studio_domain::compare::{AlignmentBasis, ComparisonSetup, Reference, Side, StreamInput};
use studio_domain::job::WirePath;
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, SamplePoint};
use studio_domain::protocol::Command;

use super::{Delivery, Intent, Outcome, Role, Route, Session, UiEffect, Workspace, ending_text};
use crate::analysis::{Origin, OutputTarget};
use crate::compare::{Compare, Effect, Input, SideActions, Status};
use crate::present::compare::basis_at;
use crate::state::RelatedAction;

pub(super) enum CompareDialog {
    Stream(Side),
    Reference,
}

impl Session {
    /// The Compare workspace.
    #[must_use]
    pub const fn compare(&self) -> &Compare {
        &self.compare
    }

    /// Whether an inspect process reads a comparison, for tests of its lifecycle.
    #[must_use]
    pub const fn comparing(&self) -> bool {
        self.compare_worker.is_some()
    }

    /// The user did something in the Compare workspace. Nothing in the
    /// queue changes.
    pub fn compare_input(&mut self, input: Input, now: Instant) -> Outcome {
        let mut outcome = self.compare_edit(input, now);
        outcome.merge(self.sync_compare_pictures());
        outcome
    }

    fn compare_edit(&mut self, input: Input, now: Instant) -> Outcome {
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        if self.compare.importing_reference()
            && matches!(
                input,
                Input::Pick(_)
                    | Input::PickReference
                    | Input::Basis(_)
                    | Input::Offset(_)
                    | Input::Grain(_)
                    | Input::OperatingPoint(..)
            )
        {
            return outcome;
        }
        let effects = match input {
            Input::PairResult => {
                return match self.state.comparable() {
                    Some(result) => self.pair_result(result, now),
                    None => outcome,
                };
            }
            Input::Analyze(side) => return self.analyze_compared(side, now),
            Input::CloneSettings(side) => {
                return self.reuse_compared(side, RelatedAction::CloneSettings, now);
            }
            Input::Reencode(side) => {
                return self.reuse_compared(side, RelatedAction::Reencode, now);
            }
            Input::Pick(side) => {
                // One dialog at a time: its answer belongs to the side it was asked for.
                if self.compare_dialog.is_none() {
                    self.compare_dialog_generation = self.compare_dialog_generation.wrapping_add(1);
                    self.compare_dialog = Some(CompareDialog::Stream(side));
                    outcome.ui.push(UiEffect::ShowCompareDialog);
                }
                return outcome;
            }
            Input::PickReference => {
                if self.compare_dialog.is_none() {
                    self.compare_dialog_generation = self.compare_dialog_generation.wrapping_add(1);
                    self.compare_dialog = Some(CompareDialog::Reference);
                    outcome.ui.push(UiEffect::ShowReferenceDialog);
                }
                return outcome;
            }
            Input::ImportReference { raw, grain, layout } => {
                self.compare.import_reference(raw, grain, &layout)
            }
            Input::CancelReference => self.compare.cancel_reference(),
            // A policy edit waits for the next save (any change of the pair
            // or the queue, or quit), so stepping the offset costs no write each.
            Input::Basis(index) => {
                if let Some(basis) = basis_at(&self.compare, index) {
                    self.compare.set_basis(basis);
                }
                self.sync_metrics();
                outcome.compare = self.compare.take_dirty();
                return outcome;
            }
            Input::Offset(offset) => {
                self.compare
                    .set_basis(AlignmentBasis::AssumedOffset { offset });
                self.sync_metrics();
                outcome.compare = self.compare.take_dirty();
                return outcome;
            }
            Input::Grain(apply) => {
                self.compare.set_grain(if apply {
                    GrainPolicy::Apply
                } else {
                    GrainPolicy::Skip
                });
                self.sync_metrics();
                outcome.compare = self.compare.take_dirty();
                return outcome;
            }
            Input::OperatingPoint(side, index) => {
                match crate::present::compare::point_at(&self.compare, side, index) {
                    Some(selection) => self.compare.select(side, selection),
                    None => return outcome,
                }
            }
            Input::Close => {
                self.compare_dialog = None;
                self.compare.close()
            }
        };
        outcome.merge(self.perform_compare(effects));
        outcome
    }

    /// Compare with Source: pairs a completed encode with the source of its
    /// job and shows Compare. The pair that is already this one stays.
    pub(super) fn pair_result(&mut self, result: StreamInput, now: Instant) -> Outcome {
        let effects = self.compare.pair_encode(result);
        if !effects.is_empty() {
            // An open dialog was asked for the pair that this one replaces.
            self.compare_dialog = None;
        }
        // The new pair first: showing Compare reads a restored pair.
        let mut outcome = self.perform_compare(effects);
        outcome.merge(self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now));
        outcome
    }

    /// What Compare offers for `side`, or why each action is unavailable.
    #[must_use]
    pub fn compare_actions(&self, side: Side) -> SideActions {
        let status = self.compare.status();
        let input = status.setup().and_then(|setup| stream_of(setup, side));
        let reference = status
            .setup()
            .map(|setup| &setup.a)
            .filter(|_| side == Side::A);
        let source = matches!(reference, Some(Reference::EncodeSource));
        let external = matches!(reference, Some(Reference::External(_)));
        let analyze = match status {
            _ if external => {
                Err("Analyze reads AV2 streams. Side A contains imported samples.".into())
            }
            _ if source => {
                Err("Side A is the source of the encode. Analyze reads AV2 streams.".into())
            }
            Status::Ready(_) => match self.compare_position() {
                Some(position) => position
                    .ordinal(side)
                    .ok_or_else(|| format!("Side {side} has no output in the selected row.")),
                None => Err("No row of the alignment is selected.".into()),
            },
            Status::Reading(_) => Err("Studio reads the files. Wait until it is done.".into()),
            Status::Failed { .. } => Err("Studio cannot compare these files.".into()),
            Status::Empty(_) => Err("Choose both files first.".into()),
        };
        let job = match input.filter(|input| input.encode.is_some()) {
            None if source => Err("The source has no encode job of its own.".into()),
            None if external => Err("The reference has no recorded encode job.".into()),
            None => Err(format!("Side {side} has no recorded encode job.")),
            Some(input) => match (self.state.publisher(input), self.state.related_refusal()) {
                (None, _) => Err(format!(
                    "The encode job of side {side} is not in the Jobs list."
                )),
                (Some(_), Some(refusal)) => Err(refusal.into()),
                (Some(item), None) => Ok(item),
            },
        };
        SideActions { analyze, job }
    }

    /// Open in Analyze from Compare: shows the stream of `side` in Analyze
    /// and selects its output of the selected row. A document of that file
    /// is used again. Nothing of the comparison changes.
    fn analyze_compared(&mut self, side: Side, now: Instant) -> Outcome {
        let Ok(output) = self.compare_actions(side).analyze else {
            return Outcome::nothing();
        };
        self.analyze_compared_at(side, output, None, now)
    }

    pub(super) fn compared_stream(&self, side: Side) -> Option<&StreamInput> {
        let Status::Ready(compared) = self.compare.status() else {
            return None;
        };
        stream_of(&compared.setup, side)
    }

    pub(super) fn analyze_compared_at(
        &mut self,
        side: Side,
        output: u64,
        sample: Option<(SamplePoint, GrainPolicy)>,
        now: Instant,
    ) -> Outcome {
        let (Some(input), Status::Ready(session)) =
            (self.compared_stream(side), self.compare.status())
        else {
            return Outcome::nothing();
        };
        let Ok(path) = input.path.to_path_buf() else {
            return Outcome::nothing();
        };
        let facts = match side {
            Side::A => &session.a,
            Side::B => &session.b,
        };
        let selection = input.selection;
        let digest = facts.digest.clone();
        let mut target = OutputTarget::new(output, selection, facts.fingerprint, digest.clone());
        let origin = self
            .state
            .publisher(input)
            .and_then(|item| self.state.analyzable_item(item))
            .map_or(Origin::File, Origin::Result);
        if let Some((point, grain)) = sample {
            target.set_sample_view(grain, super::difference::plane_surface(point.plane));
        }
        let effects = self.analysis.open_output(&path, origin, target);
        if let Some((point, grain)) = sample
            && let Some(digest) = digest
            && let Some(doc) = self.analysis.shown().filter(|doc| doc.path() == path)
        {
            self.set_mismatch_analysis_sample(super::difference::AnalyzeSample {
                document: doc.id(),
                digest,
                selection,
                output,
                point,
                grain,
            });
        }
        self.send_inspect(effects);
        let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now);
        self.persist_view();
        self.sync_analysis_preview();
        self.sync_block_overlay();
        outcome.merge(Outcome {
            analysis: self.analysis.take_dirty(),
            preview: self.preview.take_dirty(),
            ..Outcome::nothing()
        });
        outcome
    }

    /// Clone Settings or Re-encode from Compare: the encode job of `side`
    /// is checked as from Jobs. The job and the comparison stay as they are.
    fn reuse_compared(&mut self, side: Side, action: RelatedAction, now: Instant) -> Outcome {
        match self.compare_actions(side).job {
            Ok(item) => self.dispatch(Intent::PrepareRelated { item, action }, now),
            Err(_) => Outcome::nothing(),
        }
    }

    pub(crate) const fn compare_dialog_generation(&self) -> u64 {
        self.compare_dialog_generation
    }

    pub(crate) fn compare_picked_for(&mut self, generation: u64, path: Option<PathBuf>) -> Outcome {
        if generation == self.compare_dialog_generation {
            self.compare_picked(path)
        } else {
            Outcome::nothing()
        }
    }

    /// The Compare dialog closed; `None` means it was cancelled. A file that
    /// a completed encode of the list published keeps the settings of that job.
    pub fn compare_picked(&mut self, path: Option<PathBuf>) -> Outcome {
        let (Some(dialog), Some(path), false) = (self.compare_dialog.take(), path, self.shut_down)
        else {
            return Outcome::nothing();
        };
        let CompareDialog::Stream(side) = dialog else {
            self.compare
                .set_reference_draft(Some(WirePath::from_path(&path)));
            return Outcome {
                compare: self.compare.take_dirty(),
                ..Outcome::nothing()
            };
        };
        let input = self.state.published(&path).unwrap_or_else(|| StreamInput {
            path: WirePath::from_path(&path),
            selection: LayerDecodeSelection::Default,
            encode: None,
        });
        let effects = self.compare.pick(side, input);
        let mut outcome = self.perform_compare(effects);
        outcome.merge(self.sync_compare_pictures());
        outcome
    }

    /// Reads a restored comparison once Compare is shown.
    pub(super) fn read_compare_if_shown(&mut self) {
        if self.state.workspace() == Workspace::Compare {
            let effects = self.compare.read_saved();
            self.run_compare(effects);
        }
    }

    pub(super) fn deliver_compare(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        if self
            .compare_worker
            .as_ref()
            .is_none_or(|(current, _)| *current != spawn)
        {
            return Outcome::nothing();
        }
        let effects = match delivery {
            Delivery::Event(envelope) => self.compare.event(envelope.request_id, envelope.body),
            Delivery::Ended(ending) => {
                self.compare_worker = None;
                self.compare.interrupted(&ending_text(&ending))
            }
            _ => return Outcome::nothing(),
        };
        let mut outcome = self.perform_compare(effects);
        outcome.merge(self.sync_compare_pictures());
        outcome
    }

    /// Cancel of the check in Jobs: stops the check only. The pair, its
    /// position and its measurement stay.
    pub(super) fn stop_compare_check(&mut self) -> Outcome {
        let effects = self.compare.stop_check();
        let mut outcome = self.perform_compare(effects);
        outcome.merge(self.sync_compare_pictures());
        outcome
    }

    /// A check found the files of the shown session as they were read. A
    /// change that the picture views found before does not apply to them now.
    fn confirm_compare(&mut self) {
        if let Status::Ready(session) = self.compare.status()
            && let Some(identity) = session.identity()
        {
            self.metrics.confirm(&identity);
            self.compare_pictures.confirm(&identity);
        }
    }

    fn perform_compare(&mut self, effects: Vec<Effect>) -> Outcome {
        self.run_compare(effects);
        self.sync_metrics();
        self.persist_view();
        Outcome {
            compare: self.compare.take_dirty(),
            ..Outcome::nothing()
        }
    }

    pub(super) fn run_compare(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            // Dropping the worker ends its input. It stops its read and exits.
            self.compare_worker = None;
            let requests = match effect {
                Effect::Read(requests) => requests,
                Effect::Stop => continue,
                Effect::Checked => {
                    self.confirm_compare();
                    continue;
                }
            };
            let spawn = self.compare_workers_started;
            self.compare_workers_started += 1;
            let started = self
                .spawn_as(Role::Inspect, Route::Compare(spawn))
                .and_then(|mut worker| {
                    for (id, input) in requests {
                        worker
                            .send(id, Command::CompareDescribe { input })
                            .map_err(|error| format!("Cannot send the request. {error}"))?;
                    }
                    Ok(worker)
                });
            match started {
                Ok(worker) => self.compare_worker = Some((spawn, worker)),
                Err(error) => {
                    // The failure asks for no process.
                    let _ = self.compare.interrupted(&error);
                }
            }
        }
    }
}

/// The stream of `side`. Side A has none when it is the source of the encode.
fn stream_of(setup: &ComparisonSetup, side: Side) -> Option<&StreamInput> {
    match (side, &setup.a) {
        (Side::B, _) => Some(&setup.b),
        (Side::A, Reference::Stream(input)) => Some(input),
        (Side::A, Reference::EncodeSource | Reference::External(_)) => None,
    }
}
