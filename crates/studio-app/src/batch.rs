// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Session-local validation jobs and their report requests.

use std::path::{Path, PathBuf};

use studio_domain::analysis::{MAX_PAGE_ELEMENTS, SourceDigest};
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::protocol::{Command, Event};
use studio_domain::validation::{
    BatchOutcome, Finding, MAX_EXTERNAL_HLS_BYTES, MAX_VALIDATION_FINDINGS, ReportFormat,
    VALIDATION_SCHEMA, ValidationSettings, ValidationSummary,
};

/// One file submitted through Validate Files.
#[derive(Debug)]
pub struct File {
    pub(crate) id: u64,
    pub(crate) path: PathBuf,
    pub(crate) phase: Phase,
    pub(crate) archived: bool,
}

impl File {
    const fn finished(&self) -> bool {
        !matches!(
            self.phase,
            Phase::Queued | Phase::Opening | Phase::Validating | Phase::Cancelling
        )
    }

    pub(crate) fn can_open_report(&self) -> bool {
        self.archived
            && matches!(&self.phase, Phase::Report(outcome)
            if matches!(&**outcome, BatchOutcome::Validated { fingerprint, digest, .. }
                if fingerprint.len == digest.bytes))
    }
}

#[derive(Debug)]
pub(crate) enum Phase {
    Queued,
    Opening,
    Validating,
    Cancelling,
    Report(Box<BatchOutcome>),
    Cancelled,
    Failed(String),
    Interrupted,
}

pub(crate) enum Effect {
    Send(u64, Command),
    Show(Report),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Report {
    pub path: PathBuf,
    pub fingerprint: SourceFingerprint,
    pub digest: SourceDigest,
    pub summary: ValidationSummary,
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, Copy)]
enum Pending {
    Check(u64),
    Validate(u64),
}

impl Pending {
    const fn id(self) -> u64 {
        match self {
            Self::Check(id) | Self::Validate(id) => id,
        }
    }
}

struct Run {
    settings: ValidationSettings,
    pending: Pending,
}

enum Action {
    Show(Vec<Finding>),
    Export {
        destination: PathBuf,
        partial: Option<PathBuf>,
        /// Why the journal could not record the temporary file.
        unrecorded: Option<String>,
    },
    /// Removes this report, and then the reports of `rest`.
    Remove {
        rest: Vec<u64>,
    },
}

struct ReportRequest {
    request: u64,
    validation: u64,
    action: Action,
}

#[derive(Default)]
pub(crate) struct Batch {
    pub files: Vec<File>,
    pub notice: Option<String>,
    run: Option<Run>,
    report: Option<ReportRequest>,
    next_id: u64,
}

impl Batch {
    pub const fn active(&self) -> bool {
        self.run.is_some()
    }

    pub const fn update_busy(&self) -> bool {
        self.active() || self.report.is_some()
    }

    pub fn needs_worker(&self) -> bool {
        self.update_busy() || self.files.iter().any(|file| file.archived)
    }

    pub fn start(&mut self, paths: Vec<PathBuf>, settings: ValidationSettings) -> Option<Effect> {
        if paths.is_empty() {
            return None;
        }
        if self.active() {
            self.notice = Some("Wait for the current validation batch or stop it.".into());
            return None;
        }
        if settings
            .external_hls
            .as_ref()
            .is_some_and(|bytes| bytes.len() > MAX_EXTERNAL_HLS_BYTES)
        {
            self.notice = Some(format!(
                "Select an external context of at most {MAX_EXTERNAL_HLS_BYTES} bytes."
            ));
            return None;
        }
        self.notice = None;
        for path in paths {
            let id = self.next();
            self.files.push(File {
                id,
                path,
                phase: Phase::Queued,
                archived: false,
            });
        }
        let id = self.next();
        self.run = Some(Run {
            settings: settings.clone(),
            pending: Pending::Check(id),
        });
        Some(Effect::Send(id, Command::BatchCheckSettings { settings }))
    }

    pub fn cancel_remaining(&mut self) -> Option<Effect> {
        for file in &mut self.files {
            if matches!(file.phase, Phase::Queued) {
                file.phase = Phase::Cancelled;
            }
        }
        let pending = self.run.as_ref()?.pending;
        match pending {
            Pending::Check(_) => {
                self.run = None;
                None
            }
            Pending::Validate(id) => self.cancel(id),
        }
    }

    pub fn cancel(&mut self, validation: u64) -> Option<Effect> {
        let file = self.file_mut(validation)?;
        match file.phase {
            Phase::Queued => {
                file.phase = Phase::Cancelled;
                None
            }
            Phase::Opening | Phase::Validating => {
                file.phase = Phase::Cancelling;
                Some(Effect::Send(
                    self.next(),
                    Command::BatchCancel { validation },
                ))
            }
            _ => None,
        }
    }

    pub fn show(&mut self, validation: u64) -> Option<Effect> {
        self.file(validation)
            .filter(|file| file.can_open_report())?;
        self.fetch(validation, Vec::new())
    }

    pub fn export(
        &mut self,
        validation: u64,
        destination: &Path,
        format: ReportFormat,
    ) -> Option<Effect> {
        self.file(validation).filter(|file| file.archived)?;
        self.begin_report_request(
            validation,
            Action::Export {
                destination: destination.to_path_buf(),
                partial: None,
                unrecorded: None,
            },
            Command::BatchExport {
                validation,
                destination: WirePath::from_path(destination),
                format,
            },
        )
    }

    pub fn remove(&mut self, validation: u64) -> Option<Effect> {
        let file = self.file(validation)?;
        if file.archived {
            return self.remove_reports(vec![validation]);
        }
        if file.finished() {
            self.files.retain(|file| file.id != validation);
            self.notice = None;
        }
        None
    }

    /// Whether Jobs offers to remove all finished files at once. One file has its own Remove
    /// action. While a batch runs, the worker would answer only between two files.
    pub fn can_clear(&self) -> bool {
        !self.active()
            && self
                .files
                .iter()
                .filter(|file| file.finished())
                .nth(1)
                .is_some()
    }

    /// Removes the files that have finished.
    pub fn clear_finished(&mut self) -> Option<Effect> {
        self.notice = None;
        self.files.retain(|file| file.archived || !file.finished());
        let archived = self.files.iter().filter(|file| file.archived);
        let reports = archived.map(|file| file.id).collect();
        self.remove_reports(reports)
    }

    fn remove_reports(&mut self, mut rest: Vec<u64>) -> Option<Effect> {
        let validation = rest.pop()?;
        self.begin_report_request(
            validation,
            Action::Remove { rest },
            Command::BatchForget { validation },
        )
    }

    pub fn event(&mut self, request: u64, event: Event) -> Option<Effect> {
        if let Some(run) = &self.run
            && run.pending.id() == request
        {
            return match run.pending {
                Pending::Check(_) => self.settings_checked(event),
                Pending::Validate(id) => self.validation_event(id, event),
            };
        }
        if self
            .report
            .as_ref()
            .is_some_and(|pending| pending.request == request)
            && let Some(pending) = self.report.take()
        {
            return self.report_event(pending, event);
        }
        None
    }

    /// The temporary file of the report export that runs, with its
    /// destination.
    pub(crate) fn partial(&self) -> Option<(&Path, &Path)> {
        match &self.report.as_ref()?.action {
            Action::Export {
                destination,
                partial: Some(partial),
                ..
            } => Some((partial, destination)),
            _ => None,
        }
    }

    /// Notes that the journal could not record the temporary file of the
    /// report export that runs, for the reason `why`.
    pub(crate) fn unrecorded(&mut self, why: String) {
        if let Some(ReportRequest {
            action: Action::Export { unrecorded, .. },
            ..
        }) = &mut self.report
        {
            *unrecorded = Some(why);
        }
    }

    pub fn take_partial(&mut self) -> Option<(PathBuf, PathBuf)> {
        let Action::Export {
            destination,
            partial,
            ..
        } = &mut self.report.as_mut()?.action
        else {
            return None;
        };
        Some((partial.take()?, destination.clone()))
    }

    pub fn interrupted(&mut self, detail: &str) {
        self.run = None;
        self.report = None;
        for file in &mut self.files {
            file.archived = false;
            if matches!(
                file.phase,
                Phase::Opening | Phase::Validating | Phase::Cancelling | Phase::Queued
            ) {
                file.phase = Phase::Interrupted;
            }
        }
        self.notice = Some(format!("The validation worker stopped. {detail}"));
    }

    fn settings_checked(&mut self, event: Event) -> Option<Effect> {
        match event {
            Event::BatchSettingsChecked => self.next_file(),
            event => {
                let why = refusal(event);
                self.run = None;
                for file in &mut self.files {
                    if matches!(file.phase, Phase::Queued) {
                        file.phase = Phase::Failed(why.clone());
                    }
                }
                self.notice = Some(why);
                None
            }
        }
    }

    fn validation_event(&mut self, validation: u64, event: Event) -> Option<Effect> {
        let settings = &self.run.as_ref()?.settings;
        let requested = settings.buffer;
        let strict = settings.strict;
        let context = settings.external_hls.is_some();
        let file = self.file_mut(validation)?;
        match event {
            Event::BatchValidating {
                validation: reported,
            } if reported == validation => {
                if matches!(file.phase, Phase::Opening) {
                    file.phase = Phase::Validating;
                }
                return None;
            }
            Event::BatchValidated { outcome } => {
                file.archived = true;
                file.phase = if matches!(&*outcome, BatchOutcome::Validated { summary, .. }
                    if summary.schema != VALIDATION_SCHEMA || summary.buffer.is_some() != requested
                        || summary.strict != strict || summary.context.is_some() != context
                        || summary.buffer.as_ref().is_some_and(|check| !check.valid_summary()))
                {
                    Phase::Failed("The worker returned inconsistent validation evidence.".into())
                } else {
                    Phase::Report(outcome)
                };
            }
            event => file.phase = Phase::Failed(refusal(event)),
        }
        self.next_file()
    }

    fn next_file(&mut self) -> Option<Effect> {
        let mut run = self.run.take()?;
        let file = self
            .files
            .iter_mut()
            .find(|file| matches!(file.phase, Phase::Queued))?;
        file.phase = Phase::Opening;
        let validation = file.id;
        let command = Command::BatchValidate {
            source: WirePath::from_path(&file.path),
            settings: run.settings.clone(),
        };
        run.pending = Pending::Validate(validation);
        self.run = Some(run);
        Some(Effect::Send(validation, command))
    }

    fn report_event(&mut self, pending: ReportRequest, event: Event) -> Option<Effect> {
        let id = pending.validation;
        match (pending.action, event) {
            (
                Action::Show(findings),
                Event::BatchFindings {
                    validation,
                    first,
                    total,
                    findings: page,
                },
            ) if validation == id => self.accept_page(id, findings, first, total, page),
            (
                Action::Export {
                    destination,
                    partial: None,
                    unrecorded,
                },
                Event::BatchExportPrepared {
                    validation,
                    partial,
                },
            ) if validation == id => {
                let partial = partial.to_path_buf().ok();
                self.report = Some(ReportRequest {
                    action: Action::Export {
                        destination,
                        partial,
                        unrecorded,
                    },
                    ..pending
                });
                None
            }
            (Action::Export { unrecorded, .. }, Event::BatchExported { validation, .. })
                if validation == id =>
            {
                let done = "The validation report was exported.";
                self.notice = Some(match unrecorded {
                    None => done.to_owned(),
                    Some(why) => format!("{done} {}", crate::present::unrecorded(&why)),
                });
                None
            }
            (Action::Remove { rest }, Event::BatchForgotten { validation }) if validation == id => {
                self.files.retain(|file| file.id != id);
                self.remove_reports(rest)
            }
            (_, event) => {
                self.notice = Some(refusal(event));
                None
            }
        }
    }

    fn accept_page(
        &mut self,
        validation: u64,
        mut retained: Vec<Finding>,
        first: u64,
        total: u64,
        page: Vec<Finding>,
    ) -> Option<Effect> {
        let file = self.file(validation)?;
        let Phase::Report(outcome) = &file.phase else {
            return None;
        };
        let BatchOutcome::Validated {
            fingerprint,
            digest,
            summary,
            total: expected,
        } = &**outcome
        else {
            return None;
        };
        let end = first.saturating_add(page.len() as u64);
        if first != retained.len() as u64
            || total != *expected
            || total > u64::from(summary.finding_limit.min(MAX_VALIDATION_FINDINGS))
            || page.len() > MAX_PAGE_ELEMENTS as usize
            || end > total
            || (first < total && page.is_empty())
        {
            self.notice = Some("The worker returned an invalid validation page.".into());
            return None;
        }
        retained.extend(page);
        if end < total {
            self.fetch(validation, retained)
        } else {
            Some(Effect::Show(Report {
                path: file.path.clone(),
                fingerprint: *fingerprint,
                digest: digest.clone(),
                summary: (**summary).clone(),
                findings: retained,
            }))
        }
    }

    fn fetch(&mut self, validation: u64, findings: Vec<Finding>) -> Option<Effect> {
        let first = findings.len() as u64;
        self.begin_report_request(
            validation,
            Action::Show(findings),
            Command::BatchFindings {
                validation,
                first,
                count: MAX_PAGE_ELEMENTS,
            },
        )
    }

    fn begin_report_request(
        &mut self,
        validation: u64,
        action: Action,
        command: Command,
    ) -> Option<Effect> {
        if self.report.is_some() {
            self.notice = Some("Wait for the current report operation.".into());
            return None;
        }
        self.notice = None;
        let request = self.next();
        self.report = Some(ReportRequest {
            request,
            validation,
            action,
        });
        Some(Effect::Send(request, command))
    }

    fn file(&self, validation: u64) -> Option<&File> {
        self.files.iter().find(|file| file.id == validation)
    }

    fn file_mut(&mut self, validation: u64) -> Option<&mut File> {
        self.files.iter_mut().find(|file| file.id == validation)
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

fn refusal(event: Event) -> String {
    match event {
        Event::Error { message, .. } => message,
        _ => "The validation worker returned an unexpected reply.".into(),
    }
}

#[cfg(test)]
mod tests {
    use studio_domain::validation::{Severity, ValidationCompletion};

    use super::*;

    fn validated(total: u64, omitted: u64) -> BatchOutcome {
        BatchOutcome::Validated {
            fingerprint: SourceFingerprint {
                len: 36,
                modified: None,
            },
            digest: SourceDigest {
                sha256: "0".repeat(64),
                bytes: 36,
            },
            summary: Box::new(ValidationSummary {
                schema: VALIDATION_SCHEMA,
                buffer: None,
                spec_revision: "AV2 v1.0.0".into(),
                codec_revision: "fixture".into(),
                engine_version: "fixture".into(),
                strict: false,
                context: None,
                scope: "Fixture".into(),
                completion: ValidationCompletion::EndOfInput,
                checked_obus: 4,
                last_checked_obu_end: Some(36),
                malformed_units: 0,
                finalized: true,
                errors: total + omitted,
                warnings: 0,
                info: 0,
                finding_limit: MAX_VALIDATION_FINDINGS,
                omitted,
            }),
            total,
        }
    }

    #[test]
    fn a_job_says_which_details_the_report_leaves_out_and_how_to_get_them() {
        let limit = u64::from(MAX_VALIDATION_FINDINGS);
        for (total, omitted, text) in [
            (
                0,
                5,
                "Clear finished validations in Jobs, then validate this file again.",
            ),
            (limit, 5, "Correct the findings in the list"),
            (5, 0, ""),
        ] {
            let file = File {
                id: 1,
                path: "/media/a.obu".into(),
                phase: Phase::Report(Box::new(validated(total, omitted))),
                archived: true,
            };
            let detail = crate::present::jobs::line(&crate::jobs::validation(&file)).detail;
            assert!(detail.contains(text), "{detail}");
            assert_eq!(
                detail.contains("omits 5 findings"),
                omitted != 0,
                "{detail}"
            );
        }
    }

    #[test]
    fn a_batch_has_no_fixed_number_of_files() {
        let mut batch = Batch::default();
        let paths = vec!["/media/a.obu".into(); 3000];
        let effect = batch.start(paths, ValidationSettings::default());
        assert!(effect.is_some() && batch.notice.is_none());
        assert_eq!(batch.files.len(), 3000);
    }

    #[test]
    fn clearing_removes_only_the_files_that_have_finished() {
        let mut batch = Batch::default();
        let phases = [
            (Phase::Report(Box::new(validated(1, 0))), true),
            (Phase::Cancelled, false),
            (Phase::Report(Box::new(validated(1, 0))), true),
            (Phase::Validating, false),
        ];
        for (id, (phase, archived)) in (1..).zip(phases) {
            batch.files.push(File {
                id,
                path: "/media/a.obu".into(),
                phase,
                archived,
            });
        }
        batch.next_id = 10;
        assert!(batch.can_clear());
        let mut next = batch.clear_finished();
        // The user can start another batch, and a file that finishes then stays.
        batch.files[2].phase = Phase::Report(Box::new(validated(1, 0)));
        batch.files[2].archived = true;
        let mut removed = Vec::new();
        while let Some(Effect::Send(request, Command::BatchForget { validation })) = next {
            removed.push(validation);
            next = batch.event(request, Event::BatchForgotten { validation });
        }
        assert_eq!(removed, [3, 1]);
        let left: Vec<_> = batch.files.iter().map(|file| file.id).collect();
        assert_eq!(left, [4]);
        assert!(!batch.can_clear() && batch.notice.is_none());
    }

    #[test]
    fn a_report_of_a_batch_shows_every_retained_finding() {
        let total = u64::from(MAX_VALIDATION_FINDINGS);
        let mut batch = Batch::default();
        let settings = ValidationSettings::default();
        let Some(Effect::Send(check, _)) = batch.start(vec!["/media/a.obu".into()], settings)
        else {
            unreachable!("the settings are checked first")
        };
        let _ = batch.event(check, Event::BatchSettingsChecked);
        let validation = batch.files[0].id;
        let _ = batch.event(
            validation,
            Event::BatchValidated {
                outcome: Box::new(validated(total, 0)),
            },
        );
        let mut next = batch.show(validation);
        while let Some(Effect::Send(request, Command::BatchFindings { first, count, .. })) = next {
            let finding = Finding {
                rule_id: "fixture/rule".into(),
                severity: Severity::Error,
                message: "Fixture finding".into(),
                spec_section: None,
                file_offset: None,
                stream_offset: None,
                bit_offset: None,
                extended_layer_id: None,
            };
            let rows = (total - first).min(u64::from(count));
            next = batch.event(
                request,
                Event::BatchFindings {
                    validation,
                    first,
                    total,
                    findings: vec![finding; usize::try_from(rows).unwrap_or_default()],
                },
            );
        }
        let Some(Effect::Show(report)) = next else {
            unreachable!("{:?}", batch.notice)
        };
        assert_eq!(report.findings.len() as u64, total);
    }
}
