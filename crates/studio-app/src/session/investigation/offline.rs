// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! A report can only select existing, independently checked Analyze data.

use std::time::Instant;

use super::{Intent, Outcome, Session, Workspace, analysis};
use crate::investigation::offline::{Check, Checked, Locator, Report, Visit};

impl Session {
    /// Transfer the reviewed snapshot to the file picker. Cancellation drops it.
    pub fn take_report_preview(&mut self) -> Option<Box<Report>> {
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
                doc.relinking.is_none()
                    && doc.digest().is_some()
                    && doc.digest() == report.source()
                    && !doc.source_changed()
            })
            .max_by_key(|(index, _)| *index == self.analysis.shown_index());
        let locator = report.for_source(
            found.and_then(|(_, doc)| doc.digest()),
            self.codec_revision(),
        )?;
        let (index, _) = found.ok_or("Relink the stream in Analyze.")?;
        Ok((index, locator))
    }

    /// Prepare a whole-file check. Only Relink accepts a path from the picker.
    ///
    /// # Errors
    /// Explains why the source or selection is unavailable.
    pub fn prepare_report_visit(
        &self,
        action: Visit,
        selected: Option<std::path::PathBuf>,
    ) -> Result<Check, &'static str> {
        let report = self
            .investigation
            .offline
            .as_deref()
            .ok_or("Open an offline report.")?;
        let locator = report.for_source(report.source(), self.codec_revision())?;
        let path = if action == Visit::Relink {
            selected.ok_or("Choose a local stream.")?
        } else {
            let (at, _) = self.report_document()?;
            self.analysis.documents()[at].path().to_owned()
        };
        Ok(Check {
            action,
            path,
            locator: Box::new(locator.clone()),
        })
    }

    /// Apply the user request only after the file task verifies the whole local file.
    pub fn visit_report(&mut self, checked: Checked, now: Instant) -> Outcome {
        let Check {
            action,
            path,
            locator,
        } = checked.request();
        if self.shut_down {
            return Outcome::nothing();
        }
        let Some(report) = self.investigation.offline.as_deref() else {
            return Outcome::nothing();
        };
        let current = report.for_source(Some(&locator.source), self.codec_revision());
        let active = match current {
            Ok(active) => active,
            Err(why) => {
                self.investigation.say(why, true);
                return Outcome::nothing();
            }
        };
        // Relink uses the verified stream and codec. Only navigation applies coordinates.
        if active.codec != locator.codec || (action != Visit::Relink && active != locator.as_ref())
        {
            self.investigation.say(
                "The report selection changed. Select the evidence again.",
                true,
            );
            return Outcome::nothing();
        }
        if action == Visit::Relink {
            let mut outcome = self.dispatch(Intent::WorkspaceRequested(Workspace::Analyze), now);
            outcome.merge(self.analysis_input(analysis::Input::OpenVerified(path, locator.source)));
            if let Some(why) = self.analysis.notice() {
                self.investigation.say(why.to_owned(), true);
            } else {
                self.investigation.say(
                    "For a finding, run Validate if Analyze has no current findings.",
                    false,
                );
            }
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
            Visit::Scope | Visit::Sample => {
                use crate::session::difference::NativeRead;
                let (output, selection, read) = if action == Visit::Scope {
                    let scope = locator
                        .scope
                        .clone()
                        .ok_or("No measurement was selected.")?;
                    (
                        scope.query.output.ordinal,
                        scope.selection,
                        NativeRead::Scope(scope),
                    )
                } else {
                    let sample = locator.sample.ok_or("No sample was selected.")?;
                    (
                        sample.output,
                        sample.selection,
                        NativeRead::Sample(sample.point, sample.grain),
                    )
                };
                let summary = doc.summary().ok_or("Read the source in Analyze.")?;
                let target = analysis::OutputTarget::new(
                    output,
                    selection,
                    summary.fingerprint,
                    Some(locator.source.clone()),
                );
                Ok(self.analyze_output(path, doc.origin().clone(), target, Some(read), now))
            }
            Visit::Element => {
                if let Some(op) = &locator.operation
                    && op.compatible(self.codec_revision())
                {
                    let replay = op.replay();
                    return Ok(self.show_in_analyze(at, now, |a| a.go_to_operation(replay)));
                }
                let offset = locator.offset.ok_or("No element was selected.")?;
                Ok(self.show_place(at, offset, None, now))
            }
            Visit::Relink => Err("Relink the stream first."),
        }
    }
}
