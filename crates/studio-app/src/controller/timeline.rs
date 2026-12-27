// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Saves Analyze reports selected by the user.

use std::cell::RefCell;
use std::io;
use std::rc::{Rc, Weak};
use std::thread::JoinHandle;

use slint::ComponentHandle;

use super::Controller;
use crate::journal::Staging;
use studio_ui::{AppWindow, CoefficientView, StatisticsUi, TimelineUi};

pub(super) struct ReportWriters {
    tasks: RefCell<Vec<JoinHandle<()>>>,
    /// Records the temporary file of each report in the journal.
    staging: Option<Staging>,
}

impl ReportWriters {
    pub(super) fn new(staging: Option<Staging>) -> Self {
        Self {
            tasks: RefCell::default(),
            staging,
        }
    }

    pub(super) fn track(&self, task: JoinHandle<()>) {
        let mut tasks = self.tasks.borrow_mut();
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }

    pub(super) fn finish(&self) {
        for task in self.tasks.take() {
            let _ = task.join();
        }
    }
}

pub(super) fn bind(ctl: &Rc<Controller>, window: &AppWindow) {
    let writers = &ctl.report_writers;
    let weak = window.as_weak();
    let controller = Rc::downgrade(ctl);
    window.global::<StatisticsUi>().on_save(move || {
        let (Some(window), Some(ctl)) = (weak.upgrade(), controller.upgrade()) else {
            return;
        };
        let view = window.global::<StatisticsUi>();
        if window.get_update_transition() || view.get_exporting() {
            return;
        }
        let report = ctl
            .session
            .borrow()
            .analysis()
            .shown()
            .and_then(crate::analysis::Document::coding_report);
        let Some(report) = report else { return };
        let report_id = view.get_report_id().to_string();
        view.set_exporting(true);
        view.set_export_status("".into());
        save_report(
            &window,
            Rc::downgrade(&ctl.report_writers),
            move || report.json().map_err(io::Error::from),
            "Save Coding Statistics",
            "coding-statistics.json",
            ("JSON report", "json"),
            move |window, status| {
                let view = window.global::<StatisticsUi>();
                view.set_exporting(false);
                if view.get_report_id() == report_id {
                    view.set_export_status(status);
                }
            },
        );
    });

    bind_frames(ctl, window);

    let weak = window.as_weak();
    let coefficient_writers = Rc::downgrade(writers);
    window.global::<CoefficientView>().on_save(move || {
        let Some(window) = weak.upgrade() else { return };
        let view = window.global::<CoefficientView>();
        let snapshot = view.get_report().to_string();
        if window.get_update_transition() || snapshot.is_empty() || view.get_exporting() {
            return;
        }
        view.set_exporting(true);
        view.set_export_status("".into());
        save_report(
            &window,
            coefficient_writers.clone(),
            move || Ok(snapshot.into_bytes()),
            "Save Transform Coefficients",
            "transform-coefficients.json",
            ("JSON report", "json"),
            |window, status| {
                let view = window.global::<CoefficientView>();
                view.set_exporting(false);
                view.set_export_status(status);
            },
        );
    });
}

/// Copies or saves the text of all frames.
fn bind_frames(ctl: &Rc<Controller>, window: &AppWindow) {
    let controller = Rc::downgrade(ctl);
    let frames_report = move || {
        let ctl = controller.upgrade()?;
        let session = ctl.session.borrow();
        crate::render::timeline::report(session.analysis().shown()?)
    };
    let report = frames_report.clone();
    window
        .global::<TimelineUi>()
        .on_report(move || report().map_or_default(|text| text()).into());
    let timeline_writers = Rc::downgrade(&ctl.report_writers);
    let weak = window.as_weak();
    window.global::<TimelineUi>().on_save_statistics(move || {
        let Some(window) = weak.upgrade() else { return };
        let timeline = window.global::<TimelineUi>();
        if window.get_update_transition() || timeline.get_exporting() {
            return;
        }
        let Some(text) = frames_report() else { return };
        let document = timeline.get_document();
        timeline.set_exporting(true);
        timeline.set_export_status("".into());
        save_report(
            &window,
            timeline_writers.clone(),
            move || Ok(text().into_bytes()),
            "Save Frame Statistics",
            "frame-statistics.txt",
            ("Text report", "txt"),
            move |window, status| {
                let view = window.global::<TimelineUi>();
                view.set_exporting(false);
                if view.get_document() == document {
                    view.set_export_status(status);
                }
            },
        );
    });
}

fn save_report(
    window: &AppWindow,
    writers: Weak<ReportWriters>,
    snapshot: impl FnOnce() -> io::Result<Vec<u8>> + Send + 'static,
    title: &str,
    file_name: &str,
    filter: (&str, &str),
    finish: impl Fn(&AppWindow, slint::SharedString) + Clone + Send + 'static,
) {
    let dialog = rfd::AsyncFileDialog::new()
        .set_parent(&window.window().window_handle())
        .set_title(title)
        .set_file_name(file_name)
        .add_filter(filter.0, &[filter.1])
        .save_file();
    let weak = window.as_weak();
    let start_failed = finish.clone();
    if crate::file_task::spawn_local(async move {
        let Some(chosen) = dialog.await else {
            if let Some(window) = weak.upgrade() {
                finish(&window, "".into());
            }
            return;
        };
        let Some(writers) = writers.upgrade() else {
            return;
        };
        let path = chosen.path().to_path_buf();
        let completion = weak.clone();
        let staging = writers.staging.clone();
        let complete = finish.clone();
        let result = crate::file_task::thread()
            .name("analysis-report".into())
            .spawn(move || {
                let outcome = snapshot()
                    .and_then(|bytes| crate::publish::new_file(&path, &bytes, staging.as_ref()));
                let _ = completion.upgrade_in_event_loop(move |window| {
                    complete(&window, save_status(outcome));
                });
            });
        match result {
            Ok(task) => writers.track(task),
            Err(error) => {
                if let Some(window) = weak.upgrade() {
                    finish(&window, save_status(Err(error)));
                }
            }
        }
    })
    .is_err()
    {
        start_failed(window, "Cannot open the save dialog.".into());
    }
}

fn save_status(outcome: io::Result<crate::publish::Saved>) -> slint::SharedString {
    match outcome {
        Ok(saved) => saved.say("Report saved.").into(),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            "Choose a new file name. The destination already exists.".into()
        }
        Err(error) => format!("Cannot save the report. {error}").into(),
    }
}
