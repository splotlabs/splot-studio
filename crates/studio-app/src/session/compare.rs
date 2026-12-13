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
use crate::compare::{Compare, Effect, Input, SideActions, Status, StopCause};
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
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        if self
            .compare
            .running()
            .is_some_and(|running| running.kind.replaces_accepted())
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
            Input::Semantic(action) => return self.semantic_input(action, now),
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
                return self.sync_comparison();
            }
            Input::Offset(offset) => {
                self.compare
                    .set_basis(AlignmentBasis::AssumedOffset { offset });
                return self.sync_comparison();
            }
            Input::Grain(apply) => {
                self.compare.set_grain(if apply {
                    GrainPolicy::Apply
                } else {
                    GrainPolicy::Skip
                });
                return self.sync_comparison();
            }
            Input::OperatingPoint(side, index) => {
                match crate::present::compare::point_at(&self.compare, side, index) {
                    Some(selection) => self.compare.select(side, selection),
                    None => return outcome,
                }
            }
            Input::Stop => self.compare.stop(StopCause::User),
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
        let target = OutputTarget::new(output, selection, facts.fingerprint, digest);
        let origin = self
            .state
            .publisher(input)
            .and_then(|item| self.state.analyzable_item(item))
            .map_or(Origin::File, Origin::Result);
        self.analyze_output(&path, origin, target, sample, now)
    }

    /// Compare and offline navigation both request a fresh native sample.
    pub(super) fn analyze_output(
        &mut self,
        path: &std::path::Path,
        origin: Origin,
        mut target: OutputTarget,
        sample: Option<(SamplePoint, GrainPolicy)>,
        now: Instant,
    ) -> Outcome {
        let (output, selection, digest) = (target.output, target.selection, target.digest.clone());
        if let Some((point, grain)) = sample {
            target.set_sample_view(grain, super::difference::plane_surface(point.plane));
        }
        let effects = self.analysis.open_output(path, origin, target);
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

    /// The number of the process that reads for Compare now.
    #[must_use]
    pub fn compare_worker(&self) -> Option<u64> {
        self.compare_worker.as_ref().map(|(spawn, _)| *spawn)
    }

    /// The number of the last Compare file dialog that the session asked for.
    #[must_use]
    pub const fn compare_dialog_generation(&self) -> u64 {
        self.compare_dialog_generation
    }

    /// The Compare dialog with number `generation` closed; `None` means it
    /// was cancelled. The answer of an older dialog changes nothing. A file
    /// that a completed encode of the list published keeps the settings of
    /// that job.
    pub fn compare_picked_for(&mut self, generation: u64, path: Option<PathBuf>) -> Outcome {
        if generation == self.compare_dialog_generation {
            self.compare_picked(path)
        } else {
            Outcome::nothing()
        }
    }

    fn compare_picked(&mut self, path: Option<PathBuf>) -> Outcome {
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
        self.perform_compare(effects)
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
                self.compare.stop(StopCause::Engine(&ending_text(&ending)))
            }
            _ => return Outcome::nothing(),
        };
        self.perform_compare(effects)
    }

    pub(super) fn sync_comparison(&mut self) -> Outcome {
        if self.shown_pair_changed() {
            self.compare.file_changed_after_check();
        }
        let mut outcome = self.sync_compare_pictures();
        self.sync_metrics();
        outcome.compare |= self.compare.take_dirty();
        outcome
    }

    /// Whether the record has a report about a file of the shown pair after
    /// the last read that verified it.
    pub(super) fn shown_pair_changed(&self) -> bool {
        match self.compare.status() {
            Status::Ready(session) => session
                .identity()
                .is_some_and(|identity| self.changed_files.changed(&identity, &session.files(), 0)),
            _ => false,
        }
    }

    pub(super) fn perform_compare(&mut self, effects: Vec<Effect>) -> Outcome {
        self.run_compare(effects);
        // A failed change returns a restore that it interrupted to the saved pair.
        self.read_compare_if_shown();
        // Save the row selected under the new pair's alignment.
        let outcome = self.sync_comparison();
        self.persist_view();
        outcome
    }

    pub(super) fn run_compare(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            // Dropping the worker ends its input. It stops its read and exits.
            self.compare_worker = None;
            let requests = match effect {
                Effect::Read(requests) => {
                    let ticket = self.changed_files.start();
                    self.compare.read_started(ticket);
                    requests
                }
                Effect::Stop => continue,
                effect @ Effect::Verified { .. } => {
                    self.compare_found(&effect);
                    if self.shown_pair_changed() {
                        self.compare.changed_during_check();
                    }
                    continue;
                }
                effect @ Effect::Changed { .. } => {
                    self.compare_found(&effect);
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
                    let _ = self.compare.stop(StopCause::Engine(&error));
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use studio_domain::compare::Position;

    use super::*;
    use crate::compare::tests::Reply;
    use crate::journal::{self, Writer};
    use crate::metrics::tests::{compared, facts};
    use crate::state::AppState;
    use crate::testing::Scratch;

    /// Item 8 of #383: only the answer of the newest dialog picks a file.
    #[test]
    fn the_answer_of_an_older_dialog_picks_no_file() {
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(|_, _| {}),
            None,
        );
        let now = Instant::now();
        session.compare_input(Input::Pick(Side::A), now);
        let older = session.compare_dialog_generation();
        session.compare_input(Input::Close, now);
        session.compare_input(Input::Pick(Side::B), now);
        let newest = session.compare_dialog_generation();
        assert_ne!(older, newest);
        session.compare_picked_for(older, Some(PathBuf::from("/media/late.obu")));
        assert!(matches!(
            session.compare.status(),
            Status::Empty((None, None))
        ));
        session.compare_picked_for(newest, Some(PathBuf::from("/media/b.obu")));
        assert!(matches!(
            session.compare.status(),
            Status::Empty((None, Some(input))) if input.path == WirePath::from_path(std::path::Path::new("/media/b.obu"))
        ));
    }

    #[test]
    fn a_failed_import_during_a_restore_reads_the_restored_pair_again() {
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(|_, _| {}),
            None,
        );
        session.dispatch(
            Intent::WorkspaceRequested(Workspace::Compare),
            Instant::now(),
        );
        let saved = compared((5, 8), (5, 8)).saved();
        session.compare = Compare::restored(saved.clone());
        // The restore is under way when the user imports a reference.
        assert!(matches!(
            session.compare.read_saved().as_slice(),
            [Effect::Read(_)]
        ));
        session
            .compare
            .set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
        session.compare_input(
            Input::ImportReference {
                raw: false,
                grain: GrainPolicy::Apply,
                layout: String::new(),
            },
            Instant::now(),
        );
        assert!(
            session
                .compare
                .reference_draft()
                .is_some_and(|(_, error)| error.starts_with("The engine stopped during"))
        );
        // Studio started the restore again. No engine runs in this test.
        assert!(matches!(
            session.compare.status(),
            Status::Failed { message, .. }
                if message.starts_with("The engine stopped before it read a.ivf and b.ivf.")
        ));
        assert_eq!(session.compare.saved(), saved);
    }

    /// The state of Compare that a stop must give the same way from each control.
    type Draft = Option<(WirePath, String)>;

    fn after_stop(
        compare: &Compare,
    ) -> (
        String,
        Option<crate::compare::SavedComparison>,
        Option<String>,
        Option<String>,
        Draft,
        bool,
    ) {
        (
            format!("{:?}", compare.status()),
            compare.saved(),
            compare.notice().map(str::to_owned),
            compare.outcome().map(str::to_owned),
            compare
                .reference_draft()
                .map(|(path, error)| (path.clone(), error.to_owned())),
            compare.running().is_none(),
        )
    }

    /// B1, B2 and B6: Stop in Compare, Stop in the reference setup and Cancel
    /// in Jobs give the same state for each kind of read. Each keeps the
    /// pair that the journal records and the reference setup.
    #[test]
    fn a_stop_in_compare_and_in_jobs_gives_the_same_state_for_each_read() {
        use crate::compare::OperationKind;
        use crate::jobs::Work;

        for kind in [
            OperationKind::Restore,
            OperationKind::NewPair,
            OperationKind::Check,
            OperationKind::Import,
            OperationKind::ReplaceB,
            OperationKind::ReplacePair,
            OperationKind::OperatingPoint(Side::A),
            OperationKind::OperatingPoint(Side::B),
        ] {
            let states = ["Compare", "setup", "Jobs"].map(|control| {
                let mut session = Session::new(
                    AppState::default(),
                    Err("No engine in this test.".into()),
                    Arc::new(|_, _| {}),
                    None,
                );
                session.compare = crate::compare::tests::running(kind);
                let saved = session.compare.saved();
                let now = Instant::now();
                match control {
                    "Compare" => session.compare_input(Input::Stop, now),
                    "setup" => session.compare_input(Input::CancelReference, now),
                    _ => {
                        let index = session
                            .jobs()
                            .iter()
                            .position(|job| {
                                matches!(job.work, Work::Compare(_)) && job.can_cancel()
                            })
                            .unwrap_or_else(|| unreachable!("Jobs offers Cancel of {kind:?}"));
                        session.cancel_job(index, now)
                    }
                };
                let compare = &session.compare;
                assert!(compare.running().is_none(), "{kind:?} from {control}");
                assert_eq!(compare.saved(), saved, "{kind:?} from {control}");
                assert!(
                    compare.reference_draft().is_some(),
                    "{kind:?} from {control} keeps the reference setup"
                );
                after_stop(compare)
            });
            assert_eq!(states[0], states[1], "{kind:?}");
            assert_eq!(states[0], states[2], "{kind:?}");
        }
    }

    #[test]
    fn the_first_journal_for_a_replacement_reference_has_its_aligned_position()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = Scratch::new("reference-submission");
        let path = scratch.path(journal::FILE_NAME);
        let writer = Writer::spawn(path.clone(), |_| {})?;
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(|_, _| {}),
            Some(writer),
        );
        session.compare = compared((5, 8), (5, 8));
        session.compare_input(Input::Offset(-1), Instant::now());
        let previous = Position {
            a: Some(2),
            b: Some(1),
        };
        session.seek_comparison(previous);
        assert_eq!(session.compare_position(), Some(previous));

        session
            .compare
            .set_reference_draft(Some(WirePath::from_path(&scratch.path("replacement.y4m"))));
        let read = session
            .compare
            .import_reference(false, GrainPolicy::Apply, "");
        let [Effect::Read(sides)] = read.as_slice() else {
            return Err("expected the reference and stream requests".into());
        };
        session.compare.reply(sides[0].0, facts(800, 5, 8));
        let check = session.compare.reply(sides[1].0, facts(700, 5, 8));
        let [Effect::Read(reference)] = check.as_slice() else {
            return Err("expected the reference confirmation".into());
        };

        let submissions = session
            .journal
            .as_ref()
            .ok_or("expected a writer")?
            .submissions();
        let effects = session.compare.reply(reference[0].0, facts(800, 5, 8));
        session.perform_compare(effects);
        let replacement = session.compare.saved().ok_or("expected a comparison")?;
        assert!(matches!(replacement.setup.a, Reference::External(_)));
        assert!(replacement.identity.is_some());
        let writer = session.journal.as_ref().ok_or("expected a writer")?;
        // A second submission could hide a stale first position on disk.
        assert_eq!(writer.submissions(), submissions + 1);
        writer.flush();
        let journal::Loaded::Found(submitted) = journal::load(&path) else {
            return Err("expected the submitted journal on disk".into());
        };
        let comparison = submitted.view.comparison.ok_or("expected a saved pair")?;
        assert_eq!(comparison.identity, replacement.identity);
        assert_eq!(
            comparison.position,
            Some(Position {
                a: Some(1),
                b: Some(1),
            })
        );
        Ok(())
    }
}
