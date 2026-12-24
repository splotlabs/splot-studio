// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Keeps Studio open when its graphics device is lost, for example after a
//! driver reset or when an external device is unplugged.
//!
//! Slint asks for a new device only when it creates the native window again,
//! and it frees a hidden window only when the event loop ends. The session and
//! its workers do not depend on the window, so they continue meanwhile. When
//! wgpu cannot free the lost device, Studio saves the session and starts again.

use std::ffi::OsString;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, PlatformError, wgpu_30::wgpu};

use crate::APP_NAME;
use studio_ui::AppWindow;

/// New devices in one [`PERIOD`] before Studio changes to the processor.
const MAX_LOSSES: usize = 3;
const PERIOD: Duration = Duration::from_secs(60);
/// A driver needs a moment to come back after a reset.
const PAUSE: Duration = Duration::from_millis(500);

#[derive(Debug, Default)]
struct Current {
    device: u64,
    working: bool,
    failure: Option<String>,
    quitting: bool,
}

/// The state of the window's current device. wgpu reports from any thread.
#[derive(Debug, Clone, Default)]
pub(crate) struct Watch(Arc<Mutex<Current>>);

impl Watch {
    fn with<T>(&self, read: impl FnOnce(&mut Current) -> T) -> T {
        read(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Follows the new device of the window. wgpu's default for an error that
    /// no code handles is a panic, which would end Studio.
    pub(crate) fn follow(&self, device: &wgpu::Device) {
        let id = self.start();
        let lost = self.clone();
        device.set_device_lost_callback(move |reason, message| {
            lost.report(id, format!("{reason:?}. {message}"));
        });
        let failed = self.clone();
        device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
            failed.report(id, error.to_string());
        }));
    }

    fn start(&self) -> u64 {
        self.with(|now| {
            now.device += 1;
            now.working = true;
            now.failure = None;
            now.device
        })
    }

    /// Slint frees `device`, so its end is not a loss. A lost device can still
    /// hold the last frame, and then wgpu panics when Slint frees the surface.
    pub(crate) fn release(&self, device: &wgpu::Device) {
        if !self.stop() {
            let _ = device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(PAUSE),
            });
        }
    }

    /// Whether the device worked until now.
    fn stop(&self) -> bool {
        self.with(|now| std::mem::take(&mut now.working))
    }

    /// Ends the window for the user or for an update. A loss at the same time
    /// does not open it again.
    pub(crate) fn quit(&self) -> Result<(), slint::EventLoopError> {
        self.with(|now| now.quitting = true);
        slint::quit_event_loop()
    }

    fn quitting(&self) -> bool {
        self.with(|now| now.quitting)
    }

    fn report(&self, device: u64, message: String) {
        if self.fail(device, message) {
            // The loop has already ended when this fails.
            let _ = slint::quit_event_loop();
        }
    }

    /// Whether this is the first failure of the current device.
    fn fail(&self, device: u64, message: String) -> bool {
        self.with(|now| {
            let first = now.working && now.device == device;
            if first {
                now.working = false;
                now.failure = Some(message);
            }
            first
        })
    }

    /// Why the event loop ended, when the device is the reason. The loop can
    /// fail before wgpu reports the loss, so each error after the first device
    /// counts as one.
    fn loss(&self, result: &Result<(), PlatformError>) -> Option<String> {
        self.with(|now| {
            now.failure.take().or_else(|| match result {
                Err(error) if now.device > 0 => Some(error.to_string()),
                _ => None,
            })
        })
    }
}

/// How the window ended.
pub(crate) enum End {
    /// The user closed it, or it failed for a reason other than the device.
    Closed(Result<(), PlatformError>),
    /// This process cannot draw again.
    Lost {
        /// Why the device stopped.
        reason: String,
        /// Whether a new process can try the device again.
        retry: bool,
    },
}

/// Runs the window until it closes, on a new device after each loss.
/// `restarted` is whether this process already replaces one that lost it.
pub(crate) fn run(window: &AppWindow, watch: &Watch, restarted: bool) -> End {
    let mut losses: Vec<Instant> = Vec::new();
    loop {
        let result = window.show().and_then(|()| slint::run_event_loop());
        let Some(reason) = watch.loss(&result) else {
            return End::Closed(result.and_then(|()| window.hide()));
        };
        eprintln!("{APP_NAME}: the graphics device stopped. {reason}");
        // wgpu panics when it frees a surface whose frame was not shown
        // because the device was lost in the middle of that frame.
        let freed = matches!(catch_unwind(AssertUnwindSafe(|| free(window))), Ok(Ok(())));
        if !freed {
            // The window keeps the old device, so nothing may free it again.
            std::mem::forget(window.clone_strong());
        }
        if watch.quitting() {
            return End::Closed(Ok(()));
        }
        let again = allow(&mut losses, Instant::now());
        if !freed || !again {
            return End::Lost {
                reason,
                retry: again && !restarted,
            };
        }
        std::thread::sleep(PAUSE);
    }
}

/// Records a loss at `now`. Whether another device can be tried.
fn allow(losses: &mut Vec<Instant>, now: Instant) -> bool {
    losses.retain(|loss| now.duration_since(*loss) < PERIOD);
    losses.push(now);
    losses.len() <= MAX_LOSSES
}

/// Frees the native window and its device. The next run creates both again,
/// with the size and the state that the window has now.
fn free(window: &AppWindow) -> Result<(), PlatformError> {
    let view = window.window();
    let (size, maximized, fullscreen) = (view.size(), view.is_maximized(), view.is_fullscreen());
    window.hide()?;
    slint::invoke_from_event_loop(|| {
        let _ = slint::quit_event_loop();
    })
    .map_err(|error| PlatformError::from(error.to_string()))?;
    slint::run_event_loop()?;
    // The new native window starts as a normal one, and Slint passes on only
    // a state that changes.
    view.set_maximized(false);
    view.set_fullscreen(false);
    if maximized || fullscreen {
        view.set_maximized(maximized);
        view.set_fullscreen(fullscreen);
    } else {
        view.set_size(size);
    }
    Ok(())
}

const RETRY: &str = "--graphics-retry";
const PROCESSOR: &str = "--graphics-processor";

/// What a process that replaces one with a lost device was told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restarted {
    /// The text for the notices.
    pub notice: String,
    /// Whether to draw with the processor.
    pub processor: bool,
}

/// Reads the arguments of [`restart`].
#[must_use]
pub fn restarted(args: &[OsString]) -> Option<Restarted> {
    let [flag, notice] = args else { return None };
    let processor = flag == PROCESSOR;
    (processor || flag == RETRY).then(|| Restarted {
        notice: notice.to_string_lossy().into_owned(),
        processor,
    })
}

/// Starts Studio again. The caller has released the data folder, after a save
/// with the result `save`. `pending` has the notices that nobody saw yet.
///
/// # Errors
/// Returns the reason of the loss when the new process does not start.
pub(crate) fn restart(
    reason: &str,
    retry: bool,
    save: Result<(), String>,
    pending: &[String],
) -> Result<(), PlatformError> {
    let mut notice = notice(reason, retry, save);
    for other in pending {
        notice.push(' ');
        notice.push_str(other);
    }
    let started = crate::update_install::relaunch().and_then(|mut studio| {
        studio
            .arg(if retry { RETRY } else { PROCESSOR })
            .arg(&notice)
            .spawn()
    });
    started.map(drop).map_err(|error| {
        let problem = format!("{notice} The restart failed. {error}");
        // This window needs a device too, so the error is also returned.
        let _ = crate::show_notice("Splot Studio stopped", &problem);
        problem.into()
    })
}

fn notice(reason: &str, retry: bool, save: Result<(), String>) -> String {
    let next = if retry {
        "Studio started again with a new one."
    } else {
        "Studio now draws with the processor, so video can play more slowly. \
         Quit and open Studio again to use the graphics device."
    };
    let saved = match save {
        Ok(()) => String::new(),
        Err(error) => format!(" Studio could not save the last session. {error}"),
    };
    // wgpu can add lines of detail. A notice is one paragraph.
    let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("The graphics device stopped. {next}{saved} Reason: {reason}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_failure_of_the_current_device_is_a_loss() {
        let watch = Watch::default();
        let first = watch.start();
        assert!(watch.fail(first, "reset".into()));
        assert!(!watch.fail(first, "a later error of the same device".into()));
        assert_eq!(watch.loss(&Ok(())).as_deref(), Some("reset"));
        assert_eq!(watch.loss(&Ok(())), None);

        let second = watch.start();
        assert!(!watch.fail(first, "a late report of the old device".into()));
        assert!(watch.stop());
        assert!(!watch.fail(second, "Slint freed the device".into()));
        assert_eq!(watch.loss(&Ok(())), None);
    }

    #[test]
    fn a_quit_wins_over_a_loss() {
        let watch = Watch::default();
        let device = watch.start();
        // No event loop runs in this test.
        let _ = watch.quit();
        assert!(watch.fail(device, "reset".into()));
        assert!(watch.quitting());
    }

    #[test]
    fn a_window_error_is_a_loss_only_after_the_first_device() {
        let watch = Watch::default();
        let failed = Err(PlatformError::from("no adapter"));
        assert_eq!(watch.loss(&failed), None);
        watch.start();
        assert!(watch.loss(&failed).is_some());
    }

    #[test]
    fn repeated_losses_end_the_attempts_and_old_ones_do_not_count() {
        let start = Instant::now();
        let mut losses = Vec::new();
        for second in 0..3 {
            assert!(allow(&mut losses, start + Duration::from_secs(second)));
        }
        assert!(!allow(&mut losses, start + Duration::from_secs(3)));
        assert!(allow(&mut losses, start + PERIOD + Duration::from_secs(10)));
    }

    #[test]
    fn a_restart_tells_the_new_process_what_happened() {
        let args = |flag: &str, text: &str| [OsString::from(flag), OsString::from(text)];
        let text = notice(
            "Lost.\n  by the driver",
            false,
            Err("The disk is full.".into()),
        );
        assert!(text.contains("draws with the processor"), "{text}");
        assert!(text.contains("The disk is full."), "{text}");
        assert!(text.ends_with("Reason: Lost. by the driver"), "{text}");
        assert_eq!(
            restarted(&args(PROCESSOR, &text)),
            Some(Restarted {
                notice: text,
                processor: true
            })
        );
        assert!(restarted(&args(RETRY, "x")).is_some_and(|r| !r.processor));
        // Files that the user opens.
        assert_eq!(restarted(&args("a.ivf", "b.ivf")), None);
        assert_eq!(restarted(&[]), None);
    }
}
