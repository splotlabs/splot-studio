// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Wires the investigation panel: its notes and bookmarks, and the file
//! dialogs and file tasks of Save, Open and Report. One file task runs at a
//! time, on its own thread. The Slint thread reads and writes no file.

use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::Instant;

use slint::ComponentHandle;

use super::{Controller, current, with};
use crate::investigation::{self, FILE_NAME, FileError, Loaded, Record};
use crate::portable_preset::publish;
use crate::session::{Outcome, Session};
use crate::ui::{AppWindow, Investigation};

#[derive(Clone, Copy)]
enum Task {
    Save,
    Open,
    Report,
}

enum Done {
    Cancelled,
    Failed(String),
    Saved(Result<Record, String>),
    Opened(Result<Box<Loaded>, String>),
    Reported(Result<(), String>),
}

/// Draws Analyze and what depends on its documents: a bookmark can be used
/// only while a document holds its file.
pub(super) fn render_documents(window: &AppWindow, session: &Session) {
    crate::render_analysis(window, session.analysis());
    crate::render_investigation(window, session);
}

impl Controller {
    /// Applies an action on the investigation and draws the panel.
    fn investigate(self: &Rc<Self>, act: impl FnOnce(&mut Session) -> Outcome) {
        self.check_visible();
        let outcome = act(&mut self.session.borrow_mut());
        self.handle(outcome);
        if let Some(window) = self.window.upgrade() {
            crate::render_investigation(&window, &self.session.borrow());
        }
    }

    pub(super) fn wire_investigation(self: &Rc<Self>, window: &AppWindow) {
        let weak = Rc::downgrade(self);
        crate::bind_investigation(window, move |input| {
            with(&weak, |ctl| {
                ctl.investigate(|session| session.investigation_input(input, Instant::now()));
            });
        });
        let global = window.global::<Investigation>();
        let choose = |task: Task| {
            let ctl = Rc::downgrade(self);
            move || with(&ctl, |ctl| ctl.choose_investigation_file(task))
        };
        global.on_save(choose(Task::Save));
        global.on_export_report(choose(Task::Report));
        global.on_open({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    // Open replaces the notes and bookmarks: ask first when no file holds them.
                    if ctl.session.borrow().investigation().unsaved() {
                        if let Some(window) = ctl.window.upgrade() {
                            window.global::<Investigation>().set_confirm_open(true);
                        }
                    } else {
                        ctl.choose_investigation_file(Task::Open);
                    }
                });
            }
        });
        global.on_confirm_open_answer({
            let ctl = Rc::downgrade(self);
            move |replace| {
                with(&ctl, |ctl| {
                    if let Some(window) = ctl.window.upgrade() {
                        window.global::<Investigation>().set_confirm_open(false);
                    }
                    if replace {
                        ctl.choose_investigation_file(Task::Open);
                    }
                });
            }
        });
    }

    fn choose_investigation_file(self: &Rc<Self>, task: Task) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        {
            let mut running = self.investigation_task.borrow_mut();
            if running.is_some() {
                return;
            }
            *running = Some(self.session.borrow().investigation().record().clone());
        }
        window.global::<Investigation>().set_busy(true);
        let dialog = rfd::AsyncFileDialog::new().set_parent(&window.window().window_handle());
        let weak = Rc::downgrade(self);
        let spawned = slint::spawn_local(async move {
            let files = ("Splot investigations", ["json"]);
            let picked = match task {
                Task::Open => {
                    let dialog = dialog.set_title("Open Investigation");
                    dialog.add_filter(files.0, &files.1).pick_file().await
                }
                Task::Save => {
                    let dialog = dialog.set_title("Save Investigation");
                    let dialog = dialog.add_filter(files.0, &files.1);
                    dialog.set_file_name(FILE_NAME).save_file().await
                }
                Task::Report => {
                    let dialog = dialog.set_title("Export Investigation Report");
                    let dialog = dialog.add_filter("Text", &["txt"]);
                    dialog
                        .set_file_name("Investigation report.txt")
                        .save_file()
                        .await
                }
            };
            with(&weak, |ctl| match picked {
                Some(file) => ctl.run_investigation_file(task, file.path().to_path_buf()),
                None => ctl.finish_investigation_file(Done::Cancelled),
            });
        });
        if spawned.is_err() {
            self.finish_investigation_file(Done::Failed("Cannot open the file dialog.".into()));
        }
    }

    /// Takes the values to write on this thread and does the file work on another.
    fn run_investigation_file(self: &Rc<Self>, task: Task, path: PathBuf) {
        let text = |error: FileError| error.to_string();
        let work: Box<dyn FnOnce() -> Done + Send> = match task {
            Task::Save => {
                let snapshot = self.session.borrow().investigation_snapshot();
                let record = snapshot.view.investigation.clone();
                Box::new(move || {
                    let saved = investigation::save(&path, snapshot);
                    Done::Saved(saved.map(|()| record).map_err(text))
                })
            }
            Task::Open => Box::new(move || {
                Done::Opened(investigation::load(&path).map(Box::new).map_err(text))
            }),
            Task::Report => {
                let report = self.session.borrow().investigation_report();
                Box::new(move || {
                    let published = publish(&path, report.as_bytes());
                    Done::Reported(published.map_err(|error| text(error.into())))
                })
            }
        };
        let worker = thread::Builder::new()
            .name("studio-investigation-file".into())
            .spawn(move || {
                let done = work();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ctl) = current() {
                        ctl.finish_investigation_file(done);
                    }
                });
            });
        if let Err(error) = worker {
            self.finish_investigation_file(Done::Failed(format!(
                "Cannot start the file task. {error}"
            )));
        }
    }

    fn finish_investigation_file(self: &Rc<Self>, done: Done) {
        let started = self.investigation_task.borrow_mut().take();
        if let Some(window) = self.window.upgrade() {
            window.global::<Investigation>().set_busy(false);
        }
        self.investigate(|session| {
            match done {
                Done::Cancelled => {}
                Done::Failed(error) | Done::Opened(Err(error)) | Done::Reported(Err(error)) => {
                    session.investigation_said(error, true);
                }
                Done::Saved(saved) => session.investigation_saved(saved),
                // The user agreed to replace the record as it was then.
                Done::Opened(Ok(_))
                    if started.as_ref() != Some(session.investigation().record()) =>
                {
                    session.investigation_said(
                        "The notes or bookmarks changed while Studio read the file. Studio did \
                         not open the file. Open it again."
                            .into(),
                        true,
                    );
                }
                Done::Opened(Ok(loaded)) => {
                    return session.investigation_opened(*loaded, Instant::now());
                }
                Done::Reported(Ok(())) => {
                    session.investigation_said("Studio saved the report.".into(), false);
                }
            }
            Outcome::nothing()
        });
    }
}
