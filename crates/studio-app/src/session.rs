// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The app without its window: the [`AppState`], the engine workers it
//! asks for, the [`Preview`] and its engine process, the [`Analysis`] and
//! its inspect engine process, and the journal it is saved to.
//!
//! [`Session::dispatch`] applies an intent and carries out its effects:
//! starting probe and job workers, talking to them, removing a dead
//! worker's temporary file, and submitting the journal whenever the
//! durable state changed (never for progress counters). The journal also
//! records the workspace and the Analyze documents; documents restored from
//! it are read again only once Analyze is shown.
//!
//! The inspect process is started when a document needs it and let go as
//! soon as none does (every document closed, failed or not read), so an
//! idle Analyze holds no process, file handle or kept facts. What only a window
//! can do (dialogs, timers, Show in Folder) comes back as [`UiEffect`]s.
//! Worker events are handed to `post` on their reader threads; whoever owns
//! the session brings them back to its thread and calls [`Session::deliver`].
//! The window uses the Slint event loop for that, the tests a channel.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use studio_domain::analysis::RowFilter;
use studio_domain::job::{FailureCode, JobSpec, WirePath};
use studio_domain::protocol::{BuildIdentity, Command, Envelope, Event, ProtocolError};
use studio_domain::settings::OutputKind;

use crate::activity::{self, Changed};
use crate::analysis::{self, Analysis};
use crate::compare::SavedComparison;
use crate::engine::{self, Delivery, Ending, EngineStatus, Role, Worker};
use crate::jobs::{self, Work};
use crate::journal::{self, JournalView, Writer};
use crate::preview::{self, Dirty, Preview};
use crate::recovery::{Disk, RealDisk};
use crate::source::ProbeFailure;
use crate::state::{AppState, Effect, Intent, JournalProblem};
use crate::work;
use crate::workspace::Workspace;

mod advanced;
mod batch;
mod benchmark;
mod canvases;
mod compare;
mod compare_pictures;
mod decisions;
mod destinations;
mod difference;
mod evidence;
mod experiment;
mod export;
mod files;
mod investigation;
mod metrics;
mod preflight;
mod record;
mod reduction;
mod related;
pub(crate) mod semantic;
mod trace;
mod trace_pair;

pub use experiment::{Input as ExperimentInput, Plan as ExperimentPlan};

/// The request id of the startup `Hello`; probes and jobs count from 1.
const HELLO_ID: u64 = 0;

/// Which request a worker serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// The startup handshake.
    Hello,
    /// A probe, by request id.
    Probe(u64),
    /// A job, by request id.
    Job(u64),
    /// The journal save that authorizes a prepared job, by job request ID.
    Journal(u64),
    /// The Advanced request generation.
    Advanced(u64),
    /// A related job preparation request.
    Related(u64),
    /// The preview process, by how many were started before it.
    Preview(u64),
    /// The inspect process, by how many were started before it.
    Inspect(u64),
    /// The batch validation process, by spawn number.
    Batch(u64),
    /// The process that reads a comparison, by spawn number.
    Compare(u64),
    /// The process that measures a comparison, by spawn number.
    Metrics(u64),
    /// The process that scans a comparison for its first difference.
    Difference(u64),
    /// A read-only search for a smaller case.
    Reduction(u64),
    /// A read of a completed benchmark or a source check.
    Benchmark(u64),
    /// A semantic query on the selected comparison row.
    Semantic(u64),
    /// The preview process of a comparison, by spawn number.
    ComparePictures(u64),
    /// A one-shot comparison of two verified atlas samples.
    Canvases(u64),
    /// The process that checks a decision trace, by spawn number.
    Trace(u64),
    /// The export worker for this job ID.
    Export(u64),
    /// The confirmed journal write for this export job.
    ExportSaved(u64),
    /// The journal write that an answer to a temporary file announcement
    /// waits for, by answer number.
    TempRecorded(u64),
    /// The process that measures a trial of the experiment, by spawn number.
    Experiment(u64),
    /// The check of the source identity of the experiment, by check number.
    ExperimentSource(u64),
    /// The check of the free space of the output folder of the experiment
    /// preview, by check number.
    ExperimentSpace(u64),
    /// The check of the destinations of the Encode files, by check number.
    Destinations(u64),
    /// The size read of a probed Encode source, by probe request id.
    SourceSize(u64),
    /// The removal of a temporary file that a lost Encode worker left, by
    /// item.
    PartialCleaned(crate::queue::ItemId),
    /// The check of the output folders of an export, by check number.
    ExportDestinations(u64),
    /// The cleanup of what an ended export left, by cleanup number.
    ExportCleaned(u64),
    /// The removal of the temporary file of an unfinished report, by
    /// cleanup number.
    ReportCleaned(u64),
}

/// How worker deliveries leave their reader threads.
pub type Post = Arc<dyn Fn(Route, Delivery) + Send + Sync>;

/// What only the window can do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEffect {
    /// A benchmark selection is ready in Analyze.
    CloseJobs,
    /// Show the native Open dialog, to add files to convert.
    ShowOpenDialog,
    /// Show the native Open dialog, to open AV2 streams in Analyze.
    ShowAnalyzeDialog,
    /// Show the native Open dialog for one AV2 file of a comparison. Answer
    /// with [`Session::compare_picked_for`].
    ShowCompareDialog,
    /// Choose a local Y4M or raw sample file for side A.
    ShowReferenceDialog,
    /// Show the native Save dialog for a metric report. Answer with
    /// [`Session::metrics_export_picked`].
    ShowMetricsSaveDialog {
        /// The suggested file name.
        file_name: String,
        /// The file format.
        format: studio_domain::compare::metrics::MetricReportFormat,
    },
    /// Choose an entropy trace for the current capture.
    ShowEntropyDialog {
        /// Ties the dialog to one page of one document.
        id: u64,
        /// Save the current page or compare a selected file.
        save: bool,
    },
    /// Show the native Open dialog for one file: where the shown missing
    /// document is now. Answer with [`Session::locate_picked`].
    ShowLocateDialog,
    /// Show the native Save dialog.
    ShowSaveDialog {
        /// The folder to start in.
        directory: Option<PathBuf>,
        /// The suggested file name.
        file_name: String,
        /// The output kind, for the file type filter.
        output: OutputKind,
    },
    /// Arm the [`activity::CANCEL_TIMEOUT`] timer for job `0`; when it
    /// fires, dispatch [`activity::Input::CancelTimedOut`] for it.
    CancelTimer(u64),
    /// Arm the cancellation deadline for this export job.
    ExportCancelTimer(u64),
    /// Show this file in the file manager.
    Reveal(PathBuf),
    /// The startup handshake answered.
    Engine(EngineStatus),
}

/// What one dispatch changed, for the window.
// Each flag names one part of the window to draw again.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// What only the window can do, in order.
    pub ui: Vec<UiEffect>,
    /// What to redraw.
    pub changed: Changed,
    /// What of the picture area to redraw.
    pub preview: Dirty,
    /// The Analyze workspace changed.
    pub analysis: bool,
    /// The Advanced editor needs to redraw.
    pub advanced: bool,
    /// The Compare workspace changed.
    pub compare: bool,
    /// The Encoder Decisions inspector changed.
    pub decisions: bool,
    /// The picture area of the Compare workspace changed.
    pub pictures: bool,
    /// The experiment panel changed.
    pub experiment: bool,
}

impl Outcome {
    pub(crate) const fn nothing() -> Self {
        Self {
            ui: Vec::new(),
            changed: Changed::Nothing,
            preview: Dirty {
                picture: false,
                view: false,
                thumbs: false,
            },
            analysis: false,
            advanced: false,
            compare: false,
            decisions: false,
            pictures: false,
            experiment: false,
        }
    }

    /// Adds what `other` changed.
    fn merge(&mut self, other: Self) {
        self.ui.extend(other.ui);
        self.changed = more(self.changed, other.changed);
        self.preview.picture |= other.preview.picture;
        self.preview.view |= other.preview.view;
        self.preview.thumbs |= other.preview.thumbs;
        self.analysis |= other.analysis;
        self.advanced |= other.advanced;
        self.compare |= other.compare;
        self.decisions |= other.decisions;
        self.pictures |= other.pictures;
        self.experiment |= other.experiment;
    }
}

/// The state, its workers and its journal.
pub struct Session {
    state: AppState,
    engine: Result<PathBuf, String>,
    post: Post,
    hello: Option<Worker>,
    probe: Option<(u64, Worker)>,
    job: Option<(u64, Worker)>,
    preflight: Option<preflight::Preflight>,
    advanced: advanced::Advanced,
    preflight_queue: VecDeque<preflight::Request>,
    prepared: Option<(u64, JobSpec)>,
    encode_save: Option<u64>,
    confirming: Option<(u64, usize)>,
    /// Answers to temporary file announcements that wait for the journal.
    records: Vec<record::Pending>,
    records_made: u64,
    preview: Preview,
    /// The open inspection read whose playback panel is visible.
    playback_document: Option<u64>,
    /// The preview process, started on first need, with its spawn number.
    previewer: Option<(u64, Worker)>,
    previewers_started: u64,
    analysis: Analysis,
    batch: crate::batch::Batch,
    exports: crate::export_jobs::ExportJobs,
    export: Option<export::Active>,
    export_notice: Option<String>,
    /// The export disk work that runs on other threads.
    export_disk: export::DiskWork,
    /// The temporary report files whose removal runs on other threads.
    report_cleanups: files::ReportCleanups,
    batch_worker: Option<(u64, Worker)>,
    batch_workers_started: u64,
    compare: crate::compare::Compare,
    /// The inspect process that reads a comparison, with its spawn number.
    compare_worker: Option<(u64, Worker)>,
    compare_workers_started: u64,
    trace: crate::trace::Trace,
    /// The inspect process that checks a decision trace, with its spawn
    /// number. It keeps an attached trace for the Encoder Decisions inspector.
    trace_worker: Option<(u64, Worker)>,
    trace_pair: Option<Box<trace_pair::Link>>,
    trace_pair_started: u64,
    trace_anchor: Option<(crate::queue::ItemId, [u8; 32])>,
    decisions: crate::decisions::Decisions,
    trace_workers_started: u64,
    /// The Compare Open dialog is showing for this side.
    compare_dialog: Option<compare::CompareDialog>,
    compare_dialog_generation: u64,
    /// The files that changed after Studio read them. Every reader of the
    /// evidence of a comparison asks it.
    changed_files: crate::changed_files::ChangedFiles,
    /// The engine id of each Analyze read of an open document, with the
    /// tick of the record of changed files when the read started.
    analyze_reads: Vec<(u64, u64)>,
    metrics: crate::metrics::Metrics,
    /// The inspect process that measures the comparison, with its spawn number.
    metrics_worker: Option<(u64, Worker)>,
    metrics_workers_started: u64,
    semantic: semantic::Inspector,
    semantic_worker: Option<(u64, Worker)>,
    semantic_generation: u64,
    reduction: reduction::Reduction,
    benchmark: benchmark::Benchmarks,
    difference: difference::Difference,
    difference_worker: Option<(u64, Worker)>,
    difference_workers_started: u64,
    compare_pictures: crate::compare::pictures::Pictures,
    canvases: canvases::Canvases,
    /// The preview process of the comparison, with its spawn number.
    compare_previewer: Option<(u64, Worker)>,
    compare_previewers_started: u64,
    investigation: crate::investigation::Investigation,
    engine_version: Option<String>,
    lab: crate::experiment::Lab,
    /// The inspect process that measures a trial, with its spawn number.
    lab_worker: Option<(u64, Worker)>,
    lab_workers_started: u64,
    /// The inspect process, started on first need, with its spawn number.
    inspector: Option<(u64, Worker)>,
    inspectors_started: u64,
    inspect_data_dir: Option<PathBuf>,
    filmstrip_dir: Option<PathBuf>,
    /// The Analyze Open dialog is showing.
    analyze_dialog: bool,
    /// The Locate dialog is showing for the missing document of this path.
    locating: Option<PathBuf>,
    journal: Option<Writer>,
    /// The journal bytes last submitted.
    saved: Option<Vec<u8>>,
    /// The view record in them.
    saved_view: Option<JournalView>,
    /// The top-level workbench preferences in them.
    saved_workbench: Option<journal::WorkbenchPrefs>,
    /// The user's reduce-motion preference.
    reduce_motion: crate::motion::ReduceMotionPref,
    /// The top-level reduce-motion preference in the last saved journal.
    saved_reduce_motion: Option<crate::motion::ReduceMotionPref>,
    /// The temporary report files of the inspect processes in them.
    saved_staged: Vec<journal::StagedFile>,
    /// The disk that destination checks, source size reads and temporary
    /// file cleanups use, on their own threads.
    disk: Arc<dyn Disk + Send + Sync>,
    shut_down: bool,
}

impl Session {
    /// A session over `state`, starting workers from the `engine`
    /// executable (or reporting why there is none) and saving to `journal`
    /// when given. Saves once right away, so a recovered queue is recorded.
    #[must_use]
    pub fn new(
        state: AppState,
        engine: Result<PathBuf, String>,
        post: Post,
        journal: Option<Writer>,
    ) -> Self {
        Self::with_inspect_data_dir(state, engine, post, journal, None)
    }

    /// As in [`Session::new`], with an optional private application data directory
    /// for the inspection worker's on-disk index cache.
    #[must_use]
    pub fn with_inspect_data_dir(
        mut state: AppState,
        engine: Result<PathBuf, String>,
        post: Post,
        journal: Option<Writer>,
        inspect_data_dir: Option<PathBuf>,
    ) -> Self {
        let mut view = state.take_restored_view();
        let comparison = view.comparison.take();
        let metrics = view.metrics.take();
        let earlier_metrics = std::mem::take(&mut view.earlier_metrics);
        let record = std::mem::take(&mut view.investigation);
        let mut lab = crate::experiment::Lab::restored(view.experiment.take());
        if let Some(curves) = view.curves.take() {
            lab.curves = curves;
        }
        let exports = state.take_restored_exports();

        let reduce_motion = state.take_restored_reduce_motion().unwrap_or_default();
        let mut analysis = Analysis::restored(view);
        if let Some(workbench) = state.take_restored_workbench() {
            analysis.set_workbench(workbench);
        }
        let mut session = Self {
            state,
            engine,
            post,
            hello: None,
            probe: None,
            job: None,
            preflight: None,
            advanced: advanced::Advanced::default(),
            preflight_queue: VecDeque::new(),
            prepared: None,
            encode_save: None,
            confirming: None,
            records: Vec::new(),
            records_made: 0,
            preview: Preview::new(),
            playback_document: None,
            previewer: None,
            previewers_started: 0,
            analysis,
            batch: crate::batch::Batch::default(),
            exports,
            export: None,
            export_notice: None,
            export_disk: export::DiskWork::default(),
            report_cleanups: files::ReportCleanups::default(),
            batch_worker: None,
            batch_workers_started: 0,
            compare: crate::compare::Compare::restored(comparison.clone()),
            compare_worker: None,
            compare_workers_started: 0,
            trace: crate::trace::Trace::default(),
            trace_worker: None,
            trace_pair: None,
            trace_pair_started: 0,
            trace_anchor: None,
            decisions: crate::decisions::Decisions::default(),
            trace_workers_started: 0,
            compare_dialog: None,
            compare_dialog_generation: 0,
            changed_files: crate::changed_files::ChangedFiles::default(),
            analyze_reads: Vec::new(),
            metrics: crate::metrics::Metrics::restored(metrics, earlier_metrics),
            metrics_worker: None,
            metrics_workers_started: 0,
            semantic: semantic::Inspector::default(),
            semantic_worker: None,
            semantic_generation: 0,
            reduction: reduction::Reduction::default(),
            benchmark: benchmark::Benchmarks::default(),
            difference: difference::Difference::default(),
            difference_worker: None,
            difference_workers_started: 0,
            compare_pictures: crate::compare::pictures::Pictures::default(),
            canvases: canvases::Canvases::default(),
            compare_previewer: None,
            compare_previewers_started: 0,
            investigation: crate::investigation::Investigation::restored(record),
            engine_version: None,
            lab,
            lab_worker: None,
            lab_workers_started: 0,
            inspector: None,
            inspectors_started: 0,
            filmstrip_dir: engine::filmstrip_dir(),
            inspect_data_dir,
            analyze_dialog: false,
            locating: None,
            journal,
            saved: None,
            saved_view: None,
            saved_workbench: None,
            reduce_motion,
            saved_reduce_motion: None,
            saved_staged: Vec::new(),
            disk: Arc::new(RealDisk),
            shut_down: false,
        };
        session.compare_pictures.restore(comparison.as_ref());
        session.show_start_notices();
        session.read_if_shown();
        session.persist();
        session
    }

    fn show_start_notices(&mut self) {
        self.note_storage();
        if let Some(reason) = self.state.graphics_lost() {
            self.analysis.show_notice(reason);
        }
    }

    /// Tells Analyze when its documents are not saved, as Encode's notices
    /// say for the list.
    fn note_storage(&mut self) {
        let problem = if let Some(reason) = self.state.save_error() {
            Some(format!(
                "The documents cannot be saved: {reason}. They are kept until the app closes."
            ))
        } else if matches!(
            self.state.journal_problem(),
            Some(
                JournalProblem::TooNew { .. }
                    | JournalProblem::Unreadable { .. }
                    | JournalProblem::NoFolder(_)
            )
        ) {
            Some("The documents are not saved in this session; Encode says why.".to_owned())
        } else {
            None
        };
        self.analysis.set_storage_problem(problem);
    }

    /// Reads the shown document if it is not read yet, once Analyze is
    /// shown, and a restored comparison once Compare is shown.
    fn read_if_shown(&mut self) {
        if self.state.workspace() == Workspace::Analyze {
            let effects = self.analysis.read_shown();
            self.send_inspect(effects);
        }
        self.read_compare_if_shown();
    }

    /// Whether an inspect process runs, for tests of its lifecycle.
    #[must_use]
    pub const fn inspecting(&self) -> bool {
        self.inspector.is_some()
    }

    /// The state.
    #[must_use]
    pub const fn state(&self) -> &AppState {
        &self.state
    }

    pub(crate) fn set_planar_playback(&mut self, enabled: bool) {
        self.preview.planar = enabled;
    }

    /// The picture area.
    #[must_use]
    pub const fn preview(&self) -> &Preview {
        &self.preview
    }

    /// The Analyze workspace.
    #[must_use]
    pub const fn analysis(&self) -> &Analysis {
        &self.analysis
    }

    /// Returns the user's reduce-motion preference.
    #[must_use]
    pub const fn reduce_motion(&self) -> crate::motion::ReduceMotionPref {
        self.reduce_motion
    }

    /// Updates the user's reduce-motion preference and persists the journal if changed.
    pub fn set_reduce_motion(&mut self, pref: crate::motion::ReduceMotionPref) {
        if self.shut_down || self.reduce_motion == pref {
            return;
        }
        self.reduce_motion = pref;
        self.persist_view();
    }

    /// The user did something to the picture area or the window. The
    /// picture area is visible when the window is visible.
    pub fn preview_input(&mut self, input: preview::Input) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        let navigating = self.state.workspace() == Workspace::Analyze
            && matches!(
                input,
                preview::Input::Step(_)
                    | preview::Input::Seek(_)
                    | preview::Input::End
                    | preview::Input::SeekOutput(_)
            );
        if navigating {
            self.mismatch_navigated();
        }
        let was_playing = self.preview.is_playing();
        let effects = self.preview.input(input);
        self.send_preview(effects);
        self.sync_live();
        if self.note_picture_view() {
            self.persist_view();
        }
        if matches!(input, preview::Input::Surface(_) | preview::Input::Grain(_)) {
            self.sync_reference_preview();
        }
        if navigating || was_playing && !self.preview.is_playing() {
            self.select_stage_picture();
        }
        self.preview_outcome()
    }

    /// Visits the selected blend input and saves the canvas for Back.
    pub fn follow_canvas_input(&mut self, mask: bool) -> Outcome {
        if self.shut_down || self.state.workspace() != Workspace::Analyze {
            return Outcome::nothing();
        }
        if let Some((document, view, next)) = self.preview.choose_canvas_input(mask) {
            self.visit_input(document, view, next);
        }
        self.preview_outcome()
    }

    fn visit_input(
        &mut self,
        document: u64,
        view: preview::HistoryView,
        next: preview::HistoryView,
    ) {
        if self
            .analysis
            .shown()
            .is_some_and(|doc| doc.id() == document)
        {
            self.analysis.save_reference_view(Some(view));
            self.analysis.visit_canvas(next);
            self.sync_analysis_preview();
        }
    }

    /// Sends the startup `Hello`.
    pub fn start_hello(&mut self, client: BuildIdentity, now: Instant) -> Outcome {
        let started = self.spawn(Route::Hello).and_then(|mut worker| {
            worker
                .send(HELLO_ID, Command::Hello { client })
                .map_err(|e| format!("could not send the handshake: {e}"))?;
            // End of input tells the worker to exit once it has answered.
            worker.close_input();
            Ok(worker)
        });
        match started {
            Ok(worker) => {
                self.hello = Some(worker);
                Outcome::nothing()
            }
            Err(e) => {
                let status = match &self.engine {
                    Ok(path) if !path.exists() => EngineStatus::NotFound(path.clone()),
                    _ => EngineStatus::Failed(e),
                };
                self.engine_answered(status, now)
            }
        }
    }

    fn engine_answered(&mut self, status: EngineStatus, now: Instant) -> Outcome {
        let answer = match &status {
            EngineStatus::Ready {
                engine,
                capabilities,
            } => {
                self.engine_version = Some(engine.version.clone());
                let vmaf_cap = capabilities.vmaf.as_deref().cloned();
                self.metrics.set_vmaf_capability(vmaf_cap.clone());
                if let Some(measuring) = &mut self.lab.measuring {
                    measuring.metrics.set_vmaf_capability(vmaf_cap);
                }
                Ok(capabilities.clone())
            }
            EngineStatus::NotFound(path) => Err(format!(
                "The encoding engine is missing ({}). Reinstall Splot Studio.",
                path.display()
            )),
            EngineStatus::Incompatible(why) => Err(format!(
                "The encoding engine does not match this app: {why}. Reinstall Splot Studio."
            )),
            EngineStatus::Failed(why) => Err(format!("The encoding engine did not start: {why}.")),
        };
        let mut outcome = self.dispatch(Intent::EngineAnswered(answer), now);
        outcome.compare |= self.metrics.take_dirty();
        outcome.experiment = true;
        outcome.ui.insert(0, UiEffect::Engine(status));
        outcome
    }

    /// Applies `intent` and everything it leads to.
    pub fn dispatch(&mut self, intent: Intent, now: Instant) -> Outcome {
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        let workspace = self.state.workspace();
        let batch_policy = matches!(intent, Intent::QueuedPolicy { .. });
        let mut pending = VecDeque::from([intent]);
        while let Some(intent) = pending.pop_front() {
            let worker_available =
                self.job.is_none() && self.encode_save.is_none() && self.export.is_none();
            let worker_ended = matches!(
                intent,
                Intent::Job {
                    input: activity::Input::WorkerEnded { .. },
                    ..
                }
            );
            let update = self.state.apply_with_worker(intent, now, worker_available);
            if worker_ended && worker_available && update.changed != Changed::Phase {
                pending.push_back(Intent::WorkerIdle);
            }
            outcome.changed = more(outcome.changed, update.changed);
            for effect in update.effects {
                self.perform(effect, &mut pending, &mut outcome.ui);
            }
        }
        if outcome.changed == Changed::Phase {
            self.note_storage();
            outcome.analysis |= self.analysis.take_dirty();
            if !batch_policy {
                self.persist();
            }
        }
        if self.state.workspace() != workspace {
            if workspace == Workspace::Analyze && self.can_return_to_comparison() {
                self.leave_mismatch_analysis();
                outcome.compare = true;
            }
            self.read_if_shown();
            self.auto_init_analyze();
            outcome.analysis |= self.analysis.take_dirty();
            outcome.compare |= self.compare.take_dirty();
            outcome.merge(self.sync_compare_pictures());
        }
        if outcome.changed == Changed::Phase || self.state.workspace() != workspace {
            self.sync_preview();
            self.sync_block_overlay();
            outcome.analysis |= self.analysis.take_dirty();
        }
        self.advance_export(now);
        outcome.experiment |= self.check_output_space(false);
        outcome.merge(self.settle_experiment(now));
        outcome.merge(self.sync_written_evidence());
        outcome.preview = self.preview.take_dirty();
        outcome
    }

    /// Keeps the grain policy, the surface and the zoom of the picture as a
    /// view of the shown document. They are saved with it. Returns whether
    /// they changed.
    fn note_picture_view(&mut self) -> bool {
        let Some(document) = self.playback_document else {
            return false;
        };
        self.preview.history_view(document).is_some_and(|view| {
            let (grain, surface, zoom) = view.picture();
            self.analysis
                .set_picture_view(document, grain, surface, zoom)
        })
    }

    fn sync_preview(&mut self) {
        let scene = if self.state.workspace() == Workspace::Encode {
            self.playback_document = None;
            preview::scene(&self.state)
        } else if self.state.workspace() == Workspace::Compare {
            // Compare shows no picture.
            self.playback_document = None;
            preview::Scene {
                stage: None,
                thumbs: Vec::new(),
            }
        } else {
            let shown = self.analysis.shown().filter(|doc| doc.playback_open());
            let stage = shown.and_then(document_subject);
            self.playback_document = stage
                .as_ref()
                .and_then(|_| shown.map(analysis::Document::id));
            preview::Scene {
                stage,
                thumbs: Vec::new(),
            }
        };
        let mut effects = self.preview.sync(scene);
        effects.extend(self.sync_filmstrip_timeline());
        self.sync_live();
        if let Some(doc) = self
            .analysis
            .shown()
            .filter(|doc| Some(doc.id()) == self.playback_document)
        {
            let (surface, zoom) = doc.picture_view();
            for input in [
                preview::Input::Grain(doc.grain()),
                preview::Input::Surface(surface),
                preview::Input::Zoom(zoom),
            ] {
                effects.extend(self.preview.input(input));
            }
        }
        self.send_preview(effects);
        self.sync_reference_preview();
    }

    /// Asks the running job for the live pictures the picture area shows,
    /// or for none.
    fn sync_live(&mut self) {
        if let Some(effect) = self.preview.live_change() {
            // A job worker that cannot take it is ending; its end reports that.
            let _ = self.send_job(effect.request_id, effect.command);
        }
    }

    fn sync_reference_preview(&mut self) {
        let source = self
            .analysis
            .shown()
            .filter(|_| {
                self.state.workspace() == Workspace::Analyze
                    && self.analysis.motion_preview_position().is_some()
            })
            .and_then(|doc| {
                let (frame, index) = doc.reference_preview_picture()?;
                let target = document_subject(doc)?.target()?;
                Some((target, frame, index))
            });
        let effects = match source {
            Some((target, frame, index)) => {
                self.preview.request_reference_preview(target, frame, index)
            }
            None => self.preview.clear_reference_preview(),
        };
        self.send_preview(effects);
    }

    fn auto_init_analyze(&mut self) {
        if self.state.workspace() != Workspace::Analyze {
            return;
        }
        if let Some((_, effects)) = self.analysis.auto_init_shown() {
            self.send_inspect(effects);
        }
    }

    fn sync_filmstrip_timeline(&mut self) -> Vec<preview::Effect> {
        let Some(doc) = self
            .analysis
            .shown()
            .filter(|doc| Some(doc.id()) == self.playback_document)
        else {
            return Vec::new();
        };
        let Some(page) = doc.timeline().page() else {
            return Vec::new();
        };
        let total_outputs = doc.timeline().total_outputs();
        let meta = page
            .buckets
            .iter()
            .filter_map(|bucket| {
                let entry = bucket.entry?;
                let ordinal = entry.output_ordinal?;
                let time_text = entry.time.and_then(crate::present::preview::timeline_time);
                Some(preview::FilmstripMeta {
                    ordinal,
                    rap: entry.random_access,
                    redisplay: entry.showing_offset.is_some()
                        && entry.showing_offset != Some(entry.coded_offset),
                    time_text,
                })
            })
            .collect();
        self.preview
            .sync_filmstrip_timeline(doc.id(), total_outputs, page.complete, meta)
    }

    fn sync_analysis_preview(&mut self) {
        self.auto_init_analyze();
        let navigation = self.analysis.take_timeline_picture();
        if let Some((document, output)) = navigation {
            self.analysis
                .set_document_playback_open(document, output.is_some());
        }
        let restored = self.analysis.take_reference_view();
        if matches!(navigation, Some((_, Some(_)))) && restored.is_none() {
            self.analysis
                .reveal_statistics_block(self.preview.block_picture());
        }
        if let Some((document, view)) = restored {
            let (grain, surface, zoom) = view.picture();
            self.analysis
                .set_picture_view(document, grain, surface, zoom);
        }
        self.sync_preview();
        if let Some((document, view)) = restored {
            let effects = self.preview.restore_history_view(document, view);
            self.send_preview(effects);
            self.note_picture_view();
        }
        if let Some((_, Some(index))) = navigation
            && !restored.is_some_and(|(_, view)| view.atlas_view())
            && let Some(output) = index.checked_add(1)
        {
            let effects = self.preview.pause_document();
            self.send_preview(effects);
            let effects = self.preview.input(preview::Input::SeekOutput(output));
            self.send_preview(effects);
        }
    }

    /// Stops playback for an action on the picture of the stage.
    fn pause_on_stage(&mut self) {
        if self.preview.is_playing() {
            let pause = self.preview.pause_document();
            self.send_preview(pause);
            self.select_stage_picture();
        }
    }

    /// The panels and the graph select the picture that the stage goes to.
    /// Playback leaves the selection behind, so call this when it stops, but
    /// not when it stops for a jump to another place.
    fn select_stage_picture(&mut self) {
        if self.state.workspace() != Workspace::Analyze {
            return;
        }
        let scanned = self
            .analysis
            .shown()
            .is_some_and(|doc| doc.timeline().scan().is_some());
        if let Some(ordinal) = self.preview.active_output_ordinal().filter(|_| scanned) {
            let effects = self
                .analysis
                .input(analysis::Input::SyncTimelineOutput(ordinal));
            self.send_inspect(effects);
        }
    }

    fn sync_block_overlay(&mut self) {
        let analyze = self.state.workspace() == Workspace::Analyze;
        let outlines =
            analyze && self.analysis.overlay().mode != analysis::block_overlay::Mode::Off;
        self.preview.wait_for_blocks(outlines);
        let mut effects = Vec::new();
        if self.preview.is_playing() {
            // A capture for the output that playback leaves must not compete
            // with the decoder of the pictures.
            self.analysis.cancel_overlay(&mut effects);
        }
        let picture = self.preview.outlined_picture().filter(|_| outlines);
        effects.extend(self.analysis.sync_overlay(picture));
        self.send_inspect(effects);
        if !self.analysis.overlay().reads_frame() {
            let shown = self.preview.show_next();
            self.send_preview(shown);
        }
        self.analysis.keep_outlines(self.preview.changing_picture());
        let block_picture = if analyze {
            self.sync_mismatch_analysis_sample();
            self.sync_stage_pixel();
            self.preview.block_picture()
        } else {
            None
        };
        // Inspection is suspended during a drag, but the selected output and
        // its analysis are still valid until the frame itself changes.
        let mut effects = if self.preview.moving_view() {
            Vec::new()
        } else {
            self.analysis.sync_shown_picture(block_picture)
        };
        self.analysis.load_shown_detail(&mut effects);
        if !effects.is_empty() {
            self.send_inspect(effects);
        }
        self.analysis.discard_other_motion_preview();
        self.sync_reference_preview();
        if self.state.workspace() == Workspace::Analyze && self.analysis.shows_scopes() {
            let effects = self.preview.load_scope();
            self.send_preview(effects);
        }
    }

    /// The Stages panel and the main picture show one selected pixel.
    fn sync_stage_pixel(&mut self) {
        let picture = self.preview.block_picture();
        let on_screen = picture.map(|p| (p.document, p.output.coded_offset));
        let panel = self.analysis.shown().map(|d| (d.id(), d.coded_offset()));
        if on_screen == panel
            && let Some((plane, pixel)) = self.analysis.stage_mark()
            && let Some(effects) = self.preview.mark_pixel(plane, pixel)
        {
            self.analysis.stage_marked();
            self.send_preview(effects);
        }
        if let Some(shown) = self.preview.shown_pixel() {
            self.analysis.follow_pixel(&shown);
        }
    }

    /// Applies an action for the displayed block overlay.
    pub fn block_overlay_input(&mut self, input: analysis::BlockOverlayInput) -> Outcome {
        if self.shut_down || self.state.workspace() != Workspace::Analyze {
            return Outcome::nothing();
        }
        if matches!(input, analysis::BlockOverlayInput::Pick { .. }) {
            self.pause_on_stage();
        }
        let picture = self.preview.outlined_picture();
        if picture.is_none()
            && matches!(input, analysis::BlockOverlayInput::Pick { .. })
            && self.preview.changing_picture()
        {
            // The picture under the pointer is on its way out, and its records
            // are gone.
            return self.preview_outcome();
        }
        let view = picture.and_then(|picture| self.preview.history_view(picture.document));
        let point = if let analysis::BlockOverlayInput::Pick {
            x,
            y,
            width,
            height,
        } = input
        {
            if self.analysis.shows_stages() {
                // The click on a block is also a click on a pixel.
                let effects = self.preview.input(preview::Input::PickSample {
                    x,
                    y,
                    width,
                    height,
                });
                self.send_preview(effects);
                self.sync_stage_pixel();
            }
            self.preview.block_point(x, y, width, height)
        } else {
            None
        };
        let mut effects = self.analysis.change_overlay(input, picture, point, view);
        self.analysis.load_shown_detail(&mut effects);
        self.send_inspect(effects);
        self.preview_outcome()
    }

    /// Zooms the Analyze viewer onto the selected decoder block/transform, or
    /// onto the active sample coordinate when no block is selected.
    pub fn zoom_selection(&mut self) -> Outcome {
        if self.shut_down || self.state.workspace() != Workspace::Analyze {
            return Outcome::nothing();
        }
        self.pause_on_stage();
        self.sync_block_overlay();
        if let Some(rect) = self.analysis.selected_block_rect() {
            return self.preview_input(preview::Input::ZoomToRect(rect));
        }
        self.preview_input(preview::Input::ZoomToSample)
    }

    /// Handles a user action on the Analyze thumbnail filmstrip.
    pub fn filmstrip_input(&mut self, input: preview::FilmstripInput) -> Outcome {
        if self.shut_down || self.state.workspace() != Workspace::Analyze {
            return Outcome::nothing();
        }
        let navigating = matches!(
            input,
            preview::FilmstripInput::Pick(_)
                | preview::FilmstripInput::Step(_)
                | preview::FilmstripInput::JumpEnd(_)
        );
        if navigating {
            self.mismatch_navigated();
        }
        let effects = self.preview.filmstrip_input(input);
        self.send_preview(effects);
        if navigating {
            self.select_stage_picture();
        }
        self.sync_block_overlay();
        Outcome {
            analysis: self.analysis.take_dirty(),
            preview: self.preview.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// Selects a byte range linked to the displayed output.
    pub fn preview_show_bytes(&mut self, link: i32) -> Outcome {
        if let Some((document, offset)) = self.preview.output_byte(link) {
            let effects = self.preview.pause_document();
            self.send_preview(effects);
            return self.analysis_input(analysis::Input::PlaybackByte { document, offset });
        }
        Outcome::nothing()
    }

    fn explain_sample(&mut self) -> Outcome {
        self.sync_stage_pixel();
        if let Some(picture) = self.preview.block_picture()
            && let Some(offset) = picture.output.coded_offset
            && let Some(shown) = self.preview.shown_pixel()
            && let Some(point) = shown.sample()
        {
            let effects = self.analysis.go_to_operation(analysis::stages::Replay {
                offset,
                selection: picture.selection,
                point,
                grain: shown.grain,
                saved: None,
            });
            self.send_inspect(effects);
        } else {
            self.analysis.explain_unavailable();
        }
        self.sync_block_overlay();
        Outcome {
            analysis: self.analysis.take_dirty(),
            preview: self.preview.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// The user did something in the Analyze workspace.
    pub fn analysis_input(&mut self, input: analysis::Input) -> Outcome {
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        if matches!(
            input,
            analysis::Input::ResizeNavigator(_)
                | analysis::Input::ResizeInspector(_)
                | analysis::Input::ResizeDock(_)
        ) {
            let effects = self.analysis.input(input);
            self.send_inspect(effects);
            outcome.analysis = self.analysis.take_dirty();
            return outcome;
        }
        if input == analysis::Input::Stage(analysis::StageInput::ExplainSample) {
            return self.explain_sample();
        }
        if input == analysis::Input::TogglePlayback {
            self.analysis.toggle_shown_playback();
            self.sync_preview();
            return self.preview_outcome();
        }
        if input == analysis::Input::Resolve
            && let Some(doc) = self.analysis.shown()
            && *doc.phase() == analysis::Phase::Missing
        {
            // The answer goes to this document, whichever is shown then.
            if self.locating.replace(doc.path().to_path_buf()).is_none() {
                outcome.ui.push(UiEffect::ShowLocateDialog);
            }
            return outcome;
        }
        let follows_hit = matches!(
            input,
            analysis::Input::Statistics(
                analysis::StatisticsInput::Timeline | analysis::StatisticsInput::Inspect(_)
            ) | analysis::Input::Buffer(analysis::BufferInput::Follow(_))
        );
        if follows_hit
            || matches!(
                input,
                analysis::Input::TimelineSelect(_) | analysis::Input::TimelineStep(_)
            )
        {
            let pause = self.preview.pause_document();
            self.send_preview(pause);
        }
        let view = if follows_hit
            || matches!(
                input,
                analysis::Input::Layer(analysis::LayerInput::Canvas(_))
                    | analysis::Input::FollowReference(_)
                    | analysis::Input::BlockMotion(analysis::BlockMotionInput::Follow(_))
                    | analysis::Input::TimelineSelect(_)
                    | analysis::Input::Back
                    | analysis::Input::Forward
            ) {
            let view = self
                .analysis
                .shown()
                .and_then(|document| self.preview.history_view(document.id()));
            self.analysis.save_reference_view(view);
            view
        } else {
            None
        };
        if follows_hit
            || matches!(
                input,
                analysis::Input::TimelineSelect(_)
                    | analysis::Input::TimelineStep(_)
                    | analysis::Input::TimelineCancel
                    | analysis::Input::Back
                    | analysis::Input::Forward
                    | analysis::Input::Show(_)
            )
        {
            self.mismatch_navigated();
        }
        let policy = self.canvas_policy();
        let effects = self.analysis.input_with_view(input, view);
        outcome.compare |= self.update_canvases(policy);
        if let Some((id, save)) = self.analysis.take_entropy_dialog() {
            outcome.ui.push(UiEffect::ShowEntropyDialog { id, save });
        }
        self.send_inspect(effects);
        // A document shown now, or relinked, may not be read yet.
        self.read_if_shown();
        self.persist_view();
        self.sync_analysis_preview();
        self.sync_block_overlay();
        outcome.analysis = self.analysis.take_dirty();
        outcome.preview = self.preview.take_dirty();
        outcome
    }

    /// Apply a completed file task only to the same entropy capture.
    pub fn entropy_file_finished(&mut self, reply: analysis::EntropyReply) -> Outcome {
        let mut outcome = Outcome::nothing();
        outcome.analysis = !self.shut_down && self.analysis.finish_trace(reply);
        outcome
    }

    /// The Locate dialog closed; `None` means it was cancelled.
    pub fn locate_picked(&mut self, path: Option<PathBuf>) -> Outcome {
        match (self.locating.take(), path) {
            (Some(missing), Some(to)) => {
                self.analysis_input(analysis::Input::Relink { missing, to })
            }
            _ => Outcome::nothing(),
        }
    }

    /// Every job of the workspaces; see [`jobs::list`].
    #[must_use]
    pub fn jobs(&self) -> Vec<jobs::Job<'_>> {
        let mut jobs = jobs::list(&self.state, &self.analysis);
        jobs.extend(self.exports.rows().iter().map(jobs::export));
        jobs.extend(jobs::comparison(&self.compare));
        jobs.extend(jobs::measurement(&self.metrics));
        jobs.extend(self.difference_job());
        if let Some(id) = self.preview.scope_job() {
            jobs.push(jobs::Job {
                work: Work::Scope(id),
                state: jobs::State::Running,
            });
        }
        // A batch can have thousands of files, so the other jobs come first.
        jobs.extend(self.batch.files.iter().map(jobs::validation));
        jobs
    }

    /// What Studio works on, the work that the user waits for first.
    #[must_use]
    pub fn work(&self) -> Option<work::Work> {
        let of = |source, text: &str, can_stop| work::Work {
            source,
            text: text.to_owned(),
            can_stop,
        };
        if let Some(text) = self.preview.work() {
            return Some(of(work::Source::Picture, text, self.preview.waiting()));
        }
        if self.analysis.overlay().busy() {
            return Some(of(work::Source::Blocks, "Reading the blocks", true));
        }
        if let Some(text) = self.analysis.work() {
            let references = self
                .analysis
                .shown()
                .is_some_and(|doc| doc.references.busy());
            return Some(of(work::Source::Panel, text, references));
        }
        let jobs = self.jobs();
        let running = jobs
            .iter()
            .position(|job| matches!(job.state, jobs::State::Running | jobs::State::Cancelling));
        if let Some(at) = running {
            let text = crate::present::jobs::working(&jobs[at]);
            return Some(of(work::Source::Job(at), &text, jobs[at].can_cancel()));
        }
        if self.compare_pictures.update_busy() && !self.compare_pictures.is_playing() {
            return Some(of(work::Source::Panel, "Decoding the pictures", false));
        }
        self.preview
            .making_thumbnails()
            .then(|| of(work::Source::Background, "Making thumbnails", false))
    }

    /// Stops the work of `source`, the one that the window names. Other work
    /// can run by now, and it goes on.
    pub fn stop_work(&mut self, source: work::Source, now: Instant) -> Outcome {
        let work = self.work();
        match work.filter(|work| work.can_stop && work.source == source) {
            Some(work) => match work.source {
                work::Source::Picture => self.preview_input(preview::Input::CancelDecode),
                work::Source::Blocks => self.block_overlay_input(analysis::BlockOverlayInput::Stop),
                work::Source::Job(index) => self.cancel_job(index, now),
                work::Source::Panel => self.analysis_input(analysis::Input::StopReferences),
                work::Source::Background => Outcome::nothing(),
            },
            None => Outcome::nothing(),
        }
    }

    /// Shows the job at `index` of [`Self::jobs`] where it belongs: its
    /// file in Encode, or its document in Analyze.
    pub fn show_job(&mut self, index: usize, now: Instant) -> Outcome {
        let jobs = self.jobs();
        let target = jobs
            .get(index)
            .filter(|job| job.can_show())
            .map(|job| job.work);
        let target = match target {
            Some(Work::Validate(file)) => return self.show_batch(file.id, now),
            Some(Work::Export(job)) => {
                let mut outcome = Outcome::nothing();
                if let Some(path) = job.reveal_path() {
                    outcome.ui.push(UiEffect::Reveal(path));
                }
                return outcome;
            }
            Some(Work::Compare(_) | Work::Measure(_) | Work::Difference(_)) => {
                return self.dispatch(Intent::WorkspaceRequested(Workspace::Compare), now);
            }
            Some(Work::Scope(_)) => {
                let mut outcome = self.analysis_input(analysis::Input::ChooseInspectDetail(
                    analysis::InspectDetail::Scopes.as_index(),
                ));
                outcome.merge(self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now));
                return outcome;
            }
            Some(Work::Convert(item)) => Some((Workspace::Encode, self.index_of_item(item.id()))),
            Some(Work::Inspect(at, _)) => Some((Workspace::Analyze, Some(at))),
            None => None,
        };
        let mut outcome = Outcome::nothing();
        match target {
            Some((Workspace::Analyze, Some(at))) => {
                outcome.merge(self.analysis_input(analysis::Input::Show(int(at))));
                outcome.merge(self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now));
            }
            Some((_, row)) => {
                outcome.merge(self.dispatch(Intent::WorkspaceRequested(Workspace::Encode), now));
                if let Some(row) = row {
                    outcome.merge(self.dispatch(Intent::RowSelected(int(row)), now));
                }
            }
            None => {}
        }
        outcome
    }

    /// Cancels the job at `index` of [`Self::jobs`], if it can be.
    pub fn cancel_job(&mut self, index: usize, now: Instant) -> Outcome {
        let target = self
            .jobs()
            .get(index)
            .filter(|job| job.can_cancel())
            .map(|job| job.work);
        match target {
            Some(Work::Scope(_)) => self.preview_input(preview::Input::CancelScope),
            Some(Work::Convert(_)) => self.dispatch(Intent::CancelRequested, now),
            Some(Work::Inspect(at, _)) => {
                self.analysis_input(analysis::Input::CancelDocument(int(at)))
            }
            Some(Work::Validate(file)) => self.cancel_batch_file(file.id, now),
            Some(Work::Export(job)) => self.cancel_export_file(job.id, now),
            // The same stop as in Compare.
            Some(Work::Compare(_)) => self.compare_input(crate::compare::Input::Stop, now),
            Some(Work::Measure(_)) => self.metrics_input(crate::metrics::Input::Stop),
            Some(Work::Difference(_)) => self.stop_first_difference(),
            None => Outcome::nothing(),
        }
    }

    fn index_of_item(&self, id: crate::queue::ItemId) -> Option<usize> {
        self.state.items().iter().position(|i| i.id() == id)
    }

    /// Open to Analyze: shows Analyze and its Open dialog.
    pub fn analyze_open_requested(&mut self, now: Instant) -> Outcome {
        let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now);
        if !self.shut_down && !self.analyze_dialog {
            self.analyze_dialog = true;
            outcome.ui.push(UiEffect::ShowAnalyzeDialog);
        }
        outcome
    }

    /// The Analyze Open dialog closed; empty means it was cancelled.
    pub fn analyze_picked(&mut self, paths: Vec<PathBuf>) -> Outcome {
        self.analyze_dialog = false;
        if paths.is_empty() {
            return Outcome::nothing();
        }
        self.analysis_input(analysis::Input::Open(paths))
    }

    /// Open in Analyze: the shown file's converted result, as it was
    /// verified. Nothing in the queue changes.
    pub fn analyze_result(&mut self, now: Instant) -> Outcome {
        match self.state.analyzable() {
            Some(result) => self.open_result(result, now),
            None => Outcome::nothing(),
        }
    }

    /// Open in Analyze or Compare with Source, for the completed encode at
    /// `index` of [`Self::jobs`]. Nothing in the queue changes.
    pub fn job_result(&mut self, index: usize, to: Workspace, now: Instant) -> Outcome {
        let Some(item) = self
            .jobs()
            .get(index)
            .filter(|job| job.has_result())
            .and_then(|job| match job.work {
                Work::Convert(item) => Some(item.id()),
                _ => None,
            })
        else {
            return Outcome::nothing();
        };
        match to {
            Workspace::Analyze => match self.state.analyzable_item(item) {
                Some(result) => self.open_result(result, now),
                None => Outcome::nothing(),
            },
            Workspace::Compare => match self.state.comparable_item(item) {
                Some(result) => self.pair_result(result, now),
                None => Outcome::nothing(),
            },
            Workspace::Encode => Outcome::nothing(),
        }
    }

    fn open_result(&mut self, result: analysis::ResultOf, now: Instant) -> Outcome {
        let mut outcome = self.analysis_input(analysis::Input::OpenResult(result));
        outcome.merge(self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now));
        outcome
    }

    /// Sends inspect commands, starting the inspect process first if none
    /// runs. A process that cannot be written to ends by itself; its end of
    /// stream is what reports it.
    fn send_inspect(&mut self, effects: Vec<analysis::Effect>) {
        for effect in effects {
            if let Command::AnalysisOpenProgressive { document, .. } = &effect.command {
                // The engine can queue the read: this is its earliest time.
                let tick = self.changed_files.start();
                self.analyze_reads.push((*document, tick));
            }
            if self.inspector.is_none() {
                let spawn = self.inspectors_started;
                self.inspectors_started += 1;
                match self.spawn_as(Role::Inspect, Route::Inspect(spawn)) {
                    Ok(worker) => self.inspector = Some((spawn, worker)),
                    Err(why) => {
                        self.analysis.engine_failed(&why);
                        return;
                    }
                }
            }
            if let Some((_, worker)) = &mut self.inspector
                && worker.send(effect.request_id, effect.command).is_err()
            {
                worker.close_input();
            }
        }
        if self.inspector.is_some() && !self.analysis.needs_engine() {
            // Dropping it ends its input; it exits and is reaped without
            // blocking. Its late answers are for an older spawn.
            self.inspector = None;
            self.analysis.engine_released();
        }
    }

    /// One delivery from inspect process number `spawn`; older processes
    /// are ignored.
    fn deliver_inspect(&mut self, spawn: u64, delivery: Delivery, now: Instant) -> Outcome {
        if self.inspector.as_ref().is_none_or(|(n, _)| *n != spawn) {
            if let Delivery::Pictures(slot) = delivery {
                let _ = slot.take();
            }
            return Outcome::nothing();
        }
        // The findings of the documents before the delivery, which can change them.
        let before = self.analyze_findings();
        let mut located = None;
        let effects = match delivery {
            Delivery::Advanced(_)
            | Delivery::JournalSaved(_)
            | Delivery::Related(_)
            | Delivery::Fingerprint(..)
            | Delivery::FreeSpace(_)
            | Delivery::Destinations(_)
            | Delivery::PartialCleaned { .. }
            | Delivery::ExportDestinations(_)
            | Delivery::ExportCleaned(_)
            | Delivery::Pairs(_)
            | Delivery::Thumbnails(_) => {
                return Outcome::nothing();
            }
            Delivery::Blocks {
                request_id,
                document,
                list,
            } => self.analysis.block_list(request_id, document, list),
            Delivery::Event(envelope) => {
                if let Event::AnalysisLocated { document, .. } = &envelope.body {
                    located = Some((*document, envelope.request_id));
                }
                self.analysis.event(envelope.request_id, envelope.body)
            }
            Delivery::Pictures(slot) => {
                // The inspect process sends no pictures.
                let _ = slot.take();
                Vec::new()
            }
            Delivery::Ended(ending) => {
                self.inspector = None;
                self.analysis.process_ended(&ending_text(&ending));
                Vec::new()
            }
        };
        self.send_inspect(effects);
        let mut outcome = self.analyze_found(&before);
        outcome.merge(self.finish_benchmark_visit(now, located));
        outcome.decisions |= self.invalidate_changed_pair();
        self.persist_view();
        let analysis = self.analysis.take_dirty();
        if analysis {
            self.sync_analysis_preview();
            self.sync_block_overlay();
        }
        outcome.merge(Outcome {
            analysis: self.analysis.take_dirty() || analysis,
            preview: self.preview.take_dirty(),
            ..Outcome::nothing()
        });
        outcome
    }

    /// Routes one worker delivery. A temporary file that it announces is
    /// answered once a journal that holds it is on disk, or at once when
    /// this session saves no journal.
    pub fn deliver(&mut self, route: Route, delivery: Delivery, now: Instant) -> Outcome {
        let announced = record::announced(&delivery);
        let mut outcome = self.deliver_to(route, delivery, now);
        outcome.merge(self.sync_written_evidence());
        outcome.compare |= self.sync_canvases();
        outcome.compare |= self.take_difference_dirty();
        if !self.shut_down && matches!(route, Route::Batch(_) | Route::Metrics(_)) {
            self.persist_staged();
        }
        if let Some((request, partial)) = announced {
            self.acknowledge_temp(route, request, partial);
        }
        outcome
    }

    fn deliver_to(&mut self, route: Route, delivery: Delivery, now: Instant) -> Outcome {
        let nothing = Outcome::nothing();
        if self.shut_down {
            return nothing;
        }
        match route {
            Route::Hello => {
                // Only the first delivery answers; the stream ending after
                // it is the worker exiting as asked. Dropping it reaps it.
                if self.hello.take().is_some() {
                    self.engine_answered(EngineStatus::from_hello(delivery), now)
                } else {
                    nothing
                }
            }
            Route::Probe(id) => self.deliver_probe(id, delivery, now),
            Route::Job(id) => self.deliver_job(id, delivery, now),
            Route::Journal(id) => {
                let Delivery::JournalSaved(result) = delivery else {
                    return nothing;
                };
                if self.encode_save != Some(id) {
                    return nothing;
                }
                self.encode_save = None;
                if self
                    .prepared
                    .as_ref()
                    .is_none_or(|(current, _)| *current != id)
                {
                    return self.dispatch(Intent::WorkerIdle, now);
                }
                // A failed save does not stop the job, as in a session
                // without a journal. The row shows the caution.
                if let Err(why) = result {
                    self.state.unsaved(id, why);
                }
                self.start_prepared(id, now)
            }
            Route::Advanced(generation) => self.deliver_advanced(generation, delivery),
            Route::Related(request) => match delivery {
                Delivery::Related(result) => {
                    self.dispatch(Intent::RelatedPrepared { request, result }, now)
                }
                _ => nothing,
            },
            Route::Preview(spawn) => self.deliver_preview(spawn, delivery),
            Route::Inspect(spawn) => self.deliver_inspect(spawn, delivery, now),
            Route::Batch(spawn) => self.deliver_batch(spawn, delivery, now),
            Route::Compare(spawn) => self.deliver_compare(spawn, delivery),
            Route::Metrics(spawn) => self.deliver_metrics(spawn, delivery),
            Route::Semantic(spawn) => self.deliver_semantic(spawn, delivery),
            Route::Reduction(spawn) => self.deliver_reduction(spawn, delivery),
            Route::Benchmark(spawn) => self.deliver_benchmark(spawn, delivery, now),
            Route::Difference(spawn) => self.deliver_difference(spawn, delivery),
            Route::Canvases(spawn) => self.deliver_canvases(spawn, delivery),
            Route::ComparePictures(spawn) => self.deliver_compare_pictures(spawn, delivery),
            Route::Trace(spawn) => self.deliver_trace(spawn, delivery),
            Route::Export(id) => self.deliver_export(id, delivery, now),
            Route::ExportSaved(id) => self.export_saved(id, delivery, now),
            Route::TempRecorded(key) => self.temp_journalled(key, delivery),
            Route::Experiment(spawn) => self.deliver_experiment(spawn, delivery, now),
            Route::ExperimentSource(check) => self.experiment_source_checked(check, delivery),
            Route::ExperimentSpace(check) => self.output_space_checked(check, delivery),
            Route::Destinations(id) => self.destinations_checked(id, delivery, now),
            Route::SourceSize(id) => self.source_size_read(id, &delivery, now),
            Route::PartialCleaned(item) => self.partial_cleaned(item, delivery, now),
            Route::ExportDestinations(check) => self.export_checked(check, delivery, now),
            Route::ExportCleaned(cleanup) => self.export_cleaned(cleanup, delivery, now),
            Route::ReportCleaned(cleanup) => self.report_cleaned(cleanup, delivery),
        }
    }

    fn deliver_probe(&mut self, id: u64, delivery: Delivery, now: Instant) -> Outcome {
        let nothing = Outcome::nothing();
        let result = match delivery {
            Delivery::Advanced(_)
            | Delivery::JournalSaved(_)
            | Delivery::Related(_)
            | Delivery::Fingerprint(..)
            | Delivery::FreeSpace(_)
            | Delivery::Destinations(_)
            | Delivery::PartialCleaned { .. }
            | Delivery::ExportDestinations(_)
            | Delivery::ExportCleaned(_)
            | Delivery::Pairs(_)
            | Delivery::Thumbnails(_)
            | Delivery::Blocks { .. } => {
                return nothing;
            }
            Delivery::Event(e) if e.request_id != id => return nothing,
            Delivery::Pictures(slot) => {
                let _ = slot.take();
                return nothing;
            }
            Delivery::Event(e) => match e.body {
                Event::Probed { facts } => Ok(*facts),
                Event::Failed { failure, .. } => Err(ProbeFailure::from(failure)),
                Event::Error { message, .. } => Err(ProbeFailure::other(format!(
                    "The engine refused: {message}"
                ))),
                _ => return nothing,
            },
            Delivery::Ended(ending) => {
                if self
                    .probe
                    .as_ref()
                    .is_some_and(|(current, _)| *current == id)
                {
                    self.probe = None;
                }
                Err(ProbeFailure::other(format!(
                    "The engine stopped without answering ({}).",
                    ending_text(&ending)
                )))
            }
        };
        // A probe that already answered ignores this one.
        self.dispatch(Intent::ProbeAnswered { id, result }, now)
    }

    fn deliver_job(&mut self, id: u64, delivery: Delivery, now: Instant) -> Outcome {
        let nothing = Outcome::nothing();
        // A job that found its source changed may be about the experiment source.
        if let Delivery::Event(Envelope {
            body: Event::Failed { failure, file },
            ..
        }) = &delivery
            && failure.code == FailureCode::SourceChanged
        {
            self.check_experiment_source();
            // The engine found that the source is not the file of the job:
            // the file that the probe of the source read.
            let source = self
                .state
                .items()
                .iter()
                .find(|item| item.attempt().is_some_and(|attempt| attempt.request == id))
                .map(|item| {
                    let probed = item.facts().and_then(|facts| facts.file.clone());
                    (WirePath::from_path(item.source()), probed)
                });
            if let Some((source, probed)) = source {
                self.changed_files
                    .observe(&source, file.as_ref(), probed.as_ref(), 0);
            }
        }
        let reaped = matches!(delivery, Delivery::Ended(_))
            && self.job.as_ref().is_some_and(|(current, _)| *current == id);
        if reaped {
            self.job = None;
        }
        if self
            .preflight
            .as_ref()
            .is_some_and(|preflight| preflight.id == id)
        {
            return self.deliver_preflight(id, delivery, now);
        }
        let input = match delivery {
            Delivery::Advanced(_)
            | Delivery::JournalSaved(_)
            | Delivery::Related(_)
            | Delivery::Fingerprint(..)
            | Delivery::FreeSpace(_)
            | Delivery::Destinations(_)
            | Delivery::PartialCleaned { .. }
            | Delivery::ExportDestinations(_)
            | Delivery::ExportCleaned(_)
            | Delivery::Pairs(_)
            | Delivery::Thumbnails(_)
            | Delivery::Blocks { .. } => {
                return nothing;
            }
            Delivery::Event(e) if e.request_id != id => {
                eprintln!(
                    "{}: ignoring an event for request {} during job {id}",
                    crate::APP_NAME,
                    e.request_id
                );
                return nothing;
            }
            Delivery::Event(Envelope {
                body:
                    Event::JobPolicy {
                        first,
                        total,
                        values,
                    },
                ..
            }) => return self.confirm_policy(id, first, total, &values, now),
            Delivery::Event(Envelope {
                body: Event::PictureUnavailable { message, .. },
                ..
            }) => {
                self.preview.live_unavailable(id, &message);
                return self.preview_outcome();
            }
            Delivery::Event(e) => activity::Input::Event(e.body),
            Delivery::Pictures(slot) => {
                if let Some(picture) = slot.take().filter(|p| p.request_id == id) {
                    self.preview.live(id, picture);
                }
                return self.preview_outcome();
            }
            Delivery::Ended(ending) => {
                if reaped {
                    self.clear_preflight();
                }
                activity::Input::WorkerEnded {
                    detail: ending_text(&ending),
                }
            }
        };
        self.dispatch(Intent::Job { id, input }, now)
    }

    fn preview_outcome(&mut self) -> Outcome {
        if let Some((document, selection, status)) = self.preview.take_layer_decode_feedback() {
            self.analysis
                .update_layer_decode_status(document, selection, status);
        }
        self.sync_block_overlay();
        Outcome {
            analysis: self.analysis.take_dirty(),
            preview: self.preview.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// One delivery from preview process number `spawn`; older processes
    /// are ignored.
    fn deliver_preview(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        let current = self.previewer.as_ref().is_some_and(|(n, _)| *n == spawn);
        let was_playing = self.preview.is_playing();
        let effects = match delivery {
            Delivery::Advanced(_)
            | Delivery::JournalSaved(_)
            | Delivery::Related(_)
            | Delivery::Fingerprint(..)
            | Delivery::FreeSpace(_)
            | Delivery::Destinations(_)
            | Delivery::PartialCleaned { .. }
            | Delivery::ExportDestinations(_)
            | Delivery::ExportCleaned(_)
            | Delivery::Pairs(_)
            | Delivery::Blocks { .. } => {
                return Outcome::nothing();
            }
            Delivery::Pictures(slot) => match slot.take() {
                Some(picture) if current => self.preview.picture(picture),
                _ => Vec::new(),
            },
            Delivery::Thumbnails(slot) => {
                return slot
                    .take()
                    .filter(|_| current)
                    .map_or_else(Outcome::nothing, |waiting| self.played_thumbnails(waiting));
            }
            _ if !current => Vec::new(),
            Delivery::Event(envelope) => self.preview_event(envelope.body),
            Delivery::Ended(ending) => {
                let intentional = self
                    .previewer
                    .take()
                    .is_some_and(|(_, worker)| worker.stopped_cleanly_for_update());
                if intentional {
                    return self.preview_outcome();
                }
                let incompatible = matches!(
                    ending.error,
                    Some(ProtocolError::IncompatibleVersion { .. })
                );
                self.preview
                    .process_ended(&ending_text(&ending), incompatible)
            }
        };
        if was_playing && !self.preview.is_playing() {
            self.select_stage_picture();
        }
        self.preview_answer(effects)
    }

    /// One answer of the current preview process.
    fn preview_event(&mut self, event: Event) -> Vec<preview::Effect> {
        match event {
            Event::CanvasSample {
                generation,
                key,
                point,
                color,
                inputs,
            } => {
                let mut effects = Vec::new();
                if let Some((document, view, next)) =
                    self.preview
                        .canvas_answer(generation, key, point, color, inputs, &mut effects)
                {
                    self.visit_input(document, view, next);
                }
                effects
            }
            Event::PictureScope {
                generation,
                query,
                first,
                page,
            } => self.preview.scope_answer(generation, &query, first, page),
            Event::PictureSample {
                generation,
                ordinal,
                grain,
                point,
                color,
            } => self
                .preview
                .sample_answer(generation, ordinal, grain, point, color),
            Event::PictureProgress {
                generation,
                stage,
                completed,
                total,
            } => {
                self.preview.progress(generation, stage, completed, total);
                Vec::new()
            }
            Event::PictureUnavailable {
                generation,
                code,
                message,
                file,
                ..
            } => self.preview.unavailable(generation, code, &message, file),
            Event::PlaybackEnded { generation, frame } => {
                self.preview.playback_ended(generation, frame)
            }
            Event::Error { message, .. } => {
                self.previewer = None;
                self.preview.refused(&message)
            }
            // Nothing else is sent to the preview process's requests.
            _ => Vec::new(),
        }
    }

    fn played_thumbnails(&mut self, pictures: Vec<engine::Picture>) -> Outcome {
        let effects = self.preview.played_thumbnails(pictures);
        if self.preview.is_playing() {
            // The next picture or the end of the playback draws them.
            self.send_preview(effects);
            return Outcome::nothing();
        }
        self.preview_answer(effects)
    }

    /// Carries out what the preview asked for after an answer of the
    /// engine. An Analyze file that the answer found changed goes to the
    /// record of changed files.
    fn preview_answer(&mut self, effects: Vec<preview::Effect>) -> Outcome {
        self.send_preview(effects);
        let mut outcome = self.preview_outcome();
        if let Some((document, path, file)) = self.preview.take_changed_file() {
            outcome.merge(self.file_changed(document, &path, file.as_ref()));
        }
        outcome
    }

    /// Sends preview commands, starting the preview process first if none
    /// runs. A process that cannot be written to ends by itself; its end
    /// of stream is what reports it.
    fn send_preview(&mut self, effects: Vec<preview::Effect>) {
        for effect in effects {
            if self.previewer.is_none()
                && matches!(effect.command, Command::CloseDocumentPlayback { .. })
            {
                continue;
            }
            if self.previewer.is_none() {
                let spawn = self.previewers_started;
                self.previewers_started += 1;
                match self.spawn_as(Role::Preview, Route::Preview(spawn)) {
                    Ok(worker) => self.previewer = Some((spawn, worker)),
                    Err(why) => {
                        // Gives up, so nothing further is returned.
                        let _ = self.preview.spawn_failed(&why);
                        return;
                    }
                }
            }
            if let Some((_, worker)) = &mut self.previewer
                && worker.send(effect.request_id, effect.command).is_err()
            {
                worker.close_input();
            }
        }
    }

    fn perform(&mut self, effect: Effect, pending: &mut VecDeque<Intent>, ui: &mut Vec<UiEffect>) {
        match effect {
            Effect::ShowOpenDialog => ui.push(UiEffect::ShowOpenDialog),
            Effect::ShowSaveDialog {
                directory,
                file_name,
                output,
            } => ui.push(UiEffect::ShowSaveDialog {
                directory,
                file_name,
                output,
            }),
            Effect::Reveal(path) => ui.push(UiEffect::Reveal(path)),
            Effect::CheckDestinations { id, check } => self.check_destinations(id, check, pending),
            Effect::Probe { request } => {
                let id = request.id;
                self.read_source_size(id, request.path.clone(), pending);
                // Replacing an older probe drops its worker, which then exits.
                let started = self.spawn(Route::Probe(id)).and_then(|mut worker| {
                    let command = Command::Probe {
                        source: WirePath::from_path(&request.path),
                        video_stream: request.video_stream,
                    };
                    worker
                        .send(id, command)
                        .map_err(|e| format!("could not ask the engine: {e}"))?;
                    worker.close_input();
                    Ok(worker)
                });
                match started {
                    Ok(worker) => self.probe = Some((id, worker)),
                    Err(message) => {
                        self.probe = None;
                        pending.push_back(Intent::ProbeAnswered {
                            id,
                            result: Err(ProbeFailure::other(message)),
                        });
                    }
                }
            }
            Effect::PrepareRelated { request, job } => self.prepare_related(request, *job, pending),
            Effect::Start { id, job } => self.begin_preflight(id, job, pending),
            Effect::Worker { id, effect } => {
                if effect == activity::Effect::SendCancel
                    && self.confirming.is_some_and(|(current, _)| current == id)
                {
                    self.confirming = None;
                }
                if effect == activity::Effect::SendCancel
                    && (self
                        .preflight
                        .as_ref()
                        .is_some_and(|preflight| preflight.id == id)
                        || self
                            .prepared
                            .as_ref()
                            .is_some_and(|(current, _)| *current == id))
                {
                    self.clear_preflight();
                    self.stop_preflight_worker(id);
                    pending.push_back(Intent::Job {
                        id,
                        input: activity::Input::Event(Event::Cancelled),
                    });
                    return;
                }
                let Some((_, worker)) = self.job.as_mut().filter(|(current, _)| *current == id)
                else {
                    return;
                };
                match effect {
                    activity::Effect::None => {}
                    activity::Effect::SendCancel => {
                        // Cancel carries the job's request id: it is about that job.
                        if worker.send(id, Command::Cancel).is_err() {
                            // The worker is already gone; its end of stream decides.
                            worker.close_input();
                        }
                        ui.push(UiEffect::CancelTimer(id));
                    }
                    activity::Effect::CloseInput => worker.close_input(),
                    activity::Effect::Kill => worker.kill(),
                }
            }
            Effect::CleanPartial {
                item,
                partial,
                destination,
            } => self.clean_partial(item, partial, destination),
        }
    }

    fn spawn(&self, route: Route) -> Result<Worker, String> {
        self.spawn_as(Role::Worker, route)
    }

    fn spawn_as(&self, role: Role, route: Route) -> Result<Worker, String> {
        let engine = self.engine.as_ref().map_err(Clone::clone)?;
        let post = Arc::clone(&self.post);
        Worker::spawn_with_data_dir(
            engine,
            role,
            self.inspect_data_dir.as_deref(),
            self.filmstrip_dir.as_deref(),
            move |delivery| {
                // Only Analyze shows maps. This runs on the engine's reader
                // thread, so that the UI thread does not sort the records.
                let delivery = if matches!(route, Route::Inspect(_)) {
                    delivery.with_block_map()
                } else {
                    delivery
                };
                post(route, delivery);
            },
        )
        .map_err(|e| e.to_string())
    }

    /// The view record of the workspace and the Analyze documents.
    fn view(&self) -> JournalView {
        let (saved, shown) = self.analysis.saved();
        JournalView {
            comparison: self.compare.saved().map(|saved| SavedComparison {
                position: self.compare_pictures.saved_position(),
                view: self.compare_pictures.saved_view(),
                ..saved
            }),
            investigation: self.investigation.record().clone(),
            metrics: self.metrics.saved().cloned(),
            layout: self.analysis.layout(),
            experiment: self.lab.experiment().cloned(),
            curves: self.lab.saved_curves().cloned(),
            ..journal::view(self.state.workspace(), &saved, shown)
        }
    }

    /// Submits the journal when the documents or the workspace changed.
    /// A selection, filter or byte view alone waits for the next save (any
    /// change of the queue, or quit), so moving through rows costs no
    /// write each.
    fn persist_view(&mut self) {
        let outline = |view: &JournalView| {
            let mut view = view.clone();
            for doc in &mut view.documents {
                if let Some(read) = &mut doc.read {
                    read.selected_element = None;
                    read.filter = RowFilter::default();
                    read.bytes_shown = true;
                    read.tab = 0;
                }
            }
            if let Some(comparison) = &mut view.comparison {
                comparison.position = None;
            }
            view
        };
        let workbench = journal::WorkbenchPrefs::from_layout(self.analysis.workbench());
        let reduce_motion = self.persisted_reduce_motion();
        let changed = self
            .saved_view
            .as_ref()
            .is_none_or(|saved| outline(saved) != outline(&self.view()))
            || self.saved_workbench != workbench
            || self.saved_reduce_motion != reduce_motion;
        if self.journal.is_some() && changed {
            self.persist();
        }
    }

    fn persisted_reduce_motion(&self) -> Option<crate::motion::ReduceMotionPref> {
        (self.reduce_motion != crate::motion::ReduceMotionPref::System)
            .then_some(self.reduce_motion)
    }

    /// How report writers on other threads record their temporary files in
    /// the journal; `None` when this session saves no journal.
    #[must_use]
    pub fn staging(&self) -> Option<journal::Staging> {
        self.journal.as_ref().map(Writer::staging)
    }

    /// Submits the journal if it differs from the last one submitted.
    /// Returns false when the journal could not be encoded, so nothing was
    /// submitted.
    fn persist(&mut self) -> bool {
        let view = self.view();
        let Some(writer) = &self.journal else {
            return true;
        };
        let journal = self.journal_snapshot(view.clone());
        self.saved_view = Some(view);
        self.saved_workbench = journal.workbench;
        self.saved_reduce_motion = journal.reduce_motion;
        self.saved_staged.clone_from(&journal.staged);
        let Ok(bytes) = journal::encode(&journal) else {
            return false;
        };
        if self.saved.as_ref() != Some(&bytes) {
            writer.submit(journal);
            self.saved = Some(bytes);
        }
        true
    }

    /// The temporary files that the inspect processes announced for the
    /// reports they write now, and those whose removal runs.
    fn engine_staged(&self) -> Vec<journal::StagedFile> {
        [self.batch.partial(), self.metrics.partial()]
            .into_iter()
            .flatten()
            .chain(self.report_cleanups.files())
            .map(|(partial, destination)| journal::StagedFile {
                partial: WirePath::from_path(partial),
                destination: WirePath::from_path(destination),
            })
            .collect()
    }

    /// Saves the journal when the announced temporary report files changed,
    /// as the encode path saves its announced temporary files. The engine
    /// writes to the file only after a journal that holds it is on disk.
    fn persist_staged(&mut self) {
        if self.saved_staged != self.engine_staged() {
            self.persist();
        }
    }

    fn journal_snapshot(&self, view: JournalView) -> journal::Journal {
        let mut snapshot = journal::snapshot(
            self.state.next_id(),
            self.state.option_request().clone(),
            self.state.items(),
            view,
        );
        snapshot.exports = self.exports.clone();
        snapshot.earlier_metrics = self.metrics.earlier().to_vec();
        snapshot.staged = self.engine_staged();
        snapshot.workbench = journal::WorkbenchPrefs::from_layout(self.analysis.workbench());
        snapshot.reduce_motion = self.persisted_reduce_motion();
        snapshot
    }

    pub(crate) fn update_busy(&self) -> bool {
        self.state.update_busy()
            || self.job.is_some()
            || self.hello.is_some()
            || self.probe.is_some()
            || self.preflight.is_some()
            || !self.preflight_queue.is_empty()
            || self.prepared.is_some()
            || self.encode_save.is_some()
            || self.confirming.is_some()
            || !self.records.is_empty()
            || self.batch.update_busy()
            || self.export_active()
            || self.compare_worker.is_some()
            || self.metrics.update_busy()
            || self.lab_worker.is_some()
            || self.semantic_worker().is_some()
            || self.canvases.worker.is_some()
            || self.reduction.worker.is_some()
            || self.benchmark.worker.is_some()
            || self.difference_worker.is_some()
            || self.analysis.waiting()
            || matches!(
                self.trace.last_verdict(),
                Some(crate::trace::Verdict::Checking)
            )
            || self.decisions.busy()
            || self.preview.update_busy()
            || self.compare_pictures.update_busy()
            || self.analyze_dialog
            || self.compare_dialog.is_some()
            || self.locating.is_some()
    }

    pub(crate) fn confirm_update_save(
        &self,
        notify: impl FnOnce(Result<(), String>) + Send + 'static,
    ) {
        if let Some(writer) = &self.journal {
            writer.submit_confirmed(self.journal_snapshot(self.view()), notify);
        } else {
            notify(Err(
                "Studio cannot save the session. Check the data folder.".into(),
            ));
        }
    }

    pub(crate) fn close_idle_workers_for_update(
        &mut self,
    ) -> Vec<Arc<std::sync::atomic::AtomicBool>> {
        let advanced = self.close_advanced_for_update();
        [
            self.previewer.as_mut(),
            self.inspector.as_mut(),
            self.compare_previewer.as_mut(),
            self.trace_worker.as_mut(),
            self.batch_worker.as_mut(),
            self.metrics_worker.as_mut(),
            self.semantic_worker.as_mut(),
        ]
        .into_iter()
        .flatten()
        .map(|(_, worker)| worker.close_for_update(engine::EXIT_GRACE))
        .chain(advanced)
        .collect()
    }

    pub(crate) fn finish_update(&mut self) {
        self.shut_down = true;
        self.journal.take();
        self.remove_filmstrip();
    }

    fn remove_filmstrip(&mut self) {
        if let Some(dir) = self.filmstrip_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Writes and confirms the current snapshot, even after an earlier write failed.
    pub(crate) fn confirm_journal(&self) -> Result<(), String> {
        let writer = self.journal.as_ref().ok_or_else(|| {
            self.state.save_error().map_or_else(
                || {
                    self.state.journal_problem().map_or_else(
                        || "The journal is unavailable.".to_owned(),
                        |problem| crate::present::queue::journal_problem(problem).0,
                    )
                },
                str::to_owned,
            )
        })?;
        writer.flush();
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        writer.submit_confirmed(self.journal_snapshot(self.view()), move |result| {
            let _ = send.send(result);
        });
        receive
            .recv()
            .map_err(|_| "The journal writer stopped before it confirmed the save.".to_owned())?
    }

    pub(crate) const fn is_shut_down(&self) -> bool {
        self.shut_down
    }

    /// Stops the session workers and confirms the final journal save.
    ///
    /// # Errors
    /// Returns an error if Studio cannot confirm that it saved the final journal.
    pub fn shutdown(&mut self) -> Result<(), String> {
        self.stop_workers();
        self.confirm_journal()
    }

    /// Records interrupted work before it stops the workers. Then it removes
    /// temporary report and export files. Call after the event loop stops.
    pub(crate) fn stop_workers(&mut self) {
        if self.shut_down {
            return;
        }
        self.analysis.stop_trace_check();
        self.close_advanced();
        self.state.interrupt_for_shutdown();
        self.interrupt_exports();
        self.persist();
        if let Some(writer) = &self.journal {
            writer.flush();
        }
        self.shut_down = true;
        let workers = [
            self.job.take().map(|(_, w)| w),
            self.probe.take().map(|(_, w)| w),
            self.hello.take(),
            self.previewer.take().map(|(_, w)| w),
            self.inspector.take().map(|(_, w)| w),
            self.batch_worker.take().map(|(_, w)| w),
            self.compare_worker.take().map(|(_, w)| w),
            self.metrics_worker.take().map(|(_, w)| w),
            self.semantic_worker.take().map(|(_, w)| w),
            self.reduction.worker.take(),
            self.benchmark.worker.take(),
            self.difference_worker.take().map(|(_, w)| w),
            self.canvases.worker.take(),
            self.compare_previewer.take().map(|(_, w)| w),
            self.trace_worker.take().map(|(_, w)| w),
            self.lab_worker.take().map(|(_, w)| w),
            self.take_export_worker(),
        ];
        for worker in workers.into_iter().flatten() {
            worker.shutdown(engine::EXIT_GRACE);
        }
        self.remove_filmstrip();
        self.clean_reports_now();
        self.exports.clean_up(&*self.disk);
        self.persist();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop_workers();
    }
}

const fn more(a: Changed, b: Changed) -> Changed {
    match (a, b) {
        (Changed::Phase, _) | (_, Changed::Phase) => Changed::Phase,
        (Changed::Counters, _) | (_, Changed::Counters) => Changed::Counters,
        (Changed::Nothing, Changed::Nothing) => Changed::Nothing,
    }
}

fn document_subject(doc: &analysis::Document) -> Option<preview::Subject> {
    let summary = doc.summary()?;
    Some(preview::Subject::Document {
        document: doc.id(),
        path: WirePath::from_path(doc.path()),
        fingerprint: summary.fingerprint,
        digest: summary.digest.clone()?,
        selection: doc.layer_decode_selection(),
    })
}

pub(crate) fn int(index: usize) -> i32 {
    i32::try_from(index).unwrap_or(i32::MAX)
}

fn ending_text(ending: &Ending) -> String {
    match &ending.error {
        None => ending.exit.clone(),
        Some(e) => format!("{e}; {}", ending.exit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Startup;
    use crate::testing::Scratch;
    use std::{fs, io};

    #[test]
    fn final_journal_retries_an_identical_snapshot_after_a_failed_write()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = Scratch::new("final-journal");
        let folder = scratch.path("data");
        fs::write(&folder, b"cannot write into this file")?;
        let path = folder.join(journal::FILE_NAME);
        let writer = Writer::spawn(path.clone(), |_| {})?;
        let mut session = Session::new(
            AppState::new(Startup::default()),
            Err("No engine in this test.".to_owned()),
            Arc::new(|_, _| {}),
            Some(writer),
        );

        session.dispatch(
            Intent::WorkspaceRequested(Workspace::Compare),
            Instant::now(),
        );
        assert!(session.shutdown().is_err());
        assert_eq!(fs::read(&folder)?, b"cannot write into this file");
        fs::remove_file(&folder)?;
        fs::create_dir(&folder)?;
        session.shutdown()?;

        let journal::Loaded::Found(saved) = journal::load(&path) else {
            return Err(io::Error::other("The final journal does not load.").into());
        };
        assert_eq!(saved.view.workspace, journal::JournalWorkspace::Compare);
        assert_eq!(saved, session.journal_snapshot(session.view()));
        Ok(())
    }

    #[test]
    fn final_journal_drop_skips_a_rewrite_of_an_unchanged_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = Scratch::new("final-journal-drop");
        let folder = scratch.path("data");
        fs::create_dir(&folder)?;
        let (send, receive) = std::sync::mpsc::channel();
        let writer = Writer::spawn(folder.join(journal::FILE_NAME), move |result| {
            let _ = send.send(result);
        })?;
        let session = Session::new(
            AppState::new(Startup::default()),
            Err("No engine in this test.".to_owned()),
            Arc::new(|_, _| {}),
            Some(writer),
        );
        session.confirm_journal()?;
        fs::rename(&folder, scratch.path("saved"))?;
        fs::write(&folder, b"cannot write into this file")?;

        drop(session);

        assert!(receive.try_recv().is_err());
        Ok(())
    }

    #[test]
    fn final_journal_reports_unavailable_storage() {
        let mut session = Session::new(
            AppState::new(Startup {
                recovered: None,
                problem: Some(JournalProblem::NoFolder(
                    "The data folder is unavailable".into(),
                )),
                graphics: None,
            }),
            Err("No engine in this test.".to_owned()),
            Arc::new(|_, _| {}),
            None,
        );
        let result = session.shutdown();
        assert!(result.is_err_and(|error| error.contains("The data folder is unavailable")));
    }

    #[test]
    fn a_restart_for_the_graphics_device_says_why_in_analyze() {
        let session = Session::new(
            AppState::new(Startup {
                graphics: Some("The graphics device stopped.".into()),
                ..Startup::default()
            }),
            Err("No engine in this test.".to_owned()),
            Arc::new(|_, _| {}),
            None,
        );
        assert_eq!(
            session.analysis().notice(),
            Some("The graphics device stopped.")
        );
    }

    #[test]
    fn reduce_motion_restores_from_journal_and_persists_without_view_change()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::motion::ReduceMotionPref;

        let scratch = Scratch::new("reduce-motion-session");
        let folder = scratch.path("data");
        fs::create_dir(&folder)?;
        let path = folder.join(journal::FILE_NAME);

        // Fresh session defaults to System and persists without `"reduce_motion"`.
        let writer = Writer::spawn(path.clone(), |_| {})?;
        let mut session = Session::new(
            AppState::new(Startup::default()),
            Err("No engine in this test.".to_owned()),
            Arc::new(|_, _| {}),
            Some(writer),
        );
        assert_eq!(session.reduce_motion(), ReduceMotionPref::System);
        session.confirm_journal()?;
        let journal::Loaded::Found(initial) = journal::load(&path) else {
            return Err(io::Error::other("The initial journal does not load.").into());
        };
        assert_eq!(initial.reduce_motion, None);

        // Changing reduce_motion without touching view or workbench persists immediately.
        session.set_reduce_motion(ReduceMotionPref::On);
        assert_eq!(session.reduce_motion(), ReduceMotionPref::On);
        session.confirm_journal()?;
        let journal::Loaded::Found(saved_on) = journal::load(&path) else {
            return Err(io::Error::other("The updated journal does not load.").into());
        };
        assert_eq!(saved_on.reduce_motion, Some(ReduceMotionPref::On));

        // Setting back to System persists None.
        session.set_reduce_motion(ReduceMotionPref::System);
        assert_eq!(session.reduce_motion(), ReduceMotionPref::System);
        session.confirm_journal()?;
        let journal::Loaded::Found(saved_sys) = journal::load(&path) else {
            return Err(io::Error::other("The reset journal does not load.").into());
        };
        assert_eq!(saved_sys.reduce_motion, None);

        // Setting Off and restarting restores Off from the journal.
        session.set_reduce_motion(ReduceMotionPref::Off);
        session.shutdown()?;

        let journal::Loaded::Found(reloaded) = journal::load(&path) else {
            return Err(io::Error::other("The journal before restart does not load.").into());
        };
        let recovered = crate::recovery::recover(reloaded, &RealDisk);
        let restored = Session::new(
            AppState::new(Startup {
                recovered: Some(recovered),
                problem: None,
                graphics: None,
            }),
            Err("No engine in this test.".to_owned()),
            Arc::new(|_, _| {}),
            None,
        );
        assert_eq!(restored.reduce_motion(), ReduceMotionPref::Off);
        Ok(())
    }
}

#[cfg(test)]
mod update_save_tests {
    use std::fs;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::testing::Scratch;

    #[test]
    fn update_save_requires_a_confirmed_snapshot_and_recovers_after_a_write_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let scratch = Scratch::new("update-save");
        let folder = scratch.path("session");
        let path = folder.join(journal::FILE_NAME);
        let writer = Writer::spawn(path.clone(), |_| {})?;
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(|_, _| {}),
            Some(writer),
        );
        let confirm = |session: &Session| {
            let (send, receive) = mpsc::channel();
            session.confirm_update_save(move |result| {
                let _ = send.send(result);
            });
            receive.recv_timeout(Duration::from_secs(10))
        };
        assert!(confirm(&session)?.is_err());
        fs::create_dir(&folder)?;
        let _ = session.dispatch(
            Intent::WorkspaceRequested(Workspace::Analyze),
            Instant::now(),
        );
        assert_eq!(confirm(&session)?, Ok(()));
        let journal::Loaded::Found(restored) = journal::load(&path) else {
            unreachable!("the confirmed snapshot is absent")
        };
        assert_eq!(restored.view.workspace, journal::JournalWorkspace::Analyze);
        let cache = session
            .filmstrip_dir
            .clone()
            .ok_or("missing session cache")?;
        fs::write(cache.join("thumbnail"), b"pixels")?;
        session.finish_update();
        assert!(!cache.try_exists()?);
        Ok(())
    }
}
