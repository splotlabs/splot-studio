// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Owns the first-difference job and the transition between Compare and Analyze.

use std::time::Instant;

use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::scan::{ScanEnd, ScanOutcome, ScanRequest, ScanResult};
use studio_domain::compare::{EvidenceIdentity, Position, Side, SideFiles};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, SamplePlane, SamplePoint};
use studio_domain::protocol::{Command, Event};

use super::{Delivery, Intent, Outcome, Role, Route, Session, Workspace, ending_text};
use crate::compare::Status;
use crate::jobs::{Job, State, Work};

const SCAN: u64 = 1;
const CANCEL: u64 = 2;

#[derive(Default)]
pub(super) struct Difference {
    state: Option<State>,
    message: String,
    identity: Option<EvidenceIdentity>,
    result: Option<Box<ScanResult>>,
    restored: Option<Box<ScanResult>>,
    rechecking: Option<Box<ScanResult>>,
    return_from_side: Option<Side>,
    sample: Option<AnalyzeSample>,
    /// The document and the output of the last jump to a mismatch in
    /// Analyze, and whether Analyze showed it or the user navigated since.
    jump: Option<(u64, u64)>,
    arrived: bool,
    /// The tick of the record of changed files when the scan started.
    since: u64,
    /// The canonical paths of the files of the comparison that it scans.
    files: SideFiles,
    dirty: bool,
}

pub(super) enum NativeRead {
    Sample(SamplePoint, GrainPolicy),
    Scope(Box<crate::investigation::offline::ScopeLocation>),
}

impl NativeRead {
    pub(super) fn origin(&self) -> (SamplePoint, GrainPolicy) {
        match self {
            Self::Sample(point, grain) => (*point, *grain),
            Self::Scope(location) => {
                let q = location.query;
                (
                    SamplePoint {
                        plane: q.plane,
                        x: q.region.x,
                        y: q.region.y,
                    },
                    q.grain,
                )
            }
        }
    }
}

pub(super) struct AnalyzeSample {
    pub document: u64,
    pub digest: SourceDigest,
    pub selection: LayerDecodeSelection,
    pub output: u64,
    pub read: NativeRead,
}

impl Session {
    /// Returns the verified scan result for the current comparison.
    #[must_use]
    pub fn first_difference(&self) -> Option<&ScanResult> {
        let result = self.difference.result.as_deref()?;
        let Status::Ready(compared) = self.compare.status() else {
            return None;
        };
        // The result checks the files that its scan read.
        (compared.identity().as_ref() == Some(&result.identity)
            && !self
                .changed_files
                .changed(&result.identity, &self.difference.files, 0))
        .then_some(result)
    }

    pub(crate) fn first_difference_applies(&self, result: &ScanResult) -> bool {
        self.difference_request()
            .is_ok_and(|request| result.applies(&request))
    }

    pub(super) fn restore_first_difference(&mut self, saved: Option<ScanResult>) {
        self.difference_worker = None;
        self.difference = Difference {
            restored: saved.map(Box::new),
            ..Difference::default()
        };
    }

    pub(crate) fn difference_request(&self) -> Result<ScanRequest, String> {
        let Status::Ready(compared) = self.compare.status() else {
            return Err("Choose two inputs and complete the comparison.".into());
        };
        ScanRequest::of(compared).map_err(|why| why.to_string())
    }

    pub(crate) fn difference_job(&self) -> Option<Job<'_>> {
        Some(Job {
            state: self.difference.state?,
            work: Work::Difference(self.difference.message.as_str()),
        })
    }

    pub(crate) fn difference_message(&self) -> &str {
        &self.difference.message
    }

    pub(crate) const fn can_return_to_comparison(&self) -> bool {
        self.difference.return_from_side.is_some() || self.semantic.returning.is_some()
    }

    pub(crate) const fn mismatch_analysis_side(&self) -> Option<Side> {
        self.difference.return_from_side
    }

    /// Starts a first-difference job for the current comparison.
    pub fn find_first_difference(&mut self) -> Outcome {
        if self.shut_down || self.difference_worker.is_some() {
            return Outcome::nothing();
        }
        let Ok(request) = self.difference_request() else {
            return Outcome::nothing();
        };
        self.difference.restored = None;
        self.start_difference(request)
    }

    fn start_difference(&mut self, request: ScanRequest) -> Outcome {
        self.difference.result = None;
        self.difference.since = self.changed_files.start();
        self.difference.files = match self.compare.status() {
            Status::Ready(compared) => compared.files(),
            _ => SideFiles::default(),
        };
        self.difference.identity = Some(request.metrics.identity.clone());
        let message = if self.difference.rechecking.is_some() {
            "Studio checks the saved result."
        } else {
            "Studio scans the matched outputs."
        };
        self.set_difference_state(State::Running, message.into());
        let spawn = self.difference_workers_started;
        self.difference_workers_started += 1;
        let worker = self
            .spawn_as(Role::Inspect, Route::Difference(spawn))
            .and_then(|mut worker| {
                worker
                    .send(
                        SCAN,
                        Command::CompareScan {
                            request: Box::new(request),
                        },
                    )
                    .map_err(|why| format!("Cannot send the scan request. {why}"))?;
                Ok(worker)
            });
        match worker {
            Ok(worker) => self.difference_worker = Some((spawn, worker)),
            Err(why) => self.set_difference_state(State::Interrupted, why),
        }
        difference_update()
    }

    /// Requests cancellation of the first-difference job.
    pub fn stop_first_difference(&mut self) -> Outcome {
        if self.difference.state != Some(State::Running) {
            return Outcome::nothing();
        }
        let Some((_, worker)) = &mut self.difference_worker else {
            return Outcome::nothing();
        };
        if let Err(why) = worker.send(CANCEL, Command::CompareScanCancel { scan: SCAN }) {
            self.difference_worker = None;
            self.set_difference_state(State::Interrupted, format!("Cannot stop the scan. {why}"));
        } else {
            self.set_difference_state(State::Cancelling, "Studio stops the scan.".into());
        }
        difference_update()
    }

    pub(super) fn deliver_difference(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        if self
            .difference_worker
            .as_ref()
            .is_none_or(|(current, _)| *current != spawn)
        {
            return Outcome::nothing();
        }
        match delivery {
            Delivery::Event(envelope) if envelope.request_id == SCAN => match envelope.body {
                Event::CompareScanProgress {
                    scanned_pairs,
                    scanned_samples,
                } if self.difference.state == Some(State::Running) => {
                    self.difference.message =
                        format!("Compared {scanned_pairs} pairs and {scanned_samples} samples.");
                }
                Event::CompareScanned { end, files } => {
                    return self.finish_difference(end, &files);
                }
                Event::Error { message, .. } => {
                    self.difference_worker = None;
                    self.set_difference_state(State::Failed, message);
                }
                _ => return Outcome::nothing(),
            },
            Delivery::Ended(ending) => {
                self.difference_worker = None;
                self.set_difference_state(State::Interrupted, ending_text(&ending));
            }
            _ => return Outcome::nothing(),
        }
        difference_update()
    }

    /// The scan ended. A scan that found a changed input is a report about
    /// its files, also when the user stopped it before the end came. `read`
    /// are the canonical paths of the files that the scan read.
    pub(super) fn finish_difference(&mut self, end: ScanEnd, read: &SideFiles) -> Outcome {
        let changed = matches!(
            end,
            ScanEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                ..
            }
        )
        .then(|| self.difference.identity.clone())
        .flatten();
        let mut outcome = self.end_difference(end, read);
        if let Some(identity) = changed {
            let files = self.difference.files.clone();
            let since = self.difference.since;
            outcome.merge(self.files_changed(&identity, (&files, read), since));
        }
        outcome
    }

    fn end_difference(&mut self, end: ScanEnd, read: &SideFiles) -> Outcome {
        self.difference_worker = None;
        let rechecking = self.difference.rechecking.take();
        let applies =
            matches!(&end, ScanEnd::Verified { result } if self.first_difference_applies(result));
        // A path named another file when the scan read it than when the
        // scan started. The result is of that file, not of the comparison.
        let moved = *read != self.difference.files;
        let mut outcome = Outcome::nothing();
        if let (true, ScanEnd::Verified { result }) = (applies, &end) {
            // The scan verified its files, also when a saved result differs
            // or the user stopped the scan before its end came.
            self.changed_files
                .verify_identity(&result.identity, read, self.difference.since);
            outcome = self.sync_evidence();
        }
        if self.difference.state == Some(State::Cancelling) {
            self.set_difference_state(State::Cancelled, "The scan stopped.".into());
            outcome.merge(difference_update());
            return outcome;
        }
        match end {
            ScanEnd::Verified { .. } if moved => {
                self.set_difference_state(
                    State::Failed,
                    "A file of the comparison is not the file that the scan read. Read the comparison again, then scan again.".into(),
                );
                outcome.merge(difference_update());
                outcome
            }
            ScanEnd::Verified { result } if applies => {
                if rechecking.as_ref().is_some_and(|saved| **saved != *result) {
                    self.set_difference_state(
                        State::Stopped,
                        "The saved result does not match the scan. Use Find First Difference to scan again.".into(),
                    );
                    outcome.merge(difference_update());
                    return outcome;
                }
                let sample = match result.outcome {
                    ScanOutcome::FirstMismatch { sample } => Some(sample),
                    _ => None,
                };
                self.accept_difference(result);
                outcome.merge(difference_update());
                if self.state.workspace() == Workspace::Compare
                    && let Some(sample) = sample
                {
                    outcome.merge(self.select_mismatch_sample(
                        Position {
                            a: Some(sample.output_a),
                            b: Some(sample.output_b),
                        },
                        sample.point,
                        rechecking.is_none(),
                    ));
                }
                outcome
            }
            ScanEnd::Verified { .. } => {
                self.set_difference_state(
                    State::Failed,
                    "The result does not apply to this comparison. Scan again.".into(),
                );
                difference_update()
            }
            ScanEnd::Cancelled => {
                self.set_difference_state(State::Cancelled, "The scan stopped.".into());
                difference_update()
            }
            ScanEnd::Failed { message, .. } => {
                self.set_difference_state(State::Failed, message);
                difference_update()
            }
        }
    }

    fn accept_difference(&mut self, result: Box<ScanResult>) {
        let coverage = result.coverage;
        let conclusion = match &result.outcome {
            ScanOutcome::FirstMismatch { sample } => format!(
                "First differing output sample. A output {}, B output {} (zero-based). {:?} ({}, {}). A {}, B {}, B−A {:+}.",
                sample.output_a,
                sample.output_b,
                sample.point.plane,
                sample.point.x,
                sample.point.y,
                sample.a,
                sample.b,
                sample.delta,
            ),
            ScanOutcome::NoMismatch => "No difference in the verified scope.".into(),
            ScanOutcome::Unmatched => {
                "No difference in the matched pairs. Some outputs have no match.".into()
            }
        };
        self.set_difference_state(State::Completed, format!(
            "{conclusion} Compared {} of {} pairs in full and {} samples. Unmatched outputs: A {}, B {}.",
            result.scanned_pairs, coverage.pairs, result.scanned_samples, coverage.only_a, coverage.only_b,
        ));
        self.difference.identity = Some(result.identity.clone());
        self.difference.result = Some(result);
    }

    pub(super) fn set_difference_state(&mut self, state: State, message: String) {
        if !state.is_active() {
            self.difference.rechecking = None;
        }
        self.difference.state = Some(state);
        self.difference.message = message;
    }

    pub(super) fn sync_first_difference(&mut self) -> Outcome {
        let compared = match self.compare.status() {
            Status::Ready(compared) => compared.identity(),
            _ => None,
        };
        // A running scan verifies its files at its end. Only a report after
        // its start stops it. The scan and its result check the files that
        // the scan reads.
        let files = &self.difference.files;
        let since = if self.difference.result.is_some() {
            0
        } else {
            self.difference.since
        };
        let identity = compared
            .clone()
            .filter(|identity| !self.changed_files.changed(identity, files, since));
        let mut outcome = Outcome::nothing();
        if self.difference.identity.is_some() && self.difference.identity != identity {
            // A changed file keeps the way back from Analyze to the same
            // comparison, and the result: a read that verifies the same
            // bytes again gives it back.
            let message = if compared.is_some() && self.difference.identity == compared {
                "A file changed after Studio read it. Read the comparison again."
            } else {
                self.difference.return_from_side = None;
                self.difference.result = None;
                "The comparison changed. Scan again."
            };
            self.difference_worker = None;
            self.difference.identity = None;
            self.difference.rechecking = None;
            self.difference.sample = None;
            self.set_difference_state(State::Stopped, message.into());
            outcome.compare = true;
        } else if self.difference.identity.is_none()
            && let Some(result) = self.difference.result.take()
        {
            // A kept result that a changed file hid.
            if identity.as_ref() == Some(&result.identity) {
                self.accept_difference(result);
                outcome.compare = true;
            } else if compared.as_ref() == Some(&result.identity) {
                self.difference.result = Some(result);
            } else {
                // Back to Compare would open another pair.
                self.difference.return_from_side = None;
                self.set_difference_state(
                    State::Stopped,
                    "The comparison changed. Scan again.".into(),
                );
                outcome.compare = true;
            }
        }

        if !matches!(self.compare.status(), Status::Reading(_))
            && let Some(result) = self.difference.restored.take()
        {
            if let Ok(request) = self.difference_request()
                && result.applies(&request)
            {
                self.difference.rechecking = Some(result);
                outcome.merge(self.start_difference(request));
            } else {
                self.set_difference_state(
                    State::Stopped,
                    "The saved result does not apply to these inputs. Scan again.".into(),
                );
            }
            outcome.compare = true;
        }
        outcome
    }

    /// Selects the exact row, plane, and sample of the current result.
    pub fn jump_to_first_difference(&mut self) -> Outcome {
        let Some(result) = self.first_difference() else {
            return Outcome::nothing();
        };
        let ScanOutcome::FirstMismatch { sample } = result.outcome else {
            return Outcome::nothing();
        };
        self.select_mismatch_sample(
            Position {
                a: Some(sample.output_a),
                b: Some(sample.output_b),
            },
            sample.point,
            true,
        )
    }

    pub(super) fn jump_to_mismatch(&mut self, saved: &ScanResult) -> Outcome {
        let ScanOutcome::FirstMismatch { sample } = saved.outcome else {
            return Outcome::nothing();
        };
        if self.first_difference() != Some(saved) {
            return Outcome::nothing();
        }
        self.select_mismatch_sample(
            Position {
                a: Some(sample.output_a),
                b: Some(sample.output_b),
            },
            sample.point,
            true,
        )
    }

    pub(crate) fn can_analyze_mismatch(&self, side: Side) -> bool {
        matches!(
            self.first_difference().map(|result| &result.outcome),
            Some(ScanOutcome::FirstMismatch { .. })
        ) && self.compared_stream(side).is_some()
    }

    /// Opens the output and sample of the specified AV2 side in Analyze.
    pub fn analyze_mismatch(&mut self, side: Side, now: Instant) -> Outcome {
        if !self.can_analyze_mismatch(side) {
            return Outcome::nothing();
        }
        let Some(result) = self.first_difference() else {
            return Outcome::nothing();
        };
        let ScanOutcome::FirstMismatch { sample } = result.outcome else {
            return Outcome::nothing();
        };
        let output = match side {
            Side::A => sample.output_a,
            Side::B => sample.output_b,
        };
        let location = (sample.point, result.identity.grain);
        self.difference.return_from_side = Some(side);
        let mut outcome = self.analyze_compared_at(side, output, Some(location), now);
        outcome.compare = true;
        outcome
    }

    /// Returns to Compare after inspecting a difference in Analyze.
    pub fn return_to_mismatch_comparison(&mut self, now: Instant) -> Outcome {
        if !self.can_return_to_comparison() {
            return Outcome::nothing();
        }
        self.leave_mismatch_analysis();
        let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now);
        outcome.compare = true;
        outcome
    }

    pub(super) fn leave_mismatch_analysis(&mut self) {
        self.semantic.returning = None;
        self.difference.sample = None;
        self.difference.jump = None;
        self.difference.return_from_side = None;
    }

    pub(super) const fn take_difference_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.difference.dirty, false)
    }

    /// The user navigated in Analyze. From now on, another output than the
    /// output of the jump is an output that the user went to.
    pub(super) const fn mismatch_navigated(&mut self) {
        self.difference.arrived = true;
    }

    /// Follows the document and the output that Analyze shows or goes to.
    /// When Analyze leaves the output of the jump after it showed it or the
    /// user navigated, the sample and the pick of the mismatch are of an
    /// output that the user left: the pick must not come back with that
    /// output. A step that the preview clamps, or a pick of the current
    /// output, keeps them. Every path that changes the output comes here
    /// before the overlay sync: inputs, the filmstrip and the answers of
    /// the engine, a timeline locate answer among them.
    fn follow_mismatch_output(&mut self) {
        let Some((document, output)) = self.difference.jump else {
            return;
        };
        let shown = (
            self.analysis.shown().map(crate::analysis::Document::id),
            self.preview.active_output_ordinal(),
        );
        if shown == (Some(document), Some(output)) {
            self.difference.arrived = true;
        } else if self.difference.arrived {
            self.difference.jump = None;
            self.difference.sample = None;
            let effects = self.analysis.forget_held_pick();
            self.send_inspect(effects);
        }
    }

    pub(super) fn set_mismatch_analysis_sample(&mut self, sample: AnalyzeSample) {
        self.difference.jump = Some((sample.document, sample.output));
        self.difference.arrived = false;
        self.difference.sample = Some(sample);
    }

    pub(super) fn sync_mismatch_analysis_sample(&mut self) {
        self.follow_mismatch_output();
        let Some(sample) = self.difference.sample.as_ref() else {
            return;
        };
        let Some(document) = self
            .analysis
            .shown()
            .filter(|doc| doc.id() == sample.document)
        else {
            return;
        };
        let (point, grain) = sample.read.origin();
        if document.digest() != Some(&sample.digest)
            || document.layer_decode_selection() != sample.selection
            || document
                .timeline()
                .selection()
                .and_then(|selection| selection.output_ordinal)
                != Some(sample.output)
            || !self
                .preview
                .shows_mismatch_sample(sample.document, sample.output, point, grain)
        {
            return;
        }
        let document = sample.document;
        if let Some(AnalyzeSample {
            read: NativeRead::Scope(location),
            ..
        }) = self.difference.sample.take()
        {
            let effects = self
                .analysis
                .input(crate::analysis::Input::ChooseInspectDetail(
                    crate::analysis::InspectDetail::Scopes.as_index(),
                ));
            self.send_inspect(effects);
            let effects = self
                .preview
                .start_scope(location.query.region, Some(location));
            self.send_preview(effects);
            return;
        }
        let picture = self.preview.block_picture();
        let effects = self.preview.input(crate::preview::Input::ReadSample {
            x: Some(point.x),
            y: Some(point.y),
        });
        self.send_preview(effects);
        let view = self.preview.history_view(document);
        let effects = self.analysis.select_mismatch_block(picture, point, view);
        self.send_inspect(effects);
    }
}

fn difference_update() -> Outcome {
    Outcome {
        compare: true,
        ..Outcome::nothing()
    }
}

pub(super) const fn plane_surface(plane: SamplePlane) -> studio_domain::preview::PictureSurface {
    use studio_domain::preview::PictureSurface;
    match plane {
        SamplePlane::Y => PictureSurface::Y,
        SamplePlane::U => PictureSurface::U,
        SamplePlane::V => PictureSurface::V,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use studio_domain::analysis::AnalysisFailure;
    use studio_domain::compare::scan::ScanEnd;

    use super::{Session, State, Status};
    use crate::compare::tests::imported_reference_pair;
    use crate::state::AppState;

    /// A scan end that comes after the user stopped the scan still reports
    /// a changed input.
    #[test]
    fn a_stopped_scan_that_found_a_changed_input_reports_it() {
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(|_, _| {}),
            None,
        );
        session.compare = imported_reference_pair();
        let Status::Ready(pair) = session.compare.status() else {
            unreachable!("the pair is ready");
        };
        let identity = pair
            .identity()
            .unwrap_or_else(|| unreachable!("no identity"));
        let files = pair.files();
        let _ = session.find_first_difference();
        session.set_difference_state(State::Cancelling, "Studio stops the scan.".into());
        assert!(!session.changed_files.changed(&identity, &files, 0));
        let _ = session.finish_difference(
            ScanEnd::Failed {
                code: AnalysisFailure::SourceChanged,
                message: "Side B: The file changed.".into(),
            },
            &files,
        );
        assert!(session.changed_files.changed(&identity, &files, 0));
        assert_eq!(
            session.difference_message(),
            "A file changed after Studio read it. Read the comparison again."
        );
    }
}
