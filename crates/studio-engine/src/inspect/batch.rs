// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Batch results belong to the inspect process and outlive its open documents.

use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::SyncSender;

use studio_domain::analysis::AnalysisFailure;
use studio_domain::buffer::{BufferCheck, BufferPage, Observation, Unavailable};
use studio_domain::job::{FailureCode, WirePath};
use studio_domain::protocol::{Command, ErrorCode, Event};
use studio_domain::validation::{
    BatchOutcome, ContextIdentity, Finding, ReportFormat, ValidationCompletion, ValidationSettings,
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

/// The memory for the findings and buffer events of all reports. A damaged file can fill about
/// 16 MiB. A report that does not fit keeps its verdict and counts, and says what it leaves out.
const MAX_ARCHIVE_BYTES: usize = 512 << 20;

pub(super) struct Archive {
    entries: Vec<(u64, Entry)>,
    newest: Option<u64>,
    budget: usize,
    /// The bytes of the budget that the entries use.
    used: usize,
}

impl Default for Archive {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            newest: None,
            budget: MAX_ARCHIVE_BYTES,
            used: 0,
        }
    }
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
                    let (_, entry) = self.entries.remove(at);
                    self.used -= entry.bytes();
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
        entry.fit(self.budget.saturating_sub(self.used));
        self.used += entry.bytes();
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
    fn bytes(&self) -> usize {
        self.findings.iter().map(finding_bytes).sum::<usize>() + self.page_bytes()
    }

    fn page_bytes(&self) -> usize {
        let events = self.pages.iter().map(|page| page.events.capacity());
        self.pages.capacity() * size_of::<BufferPage>()
            + events.sum::<usize>() * size_of::<Observation>()
    }

    /// Keeps the evidence that fits in `room` bytes, and records what is left out. The buffer
    /// events depend on each other, so the report keeps all of them or none.
    fn fit(&mut self, mut room: usize) {
        let BatchOutcome::Validated { summary, total, .. } = &mut self.outcome else {
            return;
        };
        let kept = self
            .findings
            .iter()
            .take_while(|finding| {
                let rest = room.checked_sub(finding_bytes(finding));
                room = rest.unwrap_or(room);
                rest.is_some()
            })
            .count();
        summary.omitted += (self.findings.len() - kept) as u64;
        *total = kept as u64;
        self.findings.truncate(kept);
        self.findings.shrink_to_fit();
        if self.page_bytes() > room {
            self.pages = Vec::new();
            if let BatchOutcome::Validated { summary, .. } = &mut self.outcome
                && let Some(check) = &mut summary.buffer
            {
                check.omitted = true;
            }
        }
    }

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

fn finding_bytes(finding: &Finding) -> usize {
    size_of::<Finding>()
        + finding.rule_id.capacity()
        + finding.message.capacity()
        + finding.spec_section.as_ref().map_or(0, String::capacity)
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

#[cfg(test)]
mod tests {
    use std::path::Path;

    use studio_domain::protocol::read_event;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn validate(archive: &mut Archive, id: u64, source: &Path) -> Result<Event, String> {
        let request = Request::Validate {
            source: WirePath::from_path(source),
            settings: ValidationSettings {
                buffer: true,
                ..ValidationSettings::default()
            },
        };
        answer(archive, id, request)
    }

    fn answer(archive: &mut Archive, id: u64, request: Request) -> Result<Event, String> {
        let shared = Shared::new(Vec::new());
        archive.work(&shared, id, request);
        let output = shared.out();
        let mut bytes = output.writer.as_slice();
        let mut last = None;
        while let Some((event, _)) = read_event(&mut bytes).map_err(|error| error.to_string())? {
            last = Some(event.body);
        }
        last.ok_or_else(|| "Missing reply".into())
    }

    /// The retained findings, the omitted findings, the errors and whether events are omitted.
    fn evidence(event: Event) -> Result<(u64, u64, u64, bool), String> {
        let Event::BatchValidated { outcome } = event else {
            return Err(format!("Expected a report. Received {event:?}"));
        };
        let BatchOutcome::Validated { summary, total, .. } = *outcome else {
            return Err("Expected validation evidence.".into());
        };
        let events = summary.buffer.as_ref().is_some_and(|check| check.omitted);
        Ok((total, summary.omitted, summary.errors, events))
    }

    #[test]
    fn a_full_archive_omits_findings_until_a_removal_gives_the_room_back() -> TestResult {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("truncated.obu");
        std::fs::write(&source, [0x01, 0x08, 0x02, 0x64])?;
        let mut archive = Archive::default();
        let full = evidence(validate(&mut archive, 1, &source)?)?;
        assert!(full.0 > 0 && full.1 == 0);

        archive.budget = archive.entries[0].1.bytes();
        let (retained, omitted, errors, _) = evidence(validate(&mut archive, 2, &source)?)?;
        assert_eq!((retained, omitted, errors), (0, full.0, full.2));

        answer(&mut archive, 3, Request::Forget(1))?;
        assert_eq!(evidence(validate(&mut archive, 4, &source)?)?, full);
        Ok(())
    }

    #[test]
    fn a_schedule_without_room_keeps_its_verdict_and_can_be_exported() -> TestResult {
        let source =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inspect/fixtures/c12-reset.obu");
        let dir = tempfile::tempdir()?;
        let mut archive = Archive::default();
        let first = validate(&mut archive, 1, &source)?;
        assert!(!evidence(first.clone())?.3 && !archive.entries[0].1.pages.is_empty());
        archive.budget = archive.entries[0].1.bytes();
        let second = validate(&mut archive, 2, &source)?;
        assert!(evidence(second.clone())?.3 && archive.entries[1].1.pages.is_empty());

        let (Event::BatchValidated { outcome: a }, Event::BatchValidated { outcome: b }) =
            (first, second)
        else {
            return Err("Missing reports".into());
        };
        let (
            BatchOutcome::Validated { summary: a, .. },
            BatchOutcome::Validated { summary: b, .. },
        ) = (*a, *b)
        else {
            return Err("Missing evidence".into());
        };
        let (Some(a), Some(b)) = (a.buffer, b.buffer) else {
            return Err("Missing checks".into());
        };
        assert_eq!((a.events, a.epochs), (b.events, b.epochs));
        assert!(b.description().contains("leaves out its events"));

        let entry = &archive.entries[1].1;
        let report = report::Report {
            source: &entry.source,
            source_id: entry.source_id.as_ref(),
            strict: entry.strict,
            buffer_requested: entry.buffer_requested,
            context: None,
            outcome: &entry.outcome,
            findings: &entry.findings,
            pages: &entry.pages,
        };
        let path = dir.path().join("report.txt");
        report::export(&path, &report, ReportFormat::Text, &|_| Ok(()), &|| false)?;
        assert!(std::fs::read_to_string(path)?.contains("leaves out its events"));
        Ok(())
    }
}
