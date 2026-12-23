// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Native trace dialogs. All file reads and comparisons run off the UI thread.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};

use slint::ComponentHandle;

use super::{Controller, current, with};
use crate::analysis::EntropyReply;
use studio_ui::AppWindow;

/// Keep publication notices until delivery, even if Quit stops the event loop.
#[derive(Default)]
pub(super) struct TraceSaves(RefCell<BTreeMap<u64, Arc<OnceLock<String>>>>);

impl TraceSaves {
    fn start(&self, id: u64) -> Arc<OnceLock<String>> {
        let notice = Arc::default();
        self.0.borrow_mut().insert(id, Arc::clone(&notice));
        notice
    }

    fn delivered(&self, id: u64) {
        self.0.borrow_mut().remove(&id);
    }

    fn remaining(&self) -> Vec<String> {
        self.0
            .take()
            .into_values()
            .filter_map(|notice| notice.get().cloned())
            .collect()
    }
}

impl Controller {
    pub(crate) fn trace_notices(&self) -> Vec<String> {
        self.trace_saves.remaining()
    }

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
                let notice = save.then(|| ctl.trace_saves.start(id));
                let started = crate::file_task::thread()
                    .name("studio-entropy-trace".into())
                    .spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            task.run(&path, staging.as_ref())
                        }))
                        .unwrap_or_else(|_| {
                            EntropyReply::failed(id, "The trace task stopped unexpectedly.")
                        });
                        if let (Some(notice), Some(message)) = (notice, result.publication()) {
                            let _ = notice.set(message.to_owned());
                        }
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ctl) = current() {
                                ctl.trace_saves.delivered(id);
                                ctl.finish_entropy(result);
                            }
                        });
                    });
                match started {
                    Ok(writer) if save => ctl.report_writers.track(writer),
                    Ok(_) => {}
                    Err(_) => {
                        ctl.trace_saves.delivered(id);
                        ctl.finish_entropy(EntropyReply::failed(
                            id,
                            "Cannot start the trace task.",
                        ));
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controller::timeline::ReportWriters;

    #[test]
    fn quit_drains_writers_and_keeps_only_undelivered_publications() {
        let writers = ReportWriters::new(None);
        let saves = TraceSaves::default();
        let delivered = saves.start(1);
        assert!(delivered.set("Saved".into()).is_ok());
        saves.delivered(1);
        let _checking = saves.start(2);
        let notice = saves.start(3);
        writers.track(std::thread::spawn(move || {
            assert!(notice.set("Destination exists".into()).is_ok());
        }));
        writers.finish();
        assert_eq!(saves.remaining(), ["Destination exists"]);
        assert_eq!(saves.remaining(), Vec::<String>::new());
    }
}
