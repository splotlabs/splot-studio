// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Size the workbench independently of its active workspace.

use slint::winit_030::{WinitWindowAccessor, winit::event::WindowEvent};
use slint::{ComponentHandle, LogicalSize, PhysicalSize};

use crate::ui::AppWindow;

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
    screen: Option<LogicalSize>,
    scale_changed: bool,
}

impl Desktop {
    pub(super) fn update(&mut self, window: &AppWindow, event: &WindowEvent) {
        match event {
            WindowEvent::ScaleFactorChanged { .. } => {
                // Slint applies the new scale after this event filter returns.
                self.scale_changed = true;
                window.window().request_redraw();
                return;
            }
            WindowEvent::RedrawRequested if !self.started || self.scale_changed => {}
            WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::Focused(true) => {}
            _ => return,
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
            self.scale_changed = false;

            let maximized = native.is_maximized();
            let Some(screen) = native.current_monitor().map(|m| logical(m.size())) else {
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
            let changed = self.screen.replace(screen) != Some(screen);
            let outer = logical(native.outer_size());
            let frame =
                LogicalSize::new(outer.width - current.width, outer.height - current.height);
            let bounds = restored_bounds(screen, frame);
            // The desktop knows the actual panel and Dock sizes. Respect a
            // smaller client area even when our estimate would allow more.
            let available = if maximized {
                fit(bounds, current)
            } else {
                bounds
            };
            window.set_available_width(available.width);
            window.set_available_height(available.height);
            if maximized || native.fullscreen().is_some() || !(launch || changed) {
                return;
            }
            let preferred = LogicalSize::new(window.get_launch_width(), window.get_launch_height());
            let size = fit(if launch { preferred } else { current }, bounds);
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
