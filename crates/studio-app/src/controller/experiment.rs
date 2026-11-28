// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Wires the experiment panel.

use std::rc::Rc;
use std::time::Instant;

use super::{Controller, with};
use crate::ui::AppWindow;

impl Controller {
    pub(super) fn wire_experiment(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        crate::bind_experiment(window, move |input| {
            with(&weak, |ctl| {
                ctl.check_visible();
                let outcome = ctl
                    .session
                    .borrow_mut()
                    .experiment_input(input, Instant::now());
                ctl.handle(outcome);
            });
        });
    }
}
