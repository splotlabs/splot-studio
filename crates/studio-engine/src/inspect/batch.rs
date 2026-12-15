// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Batch results belong to the inspect process and outlive its open documents.

use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::SyncSender;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::buffer::{BufferCheck, BufferPage, Unavailable};
use studio_domain::job::{FailureCode, WirePath};
use studio_domain::protocol::{Command, ErrorCode, Event};
use studio_domain::validation::{
    BatchOutcome, ContextIdentity, Finding, MAX_BATCH_FILES, ReportFormat, ValidationCompletion,
    ValidationSettings,
};

use super::document::{Document, Refusal, evidence::page};
use super::{Pending, Queued, Shared, buffer, refusal, report, validation};
use crate::output::FileId;

#[derive(Debug)]
pub(super) enum Request {
    CheckSettings(ValidationSettings),
    Validate {
        source: WirePath,
        settings: ValidationSettings,
    },
    BufferPage {
        validation: u64,
        page: u32,
    },
    Findings {
        validation: u64,
        first: u64,
        count: u32,
    },
    Export {
        validation: u64,
        destination: WirePath,
        format: ReportFormat,
    },
    Forget(u64),
}

impl Request {
    pub(super) fn from_command(command: &Command) -> Option<Self> {
        Some(match command {
            Command::BatchCheckSettings { settings } => Self::CheckSettings(settings.clone()),
            Command::BatchValidate { source, settings } => Self::Validate {
                source: source.clone(),
                settings: settings.clone(),
            },
            Command::BatchBufferPage { validation, page } => Self::BufferPage {
                validation: *validation,
                page: *page,
            },
            Command::BatchFindings {
                validation,
                first,
                count,
            } => Self::Findings {
                validation: *validation,
                first: *first,
                count: *count,
            },
            Command::BatchExport {
                validation,
                destination,
                format,
            } => Self::Export {
                validation: *validation,
                destination: destination.clone(),
                format: *format,
            },
            Command::BatchForget { validation } => Self::Forget(*validation),
            _ => return None,
        })
    }
}

pub(super) fn queue<W: Write>(
    shared: &Shared<W>,
    requests: &SyncSender<Queued>,
    id: u64,
    request: Request,
) {
    if matches!(request, Request::Validate { .. }) {
        let operation = Pending::BatchValidation(id);
        let mut ledger = shared.ledger();
        if ledger.contains(operation) {
            drop(ledger);
            shared.send(id, duplicate());
        } else if requests
            .try_send((id, 0, super::Request::Batch(request)))
            .is_ok()
        {
            ledger.queue(operation);
        } else {
            drop(ledger);
            shared.send(id, busy());
        }
    } else if requests
        .try_send((id, 0, super::Request::Batch(request)))
        .is_err()
    {
        shared.send(id, busy());
    }
}

#[derive(Default)]
pub(super) struct Archive {
    entries: Vec<(u64, Entry)>,
    newest: Option<u64>,
}

struct Entry {
    source: PathBuf,
    source_id: Option<FileId>,
    strict: bool,
    buffer_requested: bool,
    context: Option<ContextIdentity>,
    outcome: BatchOutcome,
    findings: Vec<Finding>,
    pages: Vec<BufferPage>,
}

impl Archive {
    pub(super) fn work<W: Write>(&mut self, shared: &Shared<W>, id: u64, request: Request) {
        let event = match request {
            Request::CheckSettings(settings) => match validation::check_settings(&settings) {
                Ok(_) => Event::BatchSettingsChecked,
                Err(error) => refusal(ErrorCode::Malformed, error.message),
            },
            Request::Validate { source, settings } => {
                let operation = Pending::BatchValidation(id);
                let event = self.validate(id, &source, &settings, shared, operation);
                let mut ledger = shared.ledger();
                ledger.settle(operation);
                shared.send(id, event);
                drop(ledger);
                return;
            }
            Request::BufferPage { validation, page } => self.buffer_page(validation, page),
            Request::Findings {
                validation,
                first,
                count,
            } => self.findings(validation, first, count),
            Request::Export {
                validation,
                destination,
                format,
            } => self.export(shared, id, validation, &destination, format),
            Request::Forget(validation) => {
                if let Some(at) = self.entries.iter().position(|(id, _)| *id == validation) {
                    self.entries.remove(at);
                    Event::BatchForgotten { validation }
                } else {
                    missing()
                }
            }
        };
        shared.send(id, event);
    }

    fn validate<W: Write>(
        &mut self,
        id: u64,
        source: &WirePath,
        settings: &ValidationSettings,
        shared: &Shared<W>,
        operation: Pending,
    ) -> Event {
        if self.newest.is_some_and(|newest| id <= newest) {
            return duplicate();
        }
        if self.entries.len() >= MAX_BATCH_FILES {
            return refusal(
                ErrorCode::Busy,
                format!("Keep at most {MAX_BATCH_FILES} batch reports."),
            );
        }
        let source_path = match source.to_path_buf() {
            Ok(path) => path,
            Err(error) => return refusal(ErrorCode::Malformed, error.to_string()),
        };
        let context = match validation::check_settings(settings) {
            Ok(context) => context,
            Err(error) => return refusal(ErrorCode::Malformed, error.message),
        };
        let mut entry = Entry {
            source: source_path,
            source_id: None,
            strict: settings.strict,
            buffer_requested: settings.buffer,
            context,
            outcome: BatchOutcome::Failed {
                code: AnalysisFailure::Cancelled,
                message: "Validation was cancelled before the source opened.".into(),
            },
            findings: Vec::new(),
            pages: Vec::new(),
        };
        let cancelled = || shared.cancelled(operation);
        if !cancelled() {
            entry.collect(id, source, settings, &cancelled, &|| {
                shared.send(id, Event::BatchValidating { validation: id });
            });
        }
        let outcome = Box::new(entry.outcome.clone());
        self.entries.push((id, entry));
        self.newest = Some(id);
        Event::BatchValidated { outcome }
    }

    fn find(&self, validation: u64) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|(id, _)| *id == validation)
            .map(|(_, entry)| entry)
    }

    fn checked(&self, validation: u64) -> Result<&Entry, String> {
        let entry = self.find(validation).ok_or(NO_REPORT)?;
        if let BatchOutcome::Validated { fingerprint, .. } = &entry.outcome {
            let checked = entry.source_id.as_ref().map(|identity| {
                crate::source::still_the_same(&entry.source, identity, *fingerprint)
            });
            match checked {
                Some(Ok(())) => {}
                // A stat that the system refuses is not a change.
                Some(Err(crate::job::Stop::Failed(failure)))
                    if failure.code == FailureCode::InvalidSource =>
                {
                    return Err(failure.message);
                }
                _ => {
                    return Err(
                        "The source changed. Validate it again to inspect its findings.".into(),
                    );
                }
            }
        }
        Ok(entry)
    }

    fn buffer_page(&self, validation: u64, page: u32) -> Event {
        let entry = match self.checked(validation) {
            Ok(entry) => entry,
            Err(error) => return refusal(ErrorCode::WrongState, error),
        };
        let BatchOutcome::Validated { digest, .. } = &entry.outcome else {
            return missing();
        };
        let Some(data) = entry.pages.get(page as usize) else {
            return refusal(ErrorCode::Malformed, "The buffer page is unavailable.");
        };
        Event::BatchBufferPage {
            validation,
            page,
            digest: digest.clone(),
            data: Box::new(data.clone()),
        }
    }

    fn findings(&self, validation: u64, first: u64, count: u32) -> Event {
        let entry = match self.checked(validation) {
            Ok(entry) => entry,
            Err(error) => return refusal(ErrorCode::WrongState, error),
        };
        match page(&entry.findings, first, count) {
            Ok(page) => Event::BatchFindings {
                validation,
                first,
                total: page.total,
                findings: page.entries,
            },
            Err(error) => refusal(ErrorCode::Malformed, error.message),
        }
    }

    fn export<W: Write>(
        &self,
        shared: &Shared<W>,
        request: u64,
        validation: u64,
        destination: &WirePath,
        format: ReportFormat,
    ) -> Event {
        let Some(entry) = self.find(validation) else {
            return missing();
        };
        let destination = match destination.to_path_buf() {
            Ok(path) => path,
            Err(error) => return refusal(ErrorCode::Malformed, error.to_string()),
        };
        let report = report::Report {
            source: &entry.source,
            source_id: entry.source_id.as_ref(),
            strict: entry.strict,
            buffer_requested: entry.buffer_requested,
            context: entry.context.as_ref(),
            outcome: &entry.outcome,
            findings: &entry.findings,
            pages: &entry.pages,
        };
        let prepared = |partial: &std::path::Path| {
            let event = Event::BatchExportPrepared {
                validation,
                partial: WirePath::from_path(partial),
            };
            shared.announce(request, event, partial)
        };
        match report::export(&destination, &report, format, &prepared, &|| {
            shared.stopped()
        }) {
            Ok(bytes) => Event::BatchExported { validation, bytes },
            Err(error) => refusal(ErrorCode::WrongState, error.to_string()),
        }
    }
}

impl Entry {
    fn collect(
        &mut self,
        id: u64,
        source: &WirePath,
        settings: &ValidationSettings,
        cancelled: &dyn Fn() -> bool,
        validating: &dyn Fn(),
    ) {
        let report = (|| {
            let mut document = Document::open(source, cancelled)?;
            self.source_id = Some(document.identity().clone());
            validating();
            let fingerprint = document.summary().fingerprint;
            let (mut evidence, digest) = document.collect_validation(settings, cancelled)?;
            if settings.buffer {
                let summary = &mut evidence.summary;
                let check = if summary.complete()
                    && digest.bytes == fingerprint.len
                    && document.summary().digest.as_deref() == Some(&digest)
                {
                    let key = BufferCheck::key(id, digest.clone(), summary.codec_revision.clone());
                    let index =
                        buffer::Task::prepare(&mut document, Box::new(key), id)?.run(cancelled)?;
                    let (check, pages) = index.batch(cancelled)?;
                    document.verified_path()?;
                    self.pages = pages;
                    check
                } else {
                    let reason = if summary.malformed_units > 0
                        || summary.completion == ValidationCompletion::MalformedInput
                    {
                        Unavailable::Malformed
                    } else {
                        Unavailable::Partial
                    };
                    BufferCheck::collect(&[], Some(reason), digest.bytes).ok_or_else(|| {
                        Refusal::new(AnalysisFailure::InvalidRequest, "Invalid buffer coverage.")
                    })?
                };
                if cancelled() {
                    self.pages.clear();
                    return Err(buffer::cancelled());
                }
                summary.buffer = Some(Box::new(check));
            }
            let total = evidence.findings.len() as u64;
            self.findings = evidence.findings;
            Ok(BatchOutcome::Validated {
                fingerprint,
                digest,
                summary: Box::new(evidence.summary),
                total,
            })
        })();
        self.outcome = report
            .unwrap_or_else(|Refusal { code, message, .. }| BatchOutcome::Failed { code, message });
    }
}

fn duplicate() -> Event {
    refusal(
        ErrorCode::WrongState,
        "Use increasing batch validation request IDs.",
    )
}

const NO_REPORT: &str = "The batch report is unavailable.";

fn missing() -> Event {
    refusal(ErrorCode::WrongState, NO_REPORT)
}

fn busy() -> Event {
    refusal(ErrorCode::Busy, "The inspect request queue is full.")
}
