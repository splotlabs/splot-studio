// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Wires the decision trace controls.

use std::rc::Rc;
use std::time::Instant;

use super::{Controller, with};
use crate::render::{render, render_trace};
use crate::session::Session;
use crate::ui::AppWindow;

/// Draws the Encode workspace with the decision trace of its selected file.
pub(super) fn render_phase(window: &AppWindow, session: &Session, now: Instant) {
    render(window, session.state(), now);
    render_trace(window, session.state(), session.trace());
}

impl Controller {
    pub(super) fn wire_trace(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        crate::bind_trace(window, move |input| {
            with(&weak, |ctl| {
                ctl.check_visible();
                let outcome = ctl.session.borrow_mut().trace_input(input, Instant::now());
                ctl.handle(outcome);
            });
        });
    }
}
