// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::fs;
use std::sync::mpsc;
use std::time::Duration;

use studio_domain::validation::ValidationSettings;

use super::*;
use crate::journal::JournalView;
use crate::testing::Scratch;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn record() -> Record {
    Record {
        trace_pair: None,
        notes: "The seam".into(),
        bookmarks: Vec::new(),
    }
}

fn snapshot() -> Box<Snapshot> {
    Box::new(Snapshot {
        view: JournalView {
            investigation: record(),
            ..JournalView::default()
        },
        codec_revision: None,
        first_difference: None,
        semantic: None,
    })
}

fn save_error(path: PathBuf) -> String {
    match work(Job::Save(path, snapshot(), None)) {
        Done::Saved(Err(text)) => text,
        other => unreachable!("{other:?}"),
    }
}

fn open_error(path: PathBuf) -> String {
    match work(Job::Open(path, Arc::default())) {
        Done::Opened(Err(text)) => text,
        other => unreachable!("{other:?}"),
    }
}

#[test]
fn a_save_that_cannot_create_its_file_says_why_and_changes_nothing() -> TestResult {
    let dir = Scratch::new("file-task-save");
    let text = save_error(dir.path("gone").join("work.json"));
    assert!(
        text.starts_with("Cannot read or create the file."),
        "{text}"
    );
    assert_eq!(dir.entries(), Vec::<String>::new());

    // A name in use is never replaced.
    fs::write(dir.path("used.json"), b"keep")?;
    let text = save_error(dir.path("used.json"));
    assert!(text.contains("Choose a new name"), "{text}");
    assert_eq!(fs::read(dir.path("used.json"))?, b"keep");

    // A folder that the user cannot write.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = dir.path("locked");
        fs::create_dir(&locked)?;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o555))?;
        // A privileged user writes in any folder: the probe shows if this one is locked.
        let locked_for_us = fs::write(locked.join("probe"), b"").is_err();
        let result = locked_for_us.then(|| {
            let text = save_error(locked.join("work.json"));
            (text, fs::read_dir(&locked).map(Iterator::count))
        });
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755))?;
        if let Some((text, left)) = result {
            assert!(
                text.starts_with("Cannot read or create the file."),
                "{text}"
            );
            assert_eq!(left?, 0, "a temporary file stayed");
        }
    }
    Ok(())
}

#[test]
fn an_open_of_a_file_that_went_away_or_became_a_folder_says_why() -> TestResult {
    let dir = Scratch::new("file-task-open");
    // The dialog gave a file. It is gone when the task reads it.
    let picked = dir.path("work.json");
    fs::write(&picked, b"{}")?;
    fs::remove_file(&picked)?;
    let text = open_error(picked.clone());
    assert!(
        text.starts_with("Cannot read or create the file."),
        "{text}"
    );
    // A folder took its name.
    fs::create_dir(&picked)?;
    let text = open_error(picked);
    assert!(text.contains("Select a regular file."), "{text}");
    Ok(())
}

#[test]
fn a_file_task_runs_off_the_window_thread_and_a_new_open_cancels_the_earlier_one() -> TestResult {
    let mut tasks = FileTasks::default();
    assert!(!tasks.busy());
    tasks.choose(Task::Open)?;
    // The dialog is open: the buttons wait, and a second dialog is refused.
    assert!(tasks.busy());
    assert!(tasks.choose(Task::Save).is_err());
    let cancelled = Arc::<AtomicBool>::default();
    let Some((first, false)) = tasks.start(record(), None, Some(cancelled.clone())) else {
        unreachable!("the first open starts");
    };

    // The read of the first open does not end. The window thread goes on.
    let (release, held) = mpsc::channel::<()>();
    let (results, delivered) = mpsc::channel();
    let sent = results.clone();
    let dir = Scratch::new("superseded-open");
    let path = dir.path("work.json");
    fs::write(&path, b"{}")?;
    spawn(
        move || {
            let _ = held.recv();
            work(Job::Open(path, cancelled))
        },
        move |done| {
            let _ = sent.send((first, done));
        },
    )?;
    assert!(
        delivered.recv_timeout(Duration::from_millis(50)).is_err(),
        "the read ended early"
    );

    // While Open reads, the buttons do not wait. Save and Report say why
    // they cannot start. A new Open leaves the long one.
    assert!(!tasks.busy());
    for task in [Task::Save, Task::Report(Format::Text)] {
        let refused = tasks.choose(task);
        assert!(
            refused
                .as_ref()
                .is_err_and(|text| text.contains("reads an investigation file")),
            "{refused:?}"
        );
    }
    tasks.choose(Task::Open)?;
    let newer = Arc::<AtomicBool>::default();
    let Some((second, true)) = tasks.start(record(), None, Some(newer.clone())) else {
        unreachable!("the second open leaves the first");
    };
    assert_ne!(first, second);
    assert!(!tasks.relink_running());
    assert!(!tasks.cancel_relink());
    assert!(!newer.load(Ordering::Relaxed));

    // The superseded Open stops and its completion changes nothing.
    release.send(())?;
    let (id, done) = delivered.recv_timeout(Duration::from_secs(10))?;
    assert_eq!(id, first);
    assert!(matches!(done, Done::Opened(Err(text)) if text.contains("Studio stopped reading")));
    assert!(tasks.finish(first).is_none());
    assert!(tasks.finish(second).is_some_and(|r| r.task == Task::Open));
    assert!(tasks.finish(second).is_none());

    // A Save runs to its end before any other task.
    tasks.choose(Task::Save)?;
    let Some((save, false)) = tasks.start(record(), None, None) else {
        unreachable!("the save starts");
    };
    assert!(tasks.busy());
    let refused = tasks.choose(Task::Open);
    assert!(
        refused
            .as_ref()
            .is_err_and(|text| text.contains("saves the investigation")),
        "{refused:?}"
    );
    assert!(tasks.finish(save).is_some());
    // A closed dialog starts nothing.
    tasks.choose(Task::Report(Format::Text))?;
    tasks.cancel();
    assert!(tasks.start(record(), None, None).is_none());
    assert!(!tasks.busy());
    Ok(())
}

/// A headless window with its controller, and no engine.
fn window() -> Result<(AppWindow, Rc<Controller>), Box<dyn std::error::Error>> {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};

    struct Headless(Rc<MinimalSoftwareWindow>);

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.0.clone())
        }
    }

    let surface = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(surface)))?;
    let window = crate::new_window()?;
    window.show()?;
    let session = Session::new(
        crate::state::AppState::default(),
        Err("No engine for this test.".into()),
        super::super::post(),
        None,
    );
    let ctl = Controller::start(&window, session, Vec::new(), None);
    Ok((window, ctl))
}

#[test]
fn long_lists_show_one_page_and_name_each_row_by_its_place_in_the_list() -> TestResult {
    use slint::Model as _;

    let (window, ctl) = window()?;
    let panel = window.global::<Investigation>();
    let bookmark = |at: usize| crate::investigation::Bookmark {
        note: format!("Note {at}"),
        target: crate::investigation::Target::Stream {
            name: "a.ivf".into(),
            digest: SourceDigest {
                sha256: "ab".repeat(32),
                bytes: 82,
            },
            offset: 44,
            element: "OBU 3".into(),
            output: None,
            block: None,
            operation: None,
        },
    };
    let mut many = snapshot();
    many.view.investigation.bookmarks = (0..250).map(bookmark).collect();
    let dir = Scratch::new("long-lists");
    let path = dir.path("work.json");
    investigation::save(&path, *many, None)?;
    let loaded = investigation::load(&path)?;
    let outcome = ctl
        .session
        .borrow_mut()
        .investigation_opened(loaded, Instant::now());
    ctl.handle(outcome);
    let notes = || -> Vec<String> {
        let rows = panel.get_bookmarks();
        rows.iter().map(|row| row.note.into()).collect()
    };
    let place = || (panel.get_bookmark_first(), panel.get_bookmark_after());
    assert_eq!((notes().len(), place()), (100, (0, 150)));
    assert_eq!(panel.get_bookmark_count(), 250);
    panel.invoke_bookmark_page(100);
    assert_eq!((notes()[0].as_str(), place()), ("Note 100", (100, 50)));
    let shown = panel.get_bookmarks();
    panel.invoke_edit_note(120, "Seam".into());
    assert_eq!((notes()[20].as_str(), place()), ("Seam", (100, 50)));
    assert_eq!(panel.get_bookmarks(), shown, "an edit keeps its field");
    // Row 101 takes the place of the removed row, with its own note field.
    panel.invoke_remove(100);
    assert_eq!((notes()[0].as_str(), place()), ("Note 101", (100, 49)));
    assert_ne!(panel.get_bookmarks(), shown);
    panel.invoke_bookmark_page(200);
    assert_eq!((notes().len(), place()), (49, (200, 0)));

    let files = (0..250).map(|at| PathBuf::from(format!("/media/{at}.obu")));
    let outcome = ctl
        .session
        .borrow_mut()
        .batch_start(files.collect(), ValidationSettings::default());
    ctl.handle(outcome);
    let names = || -> Vec<String> {
        let rows = window.get_jobs();
        rows.iter().map(|row| row.name.into()).collect()
    };
    let place = || (window.get_jobs_first(), window.get_jobs_after());
    assert_eq!((names()[0].as_str(), place()), ("0.obu", (0, 150)));
    window.invoke_jobs_page(200);
    assert_eq!((names()[0].as_str(), place()), ("200.obu", (200, 0)));
    window.invoke_job_remove(200);
    assert_eq!((names()[0].as_str(), names().len()), ("201.obu", 49));
    // No job runs, so the panel opens at the start of the list.
    window.invoke_jobs_page(-1);
    assert_eq!((names()[0].as_str(), place()), ("0.obu", (0, 149)));
    Ok(())
}

#[test]
fn edits_during_open_block_native_replacement_and_allow_cli_evidence() -> TestResult {
    let (window, ctl) = window()?;
    let panel = window.global::<Investigation>();

    let dir = Scratch::new("edited-open");
    let native = dir.path("investigation.html");
    investigation::save(&native, *snapshot(), None)?;
    let report = dir.path("report.json");
    fs::write(
        &report,
        br#"{
            "schema":1,"command":"analyze","engine_version":"0.2.0",
            "codec_revision":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "status":"unsupported","result":{
                "source":"work.ivf","analysis":null,
                "failure":{"code":"unsupported","reason":"Unsupported input."}
            },"notes":"Report notes."
        }"#,
    )?;

    let complete_after_edit = |path, notes: &str| -> TestResult {
        let when_started = ctl.session.borrow().investigation().record().clone();
        let flag = Arc::default();
        let id = {
            let mut tasks = ctl.investigation_task.borrow_mut();
            tasks.choose(Task::Open)?;
            tasks
                .start(when_started, None, Some(Arc::clone(&flag)))
                .ok_or("Expected an Open task.")?
                .0
        };
        let done = work(Job::Open(path, flag));
        assert!(matches!(done, Done::Opened(Ok(_))));
        panel.invoke_edit_notes(notes.into());
        ctl.finish_investigation_file(id, done);
        assert_eq!(ctl.session.borrow().investigation().record().notes, notes);
        assert_eq!(panel.get_notes(), notes);
        Ok(())
    };

    complete_after_edit(native.clone(), "Keep this native edit.")?;
    assert!(panel.get_status_problem());
    assert!(
        panel
            .get_status()
            .contains("The notes, bookmarks or BD-rate selection changed")
    );
    assert_eq!(panel.get_result_verdict(), "");

    complete_after_edit(report, "Keep this CLI edit.")?;
    assert!(!panel.get_status_problem());
    assert_eq!(panel.get_result_verdict(), "Analyze · Unsupported");
    assert_eq!(panel.get_result_notes(), "Report notes.");

    panel.invoke_preview_report(true);
    {
        let mut tasks = ctl.investigation_task.borrow_mut();
        tasks.choose(Task::Report(Format::Html { crop: true }))?;
        tasks.export = ctl.session.borrow_mut().take_report_preview();
        assert!(tasks.export.is_some());
        tasks.cancel();
        assert!(tasks.export.is_none() && !tasks.busy());
    }
    let html = dir.path("report.html");
    let export = |path| -> Result<Done, FileError> {
        let report = ctl.session.borrow().offline_report()?;
        Ok(work(Job::Report(
            path,
            Box::new(report),
            Format::Html { crop: false },
            None,
        )))
    };
    assert!(matches!(export(html.clone())?, Done::Reported(Ok(_))));
    assert!(matches!(export(html.clone())?, Done::Reported(Err(_))));
    assert!(matches!(
        export(dir.path("absent/report.html"))?,
        Done::Reported(Err(_))
    ));
    complete_after_edit(html, "Keep this local edit.")?;
    assert_eq!(panel.get_offline_notes(), "Keep this CLI edit.");
    assert_eq!(panel.get_result_verdict(), "");
    panel.invoke_edit_notes("line\n".repeat(1200).into());
    panel.invoke_preview_report(true);
    let first = panel.get_preview_text();
    panel.invoke_preview_page(500);
    assert_eq!(
        (panel.get_preview_first(), panel.get_preview_shown()),
        (500, 500)
    );
    assert_ne!(panel.get_preview_text(), first);
    panel.invoke_preview_page(1200);
    assert_eq!(
        (panel.get_preview_first(), panel.get_preview_after()),
        (1000, 0)
    );
    panel.invoke_preview_report(false);
    assert_eq!(
        (panel.get_preview_text().as_str(), panel.get_preview_first()),
        ("", 0)
    );
    curve_edit_during_open(&ctl, &dir, native)?;
    assert!(panel.get_status_problem());
    assert!(panel.get_status().contains("BD-rate selection changed"));
    Ok(())
}

fn curve_edit_during_open(ctl: &Rc<Controller>, dir: &Scratch, path: PathBuf) -> TestResult {
    let mut loaded = investigation::load(&path)?;
    loaded.view.experiment = Some(crate::experiment::tests::curves(&dir.0, 800));
    let now = Instant::now();
    let id = {
        let mut session = ctl.session.borrow_mut();
        let _ = session.investigation_opened(loaded, now);
        let mut tasks = ctl.investigation_task.borrow_mut();
        tasks.choose(Task::Open)?;
        let (id, _) = tasks
            .start(
                session.investigation().record().clone(),
                session.experiment().saved_curves().cloned(),
                None,
            )
            .ok_or("Expected an Open task.")?;
        let _ = session.experiment_input(crate::session::ExperimentInput::Point(5), now);
        id
    };
    ctl.finish_investigation_file(id, work(Job::Open(path, Arc::default())));
    assert_eq!(
        ctl.session
            .borrow()
            .experiment()
            .saved_curves()
            .map(|c| c.selected),
        Some(5)
    );
    Ok(())
}

#[test]
fn cancelling_a_relink_discards_its_queued_completion() -> TestResult {
    let dir = Scratch::new("cancelled-relink");
    let mut tasks = FileTasks::default();
    let task = Task::Relink(0);
    for (bytes, verification) in [(b"abc", Ok(())), (b"abd", Err(RelinkError::Changed))] {
        let path = dir.path("source.ivf");
        fs::write(&path, bytes)?;
        let digest = SourceDigest {
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            bytes: 3,
        };
        let flag = Arc::default();
        tasks.choose(task)?;
        let (id, false) = tasks
            .start(record(), None, Some(Arc::clone(&flag)))
            .ok_or("Expected a Relink task.")?
        else {
            return Err("Relink replaced an active task.".into());
        };
        let job = Job::Relink(0, path, digest, Arc::clone(&flag));
        let (send, results) = mpsc::channel();
        let (queued, ready) = mpsc::channel();
        spawn(
            move || work(job),
            move |done| {
                if send.send(done).is_ok() {
                    let _ = queued.send(());
                }
            },
        )?;
        ready.recv_timeout(Duration::from_secs(10))?;
        assert!(tasks.cancel_relink());
        assert!(flag.load(Ordering::Relaxed));
        assert!(!tasks.busy());
        assert!(!tasks.relink_running());

        tasks.choose(task)?;
        let (next, false) = tasks
            .start(record(), None, Some(Arc::default()))
            .ok_or("Expected a new Relink task.")?
        else {
            return Err("The cancelled Relink stayed active.".into());
        };
        let done = results.recv_timeout(Duration::from_secs(10))?;
        assert!(matches!(done, Done::Relinked(0, outcome) if outcome == verification));
        assert!(tasks.finish(id).is_none());
        assert!(tasks.relink_running());
        assert!(tasks.finish(next).is_some());
    }
    Ok(())
}

#[test]
fn a_file_task_that_stops_unexpectedly_still_ends() -> TestResult {
    let (results, delivered) = mpsc::channel();
    spawn(
        || unreachable!("a broken file task"),
        move |done| {
            let _ = results.send(done);
        },
    )?;
    let done = delivered.recv_timeout(Duration::from_secs(10))?;
    assert!(
        matches!(&done, Done::Failed(text) if text == "The file task stopped unexpectedly."),
        "{done:?}"
    );
    Ok(())
}

#[test]
fn a_result_after_the_window_closed_changes_nothing() {
    // This thread has no controller, as after the window closed.
    assert!(!deliver(1, Done::Failed("late".into())));
}
