// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The disk work of the Encode files, each on its own thread: the size of a
//! probed source and the removal of a temporary file that a lost worker
//! left. A slow or network disk must not stop the window.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use super::{Outcome, Route, Session};
use crate::engine::Delivery;
use crate::queue::ItemId;
use crate::recovery::{self, Disk};
use crate::state::Intent;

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
        thread::Builder::new()
            .name(name.into())
            .spawn(move || post(route, work(&*disk)))
            .map(drop)
    }

    /// Reads the size of the source of probe `id` for its row. The answer
    /// comes back on [`Route::SourceSize`]. The engine reads the rest.
    pub(super) fn read_source_size(&self, id: u64, path: PathBuf, pending: &mut VecDeque<Intent>) {
        let read = self.on_disk_thread("source-size", Route::SourceSize(id), move |disk| {
            Delivery::Fingerprint(disk.fingerprint(&path))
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
        let Delivery::Fingerprint(found) = delivery else {
            return Outcome::nothing();
        };
        let size = found.map(|fingerprint| fingerprint.len);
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
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use studio_domain::job::SourceFingerprint;

    use crate::activity::Changed;
    use crate::engine::Delivery;
    use crate::queue::ItemState;
    use crate::recovery::{Disk, Kind};
    use crate::session::{Route, Session};
    use crate::state::{AppState, Intent};
    use crate::testing::abs;
    use crate::workspace::Workspace;

    /// A disk without files whose size reads do not answer until the test
    /// lets them, as a network path that does not answer for a while. A
    /// read on the window thread would answer after the timeout, too late.
    struct HeldSizes(Mutex<Receiver<()>>);

    impl Disk for HeldSizes {
        fn kind(&self, _: &Path) -> Kind {
            Kind::Missing
        }

        fn fingerprint(&self, _: &Path) -> Option<SourceFingerprint> {
            let _ = self
                .0
                .lock()
                .map(|release| release.recv_timeout(Duration::from_secs(10)));
            Some(SourceFingerprint {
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
        let stale = Delivery::Fingerprint(Some(SourceFingerprint {
            len: 1,
            modified: None,
        }));
        let outcome = session.deliver(route, stale, Instant::now());
        assert_eq!(outcome.changed, Changed::Nothing);
        assert_eq!(session.state(), &before);
    }
}
