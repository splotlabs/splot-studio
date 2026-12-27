// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The Slint-thread side of the app: window callbacks become intents for
//! the [`Session`], its outcomes become redraws, dialogs and timers.
//! Worker events and journal results reach this thread through
//! [`slint::invoke_from_event_loop`].

mod advanced;
mod batch;
mod compare;
mod decisions;
mod desktop;
mod entropy;
mod experiment;
mod export;
mod investigation;
mod metrics;
mod playback;
mod presets;
mod timeline;
mod trace;
mod updates;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::winit_030::{
    EventResult, WinitWindowAccessor,
    winit::{event::WindowEvent as WinitWindowEvent, window::Theme as WinitTheme},
};
use slint::{ComponentHandle, SharedString, Timer, TimerMode};
use studio_domain::preview::{GrainPolicy, PictureBox};
use studio_domain::protocol::BuildIdentity;
use studio_domain::settings::OutputKind;

use crate::activity::{self, Changed};
use crate::engine::{Delivery, EngineStatus};
use crate::preview::{Dirty, Input};
use crate::render::{
    render, render_analysis, render_compare, render_compare_pictures, render_counters, render_jobs,
    render_metrics, render_trace,
};
use crate::session::{Outcome, Post, Route, Session, UiEffect};
use crate::state::{Intent, RelatedAction};
use crate::workspace::Workspace;
use crate::{APP_NAME, present, reveal};
use studio_ui::{AppWindow, Appearance, JobAction, WorkspaceView};

/// The window's controller.
pub struct Controller {
    window: slint::Weak<AppWindow>,
    session: RefCell<Session>,
    graphics: crate::graphics::Watch,
    video_gpu: RefCell<Option<playback::VideoGpu>>,
    video_image: RefCell<Option<playback::FrameImage>>,
    /// Paces the played pictures that need no GPU conversion. `None` when the
    /// renderer does not tell when the window drew.
    playback_pace: RefCell<Option<playback::Pace<(Route, Delivery)>>>,
    /// Ticks the elapsed time while a file converts; stopped otherwise.
    clock: Timer,
    /// Fires once [`activity::CANCEL_TIMEOUT`] after Cancel.
    cancel_deadline: Timer,
    /// Fires [`RESIZE_SETTLE`] after the picture area's size last changed.
    resize_settle: Timer,
    /// Fires [`RESIZE_SETTLE`] after the Compare picture area's size last changed.
    compare_resize_settle: Timer,
    /// What the window says that Studio works on.
    indicator: RefCell<crate::work::Indicator>,
    /// Fires when `indicator` can change without news.
    indicator_due: Timer,
    advanced: RefCell<advanced::Editor>,
    advanced_settle: Timer,
    preset_files: presets::PresetFiles,
    report_writers: Rc<timeline::ReportWriters>,
    trace_saves: entropy::TraceSaves,
    batch_files: batch::BatchFiles,
    /// The Save, Open and Report tasks of the investigation.
    investigation_task: RefCell<investigation::FileTasks>,
    export_draft: RefCell<Option<crate::export_setup::Draft>>,
    /// The window was not minimized when last looked at.
    visible: Cell<bool>,
    os_reduce_motion: Cell<bool>,
    reduce_motion_mode: Cell<crate::motion::ReduceMotionPref>,
    motion_probe_needs_apply: Cell<bool>,
    motion_probe_pending: Arc<AtomicBool>,
    #[cfg(all(unix, not(target_os = "macos")))]
    motion_probe_in_flight: Arc<AtomicBool>,
    updates: updates::Updates,
}

thread_local! {
    /// Worker events arrive through `invoke_from_event_loop`, whose closures
    /// must be `Send`; they find the (non-`Send`) controller here, on the
    /// Slint thread.
    static CONTROLLER: RefCell<Weak<Controller>> = const { RefCell::new(Weak::new()) };
}

/// How worker deliveries reach the Slint thread.
#[must_use]
pub fn post() -> Post {
    Arc::new(|route, delivery| {
        // Fails only once the event loop is gone and nobody listens.
        let _ = slint::invoke_from_event_loop(move || deliver(route, delivery));
    })
}

/// How journal results reach the Slint thread.
pub fn journal_saved(result: Result<(), String>) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ctl) = current() {
            ctl.dispatch(Intent::JournalSaved(result));
        }
    });
}

fn current() -> Option<Rc<Controller>> {
    CONTROLLER.with(|c| c.borrow().upgrade())
}

pub(crate) fn file_task_changed() {
    if let Some(ctl) = current() {
        ctl.note_media_activity();
    }
}

fn deliver(route: Route, delivery: Delivery) {
    let kind = match (&route, &delivery) {
        (Route::Inspect(_), _) => 1,
        (_, Delivery::Pictures(_)) => 2,
        (_, Delivery::Thumbnails(_)) => 3,
        _ => 4,
    };
    studio_domain::zz("ub", kind);
    deliver_now(route, delivery);
    studio_domain::zz("ue", kind);
}

fn deliver_now(route: Route, delivery: Delivery) {
    if let Some(ctl) = current() {
        if ctl.updates.frozen() {
            if matches!(delivery, Delivery::Ended(_)) {
                ctl.updates.hold(route, delivery);
            } else {
                delivery.discard();
            }
            return;
        }
        ctl.check_visible();
        if matches!(delivery, Delivery::Thumbnails(_)) {
            // They are not on the stage, so they do not wait for its upload.
            ctl.consume(route, delivery);
            return;
        }
        if matches!(route, Route::Preview(_)) {
            if ctl.queue_video(route, &delivery) {
                return;
            }
            ctl.finish_video();
        }
        if matches!(route, Route::Preview(_) | Route::ComparePictures(_)) {
            // The final picture precedes PlaybackEnded even when both arrive
            // between draws. Never let a control message overtake the picture.
            ctl.flush_playback();
            if ctl.playback_frame(route, &delivery) {
                // While it waits, the reader's latest-only slot stays occupied.
                // New frames replace it without posting more UI work.
                if let Some((route, delivery)) = ctl.pace_playback(route, delivery) {
                    ctl.consume_played(route, delivery);
                }
                return;
            }
        }
        ctl.consume(route, delivery);
    }
}

fn with(ctl: &Weak<Controller>, f: impl FnOnce(&Rc<Controller>)) {
    if let Some(ctl) = ctl.upgrade().filter(|ctl| !ctl.updates.frozen()) {
        f(&ctl);
    }
}

/// How long the picture area's size must hold before pictures are asked
/// for at the new size (moving between screens can change it repeatedly).
pub(super) const RESIZE_SETTLE: Duration = Duration::from_millis(150);

/// The picture area and a row thumbnail, in physical pixels.
fn geometry(window: &AppWindow) -> Input {
    let size = |w: i32, h: i32| {
        PictureBox::viewport(u32::try_from(w).unwrap_or(1), u32::try_from(h).unwrap_or(1))
    };
    Input::Resized {
        stage: size(window.get_stage_px_width(), window.get_stage_px_height()),
        thumb: size(window.get_thumb_px_width(), window.get_thumb_px_height()).preview(),
    }
}

/// A logical length in whole physical pixels.
// Clamped to a range `i64` holds exactly, so the cast cannot truncate.
#[allow(clippy::cast_possible_truncation)]
fn physical(logical: f32, scale: f32) -> i64 {
    let value = (f64::from(logical) * f64::from(scale)).round();
    if value.is_finite() {
        value.clamp(-1e9, 1e9) as i64
    } else {
        0
    }
}

impl Controller {
    fn playback_frame(&self, route: Route, delivery: &Delivery) -> bool {
        let session = self.session.borrow();
        match (route, delivery) {
            (Route::Preview(_), Delivery::Pictures(_) | Delivery::Thumbnails(_)) => {
                session.preview().is_playing()
            }
            (Route::ComparePictures(_), Delivery::Pairs(_)) => {
                session.compare_pictures().is_playing()
            }
            _ => false,
        }
    }

    fn consume(self: &Rc<Self>, route: Route, delivery: Delivery) {
        let playing = self.playback_frame(route, &delivery);
        let outcome = self
            .session
            .borrow_mut()
            .deliver(route, delivery, Instant::now());
        // Keep queue, job and export controls out of the frame loop. Any
        // change outside the active viewer still needs the full handler.
        if playing && let Some(window) = self.window.upgrade() {
            let session = self.session.borrow();
            match route {
                Route::Preview(_)
                    if session.preview().is_playing()
                        && outcome
                            == (Outcome {
                                preview: outcome.preview,
                                ..Outcome::nothing()
                            }) =>
                {
                    if outcome.preview.any() {
                        self.draw_stage(&window, &session, outcome.preview);
                    }
                    return;
                }
                Route::ComparePictures(_)
                    if session.compare_pictures().is_playing()
                        && outcome
                            == (Outcome {
                                pictures: outcome.pictures,
                                ..Outcome::nothing()
                            }) =>
                {
                    if outcome.pictures {
                        render_compare_pictures(&window, session.compare_pictures());
                    }
                    return;
                }
                _ => {}
            }
        }
        self.handle(outcome);
    }

    fn flush_playback(self: &Rc<Self>) {
        let held = self
            .playback_pace
            .borrow_mut()
            .as_mut()
            .and_then(playback::Pace::release);
        if let Some((route, delivery)) = held {
            if self.updates.frozen() {
                delivery.discard();
            } else {
                self.consume_played(route, delivery);
            }
        }
    }

    /// Asks for a draw, because the next picture can wait for one and a picture
    /// from before a seek changes nothing that would cause one.
    fn consume_played(self: &Rc<Self>, route: Route, delivery: Delivery) {
        self.consume(route, delivery);
        if let Some(window) = self.window.upgrade() {
            window.window().request_redraw();
        }
    }

    /// Wires every callback of `window` to `session`, draws it and starts
    /// the engine handshake. `files` are added as if picked.
    pub fn start(
        window: &AppWindow,
        session: Session,
        files: Vec<PathBuf>,
        data_dir: Option<PathBuf>,
    ) -> Rc<Self> {
        let report_writers = Rc::new(timeline::ReportWriters::new(session.staging()));
        let initial_reduce_motion = session.reduce_motion();
        let ctl = Rc::new(Self {
            window: window.as_weak(),
            session: RefCell::new(session),
            graphics: crate::graphics::Watch::default(),
            video_gpu: RefCell::default(),
            video_image: RefCell::default(),
            playback_pace: RefCell::default(),
            clock: Timer::default(),
            cancel_deadline: Timer::default(),
            resize_settle: Timer::default(),
            compare_resize_settle: Timer::default(),
            indicator: RefCell::default(),
            indicator_due: Timer::default(),
            advanced: RefCell::default(),
            advanced_settle: Timer::default(),
            preset_files: presets::PresetFiles::default(),
            report_writers,
            trace_saves: entropy::TraceSaves::default(),
            batch_files: batch::BatchFiles::default(),
            investigation_task: RefCell::default(),
            export_draft: RefCell::default(),
            visible: Cell::new(true),
            os_reduce_motion: Cell::new(false),
            reduce_motion_mode: Cell::new(initial_reduce_motion),
            motion_probe_needs_apply: Cell::new(false),
            motion_probe_pending: Arc::new(AtomicBool::new(false)),
            #[cfg(all(unix, not(target_os = "macos")))]
            motion_probe_in_flight: Arc::new(AtomicBool::new(false)),
            updates: updates::Updates::default(),
        });
        CONTROLLER.with(|c| *c.borrow_mut() = Rc::downgrade(&ctl));
        ctl.draw(window);
        ctl.apply_reduce_motion(window);
        ctl.probe_os_reduce_motion();

        Self::wire_queue(&ctl, window);
        ctl.wire_updates(window, data_dir);
        ctl.wire_advanced(window);
        ctl.wire_presets(window);
        ctl.wire_preview(window);
        ctl.wire_analysis(window);
        ctl.wire_job_actions(window);
        timeline::bind(&ctl, window);
        ctl.wire_batch(window);
        ctl.wire_export(window);
        ctl.wire_compare(window);
        ctl.wire_metrics(window);
        ctl.wire_experiment(window);
        ctl.wire_investigation(window);
        ctl.wire_trace(window);
        ctl.wire_decisions(window);
        ctl.wire_reduce_motion(window);
        ctl.wire_desktop(window);

        let client = BuildIdentity {
            name: APP_NAME.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        let outcome = ctl.session.borrow_mut().start_hello(client, Instant::now());
        ctl.handle(outcome);
        ctl.open_files(files);
        ctl
    }

    fn wire_queue(ctl: &Rc<Self>, window: &AppWindow) {
        let on = |intent: fn(i32) -> Intent| {
            let ctl = Rc::downgrade(ctl);
            move |value| with(&ctl, |ctl| ctl.dispatch(intent(value)))
        };
        window.on_quality_selected(on(Intent::QualitySelected));
        window.on_priority_selected(on(Intent::PrioritySelected));
        window.on_output_selected(on(Intent::OutputSelected));
        window.on_track_selected(on(Intent::VideoTrackSelected));
        window.on_preset_edited(on(Intent::PresetEdited));
        window.on_crf_edited(on(Intent::CrfEdited));
        window.on_row_selected(on(Intent::RowSelected));
        window.on_row_action(on(Intent::RowAction));
        window.on_remove_requested(on(Intent::RemoveRequested));
        let on = |intent: fn() -> Intent| {
            let ctl = Rc::downgrade(ctl);
            move || with(&ctl, |ctl| ctl.dispatch(intent()))
        };
        window.on_open_requested(on(|| Intent::AddRequested));
        window.on_change_requested(on(|| Intent::ReplaceRequested));
        window.on_choose_destination_requested(on(|| Intent::ChooseDestinationRequested));
        window.on_encode_requested(on(|| Intent::ConvertRequested));
        window.on_omissions_confirmed(on(|| Intent::OmissionsConfirmed));
        window.on_omissions_declined(on(|| Intent::OmissionsDeclined));
        window.on_reset_requested(on(|| Intent::ResetRequested));
        window.on_cancel_requested(on(|| Intent::CancelRequested));
        window.on_clear_finished(on(|| Intent::ClearFinished));
        window.on_reveal_requested({
            let ctl = Rc::downgrade(ctl);
            move || {
                with(&ctl, |ctl| {
                    let path = ctl
                        .session
                        .borrow()
                        .state()
                        .focus()
                        .filter(|i| i.state() == crate::queue::ItemState::Completed)
                        .map(|i| i.destination().path.clone());
                    if let Some(path) = path {
                        ctl.reveal(path);
                    }
                });
            }
        });
    }

    /// Draws every part of the window once.
    fn draw(&self, window: &AppWindow) {
        let session = self.session.borrow();
        render(window, session.state(), Instant::now());
        render_analysis(window, session.analysis());
        render_compare(window, session.compare());
        crate::render::render_canvases(window, &session);
        crate::render_first_difference(window, &session);
        render_metrics(window, session.compare(), session.metrics());
        render_compare_pictures(window, session.compare_pictures());
        crate::render_compare_actions(window, &session);
        crate::render_investigation(window, &session);
        crate::render_experiment(window, &session);
        render_trace(window, session.state(), session.trace());
        render_jobs(window, &session.jobs());
        session.render_benchmark(window);
        let all = Dirty {
            picture: true,
            view: true,
            thumbs: true,
        };
        self.draw_stage(window, &session, all);
    }

    fn draw_stage(&self, window: &AppWindow, session: &Session, dirty: Dirty) {
        crate::render::render_stage(
            window,
            session.state(),
            session.preview(),
            dirty,
            |picture| self.show_picture(window, picture),
        );
    }

    /// Applies an intent and handles what it leads to.
    pub fn dispatch(self: &Rc<Self>, intent: Intent) {
        if self.updates.frozen() {
            return;
        }
        self.check_visible();
        if matches!(intent, Intent::ConvertRequested) && self.block_invalid_advanced() {
            return;
        }
        if self.preview_simple_preset(&intent) {
            return;
        }
        let outcome = self.session.borrow_mut().dispatch(intent, Instant::now());
        self.handle(outcome);
    }

    fn apply_reduce_motion(&self, window: &AppWindow) {
        let mode = self.reduce_motion_mode.get();
        let freeze = mode.effective_freeze(self.os_reduce_motion.get());
        window.set_reduce_motion_mode(mode.as_index());
        window.global::<crate::Motion>().set_freeze(freeze);
    }

    fn wire_reduce_motion(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        window.on_set_reduce_motion_mode(move |index| {
            with(&weak, |ctl| {
                let mode = crate::motion::ReduceMotionPref::from_index(index);
                ctl.reduce_motion_mode.set(mode);
                ctl.session.borrow_mut().set_reduce_motion(mode);
                if let Some(window) = ctl.window.upgrade() {
                    ctl.apply_reduce_motion(&window);
                }
            });
        });
    }

    fn complete_os_motion_probe(self: &Rc<Self>, window: &AppWindow, os_reduce: Option<bool>) {
        if let Some(os_reduce) = os_reduce {
            self.os_reduce_motion.set(os_reduce);
            if self.updates.frozen() {
                self.motion_probe_needs_apply.set(true);
                return;
            }
            self.motion_probe_needs_apply.set(false);
            self.apply_reduce_motion(window);
        }
        if !self.updates.frozen() && self.motion_probe_pending.swap(false, Ordering::AcqRel) {
            self.probe_os_reduce_motion();
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn probe_os_reduce_motion(self: &Rc<Self>) {
        if self.updates.frozen() {
            self.motion_probe_pending.store(true, Ordering::Release);
            return;
        }
        if self
            .motion_probe_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.motion_probe_pending.store(true, Ordering::Release);
            return;
        }
        let in_flight = Arc::clone(&self.motion_probe_in_flight);
        let weak_win = self.window.clone();
        let spawned = std::thread::Builder::new()
            .name("os-motion-probe".to_owned())
            .spawn(move || {
                let os_reduce = crate::motion::query_os_reduce_motion();
                let reset = Arc::clone(&in_flight);
                if slint::invoke_from_event_loop(move || {
                    reset.store(false, Ordering::Release);
                    let Some(window) = weak_win.upgrade() else {
                        return;
                    };
                    if let Some(ctl) = current() {
                        ctl.complete_os_motion_probe(&window, os_reduce);
                    }
                })
                .is_err()
                {
                    in_flight.store(false, Ordering::Release);
                }
            });
        if spawned.is_err() {
            self.motion_probe_in_flight.store(false, Ordering::Release);
        }
    }

    #[cfg(not(all(unix, not(target_os = "macos"))))]
    fn probe_os_reduce_motion(self: &Rc<Self>) {
        if self.updates.frozen() {
            self.motion_probe_pending.store(true, Ordering::Release);
            return;
        }
        let os_reduce = crate::motion::query_os_reduce_motion();
        if let Some(window) = self.window.upgrade() {
            self.complete_os_motion_probe(&window, os_reduce);
        }
    }

    fn wire_desktop(self: &Rc<Self>, window: &AppWindow) {
        // Seed live OS dark-mode tracking for System appearance (`ColorScheme::Unknown`)
        // before the first paint; ignored cleanly on headless non-winit test windows.
        let _ = window.window().with_winit_window(|win| {
            if let Some(theme) = win.theme() {
                window
                    .global::<Appearance>()
                    .set_system_dark(theme == WinitTheme::Dark);
            }
        });
        let weak_ctl = Rc::downgrade(self);
        let weak_win = window.as_weak();
        // Headless test platforms are not backed by winit; this callback is a
        // no-op there while live desktop windows receive native OS file drops,
        // runtime OS light/dark theme changes, and focus-triggered motion probes.
        let mut desktop = desktop::Desktop::default();
        window.window().on_winit_window_event(move |_win, event| {
            let Some(w) = weak_win.upgrade() else {
                return EventResult::Propagate;
            };
            desktop.update(&w, event);
            // The pointer can be over a picture while the keyboard focus is
            // still in the toolbar, or before any item has taken focus.
            match event {
                WinitWindowEvent::ModifiersChanged(modifiers) => {
                    let keys = modifiers.state();
                    w.global::<crate::ViewerKeys>().set_pan_held(
                        keys.control_key() || (cfg!(target_os = "macos") && keys.super_key()),
                    );
                }
                WinitWindowEvent::Focused(false) => {
                    w.global::<crate::ViewerKeys>().set_pan_held(false);
                }
                _ => {}
            }
            if let WinitWindowEvent::ThemeChanged(theme) = event {
                w.global::<Appearance>()
                    .set_system_dark(*theme == WinitTheme::Dark);
                return EventResult::Propagate;
            }
            if let WinitWindowEvent::Focused(true) = event {
                if let Some(ctl) = weak_ctl.upgrade() {
                    if ctl.updates.frozen() {
                        ctl.motion_probe_pending.store(true, Ordering::Release);
                    } else {
                        ctl.probe_os_reduce_motion();
                    }
                }
                return EventResult::Propagate;
            }
            let frozen = weak_ctl.upgrade().is_none_or(|ctl| ctl.updates.frozen());
            match classify_file_drop(event, w.get_overlay_open(), frozen, w.get_workspace()) {
                FileDropOutcome::Ignore => {}
                FileDropOutcome::SetDragActive(active) => {
                    w.set_file_drag_active(active);
                }
                FileDropOutcome::DropToAnalyze(path) => {
                    w.set_file_drag_active(false);
                    with(&weak_ctl, |ctl| {
                        if ctl.updates.frozen() {
                            return;
                        }
                        let outcome = ctl
                            .session
                            .borrow_mut()
                            .analysis_input(crate::analysis::Input::Open(vec![path]));
                        ctl.handle(outcome);
                    });
                }
                FileDropOutcome::DropToCompare(path) => {
                    w.set_file_drag_active(false);
                    with(&weak_ctl, |ctl| {
                        if ctl.updates.frozen() {
                            return;
                        }
                        let outcome = ctl
                            .session
                            .borrow_mut()
                            .compare_dropped(path, Instant::now());
                        ctl.handle(outcome);
                    });
                }
                FileDropOutcome::DropToEncode(path) => {
                    w.set_file_drag_active(false);
                    with(&weak_ctl, |ctl| {
                        ctl.open_files(vec![path]);
                    });
                }
            }
            EventResult::Propagate
        });
    }

    /// Opens each file in the workspace that reads it and shows that
    /// workspace. AV2 streams go to Analyze, other files to Encode.
    fn open_files(self: &Rc<Self>, files: Vec<PathBuf>) {
        let (streams, videos): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|path| crate::open::is_av2_stream(path));
        if !videos.is_empty() {
            self.dispatch(Intent::WorkspaceRequested(Workspace::Encode));
            self.dispatch(Intent::FilesOpened(videos));
        }
        if !streams.is_empty() {
            self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze));
            let outcome = self
                .session
                .borrow_mut()
                .analysis_input(crate::analysis::Input::Open(streams));
            self.handle(outcome);
        }
    }

    fn wire_analysis(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        crate::bind_analysis(window, move |input| {
            with(&weak, |ctl| {
                let outcome = ctl.session.borrow_mut().analysis_input(input);
                ctl.handle(outcome);
            });
        });
        let weak = Rc::downgrade(self);
        crate::bind_block_overlay(window, move |input| {
            with(&weak, |ctl| {
                ctl.check_visible();
                let outcome = ctl.session.borrow_mut().block_overlay_input(input);
                ctl.handle(outcome);
            });
        });
        let session = |act: fn(&mut Session, Instant) -> Outcome| {
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    ctl.check_visible();
                    let outcome = act(&mut ctl.session.borrow_mut(), Instant::now());
                    ctl.handle(outcome);
                });
            }
        };
        window.on_analyze_open_requested(session(Session::analyze_open_requested));
        window
            .global::<studio_ui::Analysis>()
            .on_open(session(Session::analyze_open_requested));
        window.on_analyze_result_requested(session(Session::analyze_result));
        let job = |act: fn(&mut Session, usize, Instant) -> Outcome| {
            let ctl = Rc::downgrade(self);
            move |index: i32| {
                let Ok(index) = usize::try_from(index) else {
                    return;
                };
                with(&ctl, |ctl| {
                    ctl.check_visible();
                    let outcome = act(&mut ctl.session.borrow_mut(), index, Instant::now());
                    ctl.handle(outcome);
                });
            }
        };
        window.on_jobs_page({
            let ctl = Rc::downgrade(self);
            move |at| {
                with(&ctl, |ctl| {
                    if let Some(window) = ctl.window.upgrade() {
                        window.set_jobs_first(at);
                        render_jobs(&window, &ctl.session.borrow().jobs());
                    }
                });
            }
        });
        window.on_job_show(job(Session::show_job));
        window.on_job_cancel(job(Session::cancel_job));
        window.on_job_generate_pass({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    if !ctl.block_invalid_advanced() {
                        let outcome = ctl.session.borrow_mut().generate_pass(Instant::now());
                        ctl.handle(outcome);
                    }
                });
            }
        });
        window.on_job_related_approve({
            let ctl = Rc::downgrade(self);
            move || with(&ctl, |ctl| ctl.dispatch(Intent::RelatedApproved))
        });
        window.on_job_related_decline({
            let ctl = Rc::downgrade(self);
            move || with(&ctl, |ctl| ctl.dispatch(Intent::RelatedDeclined))
        });
        window.on_workspace_chosen({
            let ctl = Rc::downgrade(self);
            move |index| {
                if let Some(workspace) = Workspace::offered(index) {
                    with(&ctl, |ctl| {
                        if ctl.window.upgrade().is_some_and(|w| w.get_modal_open()) {
                            return;
                        }
                        ctl.dispatch(Intent::WorkspaceRequested(workspace));
                    });
                }
            }
        });
    }

    /// The actions of jobs and of the converted file in Encode.
    fn wire_job_actions(self: &Rc<Self>, window: &AppWindow) {
        let view = window.global::<crate::BenchmarkResults>();
        let weak = Rc::downgrade(self);
        view.on_back(move || {
            with(&weak, |ctl| {
                let outcome = ctl.session.borrow_mut().close_benchmark();
                ctl.handle(outcome);
            });
        });
        let weak = Rc::downgrade(self);
        view.on_open(move |index| {
            with(&weak, |ctl| {
                if let Ok(index) = usize::try_from(index) {
                    let outcome = ctl.session.borrow_mut().open_benchmark(index);
                    ctl.handle(outcome);
                }
            });
        });
        let weak = Rc::downgrade(self);
        view.on_compare(move |label| {
            with(&weak, |ctl| {
                if let Some(id) = label.split_once(" · ").and_then(|(id, _)| id.parse().ok()) {
                    let outcome = ctl.session.borrow_mut().compare_benchmark(id);
                    ctl.handle(outcome);
                }
            });
        });
        let weak = Rc::downgrade(self);
        view.on_visit(move |index| {
            with(&weak, |ctl| {
                if let Ok(index) = usize::try_from(index) {
                    let outcome = ctl.session.borrow_mut().visit_benchmark(index);
                    ctl.handle(outcome);
                }
            });
        });
        window.on_job_action({
            let ctl = Rc::downgrade(self);
            move |index, action| {
                let Ok(index) = usize::try_from(index) else {
                    return;
                };
                with(&ctl, |ctl| {
                    let mut session = ctl.session.borrow_mut();
                    let now = Instant::now();
                    let outcome = match action {
                        JobAction::Analyze => session.job_result(index, Workspace::Analyze, now),
                        JobAction::Compare => session.job_result(index, Workspace::Compare, now),
                        JobAction::CloneSettings => {
                            session.prepare_job_action(index, RelatedAction::CloneSettings, now)
                        }
                        JobAction::Reencode => {
                            session.prepare_job_action(index, RelatedAction::Reencode, now)
                        }
                        JobAction::FinalPass => {
                            session.prepare_job_action(index, RelatedAction::FinalPass, now)
                        }
                    };
                    drop(session);
                    ctl.handle(outcome);
                });
            }
        });
        window.on_result_action({
            let ctl = Rc::downgrade(self);
            move |action| {
                let action = match action {
                    JobAction::CloneSettings => RelatedAction::CloneSettings,
                    JobAction::Reencode => RelatedAction::Reencode,
                    // The result panel has its own Analyze and Compare buttons.
                    JobAction::FinalPass | JobAction::Analyze | JobAction::Compare => return,
                };
                with(&ctl, |ctl| {
                    let outcome = ctl
                        .session
                        .borrow_mut()
                        .prepare_result_action(action, Instant::now());
                    ctl.handle(outcome);
                });
            }
        });
    }

    /// Hands the picture area's input to the session.
    fn preview_input(self: &Rc<Self>, input: Input) {
        self.check_visible();
        let outcome = self.session.borrow_mut().preview_input(input);
        self.handle(outcome);
    }

    /// Tells the preview when the window was minimized or restored. Slint
    /// reports no event for it, so this is looked at whenever anything
    /// happens; Wayland does not tell at all, and there the window always
    /// counts as visible.
    fn check_visible(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let visible = !window.window().is_minimized();
        if visible != self.visible.replace(visible) {
            let outcome = self
                .session
                .borrow_mut()
                .preview_input(Input::Visible(visible));
            self.handle(outcome);
            let compare = self
                .session
                .borrow_mut()
                .compare_pictures_input(crate::compare::pictures::Input::Visible(visible));
            self.handle(compare);
        }
    }

    fn wire_preview(self: &Rc<Self>, window: &AppWindow) {
        let playback = window.global::<crate::Playback>();
        let on = |input: fn(i32) -> Input| {
            let ctl = Rc::downgrade(self);
            move |value| with(&ctl, |ctl| ctl.preview_input(input(value)))
        };
        playback.on_step(on(|delta| Input::Step(i64::from(delta))));
        playback.on_seek(on(|frame| Input::Seek(u64::try_from(frame).unwrap_or(0))));
        let on = |input: Input| {
            let ctl = Rc::downgrade(self);
            move || with(&ctl, |ctl| ctl.preview_input(input))
        };
        playback.on_end(on(Input::End));
        let scopes = window.global::<studio_ui::Scopes>();
        scopes.on_measure(on(Input::MeasureScope));
        let ctl = Rc::downgrade(self);
        scopes.on_choose_whole(move |whole| {
            with(&ctl, |ctl| ctl.preview_input(Input::ScopeWhole(whole)));
        });
        let ctl = Rc::downgrade(self);
        window.global::<studio_ui::Activity>().on_stop(move || {
            with(&ctl, |ctl| {
                let shown = ctl.indicator.borrow().shown().map(|work| work.source);
                if let Some(source) = shown {
                    let outcome = ctl.session.borrow_mut().stop_work(source, Instant::now());
                    ctl.handle(outcome);
                }
            });
        });
        playback.on_seek_output({
            let ctl = Rc::downgrade(self);
            move |input| {
                with(&ctl, |ctl| {
                    ctl.preview_input(Input::SeekOutput(input.trim().parse().unwrap_or(0)));
                });
            }
        });
        playback.on_show_bytes({
            let ctl = Rc::downgrade(self);
            move |link| {
                with(&ctl, |ctl| {
                    let outcome = ctl.session.borrow_mut().preview_show_bytes(link);
                    ctl.handle(outcome);
                });
            }
        });
        playback.on_play_pause(on(Input::PlayPause));
        playback.on_retry(on(Input::Retry));
        playback.on_toggle_native(on(Input::ToggleNative));
        self.wire_viewer(&playback);
        playback.on_compare({
            let ctl = Rc::downgrade(self);
            move |held| with(&ctl, |ctl| ctl.preview_input(Input::Compare(held)))
        });
        playback.on_pan({
            let ctl = Rc::downgrade(self);
            let weak = window.as_weak();
            move |dx, dy| {
                let scale = weak.upgrade().map_or(1.0, |w| w.window().scale_factor());
                let (dx, dy) = (physical(dx, scale), physical(dy, scale));
                with(&ctl, |ctl| ctl.preview_input(Input::Pan { dx, dy }));
            }
        });
        window.on_stage_geometry_changed({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    let weak = Rc::downgrade(ctl);
                    ctl.resize_settle
                        .start(TimerMode::SingleShot, RESIZE_SETTLE, move || {
                            with(&weak, |ctl| {
                                if let Some(window) = ctl.window.upgrade() {
                                    ctl.preview_input(geometry(&window));
                                }
                            });
                        });
                });
            }
        });
        // The first size needs no settling.
        self.preview_input(geometry(window));
        let weak = Rc::downgrade(self);
        crate::bind_filmstrip(window, move |input| {
            with(&weak, |ctl| {
                ctl.check_visible();
                let outcome = ctl.session.borrow_mut().filmstrip_input(input);
                ctl.handle(outcome);
            });
        });
    }

    fn wire_viewer(self: &Rc<Self>, playback: &crate::Playback<'_>) {
        let ctl = Rc::downgrade(self);
        crate::bind_picture_surface(playback, move |input| {
            with(&ctl, |ctl| ctl.preview_input(input));
        });
        let ctl = Rc::downgrade(self);
        playback.on_choose_tool(move |index| {
            with(&ctl, |ctl| {
                ctl.preview_input(Input::Tool(crate::preview::ViewerTool::from_index(index)));
            });
        });
        let ctl = Rc::downgrade(self);
        playback.on_choose_zoom(move |index| {
            if let Some(&zoom) = usize::try_from(index)
                .ok()
                .and_then(|i| crate::preview::ZOOMS.get(i))
            {
                with(&ctl, |ctl| ctl.preview_input(Input::Zoom(zoom)));
            }
        });
        let ctl = Rc::downgrade(self);
        playback.on_zoom_step(move |delta| {
            with(&ctl, |ctl| ctl.preview_input(Input::ZoomStep(delta)));
        });
        let ctl = Rc::downgrade(self);
        playback.on_zoom_at(move |step, x, y, width, height| {
            with(&ctl, |ctl| {
                ctl.preview_input(Input::ZoomAt {
                    step,
                    x,
                    y,
                    width,
                    height,
                });
            });
        });
        let ctl = Rc::downgrade(self);
        playback.on_zoom_region(move |x, y, w, h| {
            with(&ctl, |ctl| {
                ctl.preview_input(Input::ZoomRegion([x, y, w, h]));
            });
        });
        let ctl = Rc::downgrade(self);
        playback.on_zoom_sample(move || {
            with(&ctl, |ctl| ctl.preview_input(Input::ZoomToSample));
        });
        let ctl = Rc::downgrade(self);
        playback.on_zoom_selection(move || {
            with(&ctl, |ctl| {
                ctl.check_visible();
                let outcome = ctl.session.borrow_mut().zoom_selection();
                ctl.handle(outcome);
            });
        });
        let ctl = Rc::downgrade(self);
        playback.on_toggle_grain(move |apply| {
            let grain = if apply {
                GrainPolicy::Apply
            } else {
                GrainPolicy::Skip
            };
            with(&ctl, |ctl| ctl.preview_input(Input::Grain(grain)));
        });
        let ctl = Rc::downgrade(self);
        playback.on_pick_sample(move |x, y, width, height| {
            with(&ctl, |ctl| {
                ctl.preview_input(Input::PickSample {
                    x,
                    y,
                    width,
                    height,
                });
            });
        });
        let ctl = Rc::downgrade(self);
        playback.on_set_canvas(move |second| {
            with(&ctl, |ctl| {
                let outcome = ctl.session.borrow_mut().set_canvas(second, Instant::now());
                ctl.handle(outcome);
            });
        });
        let ctl = Rc::downgrade(self);
        playback.on_follow_canvas_input(move |mask| {
            with(&ctl, |ctl| {
                let outcome = ctl.session.borrow_mut().follow_canvas_input(mask);
                ctl.handle(outcome);
            });
        });
        let ctl = Rc::downgrade(self);
        playback.on_read_sample(move |x, y| {
            let x = x.trim().parse().ok();
            let y = y.trim().parse().ok();
            with(&ctl, |ctl| ctl.preview_input(Input::ReadSample { x, y }));
        });
    }

    fn handle(self: &Rc<Self>, mut outcome: Outcome) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        for effect in std::mem::take(&mut outcome.ui) {
            match effect {
                UiEffect::CloseJobs => window.invoke_close_jobs(),
                UiEffect::ShowOpenDialog => self.show_open_dialog(&window),
                UiEffect::ShowAnalyzeDialog => self.show_analyze_dialog(&window),
                UiEffect::ShowEntropyDialog { id, save } => self.entropy_dialog(&window, id, save),
                UiEffect::ShowLocateDialog => self.show_locate_dialog(&window),
                UiEffect::ShowCompareDialog => self.show_compare_dialog(&window, false),
                UiEffect::ShowReferenceDialog => self.show_compare_dialog(&window, true),
                UiEffect::ShowMetricsSaveDialog { file_name, format } => {
                    self.show_metrics_save_dialog(&window, &file_name, format);
                }
                UiEffect::ShowSaveDialog {
                    directory,
                    file_name,
                    output,
                } => self.show_save_dialog(&window, directory, &file_name, output),
                UiEffect::CancelTimer(id) => {
                    let weak = Rc::downgrade(self);
                    self.cancel_deadline.start(
                        TimerMode::SingleShot,
                        activity::CANCEL_TIMEOUT,
                        move || {
                            with(&weak, |ctl| {
                                ctl.dispatch(Intent::Job {
                                    id,
                                    input: activity::Input::CancelTimedOut,
                                });
                            });
                        },
                    );
                }
                UiEffect::ExportCancelTimer(id) => {
                    let weak = Rc::downgrade(self);
                    self.cancel_deadline.start(
                        TimerMode::SingleShot,
                        activity::CANCEL_TIMEOUT,
                        move || {
                            with(&weak, |ctl| {
                                let outcome = ctl
                                    .session
                                    .borrow_mut()
                                    .export_cancel_timed_out(id, Instant::now());
                                ctl.handle(outcome);
                            });
                        },
                    );
                }
                UiEffect::Reveal(path) => self.reveal(path),
                UiEffect::Engine(status) => show_engine(&window, &status),
            }
        }
        self.note_media_activity();
        let session = self.session.borrow();
        self.run_clock(&session);
        let scope_changed =
            window.global::<studio_ui::Scopes>().get_running() != session.preview().scope_busy();
        self.redraw(&window, &session, &outcome);
        if outcome.analysis || outcome.preview.any() {
            crate::render::block_motion::render_reference(
                &window,
                session.analysis(),
                session.preview(),
            );
            crate::render::render_picture(&window, session.analysis(), session.preview());
        }
        export::render_export_status(&window, &session);
        window.set_validation_active(session.batch_active());
        window.set_can_clear_validations(session.batch_can_clear());
        window.set_validation_job_notice(session.batch_notice().unwrap_or_default().into());
        if scope_changed
            || outcome.analysis
            || outcome.compare
            || outcome.changed != Changed::Nothing
        {
            render_jobs(&window, &session.jobs());
            session.render_benchmark(&window);
        }
        self.show_work(&window, &session);
        drop(session);
        self.end_export_check(&window);
        if outcome.advanced || outcome.changed == Changed::Phase {
            self.check_preset_preview();
        }
    }

    /// Ticks once a second while a job runs.
    fn run_clock(self: &Rc<Self>, session: &Session) {
        if session.state().active().is_some() {
            if !self.clock.running() {
                let weak = Rc::downgrade(self);
                self.clock
                    .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                        with(&weak, Controller::tick);
                    });
            }
        } else {
            self.clock.stop();
            if !session.export_cancelling() {
                self.cancel_deadline.stop();
            }
        }
    }

    /// Draws the parts of the window that `outcome` changed.
    fn redraw(self: &Rc<Self>, window: &AppWindow, session: &Session, outcome: &Outcome) {
        let now = Instant::now();
        match outcome.changed {
            Changed::Nothing => {}
            Changed::Counters => render_counters(window, session.state(), now),
            Changed::Phase => trace::render_phase(window, session, now),
        }
        if outcome.advanced || outcome.changed == Changed::Phase {
            self.render_advanced(window, session);
        }
        if outcome.preview.any() {
            self.draw_stage(window, session, outcome.preview);
        }
        if outcome.analysis {
            investigation::render_documents(window, session);
        } else if outcome.changed == Changed::Phase && session.investigation().result().is_some() {
            crate::render_investigation(window, session);
        }
        if outcome.compare
            || outcome.analysis
            || outcome.preview.any()
            || outcome.changed == Changed::Phase
        {
            crate::render::render_canvases(window, session);
        }
        Self::draw_compare(window, session, outcome.compare, outcome.pictures);
        // Trial states follow their jobs.
        if outcome.experiment || outcome.changed == Changed::Phase {
            crate::render_experiment(window, session);
        }
        // The inspector depends on the Analyze selection and the selected file.
        if outcome.decisions || outcome.analysis || outcome.changed == Changed::Phase {
            decisions::render(window, session);
        }
    }

    /// Says in the top bar what Studio works on.
    fn show_work(self: &Rc<Self>, window: &AppWindow, session: &Session) {
        let mut indicator = self.indicator.borrow_mut();
        let due = indicator.update(session.work(), Instant::now());
        let activity = window.global::<studio_ui::Activity>();
        let shown = indicator.shown();
        activity.set_text(shown.map_or("", |work| &work.text).into());
        activity.set_can_stop(shown.is_some_and(|work| work.can_stop));
        let Some(due) = due else {
            self.indicator_due.stop();
            return;
        };
        let weak = Rc::downgrade(self);
        self.indicator_due
            .start(TimerMode::SingleShot, due, move || {
                with(&weak, |ctl| {
                    if let Some(window) = ctl.window.upgrade() {
                        ctl.show_work(&window, &ctl.session.borrow());
                    }
                });
            });
    }

    fn tick(self: &Rc<Self>) {
        if let Some(window) = self.window.upgrade() {
            let session = self.session.borrow();
            if let Some(activity) = session
                .state()
                .active()
                .and_then(crate::queue::Item::activity)
            {
                window.set_elapsed_text(present::elapsed(activity.elapsed(Instant::now())).into());
            }
        }
    }

    /// Opens a converted file's folder off the Slint thread; a failure is
    /// shown under the result.
    fn reveal(self: &Rc<Self>, path: PathBuf) {
        let weak = self.window.clone();
        if let Some(window) = weak.upgrade() {
            window.set_reveal_error(SharedString::new());
        }
        let spawned = crate::file_task::thread()
            .name("show-in-folder".to_owned())
            .spawn(move || {
                if let Err(e) = reveal::show_in_folder(&path) {
                    let text = format!("Could not show the file in its folder: {e}");
                    let _ = weak.upgrade_in_event_loop(move |w| w.set_reveal_error(text.into()));
                }
            });
        if let (Err(e), Some(window)) = (spawned, self.window.upgrade()) {
            window.set_reveal_error(format!("Could not show the file in its folder: {e}").into());
        }
    }

    /// Shows the native Open dialog without blocking the event loop: rfd's
    /// future completes on its own thread (portal) or the native panel, and
    /// is awaited on the Slint event loop. Several files may be picked.
    fn show_open_dialog(self: &Rc<Self>, window: &AppWindow) {
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Open Videos")
            .set_parent(&window.window().window_handle());
        // A convenience, not a capability claim: the engine decides what it
        // can read. macOS merges all filters into one allow-list, where
        // "All files" would not widen it; leave that panel unfiltered.
        #[cfg(not(target_os = "macos"))]
        let dialog = dialog
            .add_filter(
                "Video files",
                &["mp4", "m4v", "mov", "mkv", "webm", "ts", "avi", "y4m"],
            )
            .add_filter("All files", &["*"]);
        let picked = dialog.pick_files();
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let paths = picked.await.map_or_else(Vec::new, |files| {
                files.iter().map(|f| f.path().to_path_buf()).collect()
            });
            with(&weak, |ctl| ctl.dispatch(Intent::PickFinished(paths)));
        });
        if spawned.is_err() {
            // No event loop to drive the dialog: treat it as cancelled.
            self.dispatch(Intent::PickFinished(Vec::new()));
        }
    }

    /// Shows the native Open dialog for AV2 streams to analyze, as
    /// [`Self::show_open_dialog`] does for files to convert.
    fn show_analyze_dialog(self: &Rc<Self>, window: &AppWindow) {
        let dialog = rfd::AsyncFileDialog::new()
            .set_title("Open AV2 Streams to Analyze")
            .set_parent(&window.window().window_handle());
        // A convenience, not a capability claim: the engine identifies the
        // framing from the contents. See `show_open_dialog` for macOS.
        #[cfg(not(target_os = "macos"))]
        let dialog = dialog
            .add_filter("AV2 streams", &["ivf", "obu"])
            .add_filter("All files", &["*"]);
        let picked = dialog.pick_files();
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let paths = picked.await.map_or_else(Vec::new, |files| {
                files.iter().map(|f| f.path().to_path_buf()).collect()
            });
            with(&weak, |ctl| {
                let outcome = ctl.session.borrow_mut().analyze_picked(paths);
                ctl.handle(outcome);
            });
        });
        if spawned.is_err() {
            let outcome = self.session.borrow_mut().analyze_picked(Vec::new());
            self.handle(outcome);
        }
    }

    /// Asks where the shown missing document is now: one file, any name.
    fn show_locate_dialog(self: &Rc<Self>, window: &AppWindow) {
        let picked = rfd::AsyncFileDialog::new()
            .set_title("Locate the Stream")
            .set_parent(&window.window().window_handle())
            .pick_file();
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let path = picked.await.map(|file| file.path().to_path_buf());
            with(&weak, |ctl| {
                let outcome = ctl.session.borrow_mut().locate_picked(path);
                ctl.handle(outcome);
            });
        });
        if spawned.is_err() {
            let outcome = self.session.borrow_mut().locate_picked(None);
            self.handle(outcome);
        }
    }

    fn show_save_dialog(
        self: &Rc<Self>,
        window: &AppWindow,
        directory: Option<PathBuf>,
        file_name: &str,
        output: OutputKind,
    ) {
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Choose Output")
            .set_parent(&window.window().window_handle())
            .set_file_name(file_name)
            .add_filter(output.label(), &[output.extension()]);
        if let Some(directory) = directory {
            dialog = dialog.set_directory(directory);
        }
        let picked = dialog.save_file();
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let path = picked.await.map(|file| file.path().to_path_buf());
            with(&weak, |ctl| ctl.dispatch(Intent::DestinationPicked(path)));
        });
        if spawned.is_err() {
            self.dispatch(Intent::DestinationPicked(None));
        }
    }

    pub(crate) const fn graphics(&self) -> &crate::graphics::Watch {
        &self.graphics
    }

    /// Whether this process replaces one that lost the graphics device.
    pub(crate) fn restarted(&self) -> bool {
        self.session.borrow().state().graphics_lost().is_some()
    }

    /// Cleans up when Studio drops before the normal close path.
    pub fn shutdown_if_running(&self) {
        if !self.session.borrow().is_shut_down() {
            self.stop();
        }
    }

    /// Stops the timers and the session (see [`Session::shutdown`]).
    pub fn shutdown(&self) -> Result<(), String> {
        self.stop();
        if self.updates.installer_launched() {
            Ok(())
        } else {
            self.session.borrow().confirm_journal()
        }
    }

    fn stop(&self) {
        self.preset_files.invalidate();
        self.export_draft.borrow_mut().take();
        self.clock.stop();
        self.cancel_deadline.stop();
        self.resize_settle.stop();
        self.compare_resize_settle.stop();
        self.indicator_due.stop();
        self.session.borrow_mut().stop_workers();
        self.report_writers.finish();
    }
}

fn show_engine(window: &AppWindow, status: &EngineStatus) {
    window.set_engine_identity(
        match status {
            EngineStatus::Ready { engine, .. } => format!(
                "{} {} · protocol {}",
                engine.name,
                engine.version,
                studio_domain::protocol::PROTOCOL_VERSION
            ),
            other => other.summary(),
        }
        .into(),
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FileDropOutcome {
    Ignore,
    SetDragActive(bool),
    DropToEncode(PathBuf),
    DropToAnalyze(PathBuf),
    DropToCompare(PathBuf),
}

fn classify_file_drop(
    event: &WinitWindowEvent,
    overlay_open: bool,
    frozen: bool,
    workspace: WorkspaceView,
) -> FileDropOutcome {
    match event {
        WinitWindowEvent::HoveredFile(_) => {
            if overlay_open || frozen {
                FileDropOutcome::SetDragActive(false)
            } else {
                FileDropOutcome::SetDragActive(true)
            }
        }
        WinitWindowEvent::HoveredFileCancelled | WinitWindowEvent::Focused(false) => {
            FileDropOutcome::SetDragActive(false)
        }
        WinitWindowEvent::DroppedFile(path) => {
            if overlay_open || frozen {
                FileDropOutcome::SetDragActive(false)
            } else if workspace == WorkspaceView::Analyze {
                FileDropOutcome::DropToAnalyze(path.clone())
            } else if workspace == WorkspaceView::Compare {
                FileDropOutcome::DropToCompare(path.clone())
            } else {
                FileDropOutcome::DropToEncode(path.clone())
            }
        }
        _ => FileDropOutcome::Ignore,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_drop_events_respect_overlays_update_freeze_and_workspace_routing() {
        let clip = PathBuf::from("/media/sample.ivf");
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::HoveredFile(clip.clone()),
                false,
                false,
                WorkspaceView::Encode,
            ),
            FileDropOutcome::SetDragActive(true)
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::HoveredFileCancelled,
                false,
                false,
                WorkspaceView::Encode,
            ),
            FileDropOutcome::SetDragActive(false)
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::DroppedFile(clip.clone()),
                false,
                false,
                WorkspaceView::Encode,
            ),
            FileDropOutcome::DropToEncode(clip.clone())
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::DroppedFile(clip.clone()),
                false,
                false,
                WorkspaceView::Analyze,
            ),
            FileDropOutcome::DropToAnalyze(clip.clone())
        );
        // Active modal / About / Updates overlay must block drops and clear drag highlight.
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::HoveredFile(clip.clone()),
                true,
                false,
                WorkspaceView::Encode,
            ),
            FileDropOutcome::SetDragActive(false)
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::DroppedFile(clip.clone()),
                true,
                false,
                WorkspaceView::Analyze,
            ),
            FileDropOutcome::SetDragActive(false)
        );
        // Update freeze must block Analyze drops as well as Encode drops.
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::DroppedFile(clip),
                false,
                true,
                WorkspaceView::Analyze,
            ),
            FileDropOutcome::SetDragActive(false)
        );
    }

    #[test]
    fn compare_file_drop_events_respect_overlays_and_update_freeze() {
        let clip = PathBuf::from("/media/sample.ivf");
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::HoveredFile(clip.clone()),
                false,
                false,
                WorkspaceView::Compare,
            ),
            FileDropOutcome::SetDragActive(true)
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::HoveredFileCancelled,
                false,
                false,
                WorkspaceView::Compare,
            ),
            FileDropOutcome::SetDragActive(false)
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::DroppedFile(clip.clone()),
                false,
                false,
                WorkspaceView::Compare,
            ),
            FileDropOutcome::DropToCompare(clip.clone())
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::HoveredFile(clip.clone()),
                true,
                false,
                WorkspaceView::Compare,
            ),
            FileDropOutcome::SetDragActive(false)
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::DroppedFile(clip.clone()),
                true,
                false,
                WorkspaceView::Compare,
            ),
            FileDropOutcome::SetDragActive(false)
        );
        assert_eq!(
            classify_file_drop(
                &WinitWindowEvent::DroppedFile(clip),
                false,
                true,
                WorkspaceView::Compare,
            ),
            FileDropOutcome::SetDragActive(false)
        );
    }

    #[test]
    fn focus_loss_clears_file_drag_active_across_workspaces() {
        for workspace in [
            WorkspaceView::Encode,
            WorkspaceView::Analyze,
            WorkspaceView::Compare,
        ] {
            assert_eq!(
                classify_file_drop(&WinitWindowEvent::Focused(false), false, false, workspace),
                FileDropOutcome::SetDragActive(false)
            );
            assert_eq!(
                classify_file_drop(&WinitWindowEvent::Focused(true), false, false, workspace),
                FileDropOutcome::Ignore
            );
        }
    }

    #[test]
    fn failed_os_motion_probe_preserves_cached_reduce_motion_reading() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use slint::platform::{Platform, WindowAdapter};
        use slint::{PhysicalSize, PlatformError};

        struct Headless(Rc<MinimalSoftwareWindow>);

        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }

        let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let _ = slint::platform::set_platform(Box::new(Headless(surface)));
        let window = crate::new_window().unwrap_or_else(|error| unreachable!("{error}"));
        window.window().set_size(PhysicalSize::new(900, 680));
        window
            .show()
            .unwrap_or_else(|error| unreachable!("{error}"));
        let session = Session::new(
            crate::state::AppState::default(),
            Err("No engine for this test.".into()),
            post(),
            None,
        );
        let ctl = Controller::start(&window, session, Vec::new(), None);
        let motion = window.global::<crate::Motion>();

        ctl.complete_os_motion_probe(&window, Some(true));
        assert!(ctl.os_reduce_motion.get());
        assert!(motion.get_freeze());

        ctl.complete_os_motion_probe(&window, None);
        assert!(ctl.os_reduce_motion.get());
        assert!(motion.get_freeze());
    }
}
