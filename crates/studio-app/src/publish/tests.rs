// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::error::Error;
use std::io::{BufRead as _, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use super::*;
use crate::journal::{self, FILE_NAME, JournalView, Loaded, Writer};
use crate::recovery::{self, RealDisk};
use crate::state::INITIAL_SETTINGS;
use crate::testing::Scratch;

type TestResult = Result<(), Box<dyn Error>>;

/// A writer of the journal in `dir` that has saved an empty queue.
fn writer(dir: &Path) -> io::Result<Writer> {
    let writer = Writer::spawn(dir.join(FILE_NAME), |_| {})?;
    writer.submit(journal::snapshot(
        1,
        INITIAL_SETTINGS.into(),
        &[],
        JournalView::default(),
    ));
    writer.flush();
    Ok(writer)
}

fn staged_on_disk(dir: &Path) -> Option<Vec<StagedFile>> {
    match journal::load(&dir.join(FILE_NAME)) {
        Loaded::Found(journal) => Some(journal.staged),
        _ => None,
    }
}

#[test]
fn a_new_file_is_published_and_its_record_removed() -> TestResult {
    let scratch = Scratch::new("publish-new");
    let writer = writer(&scratch.0)?;
    let staging = writer.staging();
    new_file(&scratch.path("report.txt"), b"statistics", Some(&staging))?;
    writer.flush();
    assert_eq!(fs::read(scratch.path("report.txt"))?, b"statistics");
    assert_eq!(scratch.entries(), [FILE_NAME, "report.txt"]);
    assert_eq!(staged_on_disk(&scratch.0), Some(Vec::new()));
    Ok(())
}

#[test]
fn an_existing_destination_and_the_source_are_never_replaced() -> TestResult {
    let scratch = Scratch::new("publish-existing");
    let writer = writer(&scratch.0)?;
    let staging = writer.staging();
    let source = scratch.path("source.ivf");
    fs::write(&source, b"source")?;
    let refused = new_file(&source, b"statistics", Some(&staging));
    assert_eq!(
        refused.map_err(|error| error.kind()),
        Err(io::ErrorKind::AlreadyExists)
    );
    // Without a journal the file is still published without a replacement.
    let report = scratch.path("report.txt");
    new_file(&report, b"statistics", None)?;
    let again = new_file(&report, b"other", None);
    assert_eq!(
        again.map_err(|error| error.kind()),
        Err(io::ErrorKind::AlreadyExists)
    );
    writer.flush();
    assert_eq!(fs::read(&source)?, b"source");
    assert_eq!(fs::read(&report)?, b"statistics");
    assert_eq!(scratch.entries(), [FILE_NAME, "report.txt", "source.ivf"]);
    assert_eq!(staged_on_disk(&scratch.0), Some(Vec::new()));
    Ok(())
}

#[test]
fn a_report_is_saved_with_a_caution_when_the_journal_cannot_be_written() -> TestResult {
    let scratch = Scratch::new("publish-unrecorded");
    let data = scratch.path("data");
    fs::create_dir(&data)?;
    let failing = writer(&data)?;
    // The journal can no longer be replaced: its folder is gone.
    fs::remove_dir_all(&data)?;
    let staging = failing.staging();
    let report = scratch.path("report.txt");
    let saved = new_file(&report, b"statistics", Some(&staging))?;
    let said = saved.say("Report saved.");
    assert!(
        said.starts_with("Report saved. Studio cannot record the temporary file in its journal")
            && said.ends_with("a temporary file can stay next to the saved file."),
        "{said}"
    );
    assert_eq!(fs::read(&report)?, b"statistics");
    assert_eq!(scratch.entries(), ["report.txt"]);
    // A save with a working journal or without a journal has no caution.
    let healthy = writer(&scratch.0)?;
    let other = new_file(&scratch.path("other.txt"), b"x", Some(&healthy.staging()))?;
    assert_eq!(other.say("Report saved."), "Report saved.");
    let plain = new_file(&scratch.path("plain.txt"), b"x", None)?;
    assert_eq!(plain.say("Report saved."), "Report saved.");
    Ok(())
}

#[test]
fn the_journal_holds_the_record_before_any_byte_is_written() -> TestResult {
    let scratch = Scratch::new("publish-record-first");
    let writer = writer(&scratch.0)?;
    let staging = writer.staging();
    let stage = Stage::create(&scratch.path("report.txt"), Some(&staging))?;
    assert_eq!(stage.unrecorded, None);
    assert_eq!(fs::metadata(&stage.partial)?.len(), 0);
    let recorded = staged_on_disk(&scratch.0).unwrap_or_default();
    assert_eq!(
        recorded
            .iter()
            .map(|file| &file.partial)
            .collect::<Vec<_>>(),
        [&WirePath::from_path(&stage.partial)]
    );
    drop(stage);
    writer.flush();
    assert_eq!(scratch.entries(), [FILE_NAME]);
    assert_eq!(staged_on_disk(&scratch.0), Some(Vec::new()));
    Ok(())
}

/// A forced stop between the record and the create leaves a record of a
/// file that does not exist. Startup treats it as gone.
#[test]
fn a_recorded_temporary_file_that_was_never_created_is_gone() {
    let scratch = Scratch::new("publish-never-created");
    let mut journal = journal::snapshot(1, INITIAL_SETTINGS.into(), &[], JournalView::default());
    journal.staged = vec![StagedFile {
        partial: WirePath::from_path(&scratch.path(".report.txt.1n0.partial")),
        destination: WirePath::from_path(&scratch.path("report.txt")),
    }];
    let mut recovered = recovery::recover(journal, &RealDisk);
    assert_eq!(recovered.staged, []);
    recovery::clean_up(&mut recovered);
    assert_eq!(recovered.kept_staged, []);
    assert_eq!(scratch.entries(), Vec::<String>::new());
}

const TAKEN_NAME: &str = "SPLOT_STUDIO_TEST_TAKEN_NAME";

/// A file that already has the temporary name is not Studio's: the writer
/// keeps it, forgets its record and takes a new name.
#[test]
fn a_taken_temporary_name_is_kept_and_its_record_forgotten() -> TestResult {
    // Alone in a child process, no other test moves the name counter.
    if std::env::var_os(TAKEN_NAME).is_none() {
        let child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "publish::tests::a_taken_temporary_name_is_kept_and_its_record_forgotten",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(TAKEN_NAME, "1")
            .output()?;
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return Ok(());
    }
    let scratch = Scratch::new("publish-taken-name");
    let writer = writer(&scratch.0)?;
    let staging = writer.staging();
    let next = NEXT_FILE.load(Ordering::Relaxed);
    let name = |k: u64| scratch.path(&format!(".report.txt.{}n{k}.partial", std::process::id()));
    let taken: Vec<PathBuf> = (next..next + 8).map(name).collect();
    for file in &taken {
        fs::write(file, b"not Studio's")?;
    }
    let stage = Stage::create(&scratch.path("report.txt"), Some(&staging))?;
    assert_eq!(stage.partial, name(next + 8));
    let recorded = staged_on_disk(&scratch.0).unwrap_or_default();
    assert_eq!(
        recorded
            .iter()
            .map(|file| &file.partial)
            .collect::<Vec<_>>(),
        [&WirePath::from_path(&stage.partial)]
    );
    drop(stage);
    writer.flush();
    for file in &taken {
        assert_eq!(fs::read(file)?, b"not Studio's");
    }
    assert_eq!(staged_on_disk(&scratch.0), Some(Vec::new()));
    Ok(())
}

#[test]
fn a_250_byte_destination_name_is_published() -> TestResult {
    let scratch = Scratch::new("publish-long-name");
    let writer = writer(&scratch.0)?;
    let staging = writer.staging();
    let name = format!("{}.txt", "r".repeat(246));
    assert_eq!(name.len(), 250);
    let saved = new_file(&scratch.path(&name), b"statistics", Some(&staging))?;
    assert_eq!(saved.say("Saved."), "Saved.");
    writer.flush();
    assert_eq!(fs::read(scratch.path(&name))?, b"statistics");
    assert_eq!(staged_on_disk(&scratch.0), Some(Vec::new()));
    Ok(())
}

/// Startup removes a temporary file of a long name in the new, bounded
/// form and in the old form with the full name, which an older journal
/// names.
#[test]
fn startup_removes_both_forms_of_a_long_temporary_name() -> TestResult {
    let scratch = Scratch::new("publish-long-recovery");
    let name = format!("{}.txt", "r".repeat(196));
    let mut new_form = partial_prefix(std::ffi::OsStr::new(&name));
    new_form.push("1n0.partial");
    let new_form = scratch.0.join(new_form);
    let old_form = scratch.path(&format!(".{name}.a1.partial"));
    assert_ne!(new_form, old_form);
    let mut journal = journal::snapshot(1, INITIAL_SETTINGS.into(), &[], JournalView::default());
    for partial in [&new_form, &old_form] {
        fs::write(partial, b"bytes")?;
        journal.staged.push(StagedFile {
            partial: WirePath::from_path(partial),
            destination: WirePath::from_path(&scratch.path(&name)),
        });
    }
    let mut recovered = recovery::recover(journal, &RealDisk);
    recovery::clean_up(&mut recovered);
    assert_eq!(recovered.kept_staged, []);
    assert_eq!(scratch.entries(), Vec::<String>::new());
    Ok(())
}

const KILLED_WRITER: &str = "SPLOT_STUDIO_TEST_KILLED_WRITER";
const READY: &str = "u125-staged-and-written";

/// The child process of the test below: it stages and writes two reports
/// with a journal in `dir`, says so, and waits to be killed.
fn stage_and_wait(dir: &Path) -> TestResult {
    let writer = writer(dir)?;
    let staging = writer.staging();
    let mut new = Stage::create(&dir.join("report.txt"), Some(&staging))?;
    new.write(b"new report", File::sync_all)?;
    let mut over = Stage::create(&dir.join("existing.txt"), Some(&staging))?;
    over.write(b"replacement", File::sync_all)?;
    println!("{READY}");
    io::stdout().flush()?;
    loop {
        std::thread::park();
    }
}

/// The writer process dies between the write and the publication of its
/// temporary files. The next start removes them and nothing else.
#[test]
fn a_killed_writer_leaves_only_temporary_files_that_startup_removes() -> TestResult {
    if let Some(dir) = std::env::var_os(KILLED_WRITER) {
        return stage_and_wait(Path::new(&dir));
    }
    let scratch = Scratch::new("killed-writer");
    fs::write(scratch.path("existing.txt"), b"existing")?;
    fs::write(scratch.path("source.ivf"), b"source")?;
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "publish::tests::a_killed_writer_leaves_only_temporary_files_that_startup_removes",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(KILLED_WRITER, &scratch.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().ok_or("no child output")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let ready = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .any(|line| line.contains(READY));
        let _ = tx.send(ready);
    });
    let ready = rx.recv_timeout(Duration::from_secs(60));
    child.kill()?;
    child.wait()?;
    assert_eq!(ready, Ok(true), "the writer did not get ready");

    let partials = |scratch: &Scratch| {
        scratch
            .entries()
            .into_iter()
            .filter(|name| name.ends_with(".partial"))
            .count()
    };
    assert_eq!(partials(&scratch), 2, "{:?}", scratch.entries());
    let Loaded::Found(journal) = journal::load(&scratch.path(FILE_NAME)) else {
        return Err("the journal does not load".into());
    };
    assert_eq!(journal.staged.len(), 2);
    let mut recovered = recovery::recover(journal, &RealDisk);
    recovery::clean_up(&mut recovered);
    assert_eq!(recovered.kept_staged, []);
    assert_eq!(scratch.entries(), ["existing.txt", FILE_NAME, "source.ivf"]);
    assert_eq!(fs::read(scratch.path("existing.txt"))?, b"existing");
    assert_eq!(fs::read(scratch.path("source.ivf"))?, b"source");
    Ok(())
}

#[test]
fn startup_leaves_a_recorded_path_alone_unless_it_is_the_temporary_file() -> TestResult {
    let scratch = Scratch::new("staged-rules");
    let staged = |partial: &Path, destination: &str| StagedFile {
        partial: WirePath::from_path(partial),
        destination: WirePath::from_path(&scratch.path(destination)),
    };
    let ours = scratch.path(".report.txt.a1.partial");
    let user = scratch.path("notes.txt");
    let other_folder = scratch.path("sub");
    fs::create_dir(&other_folder)?;
    let outside = other_folder.join(".report.txt.b2.partial");
    for file in [&ours, &user, &outside] {
        fs::write(file, b"bytes")?;
    }
    // A symbolic link with the temporary name, where the system makes one.
    #[cfg(unix)]
    let link = {
        let link = scratch.path(".linked.txt.c3.partial");
        std::os::unix::fs::symlink(&user, &link)?;
        Some(link)
    };
    #[cfg(not(unix))]
    let link: Option<PathBuf> = None;
    let files = [
        staged(&ours, "report.txt"),
        staged(&user, "report.txt"),
        staged(&outside, "report.txt"),
    ]
    .into_iter()
    .chain(link.iter().map(|link| staged(link, "linked.txt")))
    .collect();
    let mut journal = journal::snapshot(1, INITIAL_SETTINGS.into(), &[], JournalView::default());
    journal.staged = files;
    let mut recovered = recovery::recover(journal, &RealDisk);
    recovery::clean_up(&mut recovered);
    assert!(!ours.exists());
    assert_eq!(fs::read(&user)?, b"bytes");
    assert_eq!(fs::read(&outside)?, b"bytes");
    if let Some(link) = &link {
        assert!(fs::symlink_metadata(link)?.is_symlink());
    }
    let kept: Vec<PathBuf> = [user, outside].into_iter().chain(link).collect();
    let kept_paths: Vec<_> = recovered
        .kept_staged
        .iter()
        .filter_map(|fate| match fate {
            crate::queue::PartialFate::Kept { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(kept_paths, kept);
    Ok(())
}

#[test]
fn failed_write_or_final_sync_never_publishes_a_report() -> TestResult {
    let scratch = Scratch::new("report-write-failure");
    let destination = scratch.path("report.html");
    {
        let mut stage = Stage::create(&destination, None)?;
        stage.file = Some(File::open(&stage.partial)?);
        assert!(stage.write(b"report", File::sync_all).is_err());
    }
    assert_eq!(scratch.entries(), Vec::<String>::new());
    let result = publish_with(&destination, None, b"report", |file| {
        assert_eq!(file.metadata()?.len(), 6);
        Err(io::Error::other("sync failed"))
    });
    assert_eq!(result.map_err(|e| e.to_string()), Err("sync failed".into()));
    assert_eq!(scratch.entries(), Vec::<String>::new());
    Ok(())
}

#[cfg(unix)]
#[test]
fn temporary_and_published_files_are_private_from_creation() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let scratch = Scratch::new("publish-private");
    let path = scratch.0.join("report.json");
    publish_with(&path, None, b"report", |file| {
        assert_eq!(file.metadata()?.permissions().mode() & 0o077, 0);
        file.sync_all()
    })?;
    assert_eq!(fs::metadata(path)?.permissions().mode() & 0o077, 0);
    Ok(())
}
