// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Owns the inspect process that measures the comparison. The process stays
//! while it measures and while it holds the rows for a report. Letting it go
//! closes its input, which stops its work.

use std::path::Path;

use studio_domain::compare::{Position, SideFiles};
use studio_domain::protocol::{Command, Event};

use super::files::Notice;
use super::{Delivery, Outcome, Role, Route, Session, UiEffect, ending_text};
use crate::compare::Status;
use crate::metrics::{Effect, Input, Measurement, Metrics};

impl Session {
    /// The quality measurement of the comparison.
    #[must_use]
    pub const fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// Whether an inspect process measures or holds a measurement, for
    /// tests of its lifecycle.
    #[must_use]
    pub const fn measuring(&self) -> bool {
        self.metrics_worker.is_some()
    }

    /// The user did something in the metrics section.
    pub fn metrics_input(&mut self, input: Input) -> Outcome {
        let mut outcome = Outcome::nothing();
        if self.shut_down {
            return outcome;
        }
        // A pick of a row moves the pictures to it, also when the row was
        // selected before and the pictures moved since.
        let picks = matches!(
            input,
            Input::Select(_) | Input::SelectAt(_) | Input::SelectLowest | Input::Move(_)
        );
        let effects = match input {
            Input::Choose(choice) => {
                self.metrics.choose(choice);
                Vec::new()
            }
            Input::ChooseIndex(index) => {
                let choices =
                    crate::metrics::MetricChoice::available(self.metrics.vmaf_capability());
                if let Some(&choice) = choices.get(index) {
                    self.metrics.choose(choice);
                }
                Vec::new()
            }
            Input::Measure => {
                let session = match self.compare.status() {
                    Status::Ready(session) => Some(session),
                    _ => None,
                };
                self.metrics.measure(session, &mut self.changed_files)
            }
            Input::Stop => self.metrics.stop(),
            Input::Select(index) => {
                self.metrics.select(index);
                Vec::new()
            }
            Input::SelectAt(share) => {
                if let Some(index) = crate::present::metrics::row_at(&self.metrics, share) {
                    self.metrics.select(index);
                }
                Vec::new()
            }
            Input::SelectLowest => {
                if let Some(index) = crate::present::metrics::lowest_row(&self.metrics) {
                    self.metrics.select(index);
                }
                Vec::new()
            }
            Input::Move(step) => {
                self.metrics.step(step);
                Vec::new()
            }
            Input::View { first, rows } => {
                self.metrics.show(first, rows);
                Vec::new()
            }
            Input::Export(format) => {
                if let Some(file_name) = self.metrics.ask_export(format) {
                    outcome.ui.push(UiEffect::ShowMetricsSaveDialog {
                        file_name: file_name.to_owned(),
                        format,
                    });
                }
                Vec::new()
            }
        };
        self.run_metrics(effects);
        if picks {
            outcome.pictures = self.show_selected_pair();
        }
        outcome.compare = self.metrics.take_dirty();
        outcome
    }

    /// The picture views of the comparison show the selected pair: its
    /// output of side A and its output of side B. Returns whether they changed.
    fn show_selected_pair(&mut self) -> bool {
        let Some(row) = self.metrics.selected_row() else {
            return false;
        };
        let position = Position {
            a: Some(row.a),
            b: Some(row.b),
        };
        self.seek_comparison(position).pictures
    }

    /// The Save dialog of a metric report closed. `None` means that it was cancelled.
    pub fn metrics_export_picked(&mut self, destination: Option<&Path>) -> Outcome {
        let effects = self.metrics.export(destination);
        self.run_metrics(effects);
        Outcome {
            compare: self.metrics.take_dirty(),
            ..Outcome::nothing()
        }
    }

    /// Drops a measurement that the comparison no longer owns. Every change
    /// of the comparison calls this.
    pub(super) fn sync_metrics(&mut self) {
        let (identity, read) = match self.compare.status() {
            Status::Ready(session) => (session.identity(), session.files()),
            _ => (None, SideFiles::default()),
        };
        let effects = self
            .metrics
            .sync(identity.as_ref(), &read, &self.changed_files);
        self.run_metrics(effects);
    }

    pub(super) fn deliver_metrics(&mut self, spawn: u64, delivery: Delivery) -> Outcome {
        if self
            .metrics_worker
            .as_ref()
            .is_none_or(|(current, _)| *current != spawn)
        {
            return Outcome::nothing();
        }
        match delivery {
            Delivery::Event(envelope) => self.metrics_event(envelope.request_id, envelope.body),
            Delivery::Ended(ending) => {
                self.metrics_worker = None;
                self.cleanup_metrics_partial();
                let active = self.metrics.measurement().is_some_and(Measurement::active);
                self.metrics.interrupted(&ending_text(&ending));
                let mut outcome = if active {
                    self.measurement_ended()
                } else {
                    Outcome::nothing()
                };
                outcome.compare |= self.metrics.take_dirty();
                outcome
            }
            _ => Outcome::nothing(),
        }
    }

    /// One answer of the process that measures. The end of the measurement
    /// goes to the record of changed files.
    pub(super) fn metrics_event(&mut self, request: u64, event: Event) -> Outcome {
        let ended = matches!(event, Event::CompareMeasured { .. });
        let active = self.metrics.measurement().is_some_and(Measurement::active);
        let effects = self.metrics.event(request, event);
        self.run_metrics(effects);
        let mut outcome = Outcome::nothing();
        if ended && active {
            outcome = self.measurement_ended();
        }
        if ended {
            // The journal keeps the last ended measurement.
            self.persist();
        }
        outcome.compare |= self.metrics.take_dirty();
        outcome
    }

    pub(super) fn run_metrics(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Stop => {
                    // Dropping the worker ends its input. It stops and exits.
                    self.metrics_worker = None;
                    self.cleanup_metrics_partial();
                }
                Effect::Start(id, command) => {
                    // A new process: the old one and its export end.
                    self.metrics_worker = None;
                    self.cleanup_metrics_partial();
                    let spawn = self.metrics_workers_started;
                    self.metrics_workers_started += 1;
                    match self.spawn_as(Role::Inspect, Route::Metrics(spawn)) {
                        Ok(worker) => self.metrics_worker = Some((spawn, worker)),
                        Err(error) => {
                            self.metrics.interrupted(&error);
                            continue;
                        }
                    }
                    self.send_metrics(id, *command);
                }
                Effect::Send(id, command) => self.send_metrics(id, *command),
            }
        }
        if !self.metrics.needs_worker() {
            self.metrics_worker = None;
        }
    }

    fn send_metrics(&mut self, id: u64, command: Command) {
        let sent = match &mut self.metrics_worker {
            Some((_, worker)) => worker
                .send(id, command)
                .map_err(|error| format!("Cannot send the request. {error}")),
            None => Err("The engine process is not running.".to_owned()),
        };
        if let Err(error) = sent {
            self.metrics_worker = None;
            self.metrics.interrupted(&error);
        }
    }

    /// Removes the temporary file of a report that the engine did not
    /// finish, on another thread. If Studio keeps the file, the notice of
    /// the section says so.
    fn cleanup_metrics_partial(&mut self) {
        if let Some(partial) = self.metrics.take_partial() {
            let notice = Notice::Metrics(self.metrics.notice().map(str::to_owned));
            self.clean_report_partial(partial, Some(notice));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::mpsc::{self, Receiver};
    use std::time::{Duration, Instant};

    use studio_domain::compare::metrics::{MetricEnd, MetricReportFormat};
    use studio_domain::job::WirePath;
    use studio_domain::protocol::{Command, Event};

    use super::{Effect, Input, Session};
    use crate::engine::Delivery;
    use crate::metrics::tests::{compared, measured, row};
    use crate::queue::PartialFate;
    use crate::session::{Outcome, Route};
    use crate::state::AppState;
    use crate::testing::Scratch;
    use crate::{compare, journal, recovery};

    type Answers = Receiver<(Route, Delivery)>;

    /// The report destination and a folder at the path of its temporary
    /// file. The cleanup rule keeps a folder.
    fn kept_folder(scratch: &Scratch) -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
        let folder = scratch.path(".report.json.123456.partial");
        fs::create_dir(&folder)?;
        Ok((scratch.path("report.json"), folder))
    }

    /// A session with `engine` whose comparison is read and whose ended
    /// measurement exports a report to `destination`. The engine announced
    /// `partial` as the temporary file of the report.
    fn exporting(
        engine: Result<PathBuf, String>,
        journal: Option<journal::Writer>,
        destination: &Path,
        partial: &Path,
    ) -> (Session, Answers) {
        let (sent, answers) = mpsc::channel();
        let mut session = Session::new(
            AppState::default(),
            engine,
            Arc::new(move |route, delivery| {
                let _ = sent.send((route, delivery));
            }),
            journal,
        );
        session.compare = compared((4, 8), (4, 8));
        session.metrics = measured(
            &session.compare,
            &[row(0, [1, 0, 0])],
            Some(MetricEnd::Cancelled),
        );
        let _ = session.metrics.ask_export(MetricReportFormat::Json);
        let effects = session.metrics.export(Some(destination));
        let [Effect::Send(request, command)] = effects.as_slice() else {
            unreachable!("{effects:?}");
        };
        let Command::CompareMetricsExport { measurement, .. } = &**command else {
            unreachable!("{command:?}");
        };
        let prepared = Event::CompareMetricsExportPrepared {
            measurement: *measurement,
            partial: WirePath::from_path(partial),
        };
        let _ = session.metrics.event(*request, prepared);
        assert_eq!(session.metrics.partial(), Some((partial, destination)));
        (session, answers)
    }

    /// Delivers what arrives until the cleanup of the temporary report
    /// answers, and returns the outcome of that answer.
    fn cleaned(session: &mut Session, answers: &Answers) -> Result<Outcome, Box<dyn Error>> {
        loop {
            let (route, delivery) = answers.recv_timeout(Duration::from_secs(30))?;
            let report = matches!(route, Route::ReportCleaned(_));
            let outcome = session.deliver(route, delivery, Instant::now());
            if report {
                return Ok(outcome);
            }
        }
    }

    fn kept(folder: &Path) -> String {
        format!(
            "Studio kept the temporary report at {} because it is a folder.",
            folder.display()
        )
    }

    /// The inspect process ends during the export. `sh inspect` cannot
    /// open a script named "inspect" and exits, as a broken engine.
    #[cfg(unix)]
    #[test]
    fn a_kept_report_is_shown_when_the_engine_ends() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("metrics-report-kept-ended");
        let (destination, folder) = kept_folder(&scratch)?;
        let (mut session, answers) = exporting(Ok("/bin/sh".into()), None, &destination, &folder);
        let worker = session.spawn_as(super::Role::Inspect, Route::Metrics(0))?;
        session.metrics_worker = Some((0, worker));
        session.metrics_workers_started = 1;
        assert!(cleaned(&mut session, &answers)?.compare);
        assert!(!session.measuring());
        assert_eq!(session.metrics.notice(), Some(kept(&folder).as_str()));
        assert_eq!(session.engine_staged(), []);
        assert!(folder.is_dir());
        Ok(())
    }

    #[test]
    fn a_kept_report_is_shown_when_a_new_measurement_starts() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("metrics-report-kept-measure");
        let (destination, folder) = kept_folder(&scratch)?;
        let (mut session, answers) = exporting(
            Err("No engine in this test.".into()),
            None,
            &destination,
            &folder,
        );
        let _ = session.metrics_input(Input::Measure);
        assert!(
            session
                .metrics
                .measurement()
                .is_some_and(|m| m.end().is_none())
        );
        assert!(cleaned(&mut session, &answers)?.compare);
        assert_eq!(session.metrics.notice(), Some(kept(&folder).as_str()));
        assert!(folder.is_dir());
        Ok(())
    }

    #[test]
    fn a_kept_report_completes_the_notice_when_the_comparison_changes() -> Result<(), Box<dyn Error>>
    {
        let scratch = Scratch::new("metrics-report-kept-changed");
        let (destination, folder) = kept_folder(&scratch)?;
        let (mut session, answers) = exporting(
            Err("No engine in this test.".into()),
            None,
            &destination,
            &folder,
        );
        let _ = session.compare_input(compare::Input::Grain(false), Instant::now());
        let changed = "The comparison changed. The earlier measurement does not apply. \
                       Measure again.";
        assert_eq!(session.metrics.notice(), Some(changed));
        assert!(cleaned(&mut session, &answers)?.compare);
        assert_eq!(
            session.metrics.notice(),
            Some(format!("{changed} {}", kept(&folder)).as_str())
        );
        Ok(())
    }

    #[test]
    fn a_kept_report_is_shown_when_the_comparison_closes() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("metrics-report-kept-closed");
        let (destination, folder) = kept_folder(&scratch)?;
        let (mut session, answers) = exporting(
            Err("No engine in this test.".into()),
            None,
            &destination,
            &folder,
        );
        let _ = session.compare_input(compare::Input::Close, Instant::now());
        assert_eq!(session.metrics.measurement(), None);
        assert!(cleaned(&mut session, &answers)?.compare);
        assert_eq!(session.metrics.notice(), Some(kept(&folder).as_str()));
        Ok(())
    }

    /// The answer comes after the notice changed: the later notice stays.
    #[test]
    fn a_late_kept_report_leaves_a_later_notice() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("metrics-report-kept-late");
        let (destination, folder) = kept_folder(&scratch)?;
        let (mut session, answers) = exporting(
            Err("No engine in this test.".into()),
            None,
            &destination,
            &folder,
        );
        let _ = session.compare_input(compare::Input::Close, Instant::now());
        session.metrics.report_kept("A later notice.".into());
        assert!(!cleaned(&mut session, &answers)?.compare);
        assert_eq!(session.metrics.notice(), Some("A later notice."));
        Ok(())
    }

    /// Shutdown cleans up on its own thread after the window closed. The
    /// journal keeps the kept file, and the next start reports it.
    #[test]
    fn a_report_kept_at_shutdown_is_reported_at_the_next_start() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("metrics-report-kept-shutdown");
        let (destination, folder) = kept_folder(&scratch)?;
        let data = scratch.path("data");
        fs::create_dir(&data)?;
        let journal_path = data.join(journal::FILE_NAME);
        let writer = journal::Writer::spawn(journal_path.clone(), |_| {})?;
        let (mut session, _answers) = exporting(
            Err("No engine in this test.".into()),
            Some(writer),
            &destination,
            &folder,
        );
        session.shutdown()?;
        drop(session);
        let journal::Loaded::Found(saved) = journal::load(&journal_path) else {
            return Err("the journal does not load".into());
        };
        assert_eq!(
            saved.staged,
            [journal::StagedFile {
                partial: WirePath::from_path(&folder),
                destination: WirePath::from_path(&destination),
            }]
        );
        let recovered = recovery::recover(saved, &recovery::RealDisk);
        assert_eq!(
            recovered.kept_staged,
            [PartialFate::Kept {
                path: folder.clone(),
                reason: "it is a folder".into(),
            }]
        );
        assert!(folder.is_dir());
        Ok(())
    }

    /// The normal case: Studio removes the temporary report and says
    /// nothing about it, also at shutdown.
    #[test]
    fn a_removed_report_shows_nothing() -> Result<(), Box<dyn Error>> {
        let scratch = Scratch::new("metrics-report-removed");
        let destination = scratch.path("report.json");
        let partial = scratch.path(".report.json.abcdef.partial");
        fs::write(&partial, b"incomplete report")?;
        let (mut session, answers) = exporting(
            Err("No engine in this test.".into()),
            None,
            &destination,
            &partial,
        );
        let _ = session.compare_input(compare::Input::Close, Instant::now());
        assert!(!cleaned(&mut session, &answers)?.compare);
        assert_eq!(session.metrics.notice(), None);
        assert!(!partial.exists());
        assert_eq!(session.engine_staged(), []);

        fs::write(&partial, b"incomplete report")?;
        let data = scratch.path("data");
        fs::create_dir(&data)?;
        let journal_path = data.join(journal::FILE_NAME);
        let writer = journal::Writer::spawn(journal_path.clone(), |_| {})?;
        let (mut session, _answers) = exporting(
            Err("No engine in this test.".into()),
            Some(writer),
            &destination,
            &partial,
        );
        session.shutdown()?;
        drop(session);
        let journal::Loaded::Found(saved) = journal::load(&journal_path) else {
            return Err("the journal does not load".into());
        };
        assert_eq!(saved.staged, []);
        assert!(!partial.exists());
        Ok(())
    }
}
