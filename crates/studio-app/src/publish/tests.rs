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
fn nothing_is_written_when_the_record_cannot_be_saved() -> TestResult {
    let scratch = Scratch::new("publish-unrecorded");
    let data = scratch.path("data");
    fs::create_dir(&data)?;
    let writer = writer(&data)?;
    // The journal can no longer be replaced: its folder is gone.
    fs::remove_dir_all(&data)?;
    let staging = writer.staging();
    let report = scratch.path("report.txt");
    let failed = new_file(&report, b"statistics", Some(&staging));
    assert!(
        failed
            .as_ref()
            .is_err_and(|error| error.to_string().contains("journal")),
        "{failed:?}"
    );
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
    new.write(b"new report")?;
    let mut over = Stage::create(&dir.join("existing.txt"), Some(&staging))?;
    over.write(b"replacement")?;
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
