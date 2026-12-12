// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A report can only select existing, independently checked Analyze data.

use std::time::Instant;

use super::{Intent, Outcome, Session, Workspace, analysis};
use crate::investigation::offline::{Checked, Locator, Report, Visit};

impl Session {
    pub(crate) fn take_report_preview(&mut self) -> Option<Box<Report>> {
        self.investigation.preview.take()
    }

    pub(crate) fn report_document(&self) -> Result<(usize, &Locator), &'static str> {
        let report = self
            .investigation
            .offline
            .as_deref()
            .ok_or("Open an offline report.")?;
        let found = self
            .analysis
            .documents()
            .iter()
            .enumerate()
            .filter(|(_, doc)| {
                doc.digest().is_some() && doc.digest() == report.source() && !doc.source_changed()
            })
            .max_by_key(|(index, _)| *index == self.analysis.shown_index());
        let locator = report.for_source(
            found.and_then(|(_, doc)| doc.digest()),
            self.codec_revision(),
        )?;
        let (index, _) = found.ok_or("Relink the stream in Analyze.")?;
        Ok((index, locator))
    }

    /// Called only after the file task verifies the whole local file.
    pub fn visit_report(&mut self, action: Visit, checked: Checked, now: Instant) -> Outcome {
        if self.shut_down {
            return Outcome::nothing();
        }
        let Some(report) = self.investigation.offline.as_deref() else {
            return Outcome::nothing();
        };
        if let Err(why) = report.for_source(Some(&checked.source), self.codec_revision()) {
            self.investigation.say(why, true);
            return Outcome::nothing();
        }
        let path = checked.path;
        if action == Visit::Relink {
            let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now);
            outcome.merge(self.analysis_input(analysis::Input::Open(vec![path])));
            self.investigation.say("Studio checked the source. Wait for Analyze to read it. For a finding, run Validate.", false);
            return outcome;
        }
        let result = self.select_report(action, &path, now);
        if result.is_ok() {
            self.investigation.say(
                "Close Investigation to see the selection in Analyze.",
                false,
            );
        }
        result.unwrap_or_else(|why| {
            self.investigation.say(why, true);
            Outcome::nothing()
        })
    }

    fn select_report(
        &mut self,
        action: Visit,
        path: &std::path::Path,
        now: Instant,
    ) -> Result<Outcome, &'static str> {
        let (at, locator) = self.report_document()?;
        let doc = &self.analysis.documents()[at];
        if doc.path() != path {
            return Err("The open stream changed. Select the evidence again.");
        }
        match action {
            Visit::Finding => {
                let (index, _) = locator.finding.as_ref().ok_or("No finding was selected.")?;
                let index = *index;
                if doc.evidence.running.is_some()
                    || !doc
                        .evidence
                        .findings
                        .get(index)
                        .is_some_and(|item| locator.matches_finding(index, item))
                {
                    return Err(
                        "Studio cannot match this finding. Run Validate on the source in Analyze.",
                    );
                }
                Ok(self.show_in_analyze(at, now, |a| a.go_to_finding(index)))
            }
            Visit::Sample => {
                let sample = locator.sample.ok_or("No sample was selected.")?;
                let summary = doc.summary().ok_or("Read the source in Analyze.")?;
                let target = analysis::OutputTarget::new(
                    sample.output,
                    sample.selection,
                    summary.fingerprint,
                    Some(locator.source.clone()),
                );
                Ok(self.analyze_output(
                    path,
                    doc.origin().clone(),
                    target,
                    Some((sample.point, sample.grain)),
                    now,
                ))
            }
            Visit::Element => {
                let offset = locator.offset.ok_or("No element was selected.")?;
                Ok(self.show_place(at, offset, None, now))
            }
            Visit::Relink => Err("Relink the stream first."),
        }
    }
}
