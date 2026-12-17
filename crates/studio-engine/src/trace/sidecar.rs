// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Writes and reads the sidecar file of a decision trace.
//!
//! A sidecar that Studio reads is untrusted data. The reader bounds each size
//! by the header limits before it allocates, and reads the file once: the
//! records that it keeps are the bytes that the digest covers. It decodes
//! each record with its checks. It runs no command and writes no file.

mod pair;

pub(crate) use pair::Pair;

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use studio_domain::job::SourceFingerprint;
use studio_domain::protocol::OptionsIdentity;
use studio_domain::trace::record::{
    EVENT_BYTES, FRAME_ENTRY_BYTES, FrameEntry, SUPERBLOCK_ENTRY_BYTES, SuperblockEntry, TraceEvent,
};
use studio_domain::trace::{
    DIGEST_BYTES, FileDigest, HEADER_BYTES, LEGACY_TRACE_SCHEMA, SidecarHeader,
    TRACE_SCHEMA_VERSION, TraceAssociation, TraceCounts, TraceEvidence, TraceManifest,
    TraceRefusal, TraceSummary,
};

use super::decisions::{Decisions, output_units};
use crate::artifact::hex;

/// The records of one sidecar, ready to write.
pub(super) struct Records {
    pub(super) frames: Vec<FrameEntry>,
    pub(super) superblocks: Vec<SuperblockEntry>,
    pub(super) events: Vec<TraceEvent>,
    pub(super) counts: TraceCounts,
}

impl Records {
    /// Builds the tables of `events`, which are in the order of the codec.
    /// More than `max_events` events, the limit of the request, are refused:
    /// the storage estimate of the request counts at most that many.
    pub(super) fn index(events: Vec<TraceEvent>, max_events: u32) -> Result<Self, &'static str> {
        const ORDER: &str = "The encoder returned a block event before its frame or superblock.";
        if events.len() as u64 > u64::from(max_events) {
            return Err("The trace has more events than the event limit of its request.");
        }
        let mut records = Self {
            frames: Vec::new(),
            superblocks: Vec::new(),
            events,
            counts: TraceCounts::default(),
        };
        for (at, event) in records.events.iter().enumerate() {
            let at = at as u64;
            records.counts.add(event);
            match event {
                TraceEvent::Frame(frame) => {
                    records.frames.push(FrameEntry {
                        display_index: frame.display_index,
                        coding_index: frame.coding_index,
                        first_event: at,
                        events: 0,
                        first_superblock: records.superblocks.len() as u64,
                        superblocks: 0,
                        attempt: frame.attempt,
                        committed: frame.outcome
                            != studio_domain::trace::record::TraceFrameOutcome::Recoded,
                    });
                }
                TraceEvent::Superblock(superblock) => {
                    records.superblocks.push(SuperblockEntry {
                        first_event: at,
                        events: 0,
                        tile: superblock.block.tile,
                        coded: superblock.block.coded,
                    });
                    records.frames.last_mut().ok_or(ORDER)?.superblocks += 1;
                }
                _ => {}
            }
            let frame = records.frames.last_mut().ok_or(ORDER)?;
            frame.events += 1;
            if !matches!(event, TraceEvent::Frame(_)) {
                // A frame event starts a coding without a superblock.
                let superblock = records
                    .superblocks
                    .last_mut()
                    .filter(|_| frame.superblocks > 0)
                    .ok_or(ORDER)?;
                superblock.events += 1;
            }
        }
        Ok(records)
    }
}

struct Hashing<W> {
    inner: W,
    hash: Sha256,
    bytes: u64,
}

impl<W: Write> Hashing<W> {
    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.inner.write_all(bytes)?;
        self.hash.update(bytes);
        self.bytes += bytes.len() as u64;
        Ok(())
    }
}

/// Returns the length and digest of the sidecar.
pub(super) fn write(
    writer: impl Write,
    schema: u32,
    manifest: &[u8],
    records: &Records,
) -> io::Result<(u64, [u8; DIGEST_BYTES])> {
    let invalid = |message: &'static str| io::Error::new(io::ErrorKind::InvalidData, message);
    let header = SidecarHeader {
        schema,
        manifest_bytes: u32::try_from(manifest.len())
            .map_err(|_| invalid("The manifest is too large."))?,
        frames: records.frames.len() as u64,
        superblocks: records.superblocks.len() as u64,
        events: records.events.len() as u64,
    };
    // The reader refuses what this check refuses.
    let encoded = header.encode();
    SidecarHeader::decode(&encoded).map_err(|_| invalid("The trace is over a sidecar limit."))?;
    let mut out = Hashing {
        inner: writer,
        hash: Sha256::new(),
        bytes: 0,
    };
    out.put(&encoded)?;
    out.put(manifest)?;
    for frame in &records.frames {
        out.put(&frame.encode())?;
    }
    for superblock in &records.superblocks {
        out.put(&superblock.encode())?;
    }
    for event in &records.events {
        let record = event
            .encode()
            .map_err(|_| invalid("An event has no record form."))?;
        out.put(&record)?;
    }
    let digest = out.hash.finalize();
    out.inner.write_all(&digest)?;
    out.inner.flush()?;
    Ok((out.bytes + digest.len() as u64, digest.into()))
}

fn stopped() -> io::Error {
    io::Error::other("The read was stopped.")
}

/// The length and SHA-256 digest of all bytes of `file`.
///
/// # Errors
/// A read error, or an error when `cancelled` returns true.
pub fn digest(mut file: &File, cancelled: &dyn Fn() -> bool) -> io::Result<FileDigest> {
    file.seek(SeekFrom::Start(0))?;
    let mut sha = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    let mut bytes = 0;
    loop {
        if cancelled() {
            return Err(stopped());
        }
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        sha.update(&buffer[..count]);
        bytes += count as u64;
    }
    Ok(FileDigest {
        sha256: hex(&sha.finalize()),
        bytes,
    })
}

/// Opens `path` when it is a regular file. A pipe or a device is never
/// opened: the open or the read can wait without an end.
fn open_regular(path: &Path) -> io::Result<File> {
    let regular = |metadata: fs::Metadata| {
        if metadata.is_file() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "It is not a regular file.",
            ))
        }
    };
    regular(fs::metadata(path)?)?;
    let file = crate::source::read_options().open(path)?;
    regular(file.metadata()?)?;
    Ok(file)
}

fn unreadable(what: &str, error: &dyn std::fmt::Display) -> TraceRefusal {
    TraceRefusal::Unreadable {
        message: format!("Cannot read {what}. {error}"),
    }
}

fn truncated(error: &io::Error) -> TraceRefusal {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        TraceRefusal::corrupt("The trace file is shorter than its header says.")
    } else {
        unreadable("the trace file", error)
    }
}

/// The one manifest field that every schema has.
#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

/// Reads a sidecar from its start and hashes each byte that it reads.
struct HashedReader<'a> {
    reader: io::BufReader<&'a File>,
    sha: Sha256,
    cancelled: &'a dyn Fn() -> bool,
}

impl HashedReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> Result<(), TraceRefusal> {
        if (self.cancelled)() {
            return Err(unreadable("the trace file", &stopped()));
        }
        self.reader
            .read_exact(bytes)
            .map_err(|error| truncated(&error))?;
        self.sha.update(&*bytes);
        Ok(())
    }

    /// Reads and decodes `count` records of `N` bytes. The caller bounds
    /// `count` with the header limits and the length of the file.
    fn records<const N: usize, T, E>(
        &mut self,
        count: u64,
        decode: impl Fn(&[u8; N]) -> Result<T, E>,
    ) -> Result<Vec<T>, TraceRefusal> {
        let mut records = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
        let mut record = [0; N];
        for _ in 0..count {
            self.read(&mut record)?;
            let decoded = decode(&record)
                .map_err(|_| TraceRefusal::corrupt("A record of the trace is not valid."))?;
            records.push(decoded);
        }
        Ok(records)
    }
}

/// A sidecar whose length, digest, manifest, records and tables are
/// checked. Its records are in memory: they are the bytes that the digest
/// covers, and a later change to the file does not change them.
#[derive(Debug)]
pub struct Sidecar {
    digest: [u8; DIGEST_BYTES],
    header: SidecarHeader,
    manifest: TraceManifest,
    records: Records,
    bytes: u64,
}

impl Sidecar {
    /// Reads `path` once from its start to its end. It checks the header and
    /// the length, hashes and decodes each record, and then checks the
    /// digest, the manifest and the tables. The header limits bound each
    /// allocation.
    ///
    /// # Errors
    /// [`TraceRefusal::Unreadable`] when the file cannot be read or the read
    /// was stopped, [`TraceRefusal::UnknownSchema`] for another schema, and
    /// [`TraceRefusal::Corrupt`] in all other cases.
    pub fn open(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self, TraceRefusal> {
        let file = open_regular(path).map_err(|error| unreadable("the trace file", &error))?;
        Self::read(&file, cancelled)
    }

    fn read(file: &File, cancelled: &dyn Fn() -> bool) -> Result<Self, TraceRefusal> {
        let metadata = file
            .metadata()
            .map_err(|error| unreadable("the trace file", &error))?;
        let mut reader = HashedReader {
            reader: io::BufReader::with_capacity(64 * 1024, file),
            sha: Sha256::new(),
            cancelled,
        };
        let mut encoded = [0; HEADER_BYTES];
        reader.read(&mut encoded)?;
        let header = SidecarHeader::decode(&encoded)?;
        if metadata.len() != header.file_bytes() {
            return Err(TraceRefusal::corrupt(
                "The trace file does not have the length that its header says.",
            ));
        }
        // The header check bounds this allocation.
        let mut manifest = vec![0; header.manifest_bytes as usize];
        reader.read(&mut manifest)?;
        let frames =
            reader.records::<FRAME_ENTRY_BYTES, _, _>(header.frames, FrameEntry::decode)?;
        let superblocks = reader
            .records::<SUPERBLOCK_ENTRY_BYTES, _, _>(header.superblocks, SuperblockEntry::decode)?;
        let events = reader.records::<EVENT_BYTES, _, _>(header.events, TraceEvent::decode)?;
        let mut recorded = [0; DIGEST_BYTES];
        reader
            .reader
            .read_exact(&mut recorded)
            .map_err(|error| truncated(&error))?;
        if reader.sha.finalize().as_slice() != recorded {
            return Err(TraceRefusal::corrupt(
                "The trace file does not match its digest.",
            ));
        }

        let not_json = |_| TraceRefusal::corrupt("The manifest of the trace is not valid.");
        let schema: Schema = serde_json::from_slice(&manifest).map_err(not_json)?;
        if !matches!(schema.schema, LEGACY_TRACE_SCHEMA | TRACE_SCHEMA_VERSION) {
            return Err(TraceRefusal::UnknownSchema {
                found: schema.schema,
            });
        }
        let manifest: TraceManifest = serde_json::from_slice(&manifest).map_err(not_json)?;
        if manifest.schema != header.schema
            || manifest.pairing.is_some() != (header.schema == TRACE_SCHEMA_VERSION)
            || !manifest.request.is_valid()
            || manifest.counts.events() != header.events
            || manifest.counts.frames != header.frames
            || manifest.counts.superblocks != header.superblocks
        {
            return Err(TraceRefusal::corrupt(
                "The manifest of the trace does not agree with its header.",
            ));
        }
        let records =
            Records::index(events, manifest.request.max_events).map_err(TraceRefusal::corrupt)?;
        if records.counts != manifest.counts
            || records.frames != frames
            || records.superblocks != superblocks
        {
            return Err(TraceRefusal::corrupt(
                "The tables of the trace do not describe its events.",
            ));
        }
        Ok(Self {
            digest: recorded,
            header,
            manifest,
            records,
            bytes: metadata.len(),
        })
    }

    /// The manifest.
    #[must_use]
    pub const fn manifest(&self) -> &TraceManifest {
        &self.manifest
    }

    /// The counts and offsets of the parts.
    #[must_use]
    pub const fn header(&self) -> SidecarHeader {
        self.header
    }

    /// The length of the file.
    #[must_use]
    pub const fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The table of frame codings, in coding order.
    #[must_use]
    pub fn frames(&self) -> &[FrameEntry] {
        &self.records.frames
    }

    /// `count` superblock entries from entry `first`. A [`FrameEntry`] names
    /// the entries of its coding.
    ///
    /// # Errors
    /// [`TraceRefusal::Corrupt`] for a range outside the table.
    pub fn superblocks(&self, first: u64, count: u32) -> Result<&[SuperblockEntry], TraceRefusal> {
        range(&self.records.superblocks, first, count)
    }

    /// `count` events from event `first`.
    ///
    /// # Errors
    /// [`TraceRefusal::Corrupt`] for a range outside the events.
    pub fn events(&self, first: u64, count: u32) -> Result<&[TraceEvent], TraceRefusal> {
        range(&self.records.events, first, count)
    }
}

/// `count` items of `all` from item `first`.
fn range<T>(all: &[T], first: u64, count: u32) -> Result<&[T], TraceRefusal> {
    usize::try_from(first)
        .ok()
        .and_then(|first| Some(first..first.checked_add(usize::try_from(count).ok()?)?))
        .and_then(|range| all.get(range))
        .ok_or_else(|| TraceRefusal::corrupt("A record range is outside the trace."))
}

/// Checks that the sidecar of `job` is a valid trace of exactly its output,
/// source, settings and codec, as the files are now.
///
/// # Errors
/// The reason that the sidecar is not evidence for the encode.
pub fn associate(
    job: &TraceAssociation,
    engine: &OptionsIdentity,
    cancelled: &dyn Fn() -> bool,
) -> Result<TraceSummary, TraceRefusal> {
    attach(job, engine, cancelled).map(|decisions| decisions.summary)
}

/// [`associate`], and the checked records with the temporal units of the
/// output, read in the same pass as the digest of the output.
///
/// # Errors
/// The reason that the sidecar is not evidence for the encode.
pub fn attach(
    job: &TraceAssociation,
    engine: &OptionsIdentity,
    cancelled: &dyn Fn() -> bool,
) -> Result<Decisions, TraceRefusal> {
    let path = |path: &studio_domain::job::WirePath, what| {
        path.to_path_buf().map_err(|error| unreadable(what, &error))
    };
    let sidecar = Sidecar::open(&path(&job.sidecar, "the trace file")?, cancelled)?;
    let output = open_regular(&path(&job.output, "the output")?)
        .map_err(|error| unreadable("the output", &error))?;
    let source = fs::metadata(path(&job.source, "the source")?)
        .map_err(|error| unreadable("the source", &error))?;
    sidecar
        .check(
            job,
            engine,
            &output,
            SourceFingerprint::of(&source),
            cancelled,
        )
        .map(|(decisions, _)| decisions)
}

impl Sidecar {
    fn check(
        self,
        job: &TraceAssociation,
        engine: &OptionsIdentity,
        output: &File,
        source: SourceFingerprint,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Decisions, TraceManifest), TraceRefusal> {
        let (output, units) = output_units(output, &self.records, cancelled)
            .map_err(|error| unreadable("the output", &error))?;
        self.manifest.attaches_to(&TraceEvidence {
            output: &output,
            source,
            job,
            engine,
        })?;
        let summary =
            TraceSummary::new(job.sidecar.clone(), self.bytes, &self.manifest, self.digest);
        Ok((
            Decisions::new(summary, self.records, psy_rd(&self.manifest), units),
            self.manifest,
        ))
    }
}

/// A trace does not say which screen-content override applied to a trial.
fn psy_rd(manifest: &TraceManifest) -> Option<u8> {
    use studio_domain::options::OptionValue;
    let mut values = manifest
        .effective
        .iter()
        .filter(|row| row.key == "preset.psy_rd");
    let row = values.next()?;
    if values.next().is_some() || row.screen.as_ref().is_some_and(|v| v != &row.value) {
        return None;
    }
    match row.value {
        OptionValue::Integer(value @ 0..=200) => u8::try_from(value).ok(),
        _ => None,
    }
}
