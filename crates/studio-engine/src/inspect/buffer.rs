// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Source checks and transport for Splot's bounded AV2 buffer simulation.

use std::fs::File;
use std::io::BufReader;

use splot_validate::buffer::{self as native, ModelError, Schedule};
use studio_domain::analysis::{AnalysisFailure, ProblemKind, ScanOutcome};
use studio_domain::buffer::{
    BUFFER_PAGE, BUFFER_SCHEMA, BUFFER_SPEC, BufferCheck, BufferKey, BufferPage, BufferReport,
    Clock, EventKind, Group, Observation, Peak, TimingSource, Unavailable,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::protocol::Event;

use super::document::{Checked, HashReader, MAX_RETAINED_ELEMENTS, MAX_UNIT_BYTES};
use super::{Document, Refusal};

pub(super) fn cancelled() -> Refusal {
    Refusal::new(AnalysisFailure::Cancelled, "Buffer analysis stopped.")
}

fn invalid() -> Refusal {
    Refusal::new(
        AnalysisFailure::InvalidRequest,
        "Request the current source, codec and buffer schema.",
    )
}

pub(super) struct Task {
    file: File,
    key: Box<BufferKey>,
    pass: u64,
    outcome: ScanOutcome,
}

impl Task {
    pub(super) fn prepare(
        doc: &mut Document,
        key: Box<BufferKey>,
        pass: u64,
    ) -> Result<Self, Refusal> {
        let file = doc.open_evidence_source()?;
        let source = doc.summary();
        if key.schema != BUFFER_SCHEMA
            || key.codec_revision != env!("SPLOT_CODEC_REVISION")
            || source.digest.as_deref() != Some(&key.digest)
        {
            return Err(invalid());
        }
        let outcome = source.outcome.clone();
        doc.begin_buffer(pass)?;
        Ok(Self {
            file,
            key,
            pass,
            outcome,
        })
    }

    pub(super) fn run(self, stop: &dyn Fn() -> bool) -> Result<Index, Refusal> {
        if stop() {
            return Err(cancelled());
        }
        let mut total = 0;
        let epochs = match self.outcome {
            ScanOutcome::Damaged { .. } => Err(Unavailable::Malformed),
            ScanOutcome::Stopped { problem } if problem.kind == ProblemKind::Malformed => {
                Err(Unavailable::Malformed)
            }
            ScanOutcome::Scanning | ScanOutcome::Stopped { .. } => Err(Unavailable::Partial),
            ScanOutcome::Complete if self.key.selection != LayerDecodeSelection::Default => {
                Err(Unavailable::Layer)
            }
            ScanOutcome::Complete if self.key.timing != TimingSource::InBand => {
                Err(Unavailable::External)
            }
            ScanOutcome::Complete => {
                let mut input = HashReader::new(Checked::new(self.file, stop));
                let result = native::simulate(
                    BufReader::new(&mut input),
                    MAX_UNIT_BYTES,
                    MAX_RETAINED_ELEMENTS as u64,
                    stop,
                );
                if stop() {
                    return Err(cancelled());
                }
                match result {
                    Err(ModelError::Read) => {
                        return Err(Refusal::new(
                            AnalysisFailure::Io,
                            "Cannot read the buffer analysis source.",
                        ));
                    }
                    Err(ModelError::Cancelled) => return Err(cancelled()),
                    Err(ModelError::Limit) => Err(Unavailable::Limit),
                    Ok(_) if input.finish() != self.key.digest => {
                        return Err(Refusal::new(
                            AnalysisFailure::SourceChanged,
                            "The buffer analysis bytes differ from the indexed source.",
                        ));
                    }
                    Err(error) => Err(unavailable(error)),
                    Ok(runs) => {
                        let mut epochs = Vec::with_capacity(runs.len());
                        for run in runs {
                            if stop() {
                                return Err(cancelled());
                            }
                            let epoch = Epoch::new(run, total)?;
                            total = total.checked_add(epoch.count).ok_or_else(invalid)?;
                            epochs.push(epoch);
                        }
                        Ok(epochs)
                    }
                }
            }
        };
        Ok(Index {
            key: self.key,
            pass: self.pass,
            total,
            epochs,
        })
    }
}

fn unavailable(error: ModelError) -> Unavailable {
    match error {
        ModelError::MissingTiming => Unavailable::MissingTiming,
        ModelError::MissingPresentation => Unavailable::MissingPresentation,
        ModelError::NoRate => Unavailable::NoRate,
        ModelError::Layer => Unavailable::Layer,
        ModelError::OutputOrder => Unavailable::OutputOrder,
        ModelError::UnavailableFrame => Unavailable::Frame,
        ModelError::Malformed => Unavailable::Malformed,
        ModelError::InvalidDelay => Unavailable::InvalidDelay,
        ModelError::InvalidOrder => Unavailable::InvalidOrder,
        ModelError::Arithmetic => Unavailable::Arithmetic,
        _ => Unavailable::Unsupported,
    }
}

#[derive(Debug)]
pub(super) struct Index {
    key: Box<BufferKey>,
    pub pass: u64,
    total: u32,
    epochs: Result<Vec<Epoch>, Unavailable>,
}

#[derive(Debug)]
struct Epoch {
    run: Schedule,
    start: u32,
    count: u32,
    peak: Peak,
    stopped: bool,
}

impl Epoch {
    fn new(run: Schedule, start: u32) -> Result<Self, Refusal> {
        let count = u32::try_from(run.events.len()).map_err(|_| invalid())?;
        let mut peak = Peak {
            position: start,
            fullness: 0,
        };
        let mut previous = 0;
        for (i, event) in (0..count).zip(&run.events) {
            if event.time < previous || event.group >= run.groups.len() {
                return Err(invalid());
            }
            previous = event.time;
            if event.before > peak.fullness {
                peak = Peak {
                    position: start.checked_add(i).ok_or_else(invalid)?,
                    fullness: event.before,
                };
            }
        }
        let stopped = run.events.last().ok_or_else(invalid)?.kind == native::EventKind::Underflow;
        Ok(Self {
            run,
            start,
            count,
            peak,
            stopped,
        })
    }

    fn page(&self, epoch: u32, first: u32) -> Result<BufferPage, Refusal> {
        let run = &self.run;
        let p = run.parameters;
        let slice = run
            .events
            .get((first - self.start) as usize..)
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        let events = slice
            .iter()
            .take(BUFFER_PAGE)
            .map(|event| {
                let g = run.groups.get(event.group).ok_or_else(invalid)?;
                Ok(Observation {
                    group: u32::try_from(event.group).map_err(|_| invalid())?,
                    kind: match event.kind {
                        native::EventKind::FirstBit => EventKind::FirstBit,
                        native::EventKind::LastBit => EventKind::LastBit,
                        native::EventKind::Removal => EventKind::Removal,
                        native::EventKind::Output => EventKind::Output,
                        native::EventKind::Deferred => EventKind::Deferred,
                        native::EventKind::Underflow => EventKind::Underflow,
                    },
                    time: event.time,
                    before: event.before,
                    after: event.after,
                    overflow: event.overflow,
                    source: Group {
                        frame: g.frame,
                        timing: g.timing,
                        sequence: g.sequence,
                        content: g.content,
                        temporal: g.temporal,
                        embedded: g.embedded,
                        coded_bits: g.coded_bits,
                        prefix_bits: g.prefix_bits,
                        removal_time: g.removal_time,
                        random_access: g.random_access,
                        luma_samples: g.luma_samples,
                    },
                })
            })
            .collect::<Result<Vec<_>, Refusal>>()?;
        Ok(BufferPage {
            epoch,
            start: self.start,
            count: self.count,
            peak: self.peak,
            stopped: self.stopped,
            clock: Clock {
                layer: p.layer,
                bit_rate: p.bit_rate,
                decode_rate: p.decode_rate,
                time_scale: p.time_scale,
                decode_tick: p.decode_tick,
                display_interval: p.display_interval,
                decoder_delay: p.decoder_delay,
                encoder_delay: p.encoder_delay,
                low_delay: p.low_delay,
                initial_display_delay_minus_1: p.initial_display_delay_minus_1,
                ticks_per_second: run.ticks_per_second,
                units_per_bit: run.units_per_bit,
            },
            events,
        })
    }
}

impl Index {
    /// Retain the same pages and clock boundaries as the interactive request.
    pub(super) fn batch(
        &self,
        stop: &dyn Fn() -> bool,
    ) -> Result<(BufferCheck, Vec<BufferPage>), Refusal> {
        let mut pages = Vec::new();
        if let Ok(epochs) = &self.epochs {
            for (i, epoch) in epochs.iter().enumerate() {
                let number = u32::try_from(i).map_err(|_| invalid())?;
                for offset in (0..epoch.count).step_by(BUFFER_PAGE) {
                    if stop() {
                        return Err(cancelled());
                    }
                    pages.push(epoch.page(number, epoch.start + offset)?);
                }
            }
        }
        let check = BufferCheck::collect(
            &pages,
            self.epochs.as_ref().err().copied(),
            self.key.digest.bytes,
        )
        .ok_or_else(invalid)?;
        Ok((check, pages))
    }

    pub(super) fn answer(&self, doc: &Document, first: u32) -> Result<Event, Refusal> {
        if doc.summary().digest.as_deref() != Some(&self.key.digest) {
            return Err(invalid());
        }
        let result = match &self.epochs {
            Err(why) if first == 0 => Err(*why),
            Ok(epochs) if first < self.total => {
                let i = epochs
                    .partition_point(|epoch| epoch.start <= first)
                    .checked_sub(1)
                    .ok_or_else(invalid)?;
                Ok(epochs[i].page(u32::try_from(i).map_err(|_| invalid())?, first)?)
            }
            _ => return Err(invalid()),
        };
        Ok(Event::AnalysisBufferReady {
            report: Box::new(BufferReport {
                key: (*self.key).clone(),
                pass: self.pass,
                spec_revision: BUFFER_SPEC.into(),
                first,
                total: self.total,
                result,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, path::Path};
    use studio_domain::job::WirePath;
    use studio_domain::protocol::read_event;

    use super::*;
    use crate::inspect::{EvidenceIndex, Pending, Shared, settle_evidence};

    fn fixture() -> WirePath {
        WirePath::from_path(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inspect/fixtures/c12-8bit.obu"),
        )
    }

    fn key(doc: &Document) -> Result<Box<BufferKey>, Refusal> {
        Ok(Box::new(BufferKey {
            document: 1,
            digest: *doc.summary().digest.clone().ok_or_else(invalid)?,
            codec_revision: env!("SPLOT_CODEC_REVISION").into(),
            schema: BUFFER_SCHEMA,
            selection: LayerDecodeSelection::Default,
            timing: TimingSource::InBand,
        }))
    }

    #[test]
    fn read_ahead_does_not_make_an_indexed_prefix_complete() -> Result<(), Refusal> {
        let mut source = Document::open_progressive(&fixture(), None, || false)?;
        assert_eq!(source.summary().outcome, ScanOutcome::Scanning);
        let request = key(&source)?;
        let index = Task::prepare(source.document_mut(), request, 1)?.run(&|| false)?;
        let Event::AnalysisBufferReady { report } = index.answer(&source, 0)? else {
            return Err(invalid());
        };
        assert_eq!(report.result, Err(Unavailable::Partial));
        assert_eq!(report.total, 0);
        Ok(())
    }

    #[test]
    fn cancellation_during_read_or_before_publication_leaves_no_pages() -> Result<(), Refusal> {
        let mut doc = Document::open(&fixture(), &|| false)?;
        let key = key(&doc)?;
        let task = Task::prepare(&mut doc, key.clone(), 1)?;
        let polls = Cell::new(0);
        let stopped = task.run(&|| {
            polls.set(polls.get() + 1);
            polls.get() >= 4
        });
        assert!(matches!(
            stopped,
            Err(Refusal {
                code: AnalysisFailure::Cancelled,
                ..
            })
        ));
        assert!(doc.buffer_page(1, 0).is_err());

        let shared = Shared::new(Vec::new());
        let op = Pending::Buffer {
            document: 1,
            pass: 2,
        };
        shared.ledger().queue(op);
        let index = Task::prepare(&mut doc, key, 2)?.run(&|| false)?;
        let answer = index.answer(&doc, 0)?;
        shared.cancel(3, op);
        settle_evidence(
            &shared,
            2,
            op,
            answer,
            Some((&mut doc, EvidenceIndex::Buffer(Box::new(index)))),
        );
        assert!(doc.buffer_page(2, 0).is_err());
        let output = shared.out();
        let mut bytes = output.writer.as_slice();
        let mut next = || {
            read_event(&mut bytes)
                .ok()
                .flatten()
                .map(|(event, _)| event.body)
        };
        assert!(matches!(next(), Some(Event::CancelRequested)));
        assert!(matches!(
            next(),
            Some(Event::AnalysisFailed {
                code: AnalysisFailure::Cancelled,
                ..
            })
        ));
        Ok(())
    }
}
