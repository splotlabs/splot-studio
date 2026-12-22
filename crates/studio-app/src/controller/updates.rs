// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Admission and safe exit for the updater. Enter only from explicit Restart
//! or normal Quit. The installer waits for this process to exit before swap.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use slint::{CloseRequestResponse, ComponentHandle, Timer};

use super::{Controller, current, deliver, with};
use crate::engine::{self, Delivery};
use crate::session::Route;
use crate::ui::AppWindow;
use crate::update_service::{Failure, PreferenceRequest, Service, Stage, Status};

#[derive(Default)]
pub(super) struct Updates {
    service: RefCell<Option<Service>>,
    status: RefCell<Option<Status>>,
    transition: Cell<Option<Transition>>,
    deliveries: RefCell<Vec<(Route, Delivery)>>,
    notice: RefCell<String>,
    busy: Cell<Option<bool>>,
    skip_exit_apply: Cell<bool>,
    preference: Cell<Option<PreferenceRequest>>,
    quit_after_preference: Cell<bool>,
    pending_show: Cell<bool>,
}

#[derive(Clone, Copy)]
enum Transition {
    Preparing { restart: bool },
    Handoff,
    Applying,
}

#[derive(Clone, Copy)]
enum Preference {
    Automatic(bool),
    Defer,
}

impl Updates {
    fn acknowledge_preference(&self, status: &Status) -> bool {
        if let Some((request, saved)) = status.preference_reply
            && self.preference.get() == Some(request)
        {
            self.preference.set(None);
            return saved;
        }
        false
    }

    pub(super) fn frozen(&self) -> bool {
        self.transition.get().is_some()
    }

    pub(super) fn installer_launched(&self) -> bool {
        self.status
            .borrow()
            .as_ref()
            .is_some_and(|status| matches!(status.stage, Stage::ApplyLaunched))
    }

    pub(super) fn hold(&self, route: Route, delivery: Delivery) {
        self.deliveries.borrow_mut().push((route, delivery));
    }
}

impl Controller {
    pub(super) fn wire_updates(self: &Rc<Self>, window: &AppWindow, data_dir: Option<PathBuf>) {
        let weak = Rc::downgrade(self);
        Timer::single_shot(Duration::ZERO, move || {
            with(&weak, |ctl| {
                let window = ctl.window.clone();
                let service =
                    Service::start(data_dir.as_deref(), ctl.media_busy(), move |status| {
                        let _ = window.upgrade_in_event_loop(move |_| {
                            if let Some(ctl) = current() {
                                ctl.update_status(status);
                            }
                        });
                    });
                ctl.updates.service.replace(Some(service));
                ctl.draw_updates();
            });
        });

        let weak = Rc::downgrade(self);
        window.on_update_draft_changed(move || with(&weak, |ctl| ctl.draw_updates()));
        let weak = Rc::downgrade(self);
        window.on_check_updates(move || {
            with(&weak, |ctl| {
                ctl.updates.notice.borrow_mut().clear();
                if let Some(service) = ctl.updates.service.borrow().as_ref() {
                    let _ = service.check(ctl.media_busy());
                }
                ctl.draw_updates();
            });
        });
        let weak = Rc::downgrade(self);
        window.on_automatic_updates_changed(move |enabled| {
            with(&weak, |ctl| {
                ctl.updates.notice.borrow_mut().clear();
                ctl.update_preference(Preference::Automatic(enabled));
            });
        });
        let weak = Rc::downgrade(self);
        window.on_defer_update(move || {
            with(&weak, |ctl| {
                ctl.updates.notice.borrow_mut().clear();
                ctl.update_preference(Preference::Defer);
            });
        });
        let weak = Rc::downgrade(self);
        window.on_restart_for_update(move || with(&weak, |ctl| ctl.begin_update(true)));
        let weak = Rc::downgrade(self);
        window.on_update_notes_failed(move || {
            with(&weak, |ctl| {
                ctl.updates
                    .notice
                    .replace("Cannot open the release notes. Check your default browser.".into());
                ctl.draw_updates();
            });
        });
        let weak = Rc::downgrade(self);
        window.on_quit_requested(move || {
            with(&weak, |ctl| {
                if !ctl.apply_on_exit() {
                    let _ = ctl.graphics.quit();
                }
            });
        });
        let weak = Rc::downgrade(self);
        window.window().on_close_requested(move || {
            // The normal run path hides the window after the loop returns.
            if weak.upgrade().map_or_else(
                || slint::quit_event_loop().is_ok(),
                |ctl| ctl.apply_on_exit() || ctl.graphics.quit().is_ok(),
            ) {
                CloseRequestResponse::KeepWindowShown
            } else {
                CloseRequestResponse::HideWindow
            }
        });
    }

    fn media_busy(&self) -> bool {
        crate::file_task::busy() || self.session.borrow().update_busy()
    }

    fn restart_busy(&self, media_busy: bool) -> bool {
        media_busy
            || self
                .window
                .upgrade()
                .is_some_and(|window| window.get_update_draft_open())
    }

    fn update_preference(&self, preference: Preference) {
        self.update_command(|service| {
            let request = match preference {
                Preference::Automatic(enabled) => service.set_automatic(enabled),
                Preference::Defer => service.defer(),
            };
            if let Some(request) = request {
                self.updates.preference.set(Some(request));
            }
            request.is_some()
        });
    }

    fn update_command(&self, command: impl FnOnce(&Service) -> bool) {
        if !self.updates.service.borrow().as_ref().is_some_and(command) {
            self.updates
                .notice
                .replace("The update service is busy. Try again.".into());
        }
        self.draw_updates();
    }

    pub(super) fn note_media_activity(&self) {
        if self.updates.busy.get() != Some(self.media_busy()) {
            self.draw_updates();
        }
    }

    pub(super) fn draw_updates(&self) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let busy = self.media_busy();
        if self.updates.busy.replace(Some(busy)) != Some(busy)
            && let Some(service) = self.updates.service.borrow().as_ref()
        {
            service.set_media_busy(busy);
        }
        let status = self.updates.status.borrow();
        let stage = status
            .as_ref()
            .map_or(&Stage::Detecting, |status| &status.stage);
        let frozen = self.updates.frozen();
        let usable = !frozen && service_available(stage);
        let preference_pending = self.updates.preference.get().is_some();
        let can_check = usable
            && !preference_pending
            && !ready(stage)
            && !matches!(
                stage,
                Stage::Checking
                    | Stage::Downloading { .. }
                    | Stage::Applying
                    | Stage::ApplyLaunched
            );
        let can_restart = usable && !preference_pending && ready(stage);
        let restart_busy = self.restart_busy(busy);
        let notice = self.updates.notice.borrow();
        window.set_update_transition(frozen);
        window.set_automatic_updates(status.as_ref().is_some_and(|status| status.automatic));
        window.set_update_available(usable && !preference_pending);
        window.set_update_check_enabled(can_check);
        window.set_update_restart_enabled(can_restart && !restart_busy);
        window.set_update_defer_enabled(can_restart);
        window.set_update_notes_url(
            update_version(stage)
                .map_or_else(String::new, |version| {
                    format!("https://github.com/splotlabs/splot-studio/releases/tag/v{version}")
                })
                .into(),
        );
        window.set_update_status(match notice.as_str() {
            "" if preference_pending => "Studio is saving its update settings.".into(),
            "" if can_restart && restart_busy => format!(
                "{} Close open dialogs. Finish active work before restarting.",
                description(stage)
            )
            .into(),
            "" => description(stage).into(),
            other => other.into(),
        });
        if !frozen && !window.get_modal_open() && self.updates.pending_show.replace(false) {
            window.invoke_show_updates();
        }
    }

    fn show_updates_when_unblocked(&self, window: &AppWindow) {
        if window.get_modal_open() {
            self.updates.pending_show.set(true);
        } else {
            self.updates.pending_show.set(false);
            window.invoke_show_updates();
        }
    }

    fn apply_on_exit(self: &Rc<Self>) -> bool {
        if self.updates.frozen() {
            return true;
        }
        if self.updates.preference.get().is_some() {
            self.updates.quit_after_preference.set(true);
            if let Some(service) = self.updates.service.borrow().as_ref() {
                service.cancel_transfer_for_quit();
            }
            return true;
        }
        let eligible =
            self.updates.status.borrow().as_ref().is_some_and(|status| {
                status.automatic && matches!(status.stage, Stage::Ready { .. })
            });
        if !eligible || self.restart_busy(self.media_busy()) || self.updates.skip_exit_apply.get() {
            return false;
        }
        self.begin_update(false);
        true
    }

    fn begin_update(self: &Rc<Self>, restart: bool) {
        if self.updates.frozen()
            || self.updates.preference.get().is_some()
            || !self
                .updates
                .status
                .borrow()
                .as_ref()
                .is_some_and(|status| ready(&status.stage))
        {
            return;
        }
        if self.restart_busy(self.media_busy()) {
            self.draw_updates();
            return;
        }
        // Every UI action uses this same event loop. Freeze admission before
        // taking the snapshot, including timer-driven intents.
        self.updates
            .transition
            .set(Some(Transition::Preparing { restart }));
        self.updates
            .notice
            .replace("Studio is saving the session.".into());
        self.draw_updates();
        self.session.borrow().confirm_update_save(|result| {
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ctl) = current() {
                    ctl.update_saved(result);
                }
            });
        });
    }

    fn update_saved(self: &Rc<Self>, result: Result<(), String>) {
        if let Err(error) = result {
            self.resume_after_update(format!("Cannot save the session. {error}"));
            return;
        }
        self.updates
            .notice
            .replace("Studio is stopping idle engine workers.".into());
        self.draw_updates();
        let workers = self.session.borrow_mut().close_idle_workers_for_update();
        let task = thread::Builder::new()
            .name("update-drain".into())
            .spawn(move || {
                let result = engine::wait_for_update(&workers);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ctl) = current() {
                        ctl.update_drained(result);
                    }
                });
            });
        if let Err(error) = task {
            self.resume_after_update(format!("Cannot wait for engine workers. {error}"));
        }
    }

    fn update_drained(self: &Rc<Self>, result: Result<(), String>) {
        if let Err(error) = result {
            self.resume_after_update(error);
            return;
        }
        let Some(Transition::Preparing { restart }) = self.updates.transition.get() else {
            return;
        };
        if !self
            .updates
            .service
            .borrow()
            .as_ref()
            .is_some_and(|service| service.handoff(restart))
        {
            self.resume_after_update("The update service is busy. Try again.".into());
            return;
        }
        self.updates.transition.set(Some(Transition::Handoff));
        self.updates
            .notice
            .replace("Studio is starting the installer.".into());
        self.draw_updates();
    }

    fn update_status(self: &Rc<Self>, status: Status) {
        let stage = &status.stage;
        let launched = matches!(stage, Stage::ApplyLaunched);
        let failed = matches!(stage, Stage::ApplyFailed { .. });
        if matches!(stage, Stage::Applying)
            && matches!(self.updates.transition.get(), Some(Transition::Handoff))
        {
            self.updates.transition.set(Some(Transition::Applying));
        }
        let preference_saved = self.updates.acknowledge_preference(&status);
        self.updates.status.replace(Some(status));
        if self.updates.preference.get().is_none()
            && self.updates.quit_after_preference.replace(false)
        {
            if preference_saved {
                if !self.apply_on_exit() {
                    let _ = self.graphics.quit();
                }
            } else if let Some(window) = self.window.upgrade() {
                self.show_updates_when_unblocked(&window);
            }
        }
        let applying = matches!(self.updates.transition.get(), Some(Transition::Applying));
        if applying && launched {
            self.session.borrow_mut().finish_update();
            if let Err(error) = self.graphics.quit()
                && error != slint::EventLoopError::EventLoopTerminated
            {
                eprintln!(
                    "{}: Cannot quit after starting the updater. {error}",
                    crate::APP_NAME
                );
                // The native loop also exits when its last window closes.
                if let Some(window) = self.window.upgrade() {
                    let _ = window.hide();
                }
            }
        } else if applying && failed {
            self.resume_after_update(String::new());
        } else {
            self.draw_updates();
        }
    }

    fn resume_after_update(self: &Rc<Self>, notice: String) {
        self.updates.transition.set(None);
        self.updates.skip_exit_apply.set(true);
        self.updates.notice.replace(notice);
        let deliveries = self.updates.deliveries.take();
        for (route, delivery) in deliveries {
            deliver(route, delivery);
        }
        if let Some(window) = self.window.upgrade() {
            self.resize_settle.stop();
            self.preview_input(super::geometry(&window));
            self.show_updates_when_unblocked(&window);
        }
        if self.motion_probe_needs_apply.replace(false)
            && let Some(window) = self.window.upgrade()
        {
            self.apply_reduce_motion(&window);
        }
        if self
            .motion_probe_pending
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            self.probe_os_reduce_motion();
        }
        self.draw_updates();
    }
}

const fn service_available(stage: &Stage) -> bool {
    !matches!(
        stage,
        Stage::Detecting
            | Stage::Unavailable(_)
            | Stage::Failed(Failure::Worker | Failure::SettingsUnavailable)
    )
}

const fn ready(stage: &Stage) -> bool {
    matches!(
        stage,
        Stage::Ready { .. }
            | Stage::ApplyFailed {
                failure: Failure::Apply | Failure::MediaBusy,
                ..
            }
    )
}

fn update_version(stage: &Stage) -> Option<&str> {
    match stage {
        Stage::Available { version }
        | Stage::Downloading { version, .. }
        | Stage::Ready { version }
        | Stage::Deferred { version }
        | Stage::ApplyFailed { version, .. } => Some(version),
        _ => None,
    }
}

fn description(stage: &Stage) -> String {
    match stage {
        Stage::Detecting => "Studio is checking this installation.".into(),
        Stage::Unavailable(reason) => reason.message().into(),
        Stage::Idle => "Check for updates when you are ready.".into(),
        Stage::Checking => "Studio is checking for updates.".into(),
        Stage::Current => "This version is current.".into(),
        Stage::Available { version } => format!("Studio {version} is available."),
        Stage::Downloading { version, percent } => {
            format!("Studio is downloading version {version}. {percent}% complete.")
        }
        Stage::Ready { version } => format!("Studio {version} is ready to install."),
        Stage::Deferred { version } => {
            format!("Studio {version} is deferred. Check for updates to select it again.")
        }
        Stage::Failed(failure) | Stage::ApplyFailed { failure, .. } => failure.message().into(),
        Stage::Applying | Stage::ApplyLaunched => "Studio is starting the installer.".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_freeze_blocks_layout_edits_and_recovery_rereads_preview_size() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use slint::platform::{Platform, WindowAdapter, WindowEvent};
        use slint::{PhysicalSize, PlatformError};

        struct Headless(Rc<MinimalSoftwareWindow>);

        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
                Ok(self.0.clone())
            }
        }

        let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(surface)))
            .unwrap_or_else(|error| unreachable!("{error}"));
        let window = crate::new_window().unwrap_or_else(|error| unreachable!("{error}"));
        window.window().set_size(PhysicalSize::new(900, 680));
        window
            .show()
            .unwrap_or_else(|error| unreachable!("{error}"));
        let session = crate::session::Session::new(
            crate::state::AppState::default(),
            Err("No engine for this test.".into()),
            super::super::post(),
            None,
        );
        let ctl = Controller::start(&window, session, vec![], None);
        let dock = || ctl.session.borrow().analysis().workbench().dock_height;
        let size = || ctl.session.borrow().preview().stage_box();
        let initial_size = size();
        let initial_dock = dock();
        let layout = window.global::<crate::ui::Analysis>();

        ctl.updates
            .transition
            .set(Some(Transition::Preparing { restart: true }));
        let motion = window.global::<crate::Motion>();
        let initial_freeze = motion.get_freeze();
        // A probe completing while frozen stores the OS state and defers applying
        // until `resume_after_update`; a subsequent probe request while frozen stays pending.
        ctl.complete_os_motion_probe(&window, Some(!initial_freeze));
        assert!(ctl.motion_probe_needs_apply.get());
        assert_eq!(motion.get_freeze(), initial_freeze);
        ctl.probe_os_reduce_motion();
        assert!(
            ctl.motion_probe_pending
                .load(std::sync::atomic::Ordering::Acquire)
        );
        layout.invoke_resize_dock(20);
        // A window with no source uses a fixed logical preview size.
        // Moving it to a denser screen changes the physical size.
        window
            .window()
            .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
        window.invoke_stage_geometry_changed();
        assert_eq!(dock(), initial_dock);
        assert_eq!(size(), initial_size);

        ctl.motion_probe_pending
            .store(false, std::sync::atomic::Ordering::Release);
        ctl.resume_after_update(String::new());
        assert!(!ctl.motion_probe_needs_apply.get());
        assert_eq!(motion.get_freeze(), !initial_freeze);
        ctl.complete_os_motion_probe(&window, Some(initial_freeze));
        assert_eq!(motion.get_freeze(), initial_freeze);
        let crate::preview::Input::Resized { stage, .. } = super::super::geometry(&window) else {
            unreachable!("Expected preview geometry.")
        };
        assert_ne!(stage, initial_size);
        assert_eq!(size(), stage);
        assert_eq!(dock(), initial_dock);
        layout.invoke_resize_dock(20);
        assert_eq!(dock(), initial_dock + 20);

        // A launched helper requires process exit. This headless platform
        // has no event-loop proxy, so the controller closes the window.
        ctl.updates.transition.set(Some(Transition::Applying));
        ctl.update_status(Status {
            automatic: false,
            stage: Stage::ApplyLaunched,
            preference_reply: None,
        });
        assert!(ctl.session.borrow().is_shut_down());
        assert!(!window.window().is_visible());
    }

    #[test]
    fn only_the_last_preference_reply_completes_the_pending_change() {
        let updates = Updates::default();
        let latest = PreferenceRequest(2);
        updates.preference.set(Some(latest));
        updates.quit_after_preference.set(true);
        let mut status = Status {
            automatic: false,
            stage: Stage::Idle,
            preference_reply: None,
        };
        // The value already matches the last toggle. Neither a normal status
        // nor the first identical toggle acknowledges the last request.
        assert!(!updates.acknowledge_preference(&status));
        status.preference_reply = Some((PreferenceRequest(0), true));
        assert!(!updates.acknowledge_preference(&status));
        assert_eq!(updates.preference.get(), Some(latest));
        assert!(updates.quit_after_preference.get());
        status.preference_reply = Some((latest, true));
        assert!(updates.acknowledge_preference(&status));
        assert_eq!(updates.preference.get(), None);

        updates.preference.set(Some(PreferenceRequest(3)));
        status.stage = Stage::Failed(Failure::Storage);
        status.preference_reply = Some((latest, false));
        assert!(!updates.acknowledge_preference(&status));
        assert_eq!(updates.preference.get(), Some(PreferenceRequest(3)));
        status.preference_reply = Some((PreferenceRequest(3), false));
        assert!(!updates.acknowledge_preference(&status));
        assert_eq!(updates.preference.get(), None);
    }

    #[test]
    fn update_controls_disable_only_after_a_terminal_storage_failure() {
        assert!(!service_available(&Stage::Failed(
            Failure::SettingsUnavailable
        )));
        assert!(service_available(&Stage::Failed(Failure::Storage)));
    }
}
