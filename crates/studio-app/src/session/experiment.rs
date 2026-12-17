// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The experiment of the session: its preview, its trial jobs in the queue,
//! the measurement of each completed trial, and the links from a trial to
//! Compare, Analyze and Encode.
//!
//! A trial is measured by one inspect process at a time: one reads the
//! pair, then one measures it. Studio measures only while no encode runs,
//! and an encode that starts stops the measurement. The measurement starts
//! again from the beginning later.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use studio_domain::compare::metrics::{PictureFormat, StructuralMetric, VmafRequest};
use studio_domain::compare::{ComparisonSetup, Reference, StreamInput};
use studio_domain::file_key::file_key;
use studio_domain::job::{JobPurpose, JobSpec, Rational, SourceFacts, WirePath};
use studio_domain::preview::SourceRef;
use studio_domain::protocol::{Command, OptionsIdentity};
use studio_domain::settings::{Crf, SpeedPreset};

use super::{Delivery, Intent, Outcome, Role, Route, Session, Workspace, ending_text};
use crate::analysis::OutputTarget;
use crate::compare::{self, SavedComparison, Status};
use crate::experiment::{
    Experiment, Lab, MAX_CRF_VALUES, MAX_PRESET_VALUES, Measuring, Sort, Trial, estimate, lowest,
    parse_values,
};
use crate::free_space;
use crate::metrics::{self, MetricChoice, Phase};
use crate::queue::{ItemId, ItemState};
use crate::recovery::{Disk, FileState, RealDisk};
use crate::state::{RelatedAction, Trials};

/// Something the user did in the experiment panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Show the panel.
    Show,
    /// Close the panel. The experiment goes on.
    Close,
    /// The matrix as typed: the rate factors, then the speed presets.
    Typed(String, String),
    /// Select a quality policy for the next experiment.
    ChooseMetric(MetricChoice),
    /// Select a quality policy by index in the available choices list.
    ChooseMetricIndex(usize),
    /// Queue the previewed trials and run them.
    Queue,
    /// Stop the running trial and the trials that wait.
    Stop,
    /// Run the trials that still wait.
    Continue,
    /// Order the ranked trials.
    Sort(Sort),
    /// Select the trial with this index in the experiment.
    Select(usize),
    /// Move the selection by this number of rows.
    Step(i32),
    /// Choose a series from the anchor or test menu.
    Series {
        /// Select the anchor when true, the test otherwise.
        anchor: bool,
        /// Position in the displayed series list.
        index: usize,
    },
    /// Keep the anchor as a reference for the next experiment.
    KeepAnchor,
    /// Remove the reference from the current view.
    ClearReference,
    /// Select a measured point or an excluded trial in the curve table.
    Point(usize),
    /// Compare the selected point with its source.
    ComparePoint,
    /// Analyze the exact output of the selected point.
    AnalyzePoint,
    /// Open the selected trial in Compare.
    Compare,
    /// Open the selected trial in Analyze.
    Analyze,
    /// Use the selected capture as the first trace.
    PickTraceA,
    /// Compare the selected capture with the first trace.
    PairTraceB,
    /// Clone the settings of the selected trial.
    CloneSettings,
}

/// The trials an experiment would queue, before it is queued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The source and its identity.
    pub source: SourceRef,
    /// Its picture format.
    pub format: PictureFormat,
    /// Constant frame rate from the same probe as the source identity.
    pub frame_rate: Rational,
    /// The codec that checks and encodes the trials.
    pub codec: OptionsIdentity,
    /// The structural policy that each trial will use, when selected.
    pub structural: Option<StructuralMetric>,
    /// The VMAF policy that each trial will use, when selected.
    pub vmaf: Option<VmafRequest>,
    /// The jobs: each speed preset from the fastest, with each rate factor.
    pub jobs: Vec<JobSpec>,
    /// The upper storage estimate of all outputs.
    pub estimate: Option<u64>,
    /// A video-only output leaves other tracks out.
    pub omits: bool,
}

/// The output name of a trial: the source name with its rate factor and
/// speed preset.
fn trial_name(source: &Path, crf: u8, preset: u8, extension: &str) -> PathBuf {
    let mut name = source.file_stem().unwrap_or_default().to_owned();
    name.push(format!("-crf{crf}-p{preset}.{extension}"));
    source.with_file_name(name)
}

impl Session {
    /// The experiment panel.
    #[must_use]
    pub const fn experiment(&self) -> &Lab {
        &self.lab
    }

    /// Whether an inspect process measures a trial, for tests of its lifecycle.
    #[must_use]
    pub const fn experimenting(&self) -> bool {
        self.lab_worker.is_some()
    }

    /// Per-field validation messages for the typed CRF and speed-preset lists,
    /// independent of non-field plan blockers (such as missing source or active
    /// trials).
    #[must_use]
    pub fn experiment_field_errors(&self) -> (Option<String>, Option<String>) {
        let (crfs, presets) = self.lab.typed();
        let crfs_err = parse_values(crfs, "rate factor", Crf::MIN..=Crf::MAX, MAX_CRF_VALUES).err();
        let presets_err = parse_values(
            presets,
            "speed preset",
            0..=SpeedPreset::MAX,
            MAX_PRESET_VALUES,
        )
        .err();
        (crfs_err, presets_err)
    }

    /// The trials that the typed matrix makes for the selected source.
    ///
    /// # Errors
    /// Why no experiment can be queued now.
    pub fn experiment_plan(&self) -> Result<Plan, String> {
        if self.lab.experiment.as_ref().is_some_and(|e| !e.ended()) {
            return Err(
                "The current experiment has trials that wait or run. Stop it or let it end first."
                    .into(),
            );
        }
        if self.lab.measuring.is_some() {
            return Err(
                "Studio measures a trial of the current experiment. Wait, or stop the experiment."
                    .into(),
            );
        }
        let (item, facts) = self.state.experiment_source()?;
        let codec = self
            .state
            .capabilities()
            .and_then(|c| c.options.clone())
            .ok_or("The engine does not describe its encoder options.")?;
        let (crfs, presets) = self.lab.typed();
        let crfs = parse_values(crfs, "rate factor", Crf::MIN..=Crf::MAX, MAX_CRF_VALUES)?;
        let presets = parse_values(
            presets,
            "speed preset",
            0..=SpeedPreset::MAX,
            MAX_PRESET_VALUES,
        )?;
        let base = self.state.option_request();
        let extension = base.base.output.extension();
        let source = SourceRef {
            path: WirePath::from_path(item.source()),
            fingerprint: facts.fingerprint,
            video_stream: facts.video_stream,
        };
        let mut jobs = Vec::with_capacity(crfs.len() * presets.len());
        // The fastest preset first, so the first results come soon.
        for &preset in presets.iter().rev() {
            for &crf in &crfs {
                let mut settings = base.clone();
                settings.base.crf = Crf::new(crf).map_err(|e| e.to_string())?;
                settings.base.preset = SpeedPreset::new(preset).map_err(|e| e.to_string())?;
                let wanted = trial_name(item.source(), crf, preset, extension);
                jobs.push(JobSpec {
                    purpose: JobPurpose::Encode,
                    source: source.path.clone(),
                    fingerprint: facts.fingerprint,
                    video_stream: facts.video_stream,
                    omissions_acknowledged: facts.omissions.any(),
                    destination: WirePath::from_path(&self.state.trial_destination(&wanted)),
                    settings,
                    identity: Some(codec.clone()),
                    pass_artifact: None,
                    pass_digest: None,
                    trace: self.state.trace_request().map(Box::new),
                });
            }
        }
        let format = format_of(facts);
        if let Some(model) = self.lab.next_metric.vmaf() {
            if let Some(reason) = self.metrics.vmaf_unavailable_reason(model) {
                return Err(reason);
            }
            if !model.supports(&format) {
                return Err(format!(
                    "{} requires visible luma of at least {} × {} samples.",
                    model.name(),
                    studio_domain::compare::metrics::VMAF_MINIMUM_LUMA_SIDE,
                    studio_domain::compare::metrics::VMAF_MINIMUM_LUMA_SIDE,
                ));
            }
        }
        Ok(Plan {
            estimate: estimate(&format, facts.frame_count, &jobs),
            frame_rate: facts.frame_rate,
            source,
            format,
            codec,
            structural: self.lab.next_metric.structural(),
            vmaf: self.lab.next_metric.vmaf_request(),
            jobs,
            omits: facts.omissions.any(),
        })
    }

    /// The user did something in the experiment panel.
    pub fn experiment_input(&mut self, input: Input, now: Instant) -> Outcome {
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        self.lab.dirty = true;
        match input {
            Input::Show => {
                self.lab.shown = true;
                self.check_experiment_source();
                let _ = self.check_output_space(true);
            }
            Input::Close => self.lab.shown = false,
            Input::Typed(crfs, presets) => {
                self.lab.typed = (crfs, presets);
                self.lab.notice = None;
            }
            Input::ChooseMetric(choice) => {
                if choice
                    .vmaf()
                    .is_none_or(|model| self.metrics.vmaf_unavailable_reason(model).is_none())
                {
                    self.lab.next_metric = choice;
                }
            }
            Input::ChooseMetricIndex(index) => {
                let choices = MetricChoice::available(self.metrics.vmaf_capability());
                if let Some(&choice) = choices.get(index) {
                    self.lab.next_metric = choice;
                }
            }
            Input::Queue => outcome = self.queue_experiment(now),
            Input::Stop => outcome = self.stop_experiment(now),
            Input::Continue => {
                if let Some(experiment) = &self.lab.experiment {
                    let ids = experiment.pending();
                    outcome = self.dispatch(Intent::Trials(Trials::Run(ids)), now);
                }
            }
            Input::Sort(sort) => self.lab.sort = sort,
            Input::Select(index) => {
                let count = self.lab.experiment.as_ref().map_or(0, |e| e.trials.len());
                if index < count {
                    self.lab.selected = Some(index);
                }
            }
            Input::Step(step) => self.step_trial(step),
            Input::Series { anchor, index } => {
                self.lab.choose_series(anchor, index);
                self.persist_view();
            }
            Input::KeepAnchor => {
                self.lab.keep_anchor();
                self.persist_view();
            }
            Input::ClearReference => {
                self.lab.clear_reference();
                self.persist_view();
            }
            Input::Point(index) => {
                if self.lab.curves.selected != index && self.lab.curve_rows().nth(index).is_some() {
                    self.lab.curves.selected = index;
                    self.persist_view();
                }
            }
            Input::Compare | Input::ComparePoint => {
                outcome = self.compare_trial(now, input == Input::ComparePoint);
            }
            Input::Analyze | Input::AnalyzePoint => {
                outcome = self.analyze_trial(now, input == Input::AnalyzePoint);
            }
            Input::PickTraceA | Input::PairTraceB => {
                outcome = self.pick_trial_trace(input == Input::PairTraceB);
            }
            Input::CloneSettings => {
                if let Ok(item) = self.trial_job() {
                    self.lab.shown = false;
                    outcome = self.dispatch(
                        Intent::PrepareRelated {
                            item,
                            action: RelatedAction::CloneSettings,
                        },
                        now,
                    );
                }
            }
        }
        outcome.experiment = true;
        outcome
    }

    fn queue_experiment(&mut self, now: Instant) -> Outcome {
        let plan = match self.experiment_plan() {
            Ok(plan) => plan,
            Err(error) => {
                self.lab.say(error, true);
                return Outcome::nothing();
            }
        };
        let first = self.state.next_id();
        let mut outcome = self.dispatch(Intent::Trials(Trials::Queue(plan.jobs.clone())), now);
        let trials: Vec<Trial> = self
            .state
            .items()
            .iter()
            .filter(|item| item.id() >= first)
            .filter_map(|item| {
                let job = item
                    .submission()
                    .map(|s| &s.job)
                    .or_else(|| item.attempt().map(|a| &a.job))?;
                Some(Trial {
                    crf: job.settings.base.crf.get(),
                    preset: job.settings.base.preset.get(),
                    item: Some(item.id()),
                    job: job.clone(),
                    outcome: None,
                    metrics: None,
                    lowest: None,
                    unmeasured: None,
                })
            })
            .collect();
        if trials.is_empty() {
            self.lab
                .say("Studio could not queue the trials. Encode says why.", true);
            return outcome;
        }
        let count = trials.len();
        self.lab.start_experiment(Experiment {
            source: plan.source,
            format: plan.format,
            frame_rate: Some(plan.frame_rate),
            codec: plan.codec,
            structural: plan.structural,
            vmaf: plan.vmaf,
            estimate: plan.estimate,
            trials,
        });
        self.lab.selected = None;
        self.lab.sort = Sort::Trial;
        self.lab.source_changed = false;
        // An answer about the replaced experiment does not apply.
        self.lab.source_check += 1;
        self.lab.say(
            format!("Studio queued {count} trials. They run one at a time."),
            false,
        );
        outcome.merge(self.settle_experiment(now));
        self.persist();
        outcome
    }

    fn stop_experiment(&mut self, now: Instant) -> Outcome {
        let Some(experiment) = &mut self.lab.experiment else {
            return Outcome::nothing();
        };
        let pending = experiment.pending();
        let items = self.state.items();
        let waiting: Vec<ItemId> = pending
            .iter()
            .copied()
            .filter(|id| {
                items
                    .iter()
                    .any(|i| i.id() == *id && !i.state().is_active())
            })
            .collect();
        let running = pending
            .iter()
            .any(|id| items.iter().any(|i| i.id() == *id && i.state().is_active()));
        let dropped = experiment.stop(&waiting);
        self.stop_measuring();
        let mut outcome = Outcome::nothing();
        if running {
            outcome.merge(self.dispatch(Intent::CancelRequested, now));
        }
        outcome.merge(self.dispatch(Intent::Trials(Trials::Drop(dropped)), now));
        self.lab.say(
            "You stopped the experiment. The completed trials stay.",
            false,
        );
        self.persist();
        outcome
    }

    fn step_trial(&mut self, step: i32) {
        let Some(experiment) = &self.lab.experiment else {
            return;
        };
        let rows = experiment.rows(self.lab.sort);
        let Some(last) = rows.len().checked_sub(1) else {
            return;
        };
        let at = self
            .lab
            .selected
            .and_then(|selected| rows.iter().position(|row| row.index == selected));
        let target = match (at, step) {
            (_, i32::MAX) => last,
            (_, i32::MIN) | (None, _) => 0,
            (Some(at), step) => at
                .saturating_add_signed(isize::try_from(step).unwrap_or(0))
                .min(last),
        };
        self.lab.selected = Some(rows[target].index);
    }

    /// The list item of the encode job of the selected trial, for Clone
    /// Settings, or why there is none.
    ///
    /// # Errors
    /// The reason, for the user.
    pub fn trial_job(&self) -> Result<ItemId, String> {
        let trial = self.lab.selected_trial().ok_or("Select a trial first.")?;
        let result = trial
            .result()
            .ok_or("The trial did not complete. It has no output.")?;
        let item = self
            .state
            .publisher(result)
            .ok_or("The encode job of this trial is not in the Jobs list.")?;
        match self.state.related_refusal() {
            Some(refusal) => Err(refusal.into()),
            None => Ok(item),
        }
    }

    /// The output of the selected trial for Compare and Analyze, or why
    /// there is none.
    ///
    /// # Errors
    /// The reason, for the user.
    pub fn trial_output(&self) -> Result<&StreamInput, String> {
        let trial = self.lab.selected_trial().ok_or("Select a trial first.")?;
        trial
            .result()
            .ok_or_else(|| "The trial did not complete. It has no output.".into())
    }

    /// Compare: the pair of the trial with its source. A measured trial
    /// opens with its measurement and at its pair with the lowest quality,
    /// once a new read shows the same files.
    fn compare_trial(&mut self, now: Instant, point: bool) -> Outcome {
        let trial = if point {
            self.lab.curve_trial()
        } else {
            self.lab.selected_trial()
        };
        let Some((result, saved, position)) = trial
            .and_then(|trial| Some((trial.result()?.clone(), trial.metrics.clone(), trial.lowest)))
        else {
            return Outcome::nothing();
        };
        self.lab.shown = false;
        let Some(saved) = saved else {
            let mut outcome = self.pair_result(result, now);
            if let Some(choice) = self.lab.experiment.as_ref().map(Experiment::metric_choice) {
                self.metrics.set_policy(choice);
            }
            outcome.compare |= self.metrics.take_dirty();
            return outcome;
        };
        let comparison = SavedComparison {
            setup: ComparisonSetup::new(Reference::EncodeSource, result),
            identity: Some(saved.request.identity.clone()),
            position,
            view: crate::compare::pictures::SavedView::default(),
        };
        self.compare_dialog = None;
        self.compare_pictures.restore(Some(&comparison));
        let effects = self.compare.replace(Some(comparison));
        self.run_compare(effects);
        let effects = self.metrics.replace(Some(saved));
        self.run_metrics(effects);
        let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now);
        self.read_compare_if_shown();
        self.sync_metrics();
        self.persist_view();
        outcome.compare |= self.compare.take_dirty() | self.metrics.take_dirty();
        outcome.merge(self.sync_compare_pictures());
        outcome
    }

    /// Analyze: the output of the trial. A measured trial selects its
    /// output with the lowest quality, once a read shows the same file.
    fn analyze_trial(&mut self, now: Instant, point: bool) -> Outcome {
        let trial = if point {
            self.lab.curve_trial()
        } else {
            self.lab.selected_trial()
        };
        let Some((trial, result)) = trial.and_then(|t| Some((t, t.result()?))) else {
            return Outcome::nothing();
        };
        let Ok(path) = result.path.to_path_buf() else {
            return Outcome::nothing();
        };
        let published = result.encode.as_ref().and_then(|e| e.file.as_ref());
        let target = trial_target(trial, result);
        let Some(digest) = trial_digest(trial) else {
            self.lab.say(
                "Studio cannot verify this trial. The output has no saved digest. To inspect the file separately, open it in Analyze.",
                true,
            );
            return Outcome::nothing();
        };
        match self
            .analysis
            .open_trial_file(path, published, digest, target)
        {
            Ok(effects) => self.send_inspect(effects),
            Err(why) => {
                self.lab.say(why, true);
                return Outcome::nothing();
            }
        }
        self.lab.shown = false;
        let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now);
        self.persist_view();
        self.sync_analysis_preview();
        self.sync_block_overlay();
        outcome.analysis |= self.analysis.take_dirty();
        outcome.preview = self.preview.take_dirty();
        outcome
    }

    /// Records the outcome of each trial that ended, and starts or stops a
    /// measurement. Every dispatch calls this.
    pub(super) fn settle_experiment(&mut self, now: Instant) -> Outcome {
        let Some(experiment) = &mut self.lab.experiment else {
            return Outcome::nothing();
        };
        let mut changed = experiment.follow(self.state.items(), now);
        let idle = self.job.is_none()
            && self.encode_save.is_none()
            && !self.state.running()
            && self.state.active().is_none();
        if !idle && self.lab.measuring.is_some() {
            self.stop_measuring();
            changed = true;
        }
        if idle && self.lab.measuring.is_none() {
            let vmaf_known = self.metrics.vmaf_capability().is_some();
            let next = self.lab.experiment.as_ref().and_then(|e| {
                // Wait for the engine handshake before attempting a pending VMAF trial.
                if e.vmaf.is_some() && !vmaf_known {
                    return None;
                }
                let trial = e.next_to_measure()?;
                Some((trial, e.trials[trial].result()?.clone(), e.metric_choice()))
            });
            if let Some((trial, result, choice)) = next {
                let mut measuring = Measuring {
                    trial,
                    ..Measuring::default()
                };
                measuring
                    .metrics
                    .set_vmaf_capability(self.metrics.vmaf_capability().cloned());
                measuring.metrics.set_policy(choice);
                let effects = measuring.compare.pair_encode(result);
                self.lab.measuring = Some(measuring);
                self.run_trial_read(effects, now);
                changed = true;
            }
        }
        if changed {
            self.lab.dirty = true;
            self.persist();
        }
        Outcome {
            experiment: changed,
            ..Outcome::nothing()
        }
    }

    fn stop_measuring(&mut self) {
        // Dropping the process ends its input. It stops and exits.
        self.lab_worker = None;
        self.lab.measuring = None;
        self.lab.dirty = true;
    }

    fn spawn_lab(&mut self) -> Result<(), String> {
        self.lab_worker = None;
        let spawn = self.lab_workers_started;
        self.lab_workers_started += 1;
        let worker = self.spawn_as(Role::Inspect, Route::Experiment(spawn))?;
        self.lab_worker = Some((spawn, worker));
        Ok(())
    }

    fn send_lab(&mut self, id: u64, command: Command) -> Result<(), String> {
        match &mut self.lab_worker {
            Some((_, worker)) => worker
                .send(id, command)
                .map_err(|error| format!("Cannot send the request. {error}")),
            None => Err("The engine process is not running.".into()),
        }
    }

    /// Carries out what the read of the pair asked for, then measures the
    /// pair once it is read.
    fn run_trial_read(&mut self, effects: Vec<compare::Effect>, now: Instant) {
        for effect in effects {
            let sent = match effect {
                compare::Effect::Read(requests) => {
                    let ticket = self.changed_files.start();
                    if let Some(measuring) = &mut self.lab.measuring {
                        measuring.compare.read_started(ticket);
                    }
                    self.spawn_lab().and_then(|()| {
                        requests.into_iter().try_for_each(|(id, input)| {
                            self.send_lab(id, Command::CompareDescribe { input })
                        })
                    })
                }
                compare::Effect::Stop => {
                    self.lab_worker = None;
                    Ok(())
                }
                // A trial read writes to the one record, as a Compare read does.
                effect @ (compare::Effect::Verified { .. } | compare::Effect::Changed { .. }) => {
                    self.compare_found(&effect);
                    Ok(())
                }
            };
            if let Err(error) = sent {
                self.end_measuring(Err(error), now);
                return;
            }
        }
        let Some(measuring) = &mut self.lab.measuring else {
            return;
        };
        let effects = match measuring.compare.status() {
            Status::Ready(session) => match measuring
                .metrics
                .measure_with(session, &mut self.changed_files)
            {
                Ok(effects) => effects,
                Err(refusal) => {
                    self.end_measuring(Err(refusal.to_string()), now);
                    return;
                }
            },
            Status::Failed { message, .. } => {
                let message = message.to_owned();
                self.end_measuring(Err(message), now);
                return;
            }
            Status::Empty(_) | Status::Reading(_) => return,
        };
        if effects.is_empty() {
            self.end_measuring(
                Err("Studio cannot measure this pair. Compare says why.".into()),
                now,
            );
            return;
        }
        for effect in effects {
            let sent = match effect {
                metrics::Effect::Start(id, command) => {
                    self.spawn_lab().and_then(|()| self.send_lab(id, *command))
                }
                metrics::Effect::Send(id, command) => self.send_lab(id, *command),
                metrics::Effect::Stop => Ok(()),
            };
            if let Err(error) = sent {
                self.end_measuring(Err(error), now);
                return;
            }
        }
    }

    /// Ends the measurement of a measured pair or of a pair that Studio
    /// cannot measure, then starts the next one.
    fn end_measuring(&mut self, result: Result<(), String>, now: Instant) {
        let Some(measuring) = self.lab.measuring.take() else {
            return;
        };
        self.lab_worker = None;
        // The scores of a file that changed are not the scores of the trial.
        let changed = measuring
            .metrics
            .measurement()
            .is_some_and(|m| super::evidence::measurement_end(&mut self.changed_files, m));
        if let Some(trial) = self
            .lab
            .experiment
            .as_mut()
            .and_then(|e| e.trials.get_mut(measuring.trial))
        {
            match result {
                Ok(()) if changed => {
                    trial.unmeasured = Some(
                        "A file of the trial changed after Studio read it. Studio did not \
                         record the scores."
                            .into(),
                    );
                }
                Ok(()) => {
                    trial.metrics = measuring.metrics.saved().cloned();
                    trial.lowest = measuring
                        .metrics
                        .measurement()
                        .and_then(|m| lowest(m.rows(), m.request()));
                    if trial.metrics.is_none() {
                        trial.unmeasured = Some("The measurement did not end.".into());
                    }
                }
                Err(message) => trial.unmeasured = Some(message),
            }
        }
        self.lab.dirty = true;
        self.persist();
        let _ = self.settle_experiment(now);
    }

    /// One delivery from the process that measures a trial.
    pub(super) fn deliver_experiment(
        &mut self,
        spawn: u64,
        delivery: Delivery,
        now: Instant,
    ) -> Outcome {
        if self
            .lab_worker
            .as_ref()
            .is_none_or(|(current, _)| *current != spawn)
        {
            return Outcome::nothing();
        }
        let Some(measuring) = &mut self.lab.measuring else {
            return Outcome::nothing();
        };
        let reading = measuring.compare.running().is_some();
        match delivery {
            Delivery::Event(envelope) if reading => {
                let effects = measuring.compare.event(envelope.request_id, envelope.body);
                self.run_trial_read(effects, now);
            }
            Delivery::Event(envelope) => {
                let _ = measuring.metrics.event(envelope.request_id, envelope.body);
                self.measured(now);
            }
            Delivery::Ended(ending) if reading => {
                self.lab_worker = None;
                let effects = measuring
                    .compare
                    .stop(crate::compare::StopCause::Engine(&ending_text(&ending)));
                self.run_trial_read(effects, now);
            }
            Delivery::Ended(ending) => {
                self.lab_worker = None;
                measuring.metrics.interrupted(&ending_text(&ending));
                self.measured(now);
            }
            _ => return Outcome::nothing(),
        }
        Outcome {
            experiment: self.lab.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// Ends the measurement once the engine ended it or stopped.
    fn measured(&mut self, now: Instant) {
        let phase = self
            .lab
            .measuring
            .as_ref()
            .and_then(|m| m.metrics.measurement())
            .map(|m| m.phase().clone());
        match phase {
            Some(Phase::Ended(_)) => self.end_measuring(Ok(()), now),
            Some(Phase::Interrupted(message)) => self.end_measuring(Err(message), now),
            Some(Phase::Running | Phase::Stopping) => {}
            None => self.end_measuring(Err("The measurement did not start.".into()), now),
        }
    }

    /// An investigation file brought `experiment`. It replaces the current
    /// one unless that one has trials that wait or run. Returns what to say.
    pub(super) fn experiment_opened(
        &mut self,
        experiment: Option<Experiment>,
        curves: Option<crate::experiment::Selection>,
    ) -> Option<String> {
        let mut experiment = experiment?;
        if self.lab.experiment.as_ref().is_some_and(|e| !e.ended()) {
            return Some(
                "Studio kept the current experiment, because its trials wait or run. Stop it \
                 and open the file again to see the experiment of the file."
                    .into(),
            );
        }
        self.stop_measuring();
        // A file saved while trials ran holds trials without an outcome, and a
        // trial of a file has no queue item. They end as not run before the
        // copy that the file holds is kept, so the next Open does not ask.
        experiment.follow(&[], Instant::now());
        self.lab.next_metric = experiment.metric_choice();
        self.lab.filed = Some(experiment.clone());
        self.lab.experiment = Some(experiment);
        self.lab.selected = None;
        self.lab.curves = curves.unwrap_or_default();
        self.lab.filed_curves = self.lab.saved_curves().cloned();
        self.lab.sort = Sort::Trial;
        self.lab.notice = None;
        self.lab.source_changed = false;
        self.check_experiment_source();
        Some("The experiment of the file shows its recorded results. Studio checks each file again before Compare or Analyze shows it.".into())
    }

    /// Checks on another thread that the source file still has the size
    /// and the modification time of the experiment, as a job preflight
    /// checks it. [`Self::experiment_source_checked`] takes the answer.
    pub(super) fn check_experiment_source(&mut self) {
        // An answer of an earlier check does not apply, even without a new one.
        self.lab.source_check += 1;
        let Some(path) = self
            .lab
            .experiment
            .as_ref()
            .and_then(|e| e.source.path.to_path_buf().ok())
        else {
            return;
        };
        let check = self.lab.source_check;
        self.lab.source_started = self.changed_files.start();
        let post = Arc::clone(&self.post);
        // A file on a slow or network disk must not stop the window. Without
        // a thread the mark stays as it was, and the next show checks again.
        let _ = crate::file_task::thread()
            .name("experiment-source-check".into())
            .spawn(move || {
                let (found, file) = check_source(&path);
                post(
                    Route::ExperimentSource(check),
                    Delivery::Fingerprint(found, file),
                );
            });
    }

    /// The answer of check `check`: a missing file or another identity
    /// marks the experiment. Its results stay. A file that Studio cannot
    /// read changes nothing: it is not a change, and the next check asks
    /// again.
    ///
    /// The mark compares the file with the experiment. The report to the
    /// record compares the file at its canonical path with the file that
    /// the last verifying read of that file found, or the experiment before
    /// one: a new file is a report also while the mark shows, and the file
    /// that Compare accepted is not. A read that verified the file after
    /// the check started can have found a later file than the check, so the
    /// check does not report then. A path that names no file hides the
    /// evidence of the path.
    pub(super) fn experiment_source_checked(&mut self, check: u64, delivery: Delivery) -> Outcome {
        let (Delivery::Fingerprint(found, file), Some(experiment)) =
            (delivery, &self.lab.experiment)
        else {
            return Outcome::nothing();
        };
        if check != self.lab.source_check {
            return Outcome::nothing();
        }
        let found = match found {
            FileState::File(fingerprint) => Some(fingerprint),
            FileState::Gone => None,
            FileState::Unreadable => return Outcome::nothing(),
        };
        let changed = found != Some(experiment.source.fingerprint);
        let path = experiment.source.path.clone();
        let started = self.lab.source_started;
        match &file {
            Some(file) => {
                // The path names `file` now, also when the file has a
                // report or did not change.
                self.changed_files.resolved(&path, Some(file), started);
                // A report stands until a read verifies the file again.
                if self.changed_files.reported(file) {
                    return self.experiment_marked(changed);
                }
                let verification = self.changed_files.last_verification(file);
                let older = verification.is_some_and(|(ended, _)| ended > started);
                let accepted =
                    verification.map_or(experiment.source.fingerprint, |(_, found)| found);
                if !older && found != Some(accepted) {
                    // The record hides the Compare evidence of the file until
                    // a read verifies it again. The check compared the file
                    // with its own verification, or else with the
                    // experiment, which is about the file that the path
                    // named.
                    let expected = verification.is_some().then_some(file);
                    self.changed_files
                        .observe(&path, Some(file), expected, started);
                }
            }
            None if !self.changed_files.path_reported(&path) => {
                self.changed_files.resolved(&path, None, started);
            }
            None => {}
        }
        self.experiment_marked(changed)
    }

    /// Shows whether the source of the experiment changed.
    fn experiment_marked(&mut self, changed: bool) -> Outcome {
        if changed == self.lab.source_changed {
            return Outcome::nothing();
        }
        self.lab.source_changed = changed;
        self.lab.dirty = true;
        Outcome {
            experiment: self.lab.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// While the panel shows, checks on another thread the free space of
    /// the folder that the trial outputs go to: on each show (`again`), and
    /// when the selected source moves the outputs to another folder.
    /// [`Self::output_space_checked`] takes the answer. Returns whether the
    /// panel changed.
    pub(super) fn check_output_space(&mut self, again: bool) -> bool {
        if !self.lab.shown {
            return false;
        }
        // The trial outputs go next to the source.
        let folder = self.state.experiment_source().ok().and_then(|(item, _)| {
            let parent = item.source().parent()?;
            Some(if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            })
        });
        if !again && self.lab.space.as_ref().map(|(shown, _)| shown) == folder.as_ref() {
            return false;
        }
        // An answer of an earlier check does not apply.
        self.lab.space_check += 1;
        self.lab.dirty = true;
        let Some(folder) = folder else {
            self.lab.space = None;
            return true;
        };
        self.lab.space = Some((folder.clone(), None));
        let check = self.lab.space_check;
        let post = Arc::clone(&self.post);
        let path = folder.clone();
        // A slow or network disk must not stop the window.
        let spawned = crate::file_task::thread()
            .name("experiment-space-check".into())
            .spawn(move || {
                let found = free_space::available_bytes(&path).map_err(|e| e.to_string());
                post(Route::ExperimentSpace(check), Delivery::FreeSpace(found));
            });
        if let Err(error) = spawned {
            self.lab.space = Some((
                folder,
                Some(Err(format!("Studio could not start the check. {error}"))),
            ));
        }
        true
    }

    /// The answer of free-space check `check`.
    pub(super) fn output_space_checked(&mut self, check: u64, delivery: Delivery) -> Outcome {
        let (Delivery::FreeSpace(found), Some((_, answer))) = (delivery, &mut self.lab.space)
        else {
            return Outcome::nothing();
        };
        if check != self.lab.space_check {
            return Outcome::nothing();
        }
        *answer = Some(found);
        self.lab.dirty = true;
        Outcome {
            experiment: self.lab.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// Whether the items of the experiment wait.
    #[must_use]
    pub fn experiment_waits(&self) -> bool {
        self.lab.experiment.as_ref().is_some_and(|e| {
            e.pending().iter().any(|id| {
                self.state
                    .items()
                    .iter()
                    .any(|i| i.id() == *id && i.state() == ItemState::Waiting)
            })
        })
    }
}

fn trial_target(trial: &Trial, result: &StreamInput) -> Option<OutputTarget> {
    let side = &trial.metrics.as_ref()?.request.identity.b;
    Some(OutputTarget::new(
        trial.lowest?.b?,
        result.selection,
        side.fingerprint,
        side.digest.clone(),
    ))
}

// A saved trial can have neither a queue item nor a measured frame.
fn trial_digest(trial: &Trial) -> Option<studio_domain::analysis::SourceDigest> {
    trial
        .metrics
        .as_ref()
        .and_then(|m| m.request.identity.b.digest.as_ref())
        .or_else(|| Some(&trial.result()?.encode.as_ref()?.file.as_ref()?.digest))
        .cloned()
}

/// What the file at `path` is now, and its key, by the rule of the engine
/// reads. The check reads the file at the key, so what it found is about
/// that file.
fn check_source(path: &Path) -> (FileState, Option<WirePath>) {
    match file_key(path, fs::canonicalize(path), || fs::metadata(path).is_ok()) {
        Ok(file) => (
            RealDisk.fingerprint(&file),
            Some(WirePath::from_path(&file)),
        ),
        Err(error) => (source_check_error(&error), None),
    }
}

/// What a path that does not resolve says about the file: a missing path,
/// or one with a file in place of a folder, names no file. Any other error
/// leaves the file unreadable.
fn source_check_error(error: &io::Error) -> FileState {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => FileState::Gone,
        _ => FileState::Unreadable,
    }
}

fn format_of(facts: &SourceFacts) -> PictureFormat {
    PictureFormat {
        width: facts.width,
        height: facts.height,
        bit_depth: facts.bit_depth,
        chroma: facts.chroma,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::{Input, Session};
    use crate::compare::Status;
    use crate::experiment::{Experiment, TrialOutcome};
    use crate::state::AppState;
    use crate::testing::Scratch;
    use crate::workspace::Workspace;

    fn session(experiment: Option<Experiment>) -> Session {
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(|_, _| {}),
            None,
        );
        session.lab.experiment = experiment;
        session
    }

    #[test]
    fn a_single_series_cannot_move_to_the_test_column() {
        let dir = Scratch::new("one-series");
        let e = crate::experiment::tests::sample(&dir.0);
        let mut s = session(Some(e.clone()));
        let _ = s.experiment_input(
            Input::Series {
                anchor: false,
                index: 0,
            },
            Instant::now(),
        );
        assert_eq!(s.lab.curve_trial(), Some(&e.trials[0]));
        assert!(s.lab.curve_rows().all(|(anchor, _, _)| anchor));
        assert_eq!(s.investigation_snapshot().view.curves, None);
    }

    #[test]
    fn the_original_pair_and_first_point_keep_both_earlier_file_formats()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = Scratch::new("original-pair");
        let mut s = session(Some(crate::experiment::tests::curves(&dir.0, 800)));
        for (step, (index, edited)) in [(0, false), (3, true), (0, false)].into_iter().enumerate() {
            let _ = s.experiment_input(Input::Point(index), Instant::now());
            let snapshot = s.investigation_snapshot();
            let journal = s.journal_snapshot(s.view());
            assert_eq!(journal.version == 29, edited);
            assert_eq!(journal.view.curves.is_some(), edited);
            let path = dir.path(&format!("selection-{step}.json"));
            crate::investigation::save(&path, snapshot, None)?;
            let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
            assert_eq!(file["version"] == 15, edited);
            assert_eq!(file["view"].get("curves").is_some(), edited);
            assert_eq!(
                file["view"]["experiment"]["trials"]
                    .as_array()
                    .map(Vec::len),
                Some(8)
            );
        }
        Ok(())
    }

    #[test]
    fn curve_selection_opens_the_saved_series_without_reordering_trials() {
        let dir = Scratch::new("curve-open");
        let e = crate::experiment::tests::curves(&dir.0, 800);
        let mut s = session(None);
        let choice = crate::experiment::Selection {
            anchor: 1,
            test: 0,
            selected: 5,
            ..Default::default()
        };
        assert!(
            s.experiment_opened(Some(e.clone()), Some(choice.clone()))
                .is_some()
        );
        assert!(!s.open_replaces_unsaved());
        assert_eq!(s.lab.curve_trial(), Some(&e.trials[1]));
        assert_eq!(s.investigation_snapshot().view.curves, Some(choice));
        let now = Instant::now();
        let _ = s.experiment_input(Input::Point(3), now);
        assert!(s.open_replaces_unsaved());
        let _ = s.experiment_input(Input::ComparePoint, now);
        let saved = s.compare().saved().unwrap_or_else(|| unreachable!());
        assert_eq!(Some(&saved.setup.b), e.trials[7].result());
        let _ = s.experiment_input(Input::Point(5), now);
        let _ = s.experiment_input(Input::AnalyzePoint, now);
        assert_eq!(
            s.analysis.shown().map(|d| d.path().to_path_buf()),
            e.trials[1].job.destination.to_path_buf().ok()
        );
        assert_eq!(s.lab.experiment(), Some(&e));
    }

    fn open_replacement(
        analysis: &mut crate::analysis::Analysis,
        effects: &[crate::analysis::Effect],
    ) {
        use crate::analysis;
        use studio_domain::protocol::{Command, Event};
        let [open] = effects else { unreachable!() };
        let Command::AnalysisOpenProgressive { document, .. } = open.command else {
            unreachable!()
        };
        let mut summary = analysis::tests::summary(888);
        summary.fingerprint.len = 8000;
        summary.digest = Some(Box::new(studio_domain::analysis::SourceDigest {
            bytes: 8000,
            sha256: "ff".repeat(32),
        }));
        let _ = analysis.event(
            open.request_id,
            Event::AnalysisOpened {
                document,
                file: None,
                summary: Box::new(summary),
            },
        );
    }

    #[test]
    fn a_full_analyze_workspace_keeps_the_trial_panel_open() {
        use crate::analysis;
        let dir = Scratch::new("trial-capacity");
        let mut s = session(Some(crate::experiment::tests::curves(&dir.0, 800)));
        let paths = (0..analysis::MAX_DOCUMENTS)
            .map(|i| dir.path(&format!("other-{i}.obu")))
            .collect();
        let _ = s.analysis.input(analysis::Input::Open(paths));
        let shown = s.analysis.shown_index();
        let now = Instant::now();
        s.lab.shown = true;
        let _ = s.experiment_input(Input::Select(0), now);
        for input in [Input::AnalyzePoint, Input::Analyze] {
            let _ = s.experiment_input(input, now);
            assert!(s.experiment().shown());
            assert!(
                s.experiment()
                    .notice()
                    .is_some_and(|(why, error)| error && why.contains("Close one"))
            );
            assert_eq!(s.analysis.shown_index(), shown);
            assert_ne!(s.state().workspace(), Workspace::Analyze);
        }
    }

    #[test]
    fn a_different_open_stream_cannot_take_the_place_of_a_saved_trial() {
        use crate::analysis;
        let dir = Scratch::new("held-trial");
        let mut experiment = crate::experiment::tests::curves(&dir.0, 800);
        experiment.trials[0].item = None;
        let path = experiment.trials[0]
            .job
            .destination
            .to_path_buf()
            .unwrap_or_else(|_| unreachable!());
        let mut s = session(Some(experiment));
        let effects = s.analysis.input(analysis::Input::Open(vec![path]));
        open_replacement(&mut s.analysis, &effects);
        let other = dir.path("shown.obu");
        let _ = s.analysis.input(analysis::Input::Open(vec![other.clone()]));
        let now = Instant::now();
        s.lab.shown = true;
        let _ = s.experiment_input(Input::Select(0), now);
        for input in [Input::AnalyzePoint, Input::Analyze] {
            let _ = s.experiment_input(input, now);
            assert!(s.experiment().shown());
            assert!(
                s.experiment()
                    .notice()
                    .is_some_and(|(why, error)| error && why.contains("different or unverified"))
            );
            assert_eq!(
                s.analysis.shown().map(analysis::Document::path),
                Some(other.as_path())
            );
            assert_ne!(s.state().workspace(), Workspace::Analyze);
        }
    }

    #[test]
    fn a_saved_trial_rejects_replacement_evidence_with_or_without_a_frame_target() {
        use super::{trial_digest, trial_target};
        use crate::analysis;
        use studio_domain::compare::Position;
        use studio_domain::protocol::{Command, Event};
        let dir = Scratch::new("trial-identity");
        let mut e = crate::experiment::tests::curves(&dir.0, 800);
        let trial = &mut e.trials[0];
        trial.item = None;
        let path = trial
            .job
            .destination
            .to_path_buf()
            .unwrap_or_else(|_| unreachable!());
        let digest = trial_digest(trial).unwrap_or_else(|| unreachable!());
        for lowest in [
            None,
            Some(Position {
                a: Some(0),
                b: Some(0),
            }),
        ] {
            trial.lowest = lowest;
            let target = trial_target(trial, trial.result().unwrap_or_else(|| unreachable!()));
            assert_eq!(target.is_some(), lowest.is_some());
            let mut analysis = analysis::Analysis::new();
            let effects = analysis
                .open_trial_file(path.clone(), None, digest.clone(), target)
                .unwrap_or_else(|e| unreachable!("{e}"));
            let [open] = effects.as_slice() else {
                unreachable!()
            };
            let Command::AnalysisOpenProgressive { document, .. } = open.command else {
                unreachable!()
            };
            let _ = analysis.event(
                open.request_id,
                Event::AnalysisOpenProgress {
                    document,
                    file: None,
                    summary: Box::new(analysis::tests::summary(8)),
                },
            );
            assert!(
                analysis
                    .shown()
                    .and_then(analysis::Document::summary)
                    .is_none()
            );
            open_replacement(&mut analysis, &effects);
            assert!(matches!(
                analysis.shown().map(analysis::Document::phase),
                Some(analysis::Phase::Failed {
                    by: analysis::ReadEnd::SourceChanged,
                    ..
                })
            ));
        }
        trial.metrics = None;
        assert_eq!(trial_digest(trial), Some(digest));
    }

    #[test]
    fn a_trial_opens_its_exact_pair_and_measurement_in_compare() {
        let scratch = Scratch::new("experiment-compare");
        let experiment = crate::experiment::tests::sample(&scratch.0);
        let trial = experiment.trials[1].clone();
        let mut session = session(Some(experiment));
        let _ = session.experiment_input(Input::Select(1), Instant::now());
        let _ = session.experiment_input(Input::Show, Instant::now());
        let _ = session.experiment_input(Input::Compare, Instant::now());
        assert!(!session.experiment().shown());
        assert_eq!(session.state().workspace(), Workspace::Compare);
        let saved = session.compare().saved().unwrap_or_else(|| unreachable!());
        assert_eq!(Some(&saved.setup.b), trial.result());
        let metrics = trial.metrics.unwrap_or_else(|| unreachable!());
        assert_eq!(saved.identity.as_ref(), Some(&metrics.request.identity));
        // Without an engine the read fails and says so. The measurement of
        // the trial waits for a read with its identity.
        assert!(matches!(session.compare().status(), Status::Failed { .. }));
        assert_eq!(session.metrics().saved(), None);
        assert!(session.metrics().earlier().contains(&metrics));
        // Clone Settings needs the job of the trial in the list.
        assert!(
            session
                .trial_job()
                .is_err_and(|why| why.contains("Jobs list"))
        );
    }

    #[test]
    fn a_measurement_that_cannot_run_says_why_and_the_trial_is_not_ranked() {
        let scratch = Scratch::new("experiment-unmeasured");
        let mut experiment = crate::experiment::tests::sample(&scratch.0);
        experiment.trials[0].metrics = None;
        let mut session = session(Some(experiment));
        let _ = session.settle_experiment(Instant::now());
        let trial = &session
            .experiment()
            .experiment()
            .unwrap_or_else(|| unreachable!())
            .trials[0];
        assert!(trial.metrics.is_none());
        assert!(
            trial
                .unmeasured
                .as_deref()
                .is_some_and(|why| why.contains("engine")),
            "{:?}",
            trial.unmeasured
        );
        assert!(session.experiment().measuring().is_none());
        let rows = session
            .experiment()
            .experiment()
            .map_or_default(|e| e.rows(crate::experiment::Sort::Size));
        assert!(rows.iter().any(|row| row.index == 0 && row.rank.is_err()));
    }

    #[test]
    fn a_trial_from_a_file_reads_no_file_until_the_user_opens_it() {
        let scratch = Scratch::new("experiment-from-file");
        let mut experiment = crate::experiment::tests::sample(&scratch.0);
        for trial in &mut experiment.trials {
            trial.item = None;
            trial.metrics = None;
            trial.lowest = None;
        }
        let mut session = session(None);
        assert!(session.experiment_opened(Some(experiment), None).is_some());
        // Idle, with completed trials that have no measurement: nothing starts.
        let _ = session.settle_experiment(Instant::now());
        let _ = session.experiment_input(
            Input::Sort(crate::experiment::Sort::Quality),
            Instant::now(),
        );
        assert!(session.experiment().measuring().is_none());
        assert!(!session.experimenting() && !session.comparing());
        assert!(matches!(session.compare().status(), Status::Empty(_)));
        let opened = session
            .experiment()
            .experiment()
            .cloned()
            .unwrap_or_else(|| unreachable!());
        assert!(
            opened
                .trials
                .iter()
                .all(|t| t.metrics.is_none() && t.unmeasured.is_none())
        );
        let rows = opened.rows(crate::experiment::Sort::Trial);
        assert!(rows.iter().all(|row| {
            row.rank
                .as_ref()
                .is_err_and(|why| why.contains("Open it in Compare"))
        }));
        // The user opens one trial in Compare: Studio reads that pair, and
        // only then. Without an engine the read fails and says so.
        let _ = session.experiment_input(Input::Select(0), Instant::now());
        let _ = session.experiment_input(Input::Compare, Instant::now());
        let saved = session.compare().saved().unwrap_or_else(|| unreachable!());
        assert_eq!(Some(&saved.setup.b), opened.trials[0].result());
        assert!(matches!(session.compare().status(), Status::Failed { .. }));
        assert!(session.experiment().measuring().is_none());
    }

    #[test]
    fn open_asks_first_for_an_ended_experiment_that_no_file_holds() {
        let scratch = Scratch::new("experiment-unsaved");
        let ended = crate::experiment::tests::sample(&scratch.0);
        // After a restart Studio cannot tell whether a file holds it.
        let mut session = session(Some(ended.clone()));
        assert!(session.open_replaces_unsaved());
        // A save holds it, until it changes.
        let record = session.investigation().record().clone();
        session.investigation_saved(Ok((record.clone(), Some(ended.clone()), None)));
        assert!(!session.open_replaces_unsaved());
        session
            .lab
            .experiment
            .as_mut()
            .unwrap_or_else(|| unreachable!())
            .trials[0]
            .unmeasured = Some("x".into());
        assert!(session.open_replaces_unsaved());
        // A save that failed holds nothing new.
        session.investigation_saved(Err("No space.".into()));
        assert!(session.open_replaces_unsaved());
        // An experiment from a file is in that file.
        let mut from_file = ended.clone();
        from_file.trials.truncate(1);
        assert!(session.experiment_opened(Some(from_file), None).is_some());
        assert!(!session.open_replaces_unsaved());
        // Also a file saved while a trial ran: that trial did not run here.
        let mut saved_early = ended.clone();
        for trial in &mut saved_early.trials {
            trial.item = None;
        }
        saved_early.trials[1].outcome = None;
        assert!(session.experiment_opened(Some(saved_early), None).is_some());
        let _ = session.settle_experiment(Instant::now());
        let opened = session.experiment().experiment();
        assert!(opened.is_some_and(|e| matches!(
            e.trials[1].outcome,
            Some(crate::experiment::TrialOutcome::NotRun { .. })
        )));
        assert!(!session.open_replaces_unsaved());
        // Open keeps an experiment whose trials wait or run: nothing to ask.
        let mut running = ended;
        running.trials[1].outcome = None;
        assert!(!self::session(Some(running)).open_replaces_unsaved());
    }

    #[test]
    fn a_changed_source_marks_the_experiment_and_keeps_its_results() {
        use std::sync::mpsc;
        use std::time::Duration;

        use studio_domain::job::{Failure, FailureCode};
        use studio_domain::protocol::{Envelope, Event, PROTOCOL_VERSION};

        use crate::engine::Delivery;
        use crate::recovery::{Disk, RealDisk};
        use crate::session::Route;

        let scratch = Scratch::new("experiment-source");
        let mut experiment = crate::experiment::tests::sample(&scratch.0);
        let source = experiment.source.path.to_path_buf().unwrap_or_default();
        std::fs::write(&source, b"the source").unwrap_or_else(|e| unreachable!("{e}"));
        experiment.source.fingerprint = RealDisk
            .fingerprint(&source)
            .file()
            .unwrap_or_else(|| unreachable!());
        let (sent, checks) = mpsc::channel();
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(move |route, delivery| {
                let _ = sent.send((route, delivery));
            }),
            None,
        );
        session.lab.experiment = Some(experiment.clone());
        let answer = |session: &mut Session| {
            let (route, delivery) = checks
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|e| unreachable!("{e}"));
            assert!(matches!(route, Route::ExperimentSource(_)), "{route:?}");
            session.deliver(route, delivery, Instant::now())
        };
        let show = |session: &mut Session| {
            let _ = session.experiment_input(Input::Close, Instant::now());
            let _ = session.experiment_input(Input::Show, Instant::now());
        };

        // The same file: no mark.
        show(&mut session);
        assert!(!answer(&mut session).experiment);
        assert!(!session.experiment().source_changed());

        // Another file at the source path: the mark, and the results stay.
        std::fs::write(&source, b"another source").unwrap_or_else(|e| unreachable!("{e}"));
        show(&mut session);
        assert!(!session.reports_changed_file(&source));
        assert!(answer(&mut session).experiment);
        assert!(session.experiment().source_changed());
        assert_eq!(session.experiment().experiment(), Some(&experiment));
        // Item 11 of #383: the check is a report to the record of changed files.
        assert!(session.reports_changed_file(&source));

        // An older answer does not apply. The original file is back for
        // check 1, then the file goes before check 2.
        experiment.source.fingerprint = RealDisk
            .fingerprint(&source)
            .file()
            .unwrap_or_else(|| unreachable!());
        session.lab.experiment = Some(experiment.clone());
        show(&mut session);
        let older = checks
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|e| unreachable!("{e}"));
        std::fs::remove_file(&source).unwrap_or_else(|e| unreachable!("{e}"));
        show(&mut session);
        assert!(!session.deliver(older.0, older.1, Instant::now()).experiment);
        assert!(session.experiment().source_changed());
        let _ = answer(&mut session);
        assert!(session.experiment().source_changed(), "a missing file");

        // A job that found its source changed checks again. Here the file of
        // the experiment is back, so the mark goes.
        std::fs::write(&source, b"the source").unwrap_or_else(|e| unreachable!("{e}"));
        experiment.source.fingerprint = RealDisk
            .fingerprint(&source)
            .file()
            .unwrap_or_else(|| unreachable!());
        session.lab.experiment = Some(experiment);
        let failed = Event::Failed {
            file: None,
            failure: Failure {
                code: FailureCode::SourceChanged,
                message: "The file changed.".into(),
            },
        };
        let envelope = Envelope {
            protocol_version: PROTOCOL_VERSION,
            request_id: 7,
            body: failed,
        };
        let _ = session.deliver(Route::Job(7), Delivery::Event(envelope), Instant::now());
        assert!(answer(&mut session).experiment);
        assert!(!session.experiment().source_changed());
    }

    /// The fingerprint of the source of `experiment` with the size `len`.
    fn source_fingerprint(
        experiment: &Experiment,
        len: u64,
    ) -> studio_domain::job::SourceFingerprint {
        let mut fingerprint = experiment.source.fingerprint;
        fingerprint.len = len;
        fingerprint
    }

    /// Review of #383: the Lab reports each new file at the source path to
    /// the record, also while its warning shows. A check that finds the
    /// file that Compare accepted again does not report it.
    #[test]
    fn a_lab_check_reports_a_new_change_while_its_warning_shows() {
        use studio_domain::compare::{DescribeInput, InputIdentity};
        use studio_domain::job::SourceFingerprint;

        use crate::engine::Delivery;

        let scratch = Scratch::new("experiment-new-change");
        let experiment = crate::experiment::tests::sample(&scratch.0);
        let path = experiment.source.path.clone();
        let file = path.to_path_buf().unwrap_or_default();
        // The check resolves the path: here it is the canonical path.
        let real = Some(path.clone());
        let fingerprint = |len| SourceFingerprint {
            len,
            modified: Some((1, 0)),
        };
        let mut session = session(Some(experiment.clone()));
        let check = |session: &mut Session, found: u64| {
            session.lab.source_check += 1;
            session.lab.source_started = session.changed_files.start();
            let check = session.lab.source_check;
            let delivery = Delivery::Fingerprint(
                crate::recovery::FileState::File(fingerprint(found)),
                real.clone(),
            );
            let _ = session.experiment_source_checked(check, delivery);
        };
        let accept = |session: &mut Session, len: u64| {
            let mut source = experiment.source.clone();
            source.fingerprint = fingerprint(len);
            let side = InputIdentity {
                input: DescribeInput::Source { source },
                fingerprint: fingerprint(len),
                digest: None,
            };
            let since = session.changed_files.start();
            session.changed_files.verify(&side, real.as_ref(), since);
        };
        // The experiment has A. The Lab finds B, and Compare accepts B.
        check(&mut session, 1001);
        assert!(session.experiment().source_changed());
        assert!(session.reports_changed_file(&file));
        accept(&mut session, 1001);
        assert!(!session.reports_changed_file(&file));
        // The Lab finds B again: no new report.
        check(&mut session, 1001);
        assert!(!session.reports_changed_file(&file), "still B");
        // The file is now C: a new report, with the warning already shown.
        check(&mut session, 1002);
        assert!(session.experiment().source_changed());
        assert!(session.reports_changed_file(&file), "C is not B");
        // A stale answer does not report.
        accept(&mut session, 1002);
        let stale = session.lab.source_check;
        session.lab.source_check += 1;
        let delivery =
            Delivery::Fingerprint(crate::recovery::FileState::File(fingerprint(1003)), real);
        let _ = session.experiment_source_checked(stale, delivery);
        assert!(!session.reports_changed_file(&file), "a stale check");
    }

    /// #387: a Lab check that finds the source path naming another file
    /// records that, also when that file did not change. The evidence of
    /// the file that the path named before is then hidden.
    #[test]
    fn a_lab_check_that_finds_another_file_at_the_path_records_it() {
        use studio_domain::compare::{
            AlignmentBasis, COMPARE_SCHEMA, DescribeInput, EvidenceIdentity, InputIdentity,
        };
        use studio_domain::job::WirePath;
        use studio_domain::preview::GrainPolicy;

        use crate::engine::Delivery;

        let scratch = Scratch::new("experiment-retarget");
        let experiment = crate::experiment::tests::sample(&scratch.0);
        let path = experiment.source.path.clone();
        let copy = WirePath::from_path(&scratch.0.join("copy.y4m"));
        let side = |path: &WirePath, len| {
            let mut source = experiment.source.clone();
            source.path = path.clone();
            source.fingerprint.len = len;
            InputIdentity {
                input: DescribeInput::Source { source },
                fingerprint: source_fingerprint(&experiment, len),
                digest: None,
            }
        };
        let len = experiment.source.fingerprint.len;
        let mut session = session(Some(experiment.clone()));
        // Compare read the source at its path, and the copy under its own path.
        let since = session.changed_files.start();
        session
            .changed_files
            .verify(&side(&path, len), Some(&path), since);
        session
            .changed_files
            .verify(&side(&copy, len + 1), Some(&copy), since);
        let identity = EvidenceIdentity {
            schema: COMPARE_SCHEMA,
            codec_revision: "1234abcd".into(),
            a: side(&path, len),
            b: side(&path, len),
            grain: GrainPolicy::Skip,
            basis: AlignmentBasis::Timestamps,
        };
        let files = [Some(path.clone()), Some(path.clone())];
        assert!(!session.changed_files.changed(&identity, &files, 0));
        // The source path names the copy now. The copy did not change.
        session.lab.source_check += 1;
        session.lab.source_started = session.changed_files.start();
        let check = session.lab.source_check;
        let found = source_fingerprint(&experiment, len + 1);
        let delivery =
            Delivery::Fingerprint(crate::recovery::FileState::File(found), Some(copy.clone()));
        let _ = session.experiment_source_checked(check, delivery);
        assert!(
            !session.changed_files.reported(&copy),
            "the copy did not change"
        );
        assert!(session.changed_files.changed(&identity, &files, 0));
    }

    /// Review of #383: a Lab check that started before Compare verified a
    /// new file B and answers after it found the file before B. It does not
    /// report B as changed. A check that starts after the verification and
    /// finds the file before B reports it.
    #[test]
    fn a_lab_check_from_before_a_verification_does_not_report() {
        use studio_domain::compare::{DescribeInput, InputIdentity};

        use crate::engine::Delivery;

        let scratch = Scratch::new("experiment-check-order");
        let experiment = crate::experiment::tests::sample(&scratch.0);
        let file = experiment.source.path.to_path_buf().unwrap_or_default();
        // The check resolves the path: here it is the canonical path.
        let real = Some(experiment.source.path.clone());
        let before = experiment.source.fingerprint;
        let mut replaced = before;
        replaced.len += 1;
        let start = |session: &mut Session| {
            session.lab.source_check += 1;
            session.lab.source_started = session.changed_files.start();
            session.lab.source_check
        };
        let answer = |session: &mut Session, check| {
            let delivery =
                Delivery::Fingerprint(crate::recovery::FileState::File(before), real.clone());
            let _ = session.experiment_source_checked(check, delivery);
        };
        let accept = |session: &mut Session| {
            let mut source = experiment.source.clone();
            source.fingerprint = replaced;
            let side = InputIdentity {
                input: DescribeInput::Source { source },
                fingerprint: replaced,
                digest: None,
            };
            let since = session.changed_files.start();
            session.changed_files.verify(&side, real.as_ref(), since);
        };
        // The check starts, Compare verifies B, the check answers.
        let mut session = session(Some(experiment.clone()));
        let check = start(&mut session);
        accept(&mut session);
        answer(&mut session, check);
        assert!(!session.reports_changed_file(&file), "an older sample");
        // Compare verifies B, then the check starts and answers.
        let mut session = self::session(Some(experiment.clone()));
        accept(&mut session);
        let check = start(&mut session);
        answer(&mut session, check);
        assert!(session.reports_changed_file(&file), "a later sample");
    }

    /// #387: the Lab check keys a file as the engine reads do. On Windows
    /// that is the plain form of a short canonical path, not `\\?\`.
    #[cfg(windows)]
    #[test]
    fn a_lab_check_keys_the_source_as_the_engine_does() -> std::io::Result<()> {
        let scratch = Scratch::new("experiment-key");
        let source = scratch.0.join("source.y4m");
        std::fs::write(&source, b"the source")?;
        let (_, file) = super::check_source(&source);
        let key =
            studio_domain::file_key::file_key(&source, std::fs::canonicalize(&source), || true)?;
        assert_eq!(file, Some(studio_domain::job::WirePath::from_path(&key)));
        assert!(!key.to_string_lossy().starts_with(r"\\?\"));
        Ok(())
    }

    /// Review of #383: only a missing path or an object that is not a file
    /// is a change of the source. A source that Studio cannot read is not
    /// reported to the record of changed files.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_source_is_not_a_change() {
        use std::os::unix::fs::PermissionsExt;

        use crate::engine::Delivery;

        let scratch = Scratch::new("experiment-unreadable");
        let folder = scratch.0.join("closed");
        std::fs::create_dir(&folder).unwrap_or_else(|e| unreachable!("{e}"));
        let source = folder.join("source.y4m");
        std::fs::write(&source, b"the source").unwrap_or_else(|e| unreachable!("{e}"));
        let mut experiment = crate::experiment::tests::sample(&scratch.0);
        experiment.source.path = studio_domain::job::WirePath::from_path(&source);
        let mut session = session(Some(experiment));
        let check = |session: &mut Session| {
            session.lab.source_check += 1;
            session.lab.source_started = session.changed_files.start();
            let check = session.lab.source_check;
            let (found, file) = super::check_source(&source);
            let _ = session.experiment_source_checked(check, Delivery::Fingerprint(found, file));
        };
        let mode = |mode| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode))
                .unwrap_or_else(|e| unreachable!("{e}"));
        };
        mode(0o000);
        // The superuser reads the file anyway: nothing to test then.
        let unreadable = std::fs::metadata(&source).is_err();
        if unreadable {
            check(&mut session);
        }
        mode(0o755);
        assert!(!session.reports_changed_file(&source), "an unreadable file");
        assert!(!session.experiment().source_changed());
        std::fs::remove_file(&source).unwrap_or_else(|e| unreachable!("{e}"));
        check(&mut session);
        assert!(session.reports_changed_file(&source), "a removed file");
        assert!(session.experiment().source_changed());
    }

    /// Items 11 and 12 of #383: the read of a trial pair writes to the one
    /// record of changed files, and the scores of a trial ask it.
    #[test]
    fn a_trial_read_writes_to_the_record_and_its_scores_ask_it() {
        use studio_domain::compare::metrics::MetricEnd;

        use crate::compare::tests::imported_reference_pair;
        use crate::compare::{Effect, Found};
        use crate::experiment::Measuring;
        use crate::metrics::tests::{measured, row};

        let scratch = Scratch::new("experiment-record");
        let pair = imported_reference_pair();
        let Status::Ready(ready) = pair.status() else {
            unreachable!("the pair is ready");
        };
        let identity = ready.identity().unwrap_or_else(|| unreachable!());
        let files = ready.files();
        let file = identity.b.input.path().clone();
        let rows: Vec<_> = (0..5).map(|n| row(n, [n, 0, 0])).collect();
        let measuring = || Measuring {
            trial: 0,
            compare: imported_reference_pair(),
            metrics: measured(&pair, &rows, Some(MetricEnd::Complete)),
        };
        let mut experiment = crate::experiment::tests::sample(&scratch.0);
        experiment.trials[0].metrics = None;
        let lab = || {
            let mut session = session(Some(experiment.clone()));
            session.lab.measuring = Some(measuring());
            session
        };
        let trial = |session: &Session| {
            session
                .experiment()
                .experiment()
                .unwrap_or_else(|| unreachable!())
                .trials[0]
                .clone()
        };
        let now = Instant::now();

        // The read finds a changed file, then a later read verifies the files.
        let mut session = lab();
        let found = Found {
            asked: file.clone(),
            file: files[1].clone(),
            expected: files[1].clone(),
        };
        let effect = Effect::Changed {
            files: vec![found],
            since: 0,
        };
        session.run_trial_read(vec![effect], now);
        assert!(session.changed_files.changed(&identity, &files, 0));
        session.lab.measuring = Some(measuring());
        let since = session.changed_files.start();
        let [a, b] = files.clone();
        let inputs = vec![(identity.a.clone(), a), (identity.b.clone(), b)];
        session.run_trial_read(vec![Effect::Verified { inputs, since }], now);
        assert!(!session.changed_files.changed(&identity, &files, 0));

        // A report after the start of the measurement: no scores.
        let mut session = lab();
        let _ = (session.changed_files.start(), session.changed_files.start());
        session
            .changed_files
            .observe(&file, files[1].as_ref(), None, 0);
        session.end_measuring(Ok(()), now);
        let changed = trial(&session);
        assert!(changed.metrics.is_none());
        assert!(
            changed
                .unmeasured
                .as_deref()
                .is_some_and(|why| why.starts_with("A file of the trial changed")),
            "{:?}",
            changed.unmeasured
        );

        // Without a report the scores are recorded.
        let mut session = lab();
        session.end_measuring(Ok(()), now);
        let recorded = trial(&session);
        assert!(recorded.metrics.is_some() && recorded.unmeasured.is_none());
    }

    #[test]
    fn only_the_answer_of_the_last_free_space_check_applies() {
        use crate::engine::Delivery;
        use crate::session::Route;

        let mut session = session(None);
        // No checked source: no folder to check, and nothing runs.
        let _ = session.experiment_input(Input::Show, Instant::now());
        assert!(session.lab.space.is_none());
        session.lab.space = Some((std::path::PathBuf::from("out"), None));
        session.lab.space_check = 2;
        let older = session.deliver(
            Route::ExperimentSpace(1),
            Delivery::FreeSpace(Ok(1)),
            Instant::now(),
        );
        assert!(!older.experiment);
        assert_eq!(session.experiment().space(), None);
        let last = session.deliver(
            Route::ExperimentSpace(2),
            Delivery::FreeSpace(Err("No disk.".into())),
            Instant::now(),
        );
        assert!(last.experiment);
        assert_eq!(session.experiment().space(), Some(&Err("No disk.".into())));
    }

    #[test]
    fn a_file_replaces_an_ended_experiment_and_never_one_that_runs() {
        let scratch = Scratch::new("experiment-opened");
        let ended = crate::experiment::tests::sample(&scratch.0);
        let mut running = ended.clone();
        running.trials[1].outcome = None;
        let mut from_file = ended.clone();
        from_file.trials.truncate(1);

        let mut session = session(Some(running.clone()));
        let said = session.experiment_opened(Some(from_file.clone()), None);
        assert!(said.is_some_and(|text| text.contains("kept the current experiment")));
        assert_eq!(session.experiment().experiment(), Some(&running));

        let mut session = self::session(Some(ended));
        assert!(
            session
                .experiment_opened(Some(from_file.clone()), None)
                .is_some()
        );
        assert_eq!(session.experiment().experiment(), Some(&from_file));
        // A file without an experiment changes nothing.
        assert!(session.experiment_opened(None, None).is_none());
        assert!(matches!(
            session
                .experiment()
                .experiment()
                .map(|e| &e.trials[0].outcome),
            Some(Some(TrialOutcome::Completed { .. }))
        ));
    }
}
