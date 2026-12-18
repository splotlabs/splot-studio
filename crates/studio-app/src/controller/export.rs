// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The decoded export form and its native destination picker.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use slint::ComponentHandle;

use crate::analysis::Document;
use crate::export_setup::{Draft, Plan};
use crate::session::{Outcome, Session};
use crate::ui::{AppWindow, DecodeExport, ExportForm, ExportPurpose, References, StageInspector};

use super::{Controller, with};

impl Controller {
    pub(super) fn wire_export(self: &Rc<Self>, window: &AppWindow) {
        window.global::<References>().on_reduce_case({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    let mut session = ctl.session.borrow_mut();
                    let outcome = if session.reduction_status().1 {
                        session.stop_reduction()
                    } else {
                        session.preview_reduction()
                    };
                    drop(session);
                    ctl.handle(outcome);
                });
            }
        });
        window.global::<References>().on_save_case({
            let ctl = Rc::downgrade(self);
            move || with(&ctl, Controller::offer_case)
        });
        window.global::<References>().on_export_media({
            let ctl = Rc::downgrade(self);
            move || with(&ctl, Controller::offer_extract)
        });
        window.global::<StageInspector>().on_export_stage({
            let ctl = Rc::downgrade(self);
            move |right| with(&ctl, |ctl| ctl.choose_stage_destination(right))
        });
        let export = window.global::<DecodeExport>();
        export.on_open({
            let ctl = Rc::downgrade(self);
            move |purpose| with(&ctl, |ctl| ctl.open_export_setup(purpose))
        });
        export.on_cancel({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    ctl.session.borrow_mut().export_check_cancel();
                    ctl.close_export_setup();
                });
            }
        });
        export.on_choose_destination({
            let ctl = Rc::downgrade(self);
            move |form| with(&ctl, |ctl| ctl.choose_export_destination(&form))
        });
        export.on_source_changed({
            let ctl = Rc::downgrade(self);
            move |index, selected| {
                with(&ctl, |ctl| {
                    ctl.edit_export(|draft| draft.select_source(index, selected));
                });
            }
        });
        export.on_depth_changed({
            let ctl = Rc::downgrade(self);
            move |index, depth| {
                with(&ctl, |ctl| {
                    ctl.edit_export(|draft| draft.choose_depth(index, depth));
                });
            }
        });
        export.on_chroma_changed({
            let ctl = Rc::downgrade(self);
            move |index, chroma| {
                with(&ctl, |ctl| {
                    ctl.edit_export(|draft| draft.choose_chroma(index, chroma));
                });
            }
        });
        export.on_cancel_batch({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    let outcome = ctl
                        .session
                        .borrow_mut()
                        .export_cancel_remaining(Instant::now());
                    ctl.handle(outcome);
                });
            }
        });
    }

    fn offer_extract(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let session = self.session.borrow();
        if window.get_modal_open()
            || window.global::<References>().get_choosing_file()
            || session.export_active()
        {
            return;
        }
        let Some((document, plan)) = session.extraction() else {
            return;
        };
        let Some(summary) = crate::export_setup::extract_summary(plan) else {
            return;
        };
        let plan = plan.clone();
        drop(session);
        self.offer_clip(
            &window,
            plan.ivf_tick.is_some(),
            "extract",
            summary,
            move |session, path| session.export_extract(document, &plan, path),
        );
    }

    fn offer_case(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let session = self.session.borrow();
        if window.get_modal_open()
            || window.global::<References>().get_choosing_file()
            || session.export_active()
        {
            return;
        }
        let Some((request, preview)) = session.reduction_preview() else {
            return;
        };
        let (ivf, name, summary) = crate::export_setup::case_summary(request, preview);
        let (request, preview) = (request.clone(), preview.clone());
        drop(session);
        self.offer_clip(&window, ivf, name, summary, move |session, path| {
            session.export_reproducer(request.clone(), preview.clone(), path)
        });
    }

    fn offer_clip(
        self: &Rc<Self>,
        window: &AppWindow,
        ivf: bool,
        name: &'static str,
        summary: String,
        save: impl Fn(&mut Session, &std::path::Path) -> Outcome + 'static,
    ) {
        let save = Rc::new(save);
        let (format, extension) = if ivf {
            ("IVF", "ivf")
        } else {
            ("Annex B", "obu")
        };
        let weak = Rc::downgrade(self);
        window.on_confirm_extract(move || {
            with(&weak, |ctl| {
                let Some(window) = ctl.window.upgrade() else {
                    return;
                };
                let dialog = rfd::AsyncFileDialog::new()
                    .set_parent(&window.window().window_handle())
                    .set_title("Save AV2 Clip and Mapping")
                    .set_file_name(format!("{name}.{extension}"))
                    .add_filter(format, &[extension]);
                let save = save.clone();
                ctl.pick_export(&window, dialog, move |session, path| save(session, path));
            });
        });
        window.invoke_show_extract(summary.into());
    }

    fn choose_stage_destination(self: &Rc<Self>, right: bool) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let view = window.global::<StageInspector>();
        if window.get_modal_open()
            || view.get_choosing_file()
            || self.session.borrow().export_active()
        {
            return;
        }
        let Some(capture) = self
            .session
            .borrow()
            .analysis()
            .shown()
            .and_then(|doc| doc.stage_export(right))
        else {
            return;
        };
        let dialog = rfd::AsyncFileDialog::new()
            .set_parent(&window.window().window_handle())
            .set_title("Export Native Stage Samples")
            .set_file_name(format!(
                "{:?}-{:?}-{}.stage",
                capture.stage, capture.plane, capture.frame.coded_offset
            ))
            .add_filter("Native stage samples", &["stage"]);
        self.pick_export(&window, dialog, move |session, path| {
            session.export_stage(right, capture, path)
        });
    }

    fn pick_export(
        self: &Rc<Self>,
        window: &AppWindow,
        dialog: rfd::AsyncFileDialog,
        save: impl FnOnce(&mut Session, &std::path::Path) -> Outcome + 'static,
    ) {
        let weak = Rc::downgrade(self);
        let view = window.global::<StageInspector>();
        window.global::<References>().set_choosing_file(true);
        view.set_choosing_file(true);
        if crate::file_task::spawn_local(async move {
            let file = dialog.save_file().await;
            with(&weak, |ctl| {
                let Some(window) = ctl.window.upgrade() else {
                    return;
                };
                window.global::<StageInspector>().set_choosing_file(false);
                window.global::<References>().set_choosing_file(false);
                if let Some(file) = file {
                    let outcome = save(&mut ctl.session.borrow_mut(), file.path());
                    ctl.handle(outcome);
                    window.invoke_show_jobs();
                }
            });
        })
        .is_err()
        {
            view.set_choosing_file(false);
            window.global::<References>().set_choosing_file(false);
            window
                .global::<DecodeExport>()
                .set_job_notice("Cannot open the export destination dialog.".into());
            window.invoke_show_jobs();
        }
    }

    fn open_export_setup(&self, purpose: ExportPurpose) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let session = self.session.borrow();
        if window.get_modal_open()
            || session.export_active()
            || (purpose == ExportPurpose::Frame && window.global::<crate::Playback>().get_playing())
        {
            return;
        }
        let draft = Draft::new(
            purpose,
            session.export_sources(),
            session.analysis().shown().map(Document::id),
            session.export_frame_source().as_ref(),
        );
        drop(session);
        let export = window.global::<DecodeExport>();
        match draft {
            Ok(draft) => {
                draft.render(&window);
                *self.export_draft.borrow_mut() = Some(draft);
                export.set_notice("".into());
                export.set_busy(false);
                export.set_checking(false);
                window.invoke_show_export_setup();
            }
            Err(error) => {
                export.set_job_notice(error.into());
                window.invoke_show_jobs();
            }
        }
    }

    fn close_export_setup(&self) {
        self.export_draft.borrow_mut().take();
        if let Some(window) = self.window.upgrade() {
            window.global::<DecodeExport>().set_checking(false);
            window.invoke_close_export_setup();
        }
    }

    fn edit_export(&self, edit: impl FnOnce(&mut Draft)) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let export = window.global::<DecodeExport>();
        if export.get_busy() {
            return;
        }
        if let Some(draft) = self.export_draft.borrow_mut().as_mut() {
            edit(draft);
            draft.render_sources(&export);
        }
    }

    fn choose_export_destination(self: &Rc<Self>, form: &ExportForm) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let export = window.global::<DecodeExport>();
        if export.get_busy() {
            return;
        }
        let (ticket, planned) = match self.export_draft.borrow().as_ref() {
            Some(draft) => (draft.ticket.clone(), draft.plan(form)),
            None => return,
        };
        let plan = match planned {
            Ok(plan) => plan,
            Err(error) => {
                export.set_notice(error.into());
                return;
            }
        };
        export.set_notice("".into());
        export.set_busy(true);

        let batch = plan.is_batch();
        let mut dialog = rfd::AsyncFileDialog::new()
            .set_parent(&window.window().window_handle())
            .set_title(if batch {
                "Choose Export Folder"
            } else if export.get_purpose() == ExportPurpose::Benchmark {
                "Save Decode Benchmark"
            } else {
                "Save Decoded Export"
            });
        if let Some((parent, name)) = plan.suggested_file() {
            dialog = dialog.set_directory(parent);
            if !batch {
                dialog = dialog.set_file_name(name.to_string_lossy());
            }
        }
        if !batch {
            dialog = dialog.add_filter(plan.format_label(), &[plan.extension()]);
        }
        let weak = Rc::downgrade(self);
        if crate::file_task::spawn_local(async move {
            let file = if batch {
                dialog.pick_folder().await
            } else {
                dialog.save_file().await
            };
            let chosen = file.map(|file| file.path().to_path_buf());
            with(&weak, |ctl| {
                ctl.export_destination_picked(&ticket, plan, chosen);
            });
        })
        .is_err()
        {
            export.set_busy(false);
            export.set_notice("Cannot open the export destination dialog.".into());
        }
    }

    fn export_destination_picked(
        self: &Rc<Self>,
        ticket: &Rc<()>,
        plan: Plan,
        chosen: Option<PathBuf>,
    ) {
        let current = self
            .export_draft
            .borrow()
            .as_ref()
            .is_some_and(|draft| Rc::ptr_eq(&draft.ticket, ticket));
        let Some(window) = self.window.upgrade().filter(|_| current) else {
            return;
        };
        let export = window.global::<DecodeExport>();
        export.set_busy(false);
        let Some(path) = chosen else {
            return;
        };

        let outcome = self.session.borrow_mut().export_start(plan.requests(&path));
        if self.session.borrow().export_checking() {
            // The form waits for the check. `end_export_check` goes on.
            export.set_busy(true);
            export.set_checking(true);
        }
        self.handle(outcome);
        if let Some(notice) = self.session.borrow().export_notice() {
            export.set_notice(notice.into());
        }
    }

    /// Goes on when the output folder check of the form answered: the form
    /// shows why the export cannot start, or closes and shows Jobs.
    pub(super) fn end_export_check(&self, window: &AppWindow) {
        let export = window.global::<DecodeExport>();
        let notice = {
            let session = self.session.borrow();
            if !export.get_checking() || session.export_checking() {
                return;
            }
            session.export_notice().map(str::to_owned)
        };
        export.set_checking(false);
        export.set_busy(false);
        if let Some(notice) = notice {
            export.set_notice(notice.into());
        } else {
            self.close_export_setup();
            window.invoke_show_jobs();
        }
    }
}

pub(super) fn render_export_status(window: &AppWindow, session: &Session) {
    let export = window.global::<DecodeExport>();
    let active = session.export_active();
    let ready = session
        .analysis()
        .shown()
        .and_then(Document::summary)
        .is_some_and(|summary| {
            summary
                .digest
                .as_ref()
                .is_some_and(|digest| digest.bytes > 0 && digest.bytes == summary.fingerprint.len)
        });
    let view = window.global::<References>();
    crate::export_setup::render_reduction(window, session);
    view.set_export_blocked(active);
    export.set_active(active);
    export.set_can_start(!active && ready);
    export.set_can_frame(
        !active
            && ready
            && !window.global::<crate::Playback>().get_playing()
            && session.export_frame_source().is_some(),
    );
    export.set_job_notice(session.export_notice().unwrap_or_default().into());
}
