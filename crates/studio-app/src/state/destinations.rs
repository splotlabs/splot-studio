// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Destination checks: whether something exists at the destination of each
//! file that can still start, and the free numbered name that a new or
//! retried file gets. The window thread never reads the disk:
//! [`Effect::CheckDestinations`] asks for a [`DestinationCheck`] on another
//! thread, and [`Intent::DestinationsChecked`](super::Intent) brings the
//! answer back. Each check has a number. Only the answer to the newest check
//! counts, and only for a file whose destination did not change meanwhile.
//!
//! Convert waits for an answer to a check sent after it was pressed, and the
//! run starts a file only when a check sent after the run could start it
//! confirmed its destination. The engine refuses to replace a file either
//! way; the check only says so earlier.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use studio_domain::job::WirePath;

use super::{AppState, Effect, Update};
use crate::queue::{Item, ItemId, ItemState};
use crate::recovery::Disk;
use crate::source::numbered;

/// How far numbered alternatives go: `clip (2).ivf` … `clip (999).ivf`.
const MAX_NUMBERED: u32 = 999;

/// One destination that a check looks at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// The file it is for.
    pub item: ItemId,
    /// The destination, or the name that the file wants.
    pub path: PathBuf,
    /// Choose the first numbered name from `path` that no file and no other
    /// item uses.
    pub rename: bool,
}

/// What a check looks at. The window thread makes it; [`Self::run`] reads
/// the disk on another thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DestinationCheck {
    /// The files that can still start, in list order.
    pub queries: Vec<Query>,
    /// The destinations of the other items. A new name never takes one.
    pub reserved: Vec<PathBuf>,
}

/// The answer for one [`Query`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The file it is for.
    pub item: ItemId,
    /// The path of the query.
    pub asked: PathBuf,
    /// The destination: `asked`, or the name that the check chose.
    pub path: PathBuf,
    /// Something exists at `path`, a dangling symlink included.
    pub exists: bool,
}

impl DestinationCheck {
    /// Reads `disk` for each query, in list order: a name chosen for one
    /// file is taken for the files after it. A slow or network disk can
    /// take long, so never call it on the window thread.
    #[must_use]
    pub fn run(&self, disk: &dyn Disk) -> Vec<Checked> {
        let mut taken = self.reserved.clone();
        self.queries
            .iter()
            .map(|query| {
                let path = if query.rename {
                    let path = first_free(&query.path, |p| {
                        taken.iter().any(|t| t == p) || disk.exists(p)
                    });
                    taken.push(path.clone());
                    path
                } else {
                    query.path.clone()
                };
                Checked {
                    item: query.item,
                    asked: query.path.clone(),
                    exists: disk.exists(&path),
                    path,
                }
            })
            .collect()
    }
}

/// `wanted`, or the first numbered alternative that is not `taken`. If all
/// are taken, `wanted` itself (and the engine will refuse it).
pub(super) fn first_free(wanted: &Path, taken: impl Fn(&Path) -> bool) -> PathBuf {
    if !taken(wanted) {
        return wanted.to_path_buf();
    }
    (2..=MAX_NUMBERED)
        .map(|n| numbered(wanted, n))
        .find(|p| !taken(p))
        .unwrap_or_else(|| wanted.to_path_buf())
}

/// What the state knows about destination checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Checks {
    /// The number of the last check sent.
    sent: u64,
    /// The check whose answer counts, with its number.
    in_flight: Option<(u64, DestinationCheck)>,
    /// An intent may have changed the disk or the queue: check again.
    pub(super) refresh: bool,
    /// The names that a check chooses from, by file.
    names: BTreeMap<ItemId, PathBuf>,
    /// The destination that a check last looked at for each file, with the
    /// number of that check.
    confirmed: BTreeMap<ItemId, (PathBuf, u64)>,
    /// Convert waits for an answer to a check with a larger number.
    convert: Option<u64>,
    /// The next file of the run starts only when a check with a larger
    /// number confirmed its destination.
    start_after: u64,
    /// The run waits for an answer to a check with a larger number to start
    /// its next file.
    start: Option<u64>,
    /// Why the last check could not run.
    failure: Option<String>,
}

impl Checks {
    /// The number of the last check sent.
    pub(super) const fn sent(&self) -> u64 {
        self.sent
    }

    /// Convert waits for a check.
    pub(super) const fn convert_waits(&self) -> bool {
        self.convert.is_some()
    }

    /// Why the last check could not run.
    pub(super) fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }

    /// Forgets the file `id`.
    pub(super) fn remove(&mut self, id: ItemId) {
        self.names.remove(&id);
        self.confirmed.remove(&id);
    }

    /// The next file of the run starts only when a check after `after`
    /// confirmed its destination.
    pub(super) const fn start_after(&mut self, after: u64) {
        self.start_after = after;
    }

    /// The number that [`Self::start_after`] set.
    pub(super) const fn started_after(&self) -> u64 {
        self.start_after
    }

    /// The run waits for an answer to a check after `after` to start a file.
    pub(super) const fn wait_to_start(&mut self, after: Option<u64>) {
        self.start = after;
    }
}

impl AppState {
    /// A file that a check looks at: one that is not converting or
    /// converted.
    fn checked(item: &Item) -> bool {
        !item.state.is_active() && item.state != ItemState::Completed
    }

    /// `wanted`, or the first numbered alternative that no item other than
    /// `id` uses. Only a check looks at the disk.
    pub(super) fn unique(&self, wanted: &Path, id: ItemId) -> PathBuf {
        first_free(wanted, |p| {
            self.items
                .iter()
                .any(|i| i.id != id && i.destination.path == p)
        })
    }

    /// The destination of file `id` for now, from `wanted`. The next check
    /// chooses the name that no file uses either.
    pub(super) fn name(&mut self, id: ItemId, wanted: PathBuf) -> PathBuf {
        let path = self.unique(&wanted, id);
        self.checks.names.insert(id, wanted);
        path
    }

    /// The file `id` keeps its destination: no check renames it.
    pub(super) fn keep_name(&mut self, id: ItemId) {
        self.checks.names.remove(&id);
    }

    /// A check confirmed the current destination of `item`, and it was sent
    /// after check number `after`.
    pub(super) fn confirmed_after(&self, item: &Item, after: u64) -> bool {
        !self.checks.names.contains_key(&item.id)
            && self
                .checks
                .confirmed
                .get(&item.id)
                .is_some_and(|(path, id)| *path == item.destination.path && *id > after)
    }

    /// Whether the window waits for a destination check: Convert or the
    /// next start of the run waits for one, or a file waits for its name.
    #[must_use]
    pub fn checks_destinations(&self) -> bool {
        self.checks.convert.is_some()
            || self.checks.start.is_some()
            || self
                .items
                .iter()
                .any(|i| Self::checked(i) && self.checks.names.contains_key(&i.id))
    }

    fn destination_check(&self) -> DestinationCheck {
        let mut check = DestinationCheck::default();
        for item in &self.items {
            let checked = Self::checked(item);
            if let Some(wanted) = self.checks.names.get(&item.id).filter(|_| checked) {
                check.queries.push(Query {
                    item: item.id,
                    path: wanted.clone(),
                    rename: true,
                });
            } else {
                check.reserved.push(item.destination.path.clone());
                if checked {
                    check.queries.push(Query {
                        item: item.id,
                        path: item.destination.path.clone(),
                        rename: false,
                    });
                }
            }
        }
        check
    }

    /// Sends a check when one is due: after an intent that may have
    /// changed something, for a name to choose, or for Convert or a start
    /// that waits for a newer answer. A check in flight for the same files
    /// answers for a refresh. After a check that could not run, only a new
    /// intent or a new wait tries again.
    pub(super) fn send_check(&mut self, update: &mut Update) {
        let refresh = std::mem::take(&mut self.checks.refresh);
        let after = self.checks.convert.max(self.checks.start);
        let check = self.destination_check();
        let due = match &self.checks.in_flight {
            Some((id, sent)) => *sent != check || after.is_some_and(|after| *id <= after),
            None if self.checks.failure.is_some() => refresh || after.is_some(),
            None => refresh || after.is_some() || check.queries.iter().any(|q| q.rename),
        };
        if !due {
            return;
        }
        if check.queries.is_empty() {
            self.checks.in_flight = None;
            return;
        }
        self.checks.sent += 1;
        let id = self.checks.sent;
        self.checks.in_flight = Some((id, check.clone()));
        update.effects.push(Effect::CheckDestinations { id, check });
    }

    /// Convert: it waits for an answer to a check sent from now on.
    pub(super) fn request_convert(&mut self) {
        if self.run.is_some() || self.confirmation.is_some() {
            return;
        }
        self.checks.convert.get_or_insert(self.checks.sent);
        self.convert_when_checked();
    }

    /// Converts when a check newer than Convert looked at every file.
    fn convert_when_checked(&mut self) {
        let Some(after) = self.checks.convert else {
            return;
        };
        let checked = self
            .items
            .iter()
            .filter(|i| Self::checked(i))
            .all(|i| self.confirmed_after(i, after));
        if checked {
            self.checks.convert = None;
            self.convert(after);
        }
    }

    /// The answer to check `id`. Returns whether the state may have
    /// changed or waits for more.
    pub(super) fn destinations_checked(
        &mut self,
        id: u64,
        result: Result<Vec<Checked>, String>,
    ) -> bool {
        if self
            .checks
            .in_flight
            .as_ref()
            .is_none_or(|(sent, _)| *sent != id)
        {
            return false;
        }
        self.checks.in_flight = None;
        // Convert or the run may go on now.
        let mut changed = self.checks.convert.is_some() || self.checks.start.is_some();
        match result {
            Ok(answers) => {
                changed |= self.checks.failure.take().is_some();
                for answer in answers {
                    changed |= self.take_answer(id, answer);
                }
                self.convert_when_checked();
            }
            Err(why) => {
                // Nothing waits for a check that cannot run; Convert tries again.
                self.checks.failure = Some(why);
                self.checks.convert = None;
                if self.checks.start.is_some() {
                    self.pause_after_current();
                }
                changed = true;
            }
        }
        changed || self.checks_destinations()
    }

    /// Records one answer of check `id`, unless the file changed since the
    /// check was sent. Returns whether the file changed.
    fn take_answer(&mut self, id: u64, answer: Checked) -> bool {
        let wanted = self.checks.names.get(&answer.item);
        let renamed = wanted == Some(&answer.asked);
        // Another item took the name meanwhile: the next check chooses again.
        let collides = self
            .items
            .iter()
            .any(|i| i.id != answer.item && i.destination.path == answer.path);
        let Some(item) = self
            .items
            .iter_mut()
            .find(|i| i.id == answer.item && Self::checked(i))
        else {
            return false;
        };
        let current = if wanted.is_some() {
            renamed && !collides
        } else {
            item.destination.path == answer.asked
        };
        if !current {
            return false;
        }
        if renamed {
            self.checks.names.remove(&answer.item);
        }
        let changed =
            item.destination.path != answer.path || item.destination.exists != answer.exists;
        if let Some(submission) = &mut item.submitted {
            submission.job.destination = WirePath::from_path(&answer.path);
        }
        item.destination.exists = answer.exists;
        item.destination.path.clone_from(&answer.path);
        self.checks.confirmed.insert(answer.item, (answer.path, id));
        changed
    }
}
