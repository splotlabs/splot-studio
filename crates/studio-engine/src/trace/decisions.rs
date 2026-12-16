// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! An attached decision trace in memory, and the bounded reads of it.
//!
//! [`super::attach`] keeps the records that it checked, so a later change of
//! the sidecar file cannot change what a read shows. The header limits bound
//! the records. A committed coding names its packet and its offset in that
//! packet. Splot's temporal unit reader gives the file offset of each packet,
//! in the same pass that hashes the output. A coding whose packet or bytes
//! are not in the file has no byte range.

mod pairing;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufReader};

use splot_core::stream_reader::TemporalUnitReader;
use studio_domain::trace::query::{
    FileRange, MAX_TRACE_ROWS, TraceCoding, TraceEventRow, TraceLocation, TracePage, TraceQuery,
    TraceSuperblockRow, holds,
};
use studio_domain::trace::record::{FrameEntry, TraceEvent, TraceFrameOutcome};
use studio_domain::trace::{FileDigest, TraceSummary};

use super::sidecar::Records;
use crate::inspect::document::{Checked, HashReader};
use crate::stream::MAX_UNIT_BYTES;

/// The digest of the file and positions of only the traced packets. Units
/// after a framing error are absent. The digest covers every byte.
///
/// # Errors
/// A read error, or an error when `cancelled` returns true.
pub(super) fn output_units(
    file: &File,
    records: &Records,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(FileDigest, BTreeMap<u64, FileRange>)> {
    let mut hash = HashReader::new(BufReader::new(file));
    // An output can contain many more temporal units than the trace budget.
    let wanted: BTreeSet<_> = records
        .events
        .iter()
        .filter_map(|event| {
            if let TraceEvent::Frame(frame) = event
                && let TraceFrameOutcome::Committed { packet, .. } = frame.outcome
            {
                return Some(packet);
            }
            None
        })
        .collect();
    let mut units = BTreeMap::new();
    {
        let mut reader = TemporalUnitReader::with_max_unit_bytes(
            Checked::new(&mut hash, cancelled),
            MAX_UNIT_BYTES,
        );
        // A framing error ends the units. The rest of the file is still hashed.
        let mut packet = 0;
        while units.len() < wanted.len()
            && let Ok(Some(unit)) = reader.next_temporal_unit()
        {
            if wanted.contains(&packet) {
                units.insert(
                    packet,
                    FileRange {
                        offset: unit.offset.get(),
                        len: unit.bytes.len() as u64,
                    },
                );
            }
            packet += 1;
        }
    }
    io::copy(&mut Checked::new(&mut hash, cancelled), &mut io::sink())?;
    let digest = hash.finish();
    Ok((
        FileDigest {
            sha256: digest.sha256,
            bytes: digest.bytes,
        },
        units,
    ))
}

/// A trace that matched its encode, with the records that were checked.
#[derive(Debug)]
pub struct Decisions {
    /// What the sidecar holds.
    pub summary: TraceSummary,
    records: Records,
    psy_rd: Option<u8>,
    units: BTreeMap<u64, FileRange>,
}

impl std::fmt::Debug for Records {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Records")
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

fn outside() -> String {
    "The read is outside the trace.".to_owned()
}

/// `count` items from `first`, or none after the end.
fn window(first: u64, count: u32, total: u64) -> std::ops::Range<u64> {
    let start = first.min(total);
    start..start.saturating_add(u64::from(count)).min(total)
}

fn index(value: u64) -> Result<usize, String> {
    usize::try_from(value).map_err(|_| outside())
}

impl Decisions {
    pub(super) const fn new(
        summary: TraceSummary,
        records: Records,
        psy_rd: Option<u8>,
        units: BTreeMap<u64, FileRange>,
    ) -> Self {
        Self {
            summary,
            records,
            psy_rd,
            units,
        }
    }

    fn event(&self, at: u64) -> Result<&TraceEvent, String> {
        self.records.events.get(index(at)?).ok_or_else(outside)
    }

    fn coding(&self, at: u64) -> Result<TraceCoding, String> {
        let entry: &FrameEntry = self.records.frames.get(index(at)?).ok_or_else(outside)?;
        let TraceEvent::Frame(frame) = *self.event(entry.first_event)? else {
            return Err(outside());
        };
        let bytes = match frame.outcome {
            TraceFrameOutcome::Committed { packet, offset, .. }
                if frame.bits % 8 == 0 && frame.bits > 0 =>
            {
                self.units
                    .get(&packet)
                    .filter(|unit| {
                        offset
                            .checked_add(frame.bits / 8)
                            .is_some_and(|end| end <= unit.len)
                    })
                    .map(|unit| FileRange {
                        offset: unit.offset + offset,
                        len: frame.bits / 8,
                    })
            }
            _ => None,
        };
        Ok(TraceCoding {
            index: at,
            first_event: entry.first_event,
            frame,
            events: entry.events,
            first_superblock: entry.first_superblock,
            superblocks: entry.superblocks,
            bytes,
        })
    }

    fn superblock(&self, at: u64) -> Result<TraceSuperblockRow, String> {
        let entry = self
            .records
            .superblocks
            .get(index(at)?)
            .ok_or_else(outside)?;
        let TraceEvent::Superblock(search) = *self.event(entry.first_event)? else {
            return Err(outside());
        };
        // The tables were built from the events, so a superblock belongs to
        // the last coding that starts before it.
        let coding = self
            .records
            .frames
            .partition_point(|frame| frame.first_superblock <= at)
            .checked_sub(1)
            .ok_or_else(outside)?;
        Ok(TraceSuperblockRow {
            index: at,
            coding: coding as u64,
            search,
            events: entry.events.saturating_sub(1),
        })
    }

    /// The block events of superblock `at`, without its superblock event.
    fn block_events(&self, at: u64) -> Result<impl Iterator<Item = TraceEventRow> + '_, String> {
        let entry = self
            .records
            .superblocks
            .get(index(at)?)
            .ok_or_else(outside)?;
        let first = entry.first_event + 1;
        let end = entry.first_event + u64::from(entry.events);
        Ok((first..end).filter_map(|at| {
            Some(TraceEventRow {
                index: at,
                event: *self.records.events.get(usize::try_from(at).ok()?)?,
            })
        }))
    }

    /// Answers `query`.
    ///
    /// # Errors
    /// Why the query has no answer.
    pub fn read(&self, query: &TraceQuery) -> Result<TracePage, String> {
        if !query.is_valid() {
            return Err(format!(
                "A trace read asks for 1 to {MAX_TRACE_ROWS} rows of a valid block."
            ));
        }
        Ok(match *query {
            TraceQuery::Codings { first, count } => {
                let total = self.records.frames.len() as u64;
                TracePage::Codings {
                    first,
                    total,
                    rows: window(first, count, total)
                        .map(|at| self.coding(at))
                        .collect::<Result<_, _>>()?,
                }
            }
            TraceQuery::Superblocks {
                coding,
                first,
                count,
            } => {
                let entry = self
                    .records
                    .frames
                    .get(index(coding)?)
                    .ok_or_else(outside)?;
                let total = u64::from(entry.superblocks);
                TracePage::Superblocks {
                    coding,
                    first,
                    total,
                    rows: window(first, count, total)
                        .map(|at| self.superblock(entry.first_superblock + at))
                        .collect::<Result<_, _>>()?,
                }
            }
            TraceQuery::Events {
                superblock,
                filter,
                first,
                count,
            } => {
                let admitted = || {
                    self.block_events(superblock)
                        .map(|rows| rows.filter(|row| filter.admits(&row.event)))
                };
                TracePage::Events {
                    superblock,
                    filter,
                    first,
                    total: admitted()?.count() as u64,
                    rows: admitted()?
                        .skip(index(first)?)
                        .take(count as usize)
                        .collect(),
                }
            }
            TraceQuery::Locate {
                coded_offset,
                block,
            } => self.locate(coded_offset, block)?,
        })
    }

    fn locate(
        &self,
        coded_offset: u64,
        block: studio_domain::blocks::BlockId,
    ) -> Result<TracePage, String> {
        let mut location = TraceLocation {
            coded_offset,
            block,
            coding: None,
            superblock: None,
            committed: None,
            trials: 0,
        };
        // Committed codings have separate bytes: at most one holds the offset.
        for at in 0..self.records.frames.len() as u64 {
            let coding = self.coding(at)?;
            if coding
                .bytes
                .is_some_and(|bytes| bytes.contains(coded_offset))
            {
                location.coding = Some(coding);
                break;
            }
        }
        if let Some(coding) = location.coding {
            let entry = &self.records.frames[index(coding.index)?];
            for at in entry.first_superblock..entry.first_superblock + u64::from(entry.superblocks)
            {
                let row = self.superblock(at)?;
                if row.search.block.tile == block.tile && holds(row.search.block.coded, block.coded)
                {
                    location.superblock = Some(row);
                    break;
                }
            }
        }
        if let Some(superblock) = location.superblock {
            for row in self.block_events(superblock.index)? {
                match row.event {
                    TraceEvent::Committed(node) if node.block == block => {
                        location.committed = Some(row.index);
                    }
                    TraceEvent::Partition(trial) if trial.block == block => location.trials += 1,
                    TraceEvent::Mode(trial) if trial.block == block => location.trials += 1,
                    _ => {}
                }
            }
        }
        Ok(TracePage::Located(Box::new(location)))
    }
}
