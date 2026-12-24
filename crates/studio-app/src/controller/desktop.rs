// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Size the workbench independently of its active workspace.

use slint::winit_030::{
    WinitWindowAccessor,
    winit::{event::WindowEvent, monitor::MonitorHandle},
};
use slint::{ComponentHandle, LogicalSize, PhysicalSize};

use studio_ui::AppWindow;

// Winit reports the whole display. Reserve space for a panel on either
// axis and for the title bar even before the window manager adds its frame.
fn restored_bounds(screen: LogicalSize, frame: LogicalSize) -> LogicalSize {
    LogicalSize::new(
        (screen.width - frame.width.max(64.0)).floor().max(1.0),
        (screen.height - frame.height.max(32.0) - 64.0)
            .floor()
            .max(1.0),
    )
}

fn fit(size: LogicalSize, bounds: LogicalSize) -> LogicalSize {
    LogicalSize::new(size.width.min(bounds.width), size.height.min(bounds.height))
}

#[derive(Default)]
pub(super) struct Desktop {
    started: bool,
    screen: Option<(MonitorHandle, PhysicalSize, f32)>,
    refresh_pending: bool,
    measured: Option<LogicalSize>,
}

impl Desktop {
    // Keep the measured work area on restore. An unusually large panel can
    // leave less room than the frame and panel estimate on either axis.
    fn available(
        &mut self,
        bounds: LogicalSize,
        changed: bool,
        maximized: Option<LogicalSize>,
    ) -> LogicalSize {
        if changed || maximized.is_some() {
            self.measured = maximized;
        }
        self.measured.map_or(bounds, |area| fit(bounds, area))
    }

    fn refresh_due(&mut self, event: &WindowEvent, redraw: impl FnOnce()) -> bool {
        match event {
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                // X11 updates the monitor after Moved returns. Slint also
                // applies a new scale after this event filter returns.
                self.refresh_pending = true;
                redraw();
                false
            }
            WindowEvent::RedrawRequested => {
                std::mem::take(&mut self.refresh_pending) || !self.started
            }
            WindowEvent::Resized(_) | WindowEvent::Focused(true) => true,
            _ => false,
        }
    }

    pub(super) fn update(&mut self, window: &AppWindow, event: &WindowEvent) {
        if !self.refresh_due(event, || window.window().request_redraw()) {
            return;
        }

        let _ = window.window().with_winit_window(|native| {
            let inner = native.inner_size();
            if inner.width == 0 || inner.height == 0 || native.is_minimized() == Some(true) {
                return;
            }
            let scale = window.window().scale_factor();
            let logical = |size: slint::winit_030::winit::dpi::PhysicalSize<u32>| {
                PhysicalSize::new(size.width, size.height).to_logical(scale)
            };
            let current = logical(inner);
            let launch = !self.started;
            self.started = true;

            let maximized = native.is_maximized();
            let Some(monitor) = native.current_monitor() else {
                // Retain the last bounds during a move. A compositor that never
                // reports a monitor can still supply a maximized content area.
                if maximized {
                    window.set_available_width(current.width);
                    window.set_available_height(current.height);
                } else if launch {
                    window.window().set_maximized(true);
                }
                return;
            };
            let pixels = monitor.size();
            let display = (
                monitor,
                PhysicalSize::new(pixels.width, pixels.height),
                scale,
            );
            let changed = self.screen.as_ref() != Some(&display);
            self.screen = Some(display);
            let outer = logical(native.outer_size());
            let frame =
                LogicalSize::new(outer.width - current.width, outer.height - current.height);
            let bounds = restored_bounds(logical(pixels), frame);
            let available = self.available(bounds, changed, maximized.then_some(current));
            window.set_available_width(available.width);
            window.set_available_height(available.height);
            if maximized || native.fullscreen().is_some() || !(launch || changed) {
                return;
            }
            let preferred = LogicalSize::new(window.get_launch_width(), window.get_launch_height());
            let size = fit(if launch { preferred } else { current }, available);
            if size != current {
                window.window().set_size(size);
            }
            if launch && size != preferred {
                window.window().set_maximized(true);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_without_resize_refreshes_on_the_next_redraw() {
        let mut desktop = Desktop {
            started: true,
            ..Desktop::default()
        };
        let mut requested = false;
        let moved = WindowEvent::Moved((1200, 0).into());
        assert!(!desktop.refresh_due(&moved, || requested = true));
        assert!(requested);
        assert!(desktop.refresh_due(&WindowEvent::RedrawRequested, || {}));
        assert!(!desktop.refresh_due(&WindowEvent::RedrawRequested, || {}));
    }

    #[test]
    fn keep_the_measured_work_area_on_restore_until_the_display_changes() {
        let mut desktop = Desktop::default();
        let bounds = restored_bounds(
            LogicalSize::new(1280.0, 720.0),
            LogicalSize::new(16.0, 40.0),
        );
        let small = LogicalSize::new(1180.0, 580.0);
        assert_eq!(desktop.available(bounds, true, Some(small)), small);
        assert_eq!(desktop.available(bounds, false, None), small);
        let larger = LogicalSize::new(1200.0, 640.0);
        assert_eq!(
            desktop.available(bounds, false, Some(larger)),
            LogicalSize::new(1200.0, 616.0)
        );
        assert_eq!(desktop.available(bounds, true, None), bounds);
    }

    #[test]
    fn reserve_native_chrome_and_fit_each_axis_independently() {
        let hd = LogicalSize::new(1280.0, 720.0);
        let full = LogicalSize::new(1920.0, 1080.0);
        let frame = LogicalSize::new(16.0, 40.0);
        assert_eq!(
            restored_bounds(hd, LogicalSize::default()),
            LogicalSize::new(1216.0, 624.0)
        );
        assert_eq!(
            restored_bounds(full, frame),
            LogicalSize::new(1856.0, 976.0)
        );
        let wide = restored_bounds(LogicalSize::new(2560.0, 1080.0), frame);
        assert_eq!(fit(full, wide), LogicalSize::new(1920.0, 976.0));
        let large = restored_bounds(LogicalSize::new(2560.0, 1440.0), frame);
        assert_eq!(fit(full, large), full);
        assert_eq!(fit(hd, large), hd);
    }
}
