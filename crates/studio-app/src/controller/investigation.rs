// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Wires the investigation panel: its notes and bookmarks, and the file
//! dialogs and file tasks of Save, Open and Report. The Slint thread reads
//! and writes no file. Each file task runs on its own thread.
//!
//! One file task controls the panel at a time. A new Open or Cancel Relink
//! stops waiting for a read and removes its authority to change the panel.
//! Save and Report write a file, so they always end before the next task.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use slint::ComponentHandle;
use studio_domain::analysis::SourceDigest;

use super::{Controller, current, with};
use crate::experiment::Experiment;
use crate::investigation::offline::{Checked, Report, Visit};
use crate::investigation::{self, FILE_NAME, FileError, OpenFile, Record, RelinkError, Snapshot};
use crate::journal::Staging;
use crate::publish::{Saved, new_file};
use crate::session::{Outcome, Session};
use crate::ui::{AppWindow, Investigation};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Task {
    Save,
    Open,
    Relink(usize),
    Report(Format),
    Evidence(Visit),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Text,
    Html { crop: bool },
}

impl Task {
    const fn doing(self) -> &'static str {
        match self {
            Self::Save => "saves the investigation",
            Self::Open => "reads an investigation file",
            Self::Relink(_) | Self::Evidence(_) => "checks a source file",
            Self::Report(_) => "saves the report",
        }
    }
}

/// The file work of one task, with the values taken on the Slint thread.
enum Job {
    Save(PathBuf, Box<Snapshot>, Option<Staging>),
    Open(PathBuf, Arc<AtomicBool>),
    Relink(usize, PathBuf, SourceDigest, Arc<AtomicBool>),
    Report(PathBuf, Box<Report>, Format, Option<Staging>),
    Check(PathBuf, SourceDigest, Arc<AtomicBool>),
}

#[derive(Debug)]
enum Done {
    Failed(String),
    Saved(Result<Box<(Record, Option<Experiment>, Saved)>, String>),
    Opened(Result<OpenFile, String>),
    Relinked(usize, Result<(), RelinkError>),
    Reported(Result<Saved, String>),
    Checked(Result<Checked, RelinkError>),
}

/// Does the file work of `job`. It runs on a file task thread.
fn work(job: Job) -> Done {
    let text = |error: FileError| error.to_string();
    match job {
        Job::Save(path, snapshot, staging) => {
            let (record, experiment) = (
                snapshot.view.investigation.clone(),
                snapshot.view.experiment.clone(),
            );
            let saved = investigation::save(&path, *snapshot, staging.as_ref());
            Done::Saved(
                saved
                    .map(|saved| Box::new((record, experiment, saved)))
                    .map_err(text),
            )
        }
        Job::Open(path, cancelled) => Done::Opened(
            investigation::read_open_with_cancel(&path, &|| cancelled.load(Ordering::Relaxed))
                .map_err(text),
        ),
        Job::Relink(index, path, digest, cancelled) => Done::Relinked(
            index,
            investigation::verify_source(&path, &digest, &|| cancelled.load(Ordering::Relaxed)),
        ),
        Job::Check(path, digest, cancelled) => Done::Checked(Checked::read(path, digest, &|| {
            cancelled.load(Ordering::Relaxed)
        })),
        Job::Report(path, report, format, staging) => {
            let published = match format {
                Format::Text => new_file(&path, report.text().as_bytes(), staging.as_ref())
                    .map_err(FileError::from),
                Format::Html { crop: false } => report.save(&path, staging.as_ref()),
                Format::Html { crop: true } => report.save_with_crop(&path, staging.as_ref()),
            };
            Done::Reported(published.map_err(text))
        }
    }
}

/// Runs `work` on a new thread and gives its result to `deliver` there.
fn spawn(
    work: impl FnOnce() -> Done + Send + 'static,
    deliver: impl FnOnce(Done) + Send + 'static,
) -> std::io::Result<()> {
    crate::file_task::thread()
        .name("studio-investigation-file".into())
        .spawn(move || {
            // A task that ends without a result would hold the panel busy.
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| Done::Failed("The file task stopped unexpectedly.".into()));
            deliver(done);
        })
        .map(drop)
}

/// The file task that runs, by its ID.
#[derive(Debug)]
struct Running {
    id: u64,
    task: Task,
    /// The notes and bookmarks when the task started.
    record: Record,
    cancelled: Option<Arc<AtomicBool>>,
}

/// The file tasks of the panel.
#[derive(Debug, Default)]
pub(super) struct FileTasks {
    /// The dialog of this task is open.
    choosing: Option<Task>,
    export: Option<Box<Report>>,
    running: Option<Running>,
    last: u64,
}

impl FileTasks {
    /// Whether the buttons of the panel wait.
    const fn busy(&self) -> bool {
        self.choosing.is_some() || matches!(&self.running, Some(r) if !matches!(r.task, Task::Open))
    }

    fn relink_running(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|r| matches!(r.task, Task::Relink(_) | Task::Evidence(_)))
    }

    fn cancel_relink(&mut self) -> bool {
        let Some(running) = self
            .running
            .take_if(|running| matches!(running.task, Task::Relink(_) | Task::Evidence(_)))
        else {
            return false;
        };
        if let Some(flag) = running.cancelled {
            flag.store(true, Ordering::Relaxed);
        }
        true
    }

    /// The user asked for `task`. `Err` says why it must wait.
    fn choose(&mut self, task: Task) -> Result<(), String> {
        if self.choosing.is_some() {
            return Err("A file dialog of the investigation is open.".into());
        }
        if let Some(running) = &self.running
            && !(running.task == Task::Open && task == Task::Open)
        {
            return Err(format!(
                "Studio {} now. Try again when it ends.",
                running.task.doing()
            ));
        }
        self.choosing = Some(task);
        Ok(())
    }

    /// The dialog closed without a file.
    fn cancel(&mut self) {
        self.choosing = None;
        self.export = None;
    }

    /// The dialog gave a file: the task starts. Returns its ID, and
    /// whether it leaves a running Open.
    fn start(&mut self, record: Record, cancelled: Option<Arc<AtomicBool>>) -> Option<(u64, bool)> {
        let task = self.choosing.take()?;
        self.last += 1;
        let left = self.running.replace(Running {
            id: self.last,
            task,
            record,
            cancelled,
        });
        let replaced = left.is_some();
        if let Some(flag) = left.and_then(|running| running.cancelled) {
            flag.store(true, Ordering::Relaxed);
        }
        Some((self.last, replaced))
    }

    /// The task `id` ended. `None` when another task left it.
    fn finish(&mut self, id: u64) -> Option<Running> {
        self.running.take_if(|running| running.id == id)
    }
}

/// Draws Analyze and what depends on its documents: a bookmark can be used
/// only while a document holds its file.
pub(super) fn render_documents(window: &AppWindow, session: &Session) {
    crate::render_analysis(window, session.analysis());
    crate::render_investigation(window, session);
}

/// Gives the result of task `id` to the controller of this thread. A closed
/// window has none: the result is then dropped and nothing changes.
fn deliver(id: u64, done: Done) -> bool {
    current().is_some_and(|ctl| {
        ctl.finish_investigation_file(id, done);
        true
    })
}

impl Controller {
    /// Applies an action on the investigation and draws the panel.
    fn investigate(self: &Rc<Self>, act: impl FnOnce(&mut Session) -> Outcome) {
        self.check_visible();
        let outcome = act(&mut self.session.borrow_mut());
        self.handle(outcome);
        if let Some(window) = self.window.upgrade() {
            let tasks = self.investigation_task.borrow();
            let global = window.global::<Investigation>();
            global.set_busy(tasks.busy());
            global.set_result_relinking(tasks.relink_running());
            crate::render_investigation(&window, &self.session.borrow());
        }
    }

    fn say(self: &Rc<Self>, text: String, problem: bool) {
        self.investigate(|session| {
            session.investigation_said(text, problem);
            Outcome::nothing()
        });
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
        global.on_export_report(choose(Task::Report(Format::Text)));
        global.on_export_offline({
            let ctl = Rc::downgrade(self);
            move |crop| {
                with(&ctl, |ctl| {
                    ctl.choose_investigation_file(Task::Report(Format::Html { crop }));
                });
            }
        });
        global.on_relink_report(choose(Task::Evidence(Visit::Relink)));
        global.on_report_element(choose(Task::Evidence(Visit::Element)));
        global.on_report_finding(choose(Task::Evidence(Visit::Finding)));
        global.on_report_sample(choose(Task::Evidence(Visit::Sample)));
        global.on_relink_result({
            let ctl = Rc::downgrade(self);
            move |index| {
                if let Ok(index) = usize::try_from(index) {
                    with(&ctl, |ctl| {
                        if ctl
                            .session
                            .borrow()
                            .investigation_reference(index)
                            .is_some()
                        {
                            ctl.choose_investigation_file(Task::Relink(index));
                        }
                    });
                }
            }
        });
        global.on_cancel_result_relink({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    let stopped = ctl.investigation_task.borrow_mut().cancel_relink();
                    if stopped {
                        ctl.investigate(|_| Outcome::nothing());
                    }
                });
            }
        });
        global.on_open({
            let ctl = Rc::downgrade(self);
            move || {
                with(&ctl, |ctl| {
                    // Open replaces the notes, the bookmarks and an ended
                    // experiment: ask first when no file holds them.
                    if ctl.session.borrow().open_replaces_unsaved() {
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
        let chosen = self.investigation_task.borrow_mut().choose(task);
        if let Err(text) = chosen {
            self.say(text, true);
            return;
        }
        if matches!(task, Task::Report(_)) {
            let Some(report) = self.session.borrow_mut().take_report_preview() else {
                self.investigation_task.borrow_mut().cancel();
                return;
            };
            self.investigation_task.borrow_mut().export = Some(report);
            crate::render_investigation(&window, &self.session.borrow());
        }
        if let Task::Evidence(action) = task
            && action != Visit::Relink
        {
            let source = {
                let session = self.session.borrow();
                session
                    .report_document()
                    .map(|(at, _)| session.analysis().documents()[at].path().to_owned())
            };
            match source {
                Ok(path) => self.run_investigation_file(task, path),
                Err(why) => {
                    self.investigation_task.borrow_mut().cancel();
                    self.say(why.into(), true);
                }
            }
            return;
        }
        window.global::<Investigation>().set_busy(true);
        let dialog = rfd::AsyncFileDialog::new().set_parent(&window.window().window_handle());
        let weak = Rc::downgrade(self);
        let spawned = crate::file_task::spawn_local(async move {
            let files = ("Splot investigations and results", ["json"]);
            let picked = match task {
                Task::Open => {
                    dialog
                        .set_title("Open Investigation or Report")
                        .add_filter("Investigations and reports", &["json", "html"])
                        .pick_file()
                        .await
                }
                Task::Relink(_) | Task::Evidence(_) => {
                    dialog.set_title("Relink Source").pick_file().await
                }
                Task::Save => {
                    let dialog = dialog.set_title("Save Investigation");
                    let dialog = dialog.add_filter(files.0, &files.1);
                    dialog.set_file_name(FILE_NAME).save_file().await
                }
                Task::Report(Format::Html { .. }) => {
                    dialog
                        .set_title("Export Offline Report")
                        .add_filter("Offline report", &["html"])
                        .set_file_name("Investigation report.html")
                        .save_file()
                        .await
                }
                Task::Report(Format::Text) => {
                    let dialog = dialog.set_title("Export Investigation Report");
                    let dialog = dialog.add_filter("Text", &["txt"]);
                    dialog
                        .set_file_name("Investigation report.txt")
                        .save_file()
                        .await
                }
            };
            with(&weak, |ctl| {
                if let Some(file) = picked {
                    ctl.run_investigation_file(task, file.path().to_path_buf());
                } else {
                    ctl.investigation_task.borrow_mut().cancel();
                    ctl.investigate(|_| Outcome::nothing());
                }
            });
        });
        if spawned.is_err() {
            self.investigation_task.borrow_mut().cancel();
            self.say("Cannot open the file dialog.".into(), true);
        }
    }

    /// Takes the values to write on this thread and does the file work on another.
    fn run_investigation_file(self: &Rc<Self>, task: Task, path: PathBuf) {
        let session = self.session.borrow();
        let record = session.investigation().record().clone();
        let job = match task {
            Task::Save => Job::Save(
                path,
                Box::new(session.investigation_snapshot()),
                session.staging(),
            ),
            Task::Open => Job::Open(path, Arc::default()),
            Task::Relink(index) => {
                let Some(reference) = session.investigation_reference(index) else {
                    drop(session);
                    self.investigation_task.borrow_mut().cancel();
                    self.investigate(|_| Outcome::nothing());
                    return;
                };
                Job::Relink(index, path, reference, Arc::default())
            }
            Task::Evidence(_) => {
                let Some(source) = session
                    .investigation()
                    .offline
                    .as_ref()
                    .and_then(|r| r.source())
                    .cloned()
                else {
                    drop(session);
                    self.investigation_task.borrow_mut().cancel();
                    self.say("The report has no source to check.".into(), true);
                    return;
                };
                Job::Check(path, source, Arc::default())
            }
            Task::Report(format) => {
                let export = self.investigation_task.borrow_mut().export.take();
                let Some(report) = export else {
                    drop(session);
                    self.investigation_task.borrow_mut().cancel();
                    self.say("Preview the report again.".into(), true);
                    return;
                };
                Job::Report(path, report, format, session.staging())
            }
        };
        drop(session);
        let cancelled = match &job {
            Job::Open(_, flag) | Job::Relink(_, _, _, flag) | Job::Check(_, _, flag) => {
                Some(flag.clone())
            }
            Job::Save(..) | Job::Report(..) => None,
        };
        let Some((id, left)) = self
            .investigation_task
            .borrow_mut()
            .start(record, cancelled)
        else {
            return;
        };
        let spawned = spawn(
            move || work(job),
            move |done| {
                let _ = slint::invoke_from_event_loop(move || {
                    deliver(id, done);
                });
            },
        );
        match spawned {
            Err(error) => {
                self.finish_investigation_file(
                    id,
                    Done::Failed(format!("Cannot start the file task. {error}")),
                );
            }
            Ok(()) if task == Task::Open => self.say(
                if left {
                    "Studio stopped waiting for the earlier file and reads this one."
                } else {
                    "Studio reads the investigation file."
                }
                .into(),
                false,
            ),
            Ok(()) => self.investigate(|_| Outcome::nothing()),
        }
    }

    fn finish_investigation_file(self: &Rc<Self>, id: u64, done: Done) {
        // A task that lost control of the panel changes nothing.
        let Some(started) = self.investigation_task.borrow_mut().finish(id) else {
            return;
        };
        self.investigate(|session| {
            match done {
                Done::Failed(error) | Done::Opened(Err(error)) | Done::Reported(Err(error)) => {
                    session.investigation_said(error, true);
                }
                Done::Saved(Err(error)) => session.investigation_saved(Err(error)),
                Done::Saved(Ok(boxed)) => {
                    let (record, experiment, saved) = *boxed;
                    session.investigation_saved(Ok((record, experiment)));
                    // The same notice, with the caution about the journal when there is one.
                    session.investigation_said(saved.say("Studio saved the investigation."), false);
                }
                // A native investigation replaces the record the user agreed to discard.
                Done::Opened(Ok(OpenFile::Investigation(_)))
                    if started.record != *session.investigation().record() =>
                {
                    session.investigation_said(
                        "The notes or bookmarks changed while Studio read the file. Studio did \
                         not open the file. Open it again."
                            .into(),
                        true,
                    );
                }
                Done::Opened(Ok(loaded)) => {
                    return session.investigation_file_opened(loaded, Instant::now());
                }
                Done::Relinked(index, result) => session.investigation_relinked(index, result),
                Done::Checked(Err(error)) => session.investigation_said(error.to_string(), true),
                Done::Checked(Ok(checked)) => {
                    if let Task::Evidence(action) = started.task {
                        return session.visit_report(action, checked, Instant::now());
                    }
                }
                Done::Reported(Ok(saved)) => {
                    session.investigation_said(saved.say("Studio saved the report."), false);
                }
            }
            Outcome::nothing()
        });
    }
}

#[cfg(test)]
mod tests;
