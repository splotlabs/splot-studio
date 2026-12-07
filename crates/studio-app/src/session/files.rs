// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The disk work of the Encode files and the reports, each on its own
//! thread: the size of a probed source, the removal of a temporary file that
//! a lost worker left, and the removal of the temporary file of a report
//! that did not end. A slow or network disk must not stop the window.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use super::{Changed, Outcome, Route, Session};
use crate::engine::Delivery;
use crate::queue::{ItemId, PartialFate};
use crate::recovery::{self, Disk};
use crate::state::Intent;

/// The temporary report files whose removal runs on other threads. The
/// journal keeps each until its answer, so that the next start removes a
/// file that the app did not.
#[derive(Default)]
pub(super) struct ReportCleanups {
    pending: Vec<ReportCleanup>,
    made: u64,
}

struct ReportCleanup {
    number: u64,
    partial: PathBuf,
    destination: PathBuf,
    /// The notice that the text about a kept file completes.
    notice: Option<Notice>,
}

/// The notice of the section of a report, as it was when the cleanup
/// started. The text about a kept file completes it only if it is the same
/// when the answer comes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Notice {
    /// The validation notice in Jobs.
    Validation(Option<String>),
    /// The notice of the metrics section in Compare.
    Metrics(Option<String>),
}

impl ReportCleanups {
    /// Each pending file with its destination.
    pub(super) fn files(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.pending
            .iter()
            .map(|cleanup| (cleanup.partial.as_path(), cleanup.destination.as_path()))
    }
}

impl Session {
    /// Runs `work` on the session's disk on a thread named `name`, and posts
    /// its answer on `route`.
    pub(super) fn on_disk_thread(
        &self,
        name: &str,
        route: Route,
        work: impl FnOnce(&dyn Disk) -> Delivery + Send + 'static,
    ) -> io::Result<()> {
        let post = Arc::clone(&self.post);
        let disk = Arc::clone(&self.disk);
        crate::file_task::thread()
            .name(name.into())
            .spawn(move || post(route, work(&*disk)))
            .map(drop)
    }

    /// Reads the size of the source of probe `id` for its row. The answer
    /// comes back on [`Route::SourceSize`]. The engine reads the rest.
    pub(super) fn read_source_size(&self, id: u64, path: PathBuf, pending: &mut VecDeque<Intent>) {
        let read = self.on_disk_thread("source-size", Route::SourceSize(id), move |disk| {
            Delivery::Fingerprint(disk.fingerprint(&path), None)
        });
        if read.is_err() {
            // The row shows no size, as for a size that cannot be read.
            pending.push_back(Intent::SourceSizeRead { id, size: None });
        }
    }

    /// The size read of probe `id` answered.
    pub(super) fn source_size_read(
        &mut self,
        id: u64,
        delivery: &Delivery,
        now: Instant,
    ) -> Outcome {
        let Delivery::Fingerprint(found, _) = delivery else {
            return Outcome::nothing();
        };
        let size = found.file().map(|fingerprint| fingerprint.len);
        self.dispatch(Intent::SourceSizeRead { id, size }, now)
    }

    /// Removes `partial`, a temporary file of `destination` that the lost
    /// worker of `item` left, if the cleanup rule allows it. The answer
    /// comes back on [`Route::PartialCleaned`].
    pub(super) fn clean_partial(&self, item: ItemId, partial: PathBuf, destination: PathBuf) {
        let cleaned = self.on_disk_thread(
            "partial-cleanup",
            Route::PartialCleaned(item),
            move |disk| {
                let fate = recovery::remove_partial_on(&partial, &destination, disk);
                Delivery::PartialCleaned { partial, fate }
            },
        );
        if let Err(error) = cleaned {
            // The file stays pending: the row says that it may remain, and
            // the next start removes it from the journal record.
            eprintln!(
                "{}: could not start the cleanup of a temporary file: {error}",
                crate::APP_NAME
            );
        }
    }

    /// The cleanup of a temporary file of `item` answered.
    pub(super) fn partial_cleaned(
        &mut self,
        item: ItemId,
        delivery: Delivery,
        now: Instant,
    ) -> Outcome {
        let Delivery::PartialCleaned { partial, fate } = delivery else {
            return Outcome::nothing();
        };
        self.dispatch(
            Intent::PartialCleaned {
                item,
                partial,
                fate,
            },
            now,
        )
    }

    /// Removes `partial`, the temporary file of an unfinished report at
    /// `destination`, if the cleanup rule allows it. The answer comes back on
    /// [`Route::ReportCleaned`]. If Studio keeps the file and the notice of
    /// the section is still `notice`, the notice then says so.
    pub(super) fn clean_report_partial(
        &mut self,
        (partial, destination): (PathBuf, PathBuf),
        notice: Option<Notice>,
    ) {
        self.report_cleanups.made += 1;
        let number = self.report_cleanups.made;
        let (file, folder) = (partial.clone(), destination.clone());
        let cleaned = self.on_disk_thread(
            "report-cleanup",
            Route::ReportCleaned(number),
            move |disk| {
                let fate = recovery::remove_partial_on(&file, &folder, disk);
                Delivery::PartialCleaned {
                    partial: file,
                    fate,
                }
            },
        );
        if let Err(error) = &cleaned {
            // The journal keeps the file, and shutdown or the next start
            // removes it.
            eprintln!(
                "{}: could not start the cleanup of a temporary report: {error}",
                crate::APP_NAME
            );
        }
        self.report_cleanups.pending.push(ReportCleanup {
            number,
            partial,
            destination,
            notice: notice.filter(|_| cleaned.is_ok()),
        });
    }

    /// The removal of the temporary report of cleanup `number` answered.
    pub(super) fn report_cleaned(&mut self, number: u64, delivery: Delivery) -> Outcome {
        let Delivery::PartialCleaned { fate, .. } = delivery else {
            return Outcome::nothing();
        };
        let pending = &mut self.report_cleanups.pending;
        let Some(at) = pending.iter().position(|cleanup| cleanup.number == number) else {
            return Outcome::nothing();
        };
        let cleanup = pending.remove(at);
        self.persist_staged();
        let (PartialFate::Kept { path, reason }, Some(notice)) = (fate, cleanup.notice) else {
            return Outcome::nothing();
        };
        let kept =
            |before: Option<String>| crate::present::kept_report(before.as_deref(), &path, &reason);
        match notice {
            Notice::Validation(before) if self.batch.notice == before => {
                self.batch.notice = Some(kept(before));
                Outcome {
                    changed: Changed::Phase,
                    ..Outcome::nothing()
                }
            }
            Notice::Metrics(before) if self.metrics.notice() == before.as_deref() => {
                self.metrics.report_kept(kept(before));
                Outcome {
                    compare: self.metrics.take_dirty(),
                    ..Outcome::nothing()
                }
            }
            _ => Outcome::nothing(),
        }
    }

    /// Removes on this thread the temporary report files that are still
    /// recorded. Only shutdown does this. The journal keeps each file that
    /// Studio keeps, so that the next start reports it.
    pub(super) fn clean_reports_now(&mut self) {
        let ended = [self.batch.take_partial(), self.metrics.take_partial()]
            .into_iter()
            .flatten()
            .map(|(partial, destination)| ReportCleanup {
                number: 0,
                partial,
                destination,
                notice: None,
            });
        let mut files: Vec<_> = self
            .report_cleanups
            .pending
            .drain(..)
            .chain(ended)
            .collect();
        files.retain(|file| {
            matches!(
                recovery::remove_partial_on(&file.partial, &file.destination, &*self.disk),
                PartialFate::Kept { .. }
            )
        });
        self.report_cleanups.pending = files;
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::Path;
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use crate::recovery::FileState;

    use studio_domain::job::{SourceFingerprint, WirePath};

    use crate::activity::Changed;
    use crate::engine::Delivery;
    use crate::journal::StagedFile;
    use crate::queue::{ItemState, PartialFate};
    use crate::recovery::{Disk, Kind, RealDisk};
    use crate::session::files::Notice;
    use crate::session::{Outcome, Route, Session};
    use crate::state::{AppState, Intent};
    use crate::testing::{Scratch, abs};
    use crate::workspace::Workspace;

    /// A disk without files whose size reads do not answer until the test
    /// lets them, as a network path that does not answer for a while. A
    /// read on the window thread would answer after the timeout, too late.
    struct HeldSizes(Mutex<Receiver<()>>);

    impl Disk for HeldSizes {
        fn kind(&self, _: &Path) -> Kind {
            Kind::Missing
        }

        fn fingerprint(&self, _: &Path) -> FileState {
            let _ = self
                .0
                .lock()
                .map(|release| release.recv_timeout(Duration::from_secs(10)));
            FileState::File(SourceFingerprint {
                len: 4096,
                modified: None,
            })
        }
    }

    #[test]
    fn intents_keep_working_while_a_size_read_waits() {
        let (release, held) = mpsc::channel();
        let (sent, answers) = mpsc::channel();
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(move |route, delivery| {
                let _ = sent.send((route, delivery));
            }),
            None,
        )
        .with_disk(Arc::new(HeldSizes(Mutex::new(held))));
        // Delivers what arrived and the destination checks; keeps back the
        // size answers.
        let mut sizes = Vec::new();
        let settle = |session: &mut Session, sizes: &mut Vec<(Route, Delivery)>| {
            loop {
                let next = if session.state().checks_destinations() {
                    Some(
                        answers
                            .recv_timeout(Duration::from_secs(30))
                            .unwrap_or_else(|e| unreachable!("{e}")),
                    )
                } else {
                    answers.try_recv().ok()
                };
                match next {
                    Some((route @ Route::SourceSize(_), delivery)) => sizes.push((route, delivery)),
                    Some((route, delivery)) => {
                        let _ = session.deliver(route, delivery, Instant::now());
                    }
                    None => return,
                }
            }
        };
        let _ = session.dispatch(Intent::FilesOpened(vec![abs("/m/a.y4m")]), Instant::now());
        settle(&mut session, &mut sizes);
        // Without an engine the probe fails at once; the size still waits.
        assert_eq!(session.state().items()[0].state(), ItemState::Unreadable);
        for intent in [
            Intent::PresetEdited(3),
            Intent::RowSelected(0),
            Intent::WorkspaceRequested(Workspace::Analyze),
            Intent::WorkspaceRequested(Workspace::Encode),
        ] {
            let _ = session.dispatch(intent, Instant::now());
            settle(&mut session, &mut sizes);
        }
        assert_eq!(session.state().settings().preset.get(), 3);
        assert_eq!(session.state().items()[0].size(), None);
        assert!(sizes.is_empty(), "the disk has not answered: {sizes:?}");

        let _ = release.send(());
        let (route, delivery) = loop {
            match answers.recv_timeout(Duration::from_secs(30)) {
                Ok(answer @ (Route::SourceSize(_), _)) => break answer,
                Ok((route, delivery)) => {
                    let _ = session.deliver(route, delivery, Instant::now());
                }
                Err(e) => unreachable!("{e}"),
            }
        };
        let outcome = session.deliver(route, delivery, Instant::now());
        assert_eq!(outcome.changed, Changed::Phase);
        assert_eq!(session.state().items()[0].size(), Some(4096));
        // An answer that no longer counts changes nothing.
        let before = session.state().clone();
        let stale = Delivery::Fingerprint(
            FileState::File(SourceFingerprint {
                len: 1,
                modified: None,
            }),
            None,
        );
        let outcome = session.deliver(route, stale, Instant::now());
        assert_eq!(outcome.changed, Changed::Nothing);
        assert_eq!(session.state(), &before);
    }

    /// The real disk, except that a question about a temporary file waits
    /// until the test lets it go on, as a network path that does not answer.
    /// A cleanup on the window thread would go on after the timeout, too
    /// late.
    struct HeldPartials(Mutex<Receiver<()>>);

    impl Disk for HeldPartials {
        fn kind(&self, path: &Path) -> Kind {
            if path.extension().is_some_and(|e| e == "partial") {
                let _ = self
                    .0
                    .lock()
                    .map(|release| release.recv_timeout(Duration::from_secs(10)));
            }
            RealDisk.kind(path)
        }
    }

    #[test]
    fn intents_keep_working_while_a_report_cleanup_waits_and_a_late_answer_changes_nothing()
    -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("report-cleanup-held");
        let destination = scratch.path("report.json");
        let partial = scratch.path(".report.json.abcdef.partial");
        let folder = scratch.path(".report.json.123456.partial");
        fs::write(&partial, b"incomplete report")?;
        fs::create_dir(&folder)?;
        let (release, held) = mpsc::channel();
        let (sent, answers) = mpsc::channel();
        let mut session = Session::new(
            AppState::default(),
            Err("No engine in this test.".into()),
            Arc::new(move |route, delivery| {
                let _ = sent.send((route, delivery));
            }),
            None,
        )
        .with_disk(Arc::new(HeldPartials(Mutex::new(held))));
        let answer = |session: &mut Session| -> Result<Outcome, Box<dyn Error>> {
            release.send(())?;
            let (route, delivery) = answers.recv_timeout(Duration::from_secs(30))?;
            assert!(matches!(route, Route::ReportCleaned(_)), "{route:?}");
            Ok(session.deliver(route, delivery, Instant::now()))
        };

        session.clean_report_partial((partial.clone(), destination.clone()), None);
        for intent in [
            Intent::PresetEdited(3),
            Intent::WorkspaceRequested(Workspace::Analyze),
            Intent::WorkspaceRequested(Workspace::Encode),
        ] {
            let _ = session.dispatch(intent, Instant::now());
        }
        assert_eq!(session.state().settings().preset.get(), 3);
        assert!(partial.is_file());
        // The journal keeps the file until the answer.
        assert_eq!(
            session.engine_staged(),
            [StagedFile {
                partial: WirePath::from_path(&partial),
                destination: WirePath::from_path(&destination),
            }]
        );
        let _ = answer(&mut session)?;
        assert!(!partial.exists());
        assert_eq!(session.engine_staged(), []);

        // A kept file completes the notice of the stopped validation worker.
        let stopped = "The validation worker stopped. exit status: 9";
        let notice = || Some(Notice::Validation(Some(stopped.to_owned())));
        session.batch.notice = Some(stopped.to_owned());
        session.clean_report_partial((folder.clone(), destination.clone()), notice());
        assert_eq!(answer(&mut session)?.changed, Changed::Phase);
        assert_eq!(
            session.batch.notice,
            Some(format!(
                "{stopped} Studio kept the temporary report at {} because it is a folder.",
                folder.display()
            ))
        );

        // An answer after the notice changed, and a repeated answer, change
        // nothing.
        session.batch.notice = Some(stopped.to_owned());
        session.clean_report_partial((folder.clone(), destination), notice());
        session.batch.notice = Some("A later notice.".to_owned());
        assert_eq!(answer(&mut session)?.changed, Changed::Nothing);
        assert_eq!(session.batch.notice.as_deref(), Some("A later notice."));
        let repeated = Delivery::PartialCleaned {
            partial: folder.clone(),
            fate: PartialFate::Gone,
        };
        let outcome = session.deliver(Route::ReportCleaned(3), repeated, Instant::now());
        assert_eq!(outcome.changed, Changed::Nothing);
        assert_eq!(session.engine_staged(), []);
        assert!(folder.is_dir());
        Ok(())
    }
}
