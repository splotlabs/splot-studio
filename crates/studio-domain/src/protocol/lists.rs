// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Commands and events with a list that can be longer than a JSON message.
//! The records of the list follow the envelope.

use std::io::{Read, Write};

use super::frame::write_header;
use super::{Command, Envelope, Event, ProtocolError};
use crate::blocks::wire::{read_records, write_records};
use crate::compare::metrics::{MAX_METRIC_PAIRS, MetricRequest};
use crate::compare::{Clock, MAX_ALIGNMENT_SEGMENTS, MAX_CLOCK_RUNS, Mapping};
use crate::timeline::MAX_TIMELINE_BUCKETS;

/// Writes one command and its lists, then flushes.
///
/// # Errors
/// See [`write_message`](super::write_message).
pub fn write_command(
    writer: &mut impl Write,
    request_id: u64,
    mut command: Command,
) -> Result<(), ProtocolError> {
    // A saved measurement keeps its runs in JSON, a message does not.
    let runs = metrics(&mut command).map(|request| std::mem::take(&mut request.runs));
    let envelope = Envelope::new(request_id, command);
    write_header(writer, &envelope)?;
    if let Command::ComparePlay { request } = &envelope.body {
        write_records(writer, request.mapping.segments())?;
        write_clock(writer, &request.clock_a)?;
        write_clock(writer, &request.clock_b)?;
    }
    if let Some(runs) = runs {
        write_records(writer, &runs)?;
    }
    writer.flush()?;
    Ok(())
}

/// Reads the lists of a decoded command that has any.
///
/// # Errors
/// After an error the next message cannot be found.
pub fn read_command_lists(
    reader: &mut impl Read,
    command: &mut Command,
) -> Result<(), ProtocolError> {
    if let Command::ComparePlay { request } = command {
        let segments = read_records(reader, MAX_ALIGNMENT_SEGMENTS as u64)?;
        request.mapping = Mapping::new(segments).ok_or(ProtocolError::InvalidList)?;
        read_clock(reader, &mut request.clock_a)?;
        read_clock(reader, &mut request.clock_b)?;
    }
    if let Some(request) = metrics(command) {
        if !request.runs.is_empty() {
            return Err(ProtocolError::InvalidList);
        }
        request.runs = read_records(reader, request.coverage.pairs.min(MAX_METRIC_PAIRS))?;
    }
    Ok(())
}

fn metrics(command: &mut Command) -> Option<&mut MetricRequest> {
    match command {
        Command::CompareScan { request } => Some(&mut request.metrics),
        Command::CompareMeasure { request, .. } => Some(request),
        _ => None,
    }
}

fn write_clock(writer: &mut impl Write, clock: &Clock) -> Result<(), ProtocolError> {
    match clock {
        Clock::Exact { runs, .. } => write_records(writer, runs),
        Clock::Absent | Clock::Unusable { .. } => Ok(()),
    }
}

fn read_clock(reader: &mut impl Read, clock: &mut Clock) -> Result<(), ProtocolError> {
    if let Clock::Exact { runs, .. } = clock {
        *runs = read_records(reader, MAX_CLOCK_RUNS as u64)?;
    }
    Ok(())
}

/// Writes an event that has such a list. `false` is another event.
pub(super) fn write(
    writer: &mut impl Write,
    envelope: &Envelope<Event>,
) -> Result<bool, ProtocolError> {
    match &envelope.body {
        Event::StatisticsReady { report } => {
            if !report.frames_match() {
                return Err(ProtocolError::InvalidList);
            }
            let header = Event::StatisticsReady {
                report: Box::new(report.without_frames()),
            };
            write_header(writer, &Envelope::new(envelope.request_id, header))?;
            write_records(writer, &report.frames)?;
        }
        Event::AnalysisTimeline { page, .. } => {
            if !page.buckets_match() {
                return Err(ProtocolError::InvalidList);
            }
            write_header(writer, envelope)?;
            write_records(writer, &page.buckets)?;
        }
        Event::CompareDescribed { facts, .. } => {
            write_header(writer, envelope)?;
            write_clock(writer, &facts.clock)?;
        }
        _ => return Ok(false),
    }
    writer.flush()?;
    Ok(true)
}

/// Reads the list of an event that has one.
pub(super) fn read(reader: &mut impl Read, event: &mut Event) -> Result<(), ProtocolError> {
    let valid = match event {
        Event::StatisticsReady { report } => {
            let limit = report.key.policy.selected(report.coded).unwrap_or_default();
            if !report.frames.is_empty() {
                return Err(ProtocolError::InvalidList);
            }
            report.frames = read_records(reader, limit)?;
            report.frames_match()
        }
        Event::AnalysisTimeline { page, .. } => {
            page.buckets = read_records(reader, u64::from(MAX_TIMELINE_BUCKETS))?;
            page.buckets_match()
        }
        Event::CompareDescribed { facts, .. } => {
            read_clock(reader, &mut facts.clock)?;
            true
        }
        _ => true,
    };
    if valid {
        Ok(())
    } else {
        Err(ProtocolError::InvalidList)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::SourceDigest;
    use crate::blocks::{BlockCoverage, BlockFrame};
    use crate::identity::DecodeLayers;
    use crate::layers::LayerDecodeSelection;
    use crate::preview::GrainPolicy;
    use crate::protocol::{read_event, write_inspect_event, write_message};
    use crate::statistics::{
        CapturePolicy, Cost, Costs, FileAccounting, FrameStatistics, STATISTICS_SCHEMA,
        SequenceFlags, Statistics, StatisticsEnd, StatisticsKey, ToolCounts,
    };
    use crate::timeline::TimelineFileBytes;

    fn frame(ordinal: u64) -> FrameStatistics {
        FrameStatistics {
            ordinal,
            frame: BlockFrame {
                coded_offset: ordinal * 9,
                sequence_offset: 0,
                layers: DecodeLayers {
                    extended: 0,
                    embedded: 0,
                    temporal: 0,
                },
            },
            enabled: SequenceFlags::default(),
            coverage: BlockCoverage::Complete,
            shared: ToolCounts::default(),
            luma: ToolCounts::default(),
            chroma: ToolCounts::default(),
            costs: Costs::default(),
            blocks: ordinal,
            complete_costs: 0,
            cost: Cost::default(),
        }
    }

    fn report(frames: u64) -> Statistics {
        Statistics {
            key: StatisticsKey {
                schema: STATISTICS_SCHEMA,
                document: 1,
                scan: 2,
                digest: SourceDigest {
                    bytes: 0,
                    sha256: "0".repeat(64),
                },
                codec_revision: "codec".into(),
                selection: LayerDecodeSelection::Default,
                grain: GrainPolicy::Skip,
                policy: CapturePolicy::default(),
                filter: None,
            },
            bytes: FileAccounting {
                timeline: TimelineFileBytes {
                    file: 0,
                    obu: 0,
                    assigned_obu: 0,
                    unassigned_obu: 0,
                    framing: 0,
                    unclassified: 0,
                },
                wrapper: 0,
                prefixes: 0,
                headers: 0,
                payloads: 0,
            },
            coded: frames,
            outputs: frames,
            frames: (0..frames).map(frame).collect(),
            shared: ToolCounts::default(),
            luma: ToolCounts::default(),
            chroma: ToolCounts::default(),
            records: 0,
            pages: 0,
            replay_bytes: 0,
            costs: Costs::default(),
            end: StatisticsEnd::EndOfStream,
            hits: None,
        }
    }

    fn ready(report: Statistics) -> Envelope<Event> {
        Envelope::new(
            7,
            Event::StatisticsReady {
                report: Box::new(report),
            },
        )
    }

    /// 10,000 frames are more than a JSON message holds.
    #[test]
    fn statistics_of_a_long_stream_travel_whole() -> Result<(), ProtocolError> {
        let sent = ready(report(10_000));
        let mut wire = Vec::new();
        write_inspect_event(&mut wire, &sent)?;
        let (got, _) = read_event(&mut wire.as_slice())?.ok_or(ProtocolError::Truncated)?;
        assert_eq!(got, sent);
        let cut = read_event(&mut &wire[..wire.len() - 1]);
        assert!(cut.is_err(), "{cut:?}");
        Ok(())
    }

    #[test]
    fn statistics_with_frames_that_do_not_fit_are_refused() -> Result<(), ProtocolError> {
        type Change = fn(&mut Statistics);
        let changes: [Change; 4] = [
            |report| report.coded = 2,
            |report| report.key.policy.first = 1,
            |report| report.key.policy.stride = 2,
            |report| report.frames[1].ordinal = 5,
        ];
        for (at, change) in changes.into_iter().enumerate() {
            let mut bad = report(3);
            change(&mut bad);
            let refused = write_inspect_event(&mut Vec::new(), &ready(bad.clone()));
            assert!(matches!(refused, Err(ProtocolError::InvalidList)), "{at}");
            // A peer that does not check its own report.
            let mut wire = Vec::new();
            write_message(&mut wire, &ready(bad.without_frames()))?;
            write_records(&mut wire, &bad.frames)?;
            assert!(read_event(&mut wire.as_slice()).is_err(), "{at}");
        }
        // Frames in the envelope would skip the check of their number.
        let mut wire = Vec::new();
        write_message(&mut wire, &ready(report(3)))?;
        let refused = read_event(&mut wire.as_slice());
        assert!(matches!(refused, Err(ProtocolError::InvalidList)));
        Ok(())
    }
}
