// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Native trace dialogs. All file reads and comparisons run off the UI thread.

use std::rc::Rc;

use slint::ComponentHandle;

use super::{Controller, current, with};
use crate::analysis::EntropyReply;
use crate::ui::AppWindow;

impl Controller {
    pub(super) fn entropy_dialog(self: &Rc<Self>, window: &AppWindow, id: u64, save: bool) {
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(&window.window().window_handle())
            .add_filter("Entropy trace", &["json"]);
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let picked = if save {
                dialog
                    .set_title("Save Entropy Trace")
                    .set_file_name("entropy.json")
                    .save_file()
                    .await
            } else {
                dialog.set_title("Compare Entropy Trace").pick_file().await
            };
            with(&weak, |ctl| {
                let Some(file) = picked else {
                    ctl.finish_entropy(EntropyReply::failed(
                        id,
                        "Studio cancelled the file selection.",
                    ));
                    return;
                };
                let task = ctl.session.borrow().analysis().entropy_file(id);
                let Some(task) = task else {
                    ctl.finish_entropy(EntropyReply::failed(id, "Read the symbols again."));
                    return;
                };
                let staging = ctl.session.borrow().staging();
                let path = file.path().to_path_buf();
                let started = crate::file_task::thread()
                    .name("studio-entropy-trace".into())
                    .spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            task.run(&path, staging.as_ref())
                        }))
                        .unwrap_or_else(|_| {
                            EntropyReply::failed(id, "The trace task stopped unexpectedly.")
                        });
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ctl) = current() {
                                ctl.finish_entropy(result);
                            }
                        });
                    });
                if started.is_err() {
                    ctl.finish_entropy(EntropyReply::failed(id, "Cannot start the trace task."));
                }
            });
        });
        if spawned.is_err() {
            self.finish_entropy(EntropyReply::failed(id, "Cannot open the trace dialog."));
        }
    }

    fn finish_entropy(self: &Rc<Self>, reply: EntropyReply) {
        let outcome = self.session.borrow_mut().entropy_file_finished(reply);
        self.handle(outcome);
    }
}
