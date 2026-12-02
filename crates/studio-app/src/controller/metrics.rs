// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Wires the metrics section and the Save dialog of its reports.

use std::rc::Rc;

use slint::ComponentHandle;
use studio_domain::compare::metrics::MetricReportFormat;

use super::{Controller, with};
use crate::session::{Outcome, Session};
use crate::ui::AppWindow;

impl Controller {
    fn metrics(self: &Rc<Self>, act: impl FnOnce(&mut Session) -> Outcome) {
        self.check_visible();
        let outcome = act(&mut self.session.borrow_mut());
        self.handle(outcome);
    }

    pub(super) fn wire_metrics(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        crate::bind_metrics(window, move |input| {
            with(&weak, |ctl| {
                ctl.metrics(|session| session.metrics_input(input));
            });
        });
    }

    /// Asks where to save a metric report.
    pub(super) fn show_metrics_save_dialog(
        self: &Rc<Self>,
        window: &AppWindow,
        file_name: &str,
        format: MetricReportFormat,
    ) {
        let (label, extension) = match format {
            MetricReportFormat::Json => ("JSON report", "json"),
            MetricReportFormat::Csv => ("CSV report", "csv"),
        };
        let selected = rfd::AsyncFileDialog::new()
            .set_parent(&window.window().window_handle())
            .set_title("Save Quality Metrics Report")
            .add_filter(label, &[extension])
            .set_file_name(file_name)
            .save_file();
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let path = selected.await.map(|file| file.path().to_path_buf());
            with(&weak, |ctl| {
                ctl.metrics(|session| session.metrics_export_picked(path.as_deref()));
            });
        });
        if spawned.is_err() {
            self.metrics(|session| session.metrics_export_picked(None));
        }
    }
}
