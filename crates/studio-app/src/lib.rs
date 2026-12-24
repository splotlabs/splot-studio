// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `studio-app` — the Splot Studio desktop window.
//!
//! The window is compiled from `ui/*.slint`. Callbacks and worker answers
//! become typed [`state::Intent`]s; [`state::AppState`] holds the queue of
//! files, the settings and the engine's answers as domain values, and the
//! window only ever receives display strings. The window is a thin shell
//! around the current [`workspace::Workspace`]: Encode, the read-only
//! Analyze ([`analysis`], served by an inspect engine process), or Compare
//! ([`compare`], whose two sides another inspect process reads). All
//! media work happens in short-lived [`engine::Worker`] processes, one job
//! at a time, run by the [`session::Session`]; their events reach the Slint
//! thread through [`slint::invoke_from_event_loop`].
//!
//! [`jobs`] lists the operations of both workspaces (conversions and
//! stream reads) for the toolbar's Jobs.
//!
//! The queue survives the app: it is journalled ([`journal`]) in the per-user
//! data folder ([`instance`]), which one running app owns at a time, and is
//! reconciled on the next launch ([`recovery`]). So are the workspace, the
//! Analyze documents and the comparison, as where to read them again; their
//! files are checked before anything about them is shown. Encoding never continues without the
//! window; after a restart nothing starts by itself.
//!
//! Licensed under `PolyForm` Noncommercial 1.0.0; commercial use requires a
//! separate written license from Bartosz Tomczyk.

pub mod activity;
mod advanced;
pub mod analysis;
mod batch;
mod changed_files;
pub mod compare;
mod controller;
pub mod cpu;
pub mod decisions;
pub mod dll_search;
pub mod engine;
pub mod experiment;
pub mod export_jobs;
pub mod export_setup;
mod file_task;
pub mod free_space;
pub mod graphics;
#[cfg(studio_installed_update_test)]
#[doc(hidden)]
pub mod installed_media_fixture;
pub mod instance;
pub mod investigation;
pub mod jobs;
pub mod journal;
pub mod metrics;
pub mod motion;
mod open;
pub mod portable_preset;
pub mod present;
pub mod preview;
mod publish;
pub mod queue;
pub mod recovery;
pub mod render;
pub mod reveal;
pub mod session;
pub mod simple;
pub mod source;
pub mod state;
#[cfg(test)]
mod testing;
pub mod trace;
pub mod update_install;
pub mod update_service;
pub mod update_trust;
pub mod work;
pub mod workspace;

use std::path::PathBuf;
use std::rc::Rc;

use slint::{ComponentHandle, SharedString};
use studio_domain::settings::{Crf, SpeedPreset};

use crate::controller::Controller;
use crate::instance::{Acquired, Instance};
use crate::journal::Loaded;
use crate::recovery::RealDisk;
use crate::session::Session;
use crate::simple::{Priority, Quality};
use crate::state::{AppState, JournalProblem, Startup};

pub use render::block_motion::render_reference as render_block_reference;
pub use render::{
    render, render_analysis, render_canvases, render_compare, render_compare_actions,
    render_compare_pictures, render_counters, render_decisions, render_experiment,
    render_filmstrip, render_first_difference, render_investigation, render_jobs, render_metrics,
    render_picture, render_preview, render_trace,
};
pub use studio_ui::{
    Activity, AdvancedOptionRow, Analysis, AnalysisState, AppWindow, Appearance, BenchmarkResults,
    BlockMotionView, BlockOverlay, Blocks, BufferUi, ByteRegion, CheckRow, CoefficientView,
    CompareArrangement, ComparePictures, CompareState, Comparison, DecisionTraces, DecodeExport,
    EntropyTableRow, EntropyView, EvidenceRow, ExportForm, ExportPurpose, ExportSourceRow, Fact,
    FieldRow, FilmstripCellState, FilmstripItem, FilmstripUi, HitRow, HotRow, JobAction, JobRow,
    JobView, Motion, NavStep, Notice, NoticeWindow, Palette, PictureFacts, PixelReading, Playback,
    Property, QueueRow, ReferenceLinkRow, References, RowState, Scopes, SourceView, StageInspector,
    StageState, StatisticsUi, TimelineBar, TimelineRow, TimelineUi, Tone, TooltipState, ViewMode,
    ViewerKeys, WorkspaceView,
};
pub use studio_ui::{
    BookmarkRow, CurvePlot, CurveRow, Curves, DecisionFact, DecisionRow, DecisionRows,
    EncoderDecisions, Experiment, FirstDifference, Investigation, LayerDetail, Layers, MetricFrame,
    MetricValue, QualityMetrics, ResultSourceRow, Semantic, SemanticAction, SemanticView, TrialRow,
};

/// The executable name, as sent to the engine.
pub const APP_NAME: &str = "splot-studio";

/// Reverse-DNS application identifier shared by the macOS bundle (`Info.plist`)
/// and XDG desktops (Wayland `app_id`, X11 `WM_CLASS`, and `.desktop` entry).
pub const APP_ID: &str = "io.github.splotlabs.studio";

/// The commit a packaged build was made from (`cargo xtask package` sets
/// `SPLOT_STUDIO_BUILD_COMMIT`, with `-dirty` for uncommitted changes);
/// `None` for a development build.
pub const BUILD_COMMIT: Option<&str> = option_env!("SPLOT_STUDIO_BUILD_COMMIT");

/// The version shown in About: the package version, and the short commit of
/// a packaged build.
#[must_use]
pub fn display_version() -> String {
    let version = env!("CARGO_PKG_VERSION");
    match BUILD_COMMIT {
        Some(commit) => {
            let (hash, dirty) = commit
                .strip_suffix("-dirty")
                .map_or((commit, ""), |hash| (hash, "-dirty"));
            let short: String = hash.chars().take(10).collect();
            format!("{version} ({short}{dirty})")
        }
        None => format!("{version} (development build)"),
    }
}

/// The `--version` text: what this executable is, which protocol it speaks,
/// and the processor floor it checks. Needs no window or display.
#[must_use]
pub fn version_text() -> String {
    format!(
        "{APP_NAME} {}\ncommit: {}\nprotocol version: {}\n{}\nupdate trust: {}\n",
        env!("CARGO_PKG_VERSION"),
        BUILD_COMMIT.unwrap_or("not recorded (development build)"),
        studio_domain::protocol::PROTOCOL_VERSION,
        cpu::describe(),
        update_trust::build_identity()
    )
}

/// What startup found before any window opens.
#[derive(Debug)]
pub enum Opening {
    /// This process owns the data folder (or has none and saves nothing).
    /// Boxed: it carries the whole restored journal.
    Owner(Box<Prepared>),
    /// Another running Splot Studio owns this data folder.
    AlreadyOpen(PathBuf),
}

/// The data folder's lock and the restored queue, ready for [`build`].
#[derive(Debug)]
pub struct Prepared {
    /// The data folder's lock; `None` when there is no usable folder.
    pub instance: Option<Instance>,
    /// Where to save the journal; `None` when this session must not.
    pub journal: Option<PathBuf>,
    /// What was restored, and what went wrong.
    pub startup: Startup,
}

/// Takes the data folder `dir` (see [`instance::data_dir`]), then reads and
/// reconciles its journal: a converting job becomes Interrupted and the
/// temporary file it announced is removed. Nothing else is started.
#[must_use]
pub fn prepare(dir: Result<PathBuf, String>) -> Opening {
    let unsaved = |why: String| {
        Opening::Owner(Box::new(Prepared {
            instance: None,
            journal: None,
            startup: Startup {
                recovered: None,
                problem: Some(JournalProblem::NoFolder(why)),
                graphics: None,
            },
        }))
    };
    let dir = match dir {
        Ok(dir) => dir,
        Err(why) => return unsaved(why),
    };
    let instance = match instance::acquire(&dir) {
        Acquired::Owner(instance) => instance,
        Acquired::AlreadyOpen => return Opening::AlreadyOpen(dir),
        Acquired::Failed(why) => return unsaved(why),
    };
    let path = dir.join(journal::FILE_NAME);
    let loaded = journal::load(&path);
    let save = loaded.may_save().then(|| path.clone());
    let (recovered, problem) = match loaded {
        Loaded::Missing => (None, None),
        Loaded::Found(journal) => {
            let mut recovered = recovery::recover(journal, &RealDisk);
            recovery::clean_up(&mut recovered);
            (Some(recovered), None)
        }
        Loaded::ViewUnreadable { journal, copy, .. } => {
            let mut recovered = recovery::recover(journal, &RealDisk);
            recovery::clean_up(&mut recovered);
            recovered.view.unreadable = Some(copy.clone());
            (Some(recovered), Some(JournalProblem::ViewUnreadable(copy)))
        }
        Loaded::TooNew { version } => (None, Some(JournalProblem::TooNew { path, version })),
        Loaded::MovedAside { to, .. } => (None, Some(JournalProblem::MovedAside(to))),
        Loaded::Unreadable { error } => (None, Some(JournalProblem::Unreadable { path, error })),
    };
    Opening::Owner(Box::new(Prepared {
        instance: Some(instance),
        journal: save,
        startup: Startup {
            recovered,
            problem,
            graphics: None,
        },
    }))
}

/// The window and everything it drives. Dropping it (or [`Studio::run`]
/// returning) stops every worker and releases the data folder.
pub struct Studio {
    window: AppWindow,
    ctl: Rc<Controller>,
    _instance: Option<Instance>,
}

impl Studio {
    /// The window.
    #[must_use]
    pub const fn window(&self) -> &AppWindow {
        &self.window
    }

    /// Runs the event loop until the window closes or Quit, then records a
    /// converting file as interrupted, stops its worker and reaps it.
    /// Encoding never continues in the background. Shows a notice if the
    /// final journal save fails.
    ///
    /// # Errors
    /// Returns a [`slint::PlatformError`] if a window or its event loop fails.
    pub fn run(self) -> Result<(), slint::PlatformError> {
        self.run_observed(|_| {})
    }

    /// As [`Self::run`], with a hook after each GPU draw. Slint has
    /// one rendering notifier per window, shared with the video presenter.
    ///
    /// # Errors
    /// Returns a [`slint::PlatformError`] if a window or its event loop fails.
    pub fn run_observed(
        self,
        after_draw: impl FnMut(&slint::GraphicsAPI<'_>) + 'static,
    ) -> Result<(), slint::PlatformError> {
        self.ctl.install_playback(&self.window, after_draw);
        let end = graphics::run(&self.window, self.ctl.graphics(), self.ctl.restarted());
        let save = self.ctl.shutdown();
        let traces = self.ctl.trace_notices();
        drop(self);
        let result = match end {
            graphics::End::Closed(result) => result,
            graphics::End::Lost { reason, retry } => {
                return graphics::restart(&reason, retry, save, &traces);
            }
        };
        if let Err(message) = save {
            eprintln!("{APP_NAME}: cannot save the final session. {message}");
            if result.is_ok() {
                show_notice("Splot Studio could not save the session", &message)?;
            }
        }
        for notice in traces {
            if result.is_ok() {
                show_notice("Entropy trace", &notice)?;
            } else {
                eprintln!("{APP_NAME}: {notice}");
            }
        }
        result
    }
}

impl Drop for Studio {
    fn drop(&mut self) {
        self.ctl.shutdown_if_running();
    }
}

/// Creates the main window over `prepared`, with every callback wired and
/// the engine handshake started. `files` are added as if picked.
///
/// # Errors
/// Returns a [`slint::PlatformError`] when no window can be created.
pub fn build(prepared: Prepared, files: Vec<PathBuf>) -> Result<Studio, slint::PlatformError> {
    let engine = engine::sibling_path().map_err(|e| format!("cannot locate the app: {e}"));
    build_with_engine(prepared, files, engine)
}

/// Creates the main window and connects it to the specified engine.
///
/// # Errors
/// Returns a platform error if Slint cannot create the window.
pub fn build_with_engine(
    prepared: Prepared,
    files: Vec<PathBuf>,
    engine: Result<PathBuf, String>,
) -> Result<Studio, slint::PlatformError> {
    let window = new_window()?;
    let Prepared {
        instance,
        journal,
        startup,
    } = prepared;
    let mut state = AppState::new(startup);
    let writer =
        journal.and_then(
            |path| match journal::Writer::spawn(path, controller::journal_saved) {
                Ok(writer) => Some(writer),
                Err(e) => {
                    state.apply(
                        state::Intent::JournalSaved(Err(format!(
                            "no thread to save it with ({e})"
                        ))),
                        std::time::Instant::now(),
                    );
                    None
                }
            },
        );
    let session = Session::with_inspect_data_dir(
        state,
        engine,
        controller::post(),
        writer,
        instance.as_ref().map(|owner| owner.dir().to_owned()),
    );
    let ctl = Controller::start(
        &window,
        session,
        files,
        instance.as_ref().map(|owner| owner.dir().to_owned()),
    );
    Ok(Studio {
        window,
        ctl,
        _instance: instance,
    })
}

/// Creates the window with its fixed labels and ranges, and nothing wired.
/// [`build`] uses it; renderer snapshots use it with [`render`] alone.
///
/// # Errors
/// Returns a [`slint::PlatformError`] when no window can be created.
pub fn new_window() -> Result<AppWindow, slint::PlatformError> {
    let window = AppWindow::new()?;
    // Slint 1.19's `set_xdg_app_id` requires an existing `SlintContext`
    // (created by `::new()`), while the winit backend reads `xdg_app_id`
    // lazily when `.show()` / `.run()` creates the OS window.
    slint::set_xdg_app_id(APP_ID)?;
    window.set_app_version(display_version().into());
    window.set_output_labels(render::output_labels());
    let labels = |all: &[&str]| render::model(all.iter().map(|&l| SharedString::from(l)).collect());
    window.set_quality_labels(labels(&Quality::ALL.map(Quality::label)));
    window.set_priority_labels(labels(&Priority::ALL.map(Priority::label)));
    window.set_preset_min(0);
    window.set_preset_max(i32::from(SpeedPreset::MAX));
    window.set_crf_min(i32::from(Crf::MIN));
    window.set_crf_max(i32::from(Crf::MAX));
    // Windows puts the confirming button first; macOS and Linux desktops
    // put it last, next to the window edge.
    window.set_confirm_first(cfg!(windows));
    window.set_preview_note(present::preview::SDR_NOTE.into());
    window.set_workspace_labels(labels(
        &workspace::Workspace::OFFERED.map(workspace::Workspace::label),
    ));
    render::bind_block_drawing(&window);
    render::bind_scope_drawing(&window);
    render::render_analysis(&window, &analysis::Analysis::new());
    render::render_filmstrip(&window, &preview::Preview::new());
    render::render_compare(&window, &compare::Compare::default());
    render::render_metrics(
        &window,
        &compare::Compare::default(),
        &metrics::Metrics::default(),
    );
    render::render_compare_pictures(&window, &compare::pictures::Pictures::default());
    Ok(window)
}

/// Wires the decoder overlay controls to the session.
pub fn bind_block_overlay(
    window: &AppWindow,
    send: impl Fn(analysis::BlockOverlayInput) + Clone + 'static,
) {
    use analysis::BlockOverlayInput as Input;
    let overlay = window.global::<BlockOverlay>();
    let action = |input: fn(i32) -> Input| {
        let send = send.clone();
        move |value| send(input(value))
    };
    overlay.on_choose(action(Input::Mode));
    overlay.on_choose_plane(action(Input::Plane));
    overlay.on_choose_tool(action(Input::Tool));
    overlay.on_select(action(Input::Select));
    overlay.on_move(action(Input::Move));
    let coefficients = window.global::<studio_ui::CoefficientView>();
    coefficients.on_select(action(Input::SelectCoefficient));
    coefficients.on_move(action(Input::MoveCoefficient));
    let read = send.clone();
    coefficients.on_read(move || read(Input::ReadCoefficients));
    let pick = send.clone();
    overlay.on_pick(move |x, y, width, height| {
        pick(Input::Pick {
            x,
            y,
            width,
            height,
        });
    });
    let parent = send.clone();
    overlay.on_select_parent(move || parent(Input::SelectParent));
}

/// Wires the Compare workspace's callbacks to `send`, as the app does.
/// UI tests use it to drive a session the way the window does.
pub fn bind_compare(window: &AppWindow, send: impl Fn(compare::Input) + Clone + 'static) {
    use compare::Input;
    use studio_domain::compare::Side;
    let global = window.global::<Comparison>();
    window.on_compare_result_requested({
        let send = send.clone();
        move || send(Input::PairResult)
    });
    global.on_pick({
        let send = send.clone();
        move |side| send(Input::Pick(if side == 0 { Side::A } else { Side::B }))
    });
    global.on_pick_reference({
        let send = send.clone();
        move || send(Input::PickReference)
    });
    global.on_import_reference({
        use studio_domain::preview::GrainPolicy;
        let send = send.clone();
        move |raw, grain, layout| {
            let grain = match grain {
                1 => GrainPolicy::Skip,
                2 => GrainPolicy::Apply,
                _ => return,
            };
            send(Input::ImportReference {
                raw,
                grain,
                layout: layout.into(),
            });
        }
    });
    global.on_cancel_reference({
        let send = send.clone();
        move || send(Input::CancelReference)
    });
    global.on_stop({
        let send = send.clone();
        move || send(Input::Stop)
    });
    global.on_choose_basis({
        let send = send.clone();
        move |index| {
            if let Ok(index) = usize::try_from(index) {
                send(Input::Basis(index));
            }
        }
    });
    global.on_edit_offset({
        let send = send.clone();
        move |offset| send(Input::Offset(i64::from(offset)))
    });
    window.global::<ComparePictures>().on_align_by_order({
        let send = send.clone();
        move || send(Input::Offset(0))
    });
    global.on_set_grain({
        let send = send.clone();
        move |apply| send(Input::Grain(apply))
    });
    global.on_close({
        let send = send.clone();
        move || send(Input::Close)
    });
    let side = |side: i32| if side == 0 { Side::A } else { Side::B };
    global.on_choose_point({
        let send = send.clone();
        move |at, index| {
            if let Ok(index) = usize::try_from(index) {
                send(Input::OperatingPoint(side(at), index));
            }
        }
    });
    global.on_analyze({
        let send = send.clone();
        move |at| send(Input::Analyze(side(at)))
    });
    global.on_clone_settings({
        let send = send.clone();
        move |at| send(Input::CloneSettings(side(at)))
    });
    bind_semantic(window, send.clone());
    global.on_reencode(move |at| send(Input::Reencode(side(at))));
}

fn bind_semantic(window: &AppWindow, send: impl Fn(compare::Input) + 'static) {
    window.global::<Semantic>().on_request({
        use SemanticAction as Ui;
        use compare::Input;
        use compare::semantic::Action;
        use studio_domain::compare::Side;
        use studio_domain::compare::headers::HeaderRole;
        use studio_domain::compare::regions::RegionKind;
        move |request| {
            send(Input::Semantic(match request {
                Ui::Sequence => Action::Header(HeaderRole::Sequence),
                Ui::Coded => Action::Header(HeaderRole::Coded),
                Ui::Showing => Action::Header(HeaderRole::Showing),
                Ui::Blocks | Ui::BlockPoint => {
                    Action::Region(RegionKind::Blocks, request == Ui::BlockPoint)
                }
                Ui::Transforms | Ui::TransformPoint => {
                    Action::Region(RegionKind::Transforms, request == Ui::TransformPoint)
                }
                Ui::Previous | Ui::Next => Action::Step(request == Ui::Next),
                Ui::SyntaxA | Ui::PictureA => Action::Analyze(Side::A, request == Ui::PictureA),
                Ui::SyntaxB | Ui::PictureB => Action::Analyze(Side::B, request == Ui::PictureB),
                Ui::Locate => Action::Locate,
                Ui::Cells => Action::Cells,
                Ui::Stop => Action::Stop,
            }));
        }
    });
}

/// Wires the callbacks of the experiment panel to `send`, as the app does.
/// UI tests use it to drive a session the way the window does.
pub fn bind_experiment(
    window: &AppWindow,
    send: impl Fn(session::ExperimentInput) + Clone + 'static,
) {
    use experiment::Sort;
    use session::ExperimentInput as Input;
    let global = window.global::<Experiment>();
    let plain = |input: Input| {
        let send = send.clone();
        move || send(input.clone())
    };
    {
        let send = send.clone();
        window.on_experiment_requested(move || send(Input::Show));
    }
    global.on_close(plain(Input::Close));
    global.on_queue(plain(Input::Queue));
    global.on_stop(plain(Input::Stop));
    global.on_continue_run(plain(Input::Continue));
    global.on_open_compare(plain(Input::Compare));
    global.on_open_analyze(plain(Input::Analyze));
    global.on_clone_settings(plain(Input::CloneSettings));
    global.on_pick_trace_a(plain(Input::PickTraceA));
    global.on_pair_trace_b(plain(Input::PairTraceB));
    let curves = window.global::<Curves>();
    curves.on_keep_anchor(plain(Input::KeepAnchor));
    curves.on_clear_reference(plain(Input::ClearReference));
    curves.on_compare(plain(Input::ComparePoint));
    curves.on_analyze(plain(Input::AnalyzePoint));
    curves.on_choose({
        let send = send.clone();
        move |anchor, index| {
            if let Ok(index) = usize::try_from(index) {
                send(Input::Series { anchor, index });
            }
        }
    });
    curves.on_select({
        let send = send.clone();
        move |index| {
            if let Ok(index) = usize::try_from(index) {
                send(Input::Point(index));
            }
        }
    });
    global.on_edited({
        let send = send.clone();
        move |crfs, presets| send(Input::Typed(crfs.into(), presets.into()))
    });
    global.on_choose_metric({
        let send = send.clone();
        move |index| {
            if let Ok(i) = usize::try_from(index) {
                send(Input::ChooseMetricIndex(i));
            }
        }
    });
    global.on_sort_by({
        let send = send.clone();
        move |column| {
            send(Input::Sort(match column {
                1 => Sort::Size,
                2 => Sort::Quality,
                _ => Sort::Trial,
            }));
        }
    });
    global.on_select({
        let send = send.clone();
        move |index| {
            if let Ok(index) = usize::try_from(index) {
                send(Input::Select(index));
            }
        }
    });
    global.on_step(move |step| send(Input::Step(step)));
}

/// Wires the callbacks of the metrics section to `send`, as the app does.
/// UI tests use it to drive a session the way the window does.
pub fn bind_metrics(window: &AppWindow, send: impl Fn(metrics::Input) + Clone + 'static) {
    use metrics::Input;
    use studio_domain::compare::metrics::MetricReportFormat;
    let global = window.global::<QualityMetrics>();
    global.on_choose_metric({
        let send = send.clone();
        move |index| {
            if let Ok(at) = usize::try_from(index) {
                send(Input::ChooseIndex(at));
            }
        }
    });
    global.on_measure({
        let send = send.clone();
        move || send(Input::Measure)
    });
    global.on_stop({
        let send = send.clone();
        move || send(Input::Stop)
    });
    global.on_select({
        let send = send.clone();
        move |index| {
            if let Ok(index) = usize::try_from(index) {
                send(Input::Select(index));
            }
        }
    });
    global.on_select_at({
        let send = send.clone();
        move |share| send(Input::SelectAt(share))
    });
    global.on_select_lowest({
        let send = send.clone();
        move || send(Input::SelectLowest)
    });
    global.on_move({
        let send = send.clone();
        move |step| send(Input::Move(step))
    });
    global.on_view({
        let send = send.clone();
        move |first, rows| {
            if let (Ok(first), Ok(rows)) = (usize::try_from(first), usize::try_from(rows)) {
                send(Input::View { first, rows });
            }
        }
    });
    global.on_export(move |format| {
        send(Input::Export(if format == 0 {
            MetricReportFormat::Json
        } else {
            MetricReportFormat::Csv
        }));
    });
}

/// Wires the callbacks of the picture area of Compare to `send`, as the app
/// does. UI tests use it to drive a session the way the window does.
#[allow(clippy::too_many_lines)]
pub fn bind_compare_pictures(
    window: &AppWindow,
    send: impl Fn(compare::pictures::Input) + Clone + 'static,
) {
    use compare::pictures::Input;
    use studio_domain::compare::Side;
    let global = window.global::<ComparePictures>();
    let index = |send: &dyn Fn(Input), make: fn(usize) -> Input, value: i32| {
        if let Ok(value) = usize::try_from(value) {
            send(make(value));
        }
    };
    global.on_choose_mode({
        let send = send.clone();
        move |mode| index(&send, Input::Mode, mode)
    });
    global.on_choose_surface({
        let send = send.clone();
        move |surface| index(&send, Input::Surface, surface)
    });
    global.on_choose_zoom({
        let send = send.clone();
        move |zoom| index(&send, Input::Zoom, zoom)
    });
    global.on_zoom_step({
        let send = send.clone();
        move |delta| send(Input::ZoomStep(delta))
    });
    global.on_zoom_at({
        let send = send.clone();
        move |step, x, y, width, height| {
            send(Input::ZoomAt {
                step,
                x,
                y,
                width,
                height,
            });
        }
    });
    global.on_zoom_region({
        let send = send.clone();
        move |x, y, w, h| send(Input::ZoomRegion([x, y, w, h]))
    });
    global.on_zoom_sample({
        let send = send.clone();
        move || send(Input::ZoomToSample)
    });
    global.on_choose_tool({
        let send = send.clone();
        move |tool| send(Input::Tool(crate::preview::ViewerTool::from_index(tool)))
    });
    global.on_choose_gain({
        let send = send.clone();
        move |gain| index(&send, Input::Gain, gain)
    });
    global.on_show_side({
        let send = send.clone();
        move |side| send(Input::Show(if side == 0 { Side::A } else { Side::B }))
    });
    global.on_hold({
        let send = send.clone();
        move |held| send(Input::Hold(held))
    });
    global.on_pan({
        let send = send.clone();
        let weak = window.as_weak();
        move |dx, dy| {
            let scale = weak.upgrade().map_or(1.0, |w| w.window().scale_factor());
            // A pan is a few thousand pixels at most, so the cast cannot truncate.
            #[allow(clippy::cast_possible_truncation)]
            let physical = |logical: f32| (f64::from(logical) * f64::from(scale)).round() as i64;
            send(Input::Pan(physical(dx), physical(dy)));
        }
    });
    global.on_set_wipe({
        let send = send.clone();
        move |position| {
            let position = u16::try_from(position.max(0)).unwrap_or(u16::MAX);
            send(Input::Wipe(position));
        }
    });
    global.on_set_signed({
        let send = send.clone();
        move |signed| send(Input::Signed(signed))
    });
    global.on_step({
        let send = send.clone();
        move |rows| send(Input::Step(i64::from(rows)))
    });
    global.on_seek({
        let send = send.clone();
        move |row| {
            if let Ok(row) = u64::try_from(row) {
                send(Input::Seek(row));
            }
        }
    });
    global.on_play_pause({
        let send = send.clone();
        move || send(Input::PlayPause)
    });
    global.on_resized({
        let send = send.clone();
        move |width, height, gap| {
            if let (Ok(width), Ok(height), Ok(gap)) = (
                u32::try_from(width),
                u32::try_from(height),
                u32::try_from(gap),
            ) {
                send(Input::Resized { width, height, gap });
            }
        }
    });
    global.on_pick({
        let send = send.clone();
        move |x, y, width, height| {
            send(Input::Pick {
                x,
                y,
                width,
                height,
            });
        }
    });
    global.on_read_sample({
        let send = send.clone();
        move |x, y| send(Input::Sample(x.trim().parse().ok(), y.trim().parse().ok()))
    });
    global.on_move_sample({
        let send = send.clone();
        move |dx, dy| send(Input::MoveSample(i64::from(dx), i64::from(dy)))
    });
    global.on_clear_sample({
        let send = send.clone();
        move || send(Input::ClearSample)
    });
    global.on_retry(move || send(Input::Retry));
}

/// Wires the panel notes, bookmarks, and result selection to `send`, as
/// the app does. UI tests use it to drive a session the way the window does.
pub fn bind_investigation(
    window: &AppWindow,
    send: impl Fn(investigation::Input) + Clone + 'static,
) {
    use investigation::Input;
    let global = window.global::<studio_ui::Investigation>();
    let at = |act: fn(usize) -> Input| {
        let send = send.clone();
        move |index: i32| {
            if let Ok(index) = usize::try_from(index) {
                send(act(index));
            }
        }
    };
    global.on_preview_report({
        let send = send.clone();
        move |open| send(Input::PreviewReport(open))
    });
    global.on_go(at(Input::Go));
    global.on_remove(at(Input::Remove));
    global.on_edit_notes({
        let send = send.clone();
        move |text| send(Input::Notes(text.into()))
    });
    global.on_edit_note({
        let send = send.clone();
        move |index, text| {
            if let Ok(index) = usize::try_from(index) {
                send(Input::Note(index, text.into()));
            }
        }
    });
    global.on_step_result({
        let send = send.clone();
        move |forward| send(Input::StepResult(forward))
    });
    global.on_open_pair({
        let send = send.clone();
        move || send(Input::OpenPair)
    });
    global.on_remove_pair({
        let send = send.clone();
        move || send(Input::RemovePair)
    });
    global.on_add_bookmark(move || send(Input::Add));
}

/// Route a report choice to the export or source-check file task.
pub fn bind_report_files(
    window: &AppWindow,
    export: impl Fn(investigation::offline::Format) + Clone + 'static,
    check: impl Fn(investigation::offline::Visit) + Clone + 'static,
) {
    use investigation::offline::{Format, Visit};
    let global = window.global::<studio_ui::Investigation>();
    global.on_export_report({
        let export = export.clone();
        move || export(Format::Text)
    });
    global.on_export_offline(move |crop| export(Format::Html { crop }));
    let visit = |action| {
        let check = check.clone();
        move || check(action)
    };
    global.on_relink_report(visit(Visit::Relink));
    global.on_report_element(visit(Visit::Element));
    global.on_report_finding(visit(Visit::Finding));
    global.on_report_scope(visit(Visit::Scope));
    global.on_report_sample(visit(Visit::Sample));
}

/// Wires the decision trace callbacks to `send`, as the app does.
/// UI tests use it to drive a session the way the window does.
pub fn bind_trace(window: &AppWindow, send: impl Fn(trace::Input) + Clone + 'static) {
    use trace::Input;
    let global = window.global::<DecisionTraces>();
    global.on_toggle({
        let send = send.clone();
        move |on| send(Input::Toggle(on))
    });
    global.on_edit({
        let send = send.clone();
        move |id, text| {
            send(Input::Edit {
                id: id.into(),
                text: text.into(),
            });
        }
    });
    global.on_set_kind({
        let send = send.clone();
        move |id, on| send(Input::Kind { id: id.into(), on })
    });
    global.on_verify(move || send(Input::Verify));
}

/// Wires the Encoder Decisions callbacks to `send`, as the app does. Export
/// needs a file dialog: the app wires it itself. UI tests use this to drive
/// a session the way the window does.
pub fn bind_decisions(window: &AppWindow, send: impl Fn(decisions::Input) + Clone + 'static) {
    use decisions::{Input, List, View};
    let global = window.global::<EncoderDecisions>();
    let simple = |input: Input| {
        let send = send.clone();
        move || send(input.clone())
    };
    global.on_open(simple(Input::Open));
    global.on_open_from_analyze(simple(Input::OpenFromAnalyze));
    global.on_close(simple(Input::Close));
    global.on_explain(simple(Input::ExplainBlock));
    global.on_job_trace({
        let send = send.clone();
        move |key, second| {
            if let Some(id) = key.strip_prefix("convert:").and_then(|n| n.parse().ok()) {
                send(Input::JobTrace(id, second));
            }
        }
    });
    global.on_swap_side(simple(Input::SwapSide));
    global.on_compare_pair(simple(Input::ComparePair));
    global.on_step_match({
        let send = send.clone();
        move |by| send(Input::StepMatch(by.into()))
    });
    global.on_analyze_side({
        use studio_domain::trace::pair::Side;
        let send = send.clone();
        move |b| send(Input::AnalyzeSide(if b { Side::B } else { Side::A }))
    });
    global.on_show_bytes(simple(Input::ShowBytes));
    global.on_bookmark(simple(Input::Bookmark));
    global.on_select({
        let send = send.clone();
        move |list, position| {
            if let Some(list) = List::from_index(list) {
                send(Input::Select(list, position.into()));
            }
        }
    });
    global.on_move({
        let send = send.clone();
        move |list, step| {
            if let Some(list) = List::from_index(list) {
                send(Input::Move(list, step.into()));
            }
        }
    });
    global.on_view({
        let send = send.clone();
        move |list, first, rows| {
            if let (Some(list), Ok(first), Ok(rows)) =
                (List::from_index(list), first.try_into(), rows.try_into())
            {
                send(Input::View(list, View { first, rows }));
            }
        }
    });
    global.on_set_kind({
        let send = send.clone();
        move |id, on| send(Input::Kind(id.into(), on))
    });
    global.on_filter_node(move |on| send(Input::OnlyNode(on)));
}

/// Wires the Analyze workspace's callbacks to `send`, as the app does.
/// UI tests use it to drive a session the way the window does.
#[allow(clippy::too_many_lines)]
pub fn bind_analysis(window: &AppWindow, send: impl Fn(analysis::Input) + Clone + 'static) {
    use analysis::{Input, Step};
    render::buffer::bind(window, send.clone());
    render::statistics::bind(window, send.clone());
    render::timeline::bind(window, send.clone());
    render::blocks::bind(window, send.clone());
    render::block_motion::bind(window, send.clone());
    render::entropy::bind(window, send.clone());
    let global = window.global::<Analysis>();
    let step = |step: NavStep| match step {
        // The window sends no `None`; treat it as no movement.
        NavStep::None => None,
        NavStep::Up => Some(Step::Up),
        NavStep::Down => Some(Step::Down),
        NavStep::PageUp => Some(Step::PageUp),
        NavStep::PageDown => Some(Step::PageDown),
        NavStep::Home => Some(Step::Home),
        NavStep::End => Some(Step::End),
        NavStep::Left => Some(Step::Left),
        NavStep::Right => Some(Step::Right),
    };
    let on = |input: Input| {
        let send = send.clone();
        move || send(input.clone())
    };
    global.on_close(on(Input::Close));
    global.on_reopen(on(Input::Reopen));
    global.on_cancel(on(Input::Cancel));
    global.on_resolve(on(Input::Resolve));
    global.on_select_at_cursor(on(Input::SelectAtCursor));
    global.on_toggle_bytes(on(Input::ToggleBytes));
    global.on_toggle_playback(on(Input::TogglePlayback));
    global.on_back(on(Input::Back));
    global.on_forward(on(Input::Forward));
    global.on_clear_filters(on(Input::ClearFilters));
    global.on_validate_stream(on(Input::Validate));
    global.on_clear_cache(on(Input::ClearCache));
    global.on_cancel_validation(on(Input::CancelValidation));
    let on = |input: fn(i32) -> Input| {
        let send = send.clone();
        move |value| send(input(value))
    };
    global.on_show(on(Input::Show));
    global.on_row_clicked(on(Input::RowClicked));
    global.on_fit_evidence_rows(on(Input::EvidenceRows));
    global.on_byte_clicked(on(Input::ByteClicked));
    global.on_type_filter(on(Input::TypeFilter));
    global.on_layer_filter(on(Input::LayerFilter));
    let references = window.global::<References>();
    references.on_inspect({
        let send = send.clone();
        move || send(Input::InspectReferences)
    });
    references.on_preview_extraction({
        let send = send.clone();
        move || send(Input::PreviewExtraction)
    });
    references.on_step(on(Input::ExtractionStep));
    references.on_cancel({
        let send = send.clone();
        move || send(Input::StopReferences)
    });
    references.on_follow(on(Input::FollowReference));
    global.on_evidence_view(on(Input::EvidenceView));
    global.on_choose_task(on(Input::ChooseTask));
    global.on_choose_inspect_detail(on(Input::ChooseInspectDetail));
    global.on_resize_navigator(on(Input::ResizeNavigator));
    global.on_resize_inspector(on(Input::ResizeInspector));
    global.on_resize_dock(on(Input::ResizeDock));
    global.on_set_navigator_open({
        let send = send.clone();
        move |open| send(Input::SetNavigatorOpen(open))
    });
    global.on_set_inspector_open({
        let send = send.clone();
        move |open| send(Input::SetInspectorOpen(open))
    });
    global.on_set_dock_open({
        let send = send.clone();
        move |open| send(Input::SetDockOpen(open))
    });
    global.on_set_inspect_bytes_open({
        let send = send.clone();
        move |open| send(Input::SetInspectBytesOpen(open))
    });
    global.on_set_focus_viewer({
        let send = send.clone();
        move |on| send(Input::SetFocusViewer(on))
    });
    global.on_reset_layout({
        let send = send.clone();
        move || send(Input::ResetLayout)
    });
    global.on_evidence_severity(on(Input::EvidenceSeverity));
    global.on_evidence_layer(on(Input::EvidenceLayer));
    global.on_evidence_pick(on(Input::EvidencePick));
    global.on_evidence_page(on(Input::EvidencePage));
    global.on_finding_step(on(Input::FindingStep));
    global.on_evidence_move({
        let send = send.clone();
        move |s| {
            if let Some(s) = step(s) {
                send(Input::EvidenceMove(s));
            }
        }
    });
    global.on_evidence_search({
        let send = send.clone();
        move |text| send(Input::EvidenceSearch(text.to_string()))
    });
    global.on_evidence_rule({
        let send = send.clone();
        move |text| send(Input::EvidenceRule(text.to_string()))
    });
    global.on_move({
        let send = send.clone();
        move |s| {
            if let Some(s) = step(s) {
                send(Input::Move(s));
            }
        }
    });
    global.on_cursor({
        let send = send.clone();
        move |s| {
            if let Some(s) = step(s) {
                send(Input::Cursor(s));
            }
        }
    });
    global.on_view_rows({
        let send = send.clone();
        move |first, rows| send(Input::NavigatorView { first, rows })
    });
    global.on_view_bytes({
        let send = send.clone();
        move |first, lines| send(Input::ByteView { first, lines })
    });
    global.on_scroll_bytes({
        let send = send.clone();
        move |share| send(Input::ByteScroll(share))
    });
    global.on_go_to({
        let send = send.clone();
        move |text| send(Input::GoTo(text.to_string()))
    });
    render::layers::bind(window, send);
}

/// Connects the picture surface selector to the Analyze preview.
pub fn bind_picture_surface(playback: &Playback<'_>, send: impl Fn(preview::Input) + 'static) {
    use studio_domain::preview::PictureSurface;
    playback.on_choose_surface(move |index| {
        let surface = match index {
            0 => PictureSurface::Rgb,
            1 => PictureSurface::Y,
            2 => PictureSurface::U,
            3 => PictureSurface::V,
            _ => return,
        };
        send(preview::Input::Surface(surface));
    });
}

/// Wires the Analyze thumbnail filmstrip callbacks to `send`.
pub fn bind_filmstrip(
    window: &AppWindow,
    send: impl Fn(preview::FilmstripInput) + Clone + 'static,
) {
    use preview::FilmstripInput as Input;
    let ui = window.global::<FilmstripUi>();
    ui.on_set_viewport({
        let send = send.clone();
        move |first, visible| {
            let first = u64::try_from(first.max(0)).unwrap_or(0);
            let visible = u32::try_from(visible.max(1)).unwrap_or(1);
            send(Input::SetViewport { first, visible });
        }
    });
    ui.on_scroll_by({
        let send = send.clone();
        move |delta| send(Input::ScrollBy(i64::from(delta)))
    });
    ui.on_center_current({
        let send = send.clone();
        move || send(Input::CenterCurrent)
    });
    ui.on_pick({
        let send = send.clone();
        move |ordinal| {
            if let Ok(ordinal) = u64::try_from(ordinal) {
                send(Input::Pick(ordinal));
            }
        }
    });
    ui.on_step({
        let send = send.clone();
        move |delta| send(Input::Step(i64::from(delta)))
    });
    ui.on_jump(move |end| send(Input::JumpEnd(end != 0)));
}

/// The small window a second instance shows: Splot Studio is already open,
/// with Quit. Returns when it is closed.
///
/// # Errors
/// Returns a [`slint::PlatformError`] when no window can be created.
pub fn show_already_open() -> Result<(), slint::PlatformError> {
    show_notice(ALREADY_OPEN.0, ALREADY_OPEN.1)
}

/// The heading and message a second instance shows.
pub const ALREADY_OPEN: (&str, &str) = (
    "Splot Studio is already open",
    "Use the window that is already open. Only one can run at a time, so the list of files is \
     kept in one place.",
);

/// A small window with `heading`, `message` and Quit, shown instead of the
/// main window when the app cannot start. Returns when it is closed.
///
/// # Errors
/// Returns a [`slint::PlatformError`] when no window can be created.
pub fn show_notice(heading: &str, message: &str) -> Result<(), slint::PlatformError> {
    let window = NoticeWindow::new()?;
    // Must run after `::new()` creates the `SlintContext` and before `.run()`
    // creates the OS window (see `new_window`).
    slint::set_xdg_app_id(APP_ID)?;
    window.set_heading(heading.into());
    window.set_message(message.into());
    window.on_quit_requested(|| {
        let _ = slint::quit_event_loop();
    });
    window.run()
}
