// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! OS accessibility reduce-motion detection and user preference model.

use serde::{Deserialize, Serialize};

/// User preference for reducing UI motion and animations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReduceMotionPref {
    /// Follow the host operating system's reduce-motion setting.
    #[default]
    System,
    /// Always freeze UI motion regardless of OS settings.
    On,
    /// Always allow UI motion regardless of OS settings.
    Off,
}

impl ReduceMotionPref {
    /// Returns the Slint menu/radio index for this preference (`0 = System`, `1 = On`, `2 = Off`).
    #[must_use]
    pub const fn as_index(self) -> i32 {
        match self {
            Self::System => 0,
            Self::On => 1,
            Self::Off => 2,
        }
    }

    /// Converts a Slint menu/radio index to a preference, defaulting out-of-range values to [`Self::System`].
    #[must_use]
    pub const fn from_index(index: i32) -> Self {
        match index {
            1 => Self::On,
            2 => Self::Off,
            _ => Self::System,
        }
    }

    /// Computes whether UI motion should be frozen given the OS reduce-motion flag.
    #[must_use]
    pub const fn effective_freeze(self, os_reduce_motion: bool) -> bool {
        match self {
            Self::System => os_reduce_motion,
            Self::On => true,
            Self::Off => false,
        }
    }
}

/// Queries the host operating system's reduce-motion setting.
///
/// Returns `Some(bool)` when the OS setting was genuinely read, or `None` when
/// the query failed, timed out, or could not run (so callers can preserve a
/// previously cached reading instead of spuriously resetting it).
#[must_use]
pub fn query_os_reduce_motion() -> Option<bool> {
    platform::query_os_reduce_motion()
}

/// Detects whether the host operating system requests reduced motion.
///
/// Always fails safe to `false` when the OS setting cannot be queried.
#[must_use]
pub fn detect_os_reduce_motion() -> bool {
    query_os_reduce_motion().unwrap_or(false)
}

/// Interprets the Win32 `SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, ...)` result.
///
/// Returns `None` when the API call failed (`api_ok == 0`), `Some(true)` when
/// client area animations are explicitly disabled (`animations_enabled == 0`),
/// and `Some(false)` otherwise.
#[cfg(any(test, target_os = "windows"))]
#[must_use]
pub(crate) const fn parse_client_area_animation_result_opt(
    api_ok: i32,
    animations_enabled: i32,
) -> Option<bool> {
    if api_ok != 0 {
        Some(animations_enabled == 0)
    } else {
        None
    }
}

/// Fail-safe boolean wrapper around [`parse_client_area_animation_result_opt`].
#[cfg(test)]
#[must_use]
pub(crate) const fn parse_client_area_animation_result(
    api_ok: i32,
    animations_enabled: i32,
) -> bool {
    match parse_client_area_animation_result_opt(api_ok, animations_enabled) {
        Some(reduced) => reduced,
        None => false,
    }
}

/// Interprets the XDG Desktop Portal `org.freedesktop.appearance` `reduced-motion` value.
///
/// Per the portal specification, `1` means reduced motion is requested, `0` means no
/// preference, and any unrecognized value fails safe to `false`.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
#[must_use]
pub(crate) const fn parse_portal_reduced_motion(value: u32) -> bool {
    value == 1
}

/// Runs `query` on a helper thread bounded by `timeout`, guarded by `in_flight`
/// so a permanently wedged session bus cannot spawn unbounded threads.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
fn run_bounded_probe(
    in_flight: &'static std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
    query: impl FnOnce() -> Option<bool> + Send + 'static,
) -> Option<bool> {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::thread;

    struct ResetGuard(&'static std::sync::atomic::AtomicBool);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }

    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return None;
    }

    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = thread::Builder::new()
        .name("os-motion-dbus".to_owned())
        .spawn(move || {
            let guard = ResetGuard(in_flight);
            let result = query();
            drop(guard);
            let _ = tx.send(result);
        });

    if spawned.is_err() {
        in_flight.store(false, Ordering::Release);
        return None;
    }

    rx.recv_timeout(timeout).ok().flatten()
}

#[cfg(target_os = "macos")]
mod platform {
    #[allow(clippy::unnecessary_wraps)]
    pub(super) fn query_os_reduce_motion() -> Option<bool> {
        Some(objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion())
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[deny(
    clippy::undocumented_unsafe_blocks,
    clippy::multiple_unsafe_ops_per_block
)]
mod platform {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
    };

    pub(super) fn query_os_reduce_motion() -> Option<bool> {
        let mut animations_enabled: i32 = 1;
        // SAFETY: `animations_enabled` is a valid, stack-allocated, properly aligned
        // `BOOL` (`i32`) writable for the duration of this synchronous Win32 query;
        // `fWinIni` is 0 because we are only reading (`SPI_GETCLIENTAREAANIMATION`).
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                (&raw mut animations_enabled).cast::<core::ffi::c_void>(),
                0,
            )
        };
        super::parse_client_area_animation_result_opt(ok, animations_enabled)
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use zbus::blocking::connection::Builder;
    use zbus::zvariant::OwnedValue;

    const PORTAL_TIMEOUT: Duration = Duration::from_secs(2);
    static HUNG_PROBE: AtomicBool = AtomicBool::new(false);

    pub(super) fn query_os_reduce_motion() -> Option<bool> {
        super::run_bounded_probe(&HUNG_PROBE, PORTAL_TIMEOUT, query_portal_reduce_motion)
    }

    fn query_portal_reduce_motion() -> Option<bool> {
        let builder = Builder::session().ok()?;
        let connection = builder.method_timeout(PORTAL_TIMEOUT).build().ok()?;
        let reply = connection
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.Settings"),
                "ReadOne",
                &("org.freedesktop.appearance", "reduced-motion"),
            )
            .ok()?;
        let value = reply.body().deserialize::<OwnedValue>().ok()?;
        let raw = u32::try_from(value).ok()?;
        Some(super::parse_portal_reduced_motion(raw))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", unix)))]
mod platform {
    #[allow(clippy::unnecessary_wraps)]
    pub(super) const fn query_os_reduce_motion() -> Option<bool> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pref_index_round_trips_and_clamps_out_of_range_to_system() {
        assert_eq!(ReduceMotionPref::default(), ReduceMotionPref::System);
        for (pref, idx) in [
            (ReduceMotionPref::System, 0),
            (ReduceMotionPref::On, 1),
            (ReduceMotionPref::Off, 2),
        ] {
            assert_eq!(pref.as_index(), idx);
            assert_eq!(ReduceMotionPref::from_index(idx), pref);
        }
        for invalid in [i32::MIN, -1, 3, 99, i32::MAX] {
            assert_eq!(
                ReduceMotionPref::from_index(invalid),
                ReduceMotionPref::System
            );
        }
    }

    #[test]
    fn effective_freeze_respects_mode_and_os_flag() {
        assert!(!ReduceMotionPref::System.effective_freeze(false));
        assert!(ReduceMotionPref::System.effective_freeze(true));
        assert!(ReduceMotionPref::On.effective_freeze(false));
        assert!(ReduceMotionPref::On.effective_freeze(true));
        assert!(!ReduceMotionPref::Off.effective_freeze(false));
        assert!(!ReduceMotionPref::Off.effective_freeze(true));
    }

    #[test]
    fn pref_serde_uses_snake_case() -> serde_json::Result<()> {
        assert_eq!(
            serde_json::to_string(&ReduceMotionPref::System)?,
            r#""system""#
        );
        assert_eq!(serde_json::to_string(&ReduceMotionPref::On)?, r#""on""#);
        assert_eq!(serde_json::to_string(&ReduceMotionPref::Off)?, r#""off""#);
        assert_eq!(
            serde_json::from_str::<ReduceMotionPref>(r#""system""#)?,
            ReduceMotionPref::System
        );
        assert_eq!(
            serde_json::from_str::<ReduceMotionPref>(r#""on""#)?,
            ReduceMotionPref::On
        );
        assert_eq!(
            serde_json::from_str::<ReduceMotionPref>(r#""off""#)?,
            ReduceMotionPref::Off
        );
        Ok(())
    }

    #[test]
    fn windows_client_area_animation_parser_handles_boundaries() {
        // API failure (0) must return None and fail-safe to false.
        assert_eq!(parse_client_area_animation_result_opt(0, 0), None);
        assert_eq!(parse_client_area_animation_result_opt(0, 1), None);
        assert_eq!(parse_client_area_animation_result_opt(0, -1), None);
        assert!(!parse_client_area_animation_result(0, 0));
        assert!(!parse_client_area_animation_result(0, 1));
        assert!(!parse_client_area_animation_result(0, -1));
        // API success (non-zero) with animations disabled (0) => Some(true).
        assert_eq!(parse_client_area_animation_result_opt(1, 0), Some(true));
        assert_eq!(parse_client_area_animation_result_opt(-1, 0), Some(true));
        assert!(parse_client_area_animation_result(1, 0));
        assert!(parse_client_area_animation_result(-1, 0));
        // API success with animations enabled (non-zero) => Some(false).
        assert_eq!(parse_client_area_animation_result_opt(1, 1), Some(false));
        assert_eq!(parse_client_area_animation_result_opt(1, 2), Some(false));
        assert!(!parse_client_area_animation_result(1, 1));
        assert!(!parse_client_area_animation_result(1, 2));
    }

    #[test]
    fn linux_portal_reduced_motion_parser_handles_boundaries() {
        assert!(!parse_portal_reduced_motion(0));
        assert!(parse_portal_reduced_motion(1));
        assert!(!parse_portal_reduced_motion(2));
        assert!(!parse_portal_reduced_motion(u32::MAX));
    }

    #[test]
    fn bounded_probe_times_out_deduplicates_and_recovers_when_unblocked() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::mpsc;
        use std::time::Duration;

        static IN_FLIGHT: AtomicBool = AtomicBool::new(false);
        let runs = Arc::new(AtomicUsize::new(0));
        let (started_tx, started_rx) = mpsc::sync_channel::<()>(1);
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);

        // Wedged probe times out cleanly (`None`) and keeps `IN_FLIGHT` latched.
        let runs_clone = Arc::clone(&runs);
        assert_eq!(
            run_bounded_probe(&IN_FLIGHT, Duration::from_millis(20), move || {
                runs_clone.fetch_add(1, Ordering::SeqCst);
                let _ = started_tx.send(());
                let _ = release_rx.recv();
                let _ = done_tx.send(());
                Some(true)
            }),
            None
        );
        assert!(started_rx.recv_timeout(Duration::from_secs(2)).is_ok());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(IN_FLIGHT.load(Ordering::Acquire));

        // While still wedged, a subsequent probe returns `None` immediately without spawning.
        let runs_clone = Arc::clone(&runs);
        assert_eq!(
            run_bounded_probe(&IN_FLIGHT, Duration::from_millis(20), move || {
                runs_clone.fetch_add(1, Ordering::SeqCst);
                Some(true)
            }),
            None
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // Once the wedged call finishes, `IN_FLIGHT` clears and new probes return exact readings.
        let _ = release_tx.send(());
        let _ = done_rx.recv_timeout(Duration::from_secs(2));
        for _ in 0..50 {
            if !IN_FLIGHT.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!IN_FLIGHT.load(Ordering::Acquire));
        assert_eq!(
            run_bounded_probe(&IN_FLIGHT, Duration::from_secs(2), || None),
            None
        );
        assert!(!IN_FLIGHT.load(Ordering::Acquire));
        assert_eq!(
            run_bounded_probe(&IN_FLIGHT, Duration::from_secs(2), || Some(false)),
            Some(false)
        );
        assert!(!IN_FLIGHT.load(Ordering::Acquire));
        assert_eq!(
            run_bounded_probe(&IN_FLIGHT, Duration::from_secs(2), || Some(true)),
            Some(true)
        );
        assert!(!IN_FLIGHT.load(Ordering::Acquire));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_detect_os_reduce_motion_runs_without_panicking() {
        let reading = query_os_reduce_motion();
        assert!(reading.is_some());
        assert_eq!(detect_os_reduce_motion(), reading.unwrap_or(false));
    }
}
