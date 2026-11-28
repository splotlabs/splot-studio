// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The queue side of an experiment: its source, its trial jobs and their
//! run. Each trial is an ordinary item with a frozen submission. The run
//! that starts them leaves every other item alone.

use std::path::{Path, PathBuf};

use studio_domain::job::{JobSpec, SourceFacts, WirePath};
use studio_domain::trace::TraceRequest;

use super::AppState;
use crate::queue::{Item, ItemId, ItemState, Submission, Transition};
use crate::recovery::Disk;

/// An action on the items of an experiment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trials {
    /// Queue these trial jobs for the selected source and run them. Each
    /// keeps its settings and gets a free destination.
    Queue(Vec<JobSpec>),
    /// Run the trial items that still wait.
    Run(Vec<ItemId>),
    /// Remove the trial items that have not started.
    Drop(Vec<ItemId>),
}

impl AppState {
    /// The selected source for a new experiment and its checked facts, or
    /// why there is none.
    ///
    /// # Errors
    /// The reason, for the user.
    pub fn experiment_source(&self) -> Result<(&Item, &SourceFacts), &'static str> {
        if let Some(refusal) = self.related_refusal() {
            return Err(refusal);
        }
        let item = self
            .selected()
            .filter(|item| item.state == ItemState::Waiting)
            .ok_or("Select a source that waits in the list. Studio uses the facts of its check.")?;
        let facts = item
            .facts
            .as_ref()
            .ok_or("Studio has not checked this source.")?;
        let values = &self.option_request().values;
        if values.contains_key("rate_control") || values.contains_key("preset") {
            return Err(
                "Each trial sets its own rate factor and speed preset. Remove the rate \
                        control and preset overrides in Advanced first.",
            );
        }
        let output = self.option_request().base.output;
        if !self
            .capabilities()
            .is_some_and(|c| c.encode_outputs.contains(&output))
        {
            return Err("This engine does not write the selected output kind.");
        }
        Ok((item, facts))
    }

    /// The decision trace that the next jobs ask for.
    #[must_use]
    pub const fn trace_request(&self) -> Option<TraceRequest> {
        self.trace
    }

    /// Where a trial output that wants `wanted` goes: `wanted`, or the
    /// first numbered name that no item and no file uses.
    #[must_use]
    pub fn trial_destination(&self, wanted: &Path, disk: &dyn Disk) -> PathBuf {
        self.unique(wanted.to_path_buf(), 0, Some(disk))
    }

    /// Applies an action on the items of an experiment.
    pub(super) fn trials(&mut self, trials: Trials, disk: &dyn Disk) {
        match trials {
            Trials::Queue(jobs) => self.queue_trials(jobs, disk),
            Trials::Run(ids) => self.run_trials(&ids),
            Trials::Drop(ids) => self.drop_trials(&ids),
        }
    }

    /// Adds one item for each job, with the facts of the selected source,
    /// and runs them. A job keeps its settings. Its destination becomes a
    /// name that no item and no file uses.
    fn queue_trials(&mut self, jobs: Vec<JobSpec>, disk: &dyn Disk) {
        let Ok((source, facts)) = self.experiment_source() else {
            return;
        };
        let (path, facts) = (source.source.clone(), facts.clone());
        let mut ids = Vec::with_capacity(jobs.len());
        for mut job in jobs {
            let Ok(wanted) = job.destination.to_path_buf() else {
                continue;
            };
            if job.source != WirePath::from_path(&path) || job.fingerprint != facts.fingerprint {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            let destination = self.unique(wanted, id, Some(disk));
            job.destination = WirePath::from_path(&destination);
            let mut item = Item::new(id, path.clone(), destination);
            item.stream = Some(job.video_stream);
            item.size = Some(facts.fingerprint.len);
            item.facts = Some(facts.clone());
            item.submitted = Some(Submission {
                job,
                policy: Vec::new(),
            });
            let _ = item.transition(Transition::Probed);
            self.items.push(item);
            ids.push(id);
        }
        self.run_trials(&ids);
    }

    /// Runs the items `ids` that wait. No other item joins this run.
    fn run_trials(&mut self, ids: &[ItemId]) {
        if self.run.is_some() || self.related_refusal().is_some() || ids.is_empty() {
            return;
        }
        self.begin_run();
        let others = self
            .items
            .iter()
            .filter(|item| !ids.contains(&item.id))
            .map(|item| item.id);
        if let Some(run) = &mut self.run {
            run.attempted.extend(others);
        }
    }

    /// Removes the items `ids` that have not started.
    fn drop_trials(&mut self, ids: &[ItemId]) {
        for &id in ids {
            let waiting = self.item(id).is_some_and(|item| {
                matches!(
                    item.state,
                    ItemState::Probing | ItemState::Waiting | ItemState::Unreadable
                )
            });
            if waiting {
                self.remove(id);
            }
        }
    }
}
