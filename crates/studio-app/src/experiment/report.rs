// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Capture the experiment before the file dialog. Export only the selected series.

use std::path::Path;
use studio_domain::compare::metrics::{MetricEnd, MetricReportFormat};
use studio_domain::compare::rd::report::{self, Error, Excluded, Outcome, Pair, Report, Series};
use studio_domain::task::{MAX_TASK_REPORT_BYTES, TASK_REPORT_SCHEMA, TaskReport};

use super::{Experiment, Lab, Selection, Trial, TrialOutcome};
use crate::journal::Staging;
use crate::publish::{self, Saved};

#[derive(Debug)]
pub(crate) struct Export {
    experiment: Experiment,
    selection: Selection,
    source_changed: bool,
    engine_version: String,
    codec_revision: String,
}

impl Lab {
    pub(crate) fn capture(&self, engine_version: &str, codec_revision: &str) -> Option<Export> {
        let experiment = self.experiment()?;
        self.series().get(self.curves.test)?;
        Some(Export {
            experiment: experiment.clone(),
            selection: self.curves.clone(),
            source_changed: self.source_changed,
            engine_version: engine_version.into(),
            codec_revision: codec_revision.into(),
        })
    }
}

fn excluded(t: &Trial, reason: studio_domain::compare::rd::Refusal) -> Excluded {
    let metric = t.metrics.as_ref();
    let output = t.result().and_then(|r| r.encode.as_deref());
    let outcome = match &t.outcome {
        None => Outcome::Pending,
        Some(TrialOutcome::NotRun { .. }) => Outcome::NotRun,
        Some(TrialOutcome::Cancelled) => Outcome::Cancelled,
        Some(TrialOutcome::Failed { .. }) => Outcome::Failed,
        Some(TrialOutcome::Lost { .. } | TrialOutcome::Interrupted) => Outcome::Interrupted,
        Some(TrialOutcome::Completed { .. }) => match metric.map(|m| &m.end) {
            Some(MetricEnd::Failed { .. }) => Outcome::Failed,
            Some(MetricEnd::Cancelled) => Outcome::Cancelled,
            Some(MetricEnd::Complete) => Outcome::Measured,
            None => Outcome::Unmeasured,
        },
    };
    Excluded {
        requested: t.job.settings.clone(),
        outcome,
        reason,
        frames: output.map(|o| o.frames),
        bytes: t.bytes(),
        source: metric.and_then(|m| {
            let input = &m.request.identity.a;
            input
                .digest
                .clone()
                .filter(|d| d.bytes == input.fingerprint.len)
        }),
        output: output.and_then(|o| o.file.as_ref().map(|f| f.digest.clone())),
        measured: metric.map(|m| m.measured),
        grain: metric.map(|m| m.request.identity.grain),
    }
}

fn series((e, preset): (&Experiment, u8), separate: bool) -> Series {
    let trials = e
        .trials
        .iter()
        .filter(|t| t.preset == preset)
        .map(|t| {
            e.rd_point(t)
                .and_then(|p| report::Trial::measured(p, separate))
                .unwrap_or_else(|why| report::Trial::excluded(excluded(t, why)))
        })
        .collect();
    Series {
        track: e.source.video_stream,
        frame_rate: e.frame_rate,
        format: e.format,
        encoder: e.codec.clone(),
        structural: e.structural,
        vmaf: e.vmaf,
        trials,
    }
}

impl Selection {
    /// Build a path-free comparison of the selected presets in an experiment.
    /// Indicate if a check has invalidated the source.
    ///
    /// # Errors
    /// Refuses a stale selection or invalid trial evidence.
    pub fn report(&self, experiment: &Experiment, source_changed: bool) -> Result<Report, Error> {
        experiment.validate().map_err(|_| Error::Evidence)?;
        self.validate(Some(experiment))
            .map_err(|_| Error::Evidence)?;
        let choices = self.series(experiment);
        let anchor = *choices.get(self.anchor).ok_or(Error::Evidence)?;
        let test = *choices.get(self.test).ok_or(Error::Evidence)?;
        let separate = anchor.0.source.path != test.0.source.path;
        Report::new(vec![Pair::new(
            series(anchor, false),
            series(test, separate),
            source_changed,
        )?])
    }
}

impl Export {
    pub(crate) fn matches(&self, lab: &Lab) -> bool {
        lab.experiment() == Some(&self.experiment)
            && lab.source_changed() == self.source_changed
            && lab.curves.anchor == self.selection.anchor
            && lab.curves.test == self.selection.test
            && lab.curves.reference == self.selection.reference
    }

    fn encode(&self, format: MetricReportFormat) -> Result<Vec<u8>, Error> {
        let result = self
            .selection
            .report(&self.experiment, self.source_changed)?;
        if format == MetricReportFormat::Csv {
            return result.csv();
        }
        let task = TaskReport {
            schema: TASK_REPORT_SCHEMA,
            engine_version: self.engine_version.clone(),
            studio_build_commit: crate::BUILD_COMMIT.map(str::to_owned),
            codec_revision: self.codec_revision.clone(),
            command: report::COMMAND.into(),
            status: result.status(),
            publication_failure: None,
            result,
        };
        let mut bytes = serde_json::to_vec(&task).map_err(|_| Error::Evidence)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_TASK_REPORT_BYTES {
            return Err(Error::Limit);
        }
        Report::read(&bytes)?;
        Ok(bytes)
    }

    pub(crate) fn save(
        &self,
        path: &Path,
        format: MetricReportFormat,
        staging: Option<&Staging>,
    ) -> Result<Saved, String> {
        for e in std::iter::once(&self.experiment).chain(self.selection.saved_reference()) {
            for wire in
                std::iter::once(&e.source.path).chain(e.trials.iter().map(|t| &t.job.destination))
            {
                if wire.to_path_buf().is_ok_and(|p| p == path) {
                    return Err("Choose a report name that differs from the media names.".into());
                }
            }
        }
        let bytes = self.encode(format).map_err(|e| e.to_string())?;
        publish::new_file(path, &bytes, staging)
            .map_err(|e| crate::investigation::FileError::File(e).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experiment::tests::curves;
    use crate::investigation::{OpenFile, read_open};
    use crate::testing::Scratch;
    use std::fs;
    use studio_domain::compare::rd::Refusal;
    use studio_domain::task::TaskStatus;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn captured_direction_survives_selection_changes_and_publication_errors() -> TestResult {
        let dir = Scratch::new("rd-report");
        let mut lab = Lab::restored(Some(curves(&dir.0, 800)));
        let export = lab.capture("0.2.0", &"ab".repeat(20)).ok_or("no report")?;
        assert!(export.matches(&lab));
        lab.curves.anchor = 1;
        lab.curves.test = 0;
        assert!(!export.matches(&lab));
        let path = dir.0.join("report.json");
        export.save(&path, MetricReportFormat::Json, None)?;
        let original = fs::read(&path)?;
        let report = Report::read(&original)?.result;
        assert_eq!(report.status(), TaskStatus::Complete);
        assert!(report.summary().contains("-20.0000000000%"));
        let OpenFile::Result(view) = read_open(&path)? else {
            unreachable!("Expected read-only evidence.");
        };
        assert_eq!(view.summary(), report.summary());
        assert_eq!(export.encode(MetricReportFormat::Csv)?, report.csv()?);
        assert!(!String::from_utf8(original.clone())?.contains("clip.y4m"));
        let other = lab.capture("0.2.0", &"ab".repeat(20)).ok_or("no report")?;
        assert!(other.save(&path, MetricReportFormat::Json, None).is_err());
        assert_eq!(fs::read(path)?, original);
        let source = export.experiment.source.path.to_path_buf()?;
        assert!(other.save(&source, MetricReportFormat::Csv, None).is_err());
        assert!(!source.exists());
        Ok(())
    }

    #[test]
    fn retain_unequal_frame_counts_and_distinguish_relink_actions() -> TestResult {
        let dir = Scratch::new("rd-coverage");
        let mut e = curves(&dir.0, 800);
        let selection = Selection::default();
        let same = selection.report(&e, false)?;
        assert_eq!(same.identities().len(), 9);
        for t in &mut e.trials[4..] {
            let input = &mut t
                .metrics
                .as_mut()
                .ok_or("no measurement")?
                .request
                .identity
                .a;
            input.digest.as_mut().ok_or("no digest")?.sha256 = "cd".repeat(32);
        }
        let different = selection.report(&e, false)?;
        let ids = different.identities();
        assert_eq!(ids.len(), 10);
        assert!(ids.iter().any(|(label, _)| label == "Source 1 · Anchor"));
        assert!(ids.iter().any(|(label, _)| label == "Source 1 · Test"));
        let Some(TrialOutcome::Completed { result, .. }) = &mut e.trials[0].outcome else {
            unreachable!("Expected an output.");
        };
        result.encode.as_mut().ok_or("no encode")?.frames = 1;
        let partial = selection.report(&e, false)?;
        let value = serde_json::to_value(&partial)?;
        let row = &value["pairs"][0]["anchor"]["trials"][0]["input"]["excluded"];
        assert_eq!(row["frames"], 1);
        assert_eq!(row["measured"], 4);
        assert_eq!(row["reason"], "coverage");
        assert!(String::from_utf8(partial.csv()?)?.contains("coverage"));
        Ok(())
    }

    #[test]
    fn changed_and_failed_trials_preserve_reasons_without_private_diagnostics() -> TestResult {
        let dir = Scratch::new("rd-incomplete");
        let mut e = curves(&dir.0, 800);
        let selection = Selection::default();
        let changed = selection.report(&e, true)?;
        assert_eq!(changed.status(), TaskStatus::Incomparable);
        assert_eq!(changed.into_pairs()[0].score(), Err(Refusal::Source));
        e.trials[0].metrics = None;
        e.trials[0].unmeasured = Some("private-path".into());
        let report = selection.report(&e, false)?;
        assert_eq!(report.status(), TaskStatus::Partial);
        let csv = String::from_utf8(report.csv()?)?;
        assert_eq!(csv.lines().count(), 9);
        assert!(!csv.contains("private-path"));
        assert!(csv.contains("unmeasured"));
        assert_eq!(report.into_pairs()[0].score(), Err(Refusal::Coverage));
        Ok(())
    }
}
