// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Wires the Encoder Decisions inspector, and the file dialog and file task
//! of its export. The Slint thread writes no file.

use std::rc::Rc;
use std::thread;
use std::time::Instant;

use slint::ComponentHandle;

use super::{Controller, current, with};
use crate::portable_preset::publish;
use crate::render::{render_decisions, render_investigation};
use crate::session::Session;
use crate::ui::{AppWindow, EncoderDecisions};

/// Draws the inspector, and the bookmarks whose trace it attaches.
pub(super) fn render(window: &AppWindow, session: &Session) {
    render_decisions(window, session);
    render_investigation(window, session);
}

impl Controller {
    pub(super) fn wire_decisions(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        crate::bind_decisions(window, move |input| {
            with(&weak, |ctl| {
                ctl.check_visible();
                let outcome = ctl
                    .session
                    .borrow_mut()
                    .decisions_input(input, Instant::now());
                ctl.handle(outcome);
            });
        });
        let weak = Rc::downgrade(self);
        window
            .global::<EncoderDecisions>()
            .on_export(move || with(&weak, Controller::export_decision));
    }

    /// Asks where to write the explanation, then writes it on another thread.
    fn export_decision(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        // The text is the selection when the user asked for it.
        let Some(text) = self
            .session
            .borrow()
            .decisions_explanation(env!("CARGO_PKG_VERSION"))
        else {
            return;
        };
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(&window.window().window_handle())
            .set_title("Export Decision Explanation")
            .add_filter("Text", &["txt"])
            .set_file_name("Decision explanation.txt");
        let spawned = slint::spawn_local(async move {
            let Some(file) = dialog.save_file().await else {
                return;
            };
            let path = file.path().to_path_buf();
            let worker = thread::Builder::new()
                .name("studio-decision-export".into())
                .spawn(move || {
                    let done = publish(&path, text.as_bytes()).map_err(|error| error.to_string());
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ctl) = current() {
                            ctl.decision_exported(done);
                        }
                    });
                });
            if let Err(error) = worker {
                if let Some(ctl) = current() {
                    ctl.decision_exported(Err(format!("Cannot start the file task. {error}")));
                }
            }
        });
        if spawned.is_err() {
            self.decision_exported(Err("Cannot open the file dialog.".into()));
        }
    }

    fn decision_exported(self: &Rc<Self>, done: Result<(), String>) {
        let outcome = self.session.borrow_mut().decisions_said(match done {
            Ok(()) => ("Studio saved the explanation.".into(), false),
            Err(error) => (error, true),
        });
        self.handle(outcome);
    }
}
