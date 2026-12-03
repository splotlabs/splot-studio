// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Wires the Compare workspace and its file dialog.

use std::rc::Rc;
use std::time::Instant;

use slint::{ComponentHandle, TimerMode};

use super::{Controller, RESIZE_SETTLE, with};
use crate::compare::pictures::Input;
use crate::session::{Outcome, Session};
use crate::ui::AppWindow;

impl Controller {
    fn compare(self: &Rc<Self>, act: impl FnOnce(&mut Session) -> Outcome) {
        self.check_visible();
        let outcome = act(&mut self.session.borrow_mut());
        self.handle(outcome);
    }

    /// Draws the parts of the Compare workspace that changed: the text of
    /// the `pair`, the `pictures`, or both.
    pub(super) fn draw_compare(window: &AppWindow, session: &Session, pair: bool, pictures: bool) {
        if pair {
            crate::render_compare(window, session.compare());
            crate::render_metrics(window, session.compare(), session.metrics());
        }
        if pictures {
            crate::render_compare_pictures(window, session.compare_pictures());
        }
        // The actions also follow the queue, so they are drawn each time.
        crate::render_compare_actions(window, session);
    }

    pub(super) fn wire_compare(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        crate::bind_compare(window, move |input| {
            with(&weak, |ctl| {
                ctl.compare(|session| session.compare_input(input, Instant::now()));
            });
        });
        let weak = Rc::downgrade(self);
        crate::bind_compare_pictures(window, move |input| {
            with(&weak, |ctl| {
                // The first size goes at once. A later size must hold
                // first, so a window drag does not restart the decode.
                if matches!(input, Input::Resized { .. })
                    && ctl.session.borrow().compare_pictures().sized()
                {
                    let weak = Rc::downgrade(ctl);
                    ctl.compare_resize_settle.start(
                        TimerMode::SingleShot,
                        RESIZE_SETTLE,
                        move || {
                            with(&weak, |ctl| {
                                ctl.compare(|session| session.compare_pictures_input(input));
                            });
                        },
                    );
                    return;
                }
                ctl.compare(|session| session.compare_pictures_input(input));
            });
        });
    }

    /// Asks for one file of the comparison.
    pub(super) fn show_compare_dialog(self: &Rc<Self>, window: &AppWindow, reference: bool) {
        let dialog = rfd::AsyncFileDialog::new()
            .set_title(if reference {
                "Choose a Y4M or Raw Reference"
            } else {
                "Choose an AV2 Stream to Compare"
            })
            .set_parent(&window.window().window_handle());
        // A convenience, not a capability claim. See `show_open_dialog` for macOS.
        #[cfg(not(target_os = "macos"))]
        let dialog = if reference {
            dialog.add_filter("Reference samples", &["y4m", "yuv", "raw"])
        } else {
            dialog.add_filter("AV2 streams", &["ivf", "obu"])
        }
        .add_filter("All files", &["*"]);
        let generation = self.session.borrow().compare_dialog_generation();
        let picked = dialog.pick_file();
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let path = picked.await.map(|file| file.path().to_path_buf());
            with(&weak, |ctl| {
                ctl.compare(|session| session.compare_picked_for(generation, path));
            });
        });
        if spawned.is_err() {
            self.compare(|session| session.compare_picked_for(generation, None));
        }
    }
}
