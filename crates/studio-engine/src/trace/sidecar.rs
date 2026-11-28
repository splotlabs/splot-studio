// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Writes and reads the sidecar file of a decision trace.
//!
//! A sidecar that Studio reads is untrusted data. The reader bounds each size
//! by the header limits before it allocates, checks the digest of the file,
//! and decodes each record with its checks. It runs no command and writes no
//! file.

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
    DIGEST_BYTES, FileDigest, HEADER_BYTES, SidecarHeader, TRACE_SCHEMA_VERSION, TraceAssociation,
    TraceCounts, TraceEvidence, TraceManifest, TraceRefusal, TraceSummary,
};

use super::decisions::{Decisions, output_units};
use crate::artifact::hex;

/// The most event records of one [`Sidecar::events`] call.
pub const MAX_EVENTS_PER_READ: u32 = 4096;

/// The records of one sidecar, ready to write.
pub(super) struct Records {
    pub(super) frames: Vec<FrameEntry>,
    pub(super) superblocks: Vec<SuperblockEntry>,
    pub(super) events: Vec<TraceEvent>,
    pub(super) counts: TraceCounts,
}

impl Records {
    /// Builds the tables of `events`, which are in the order of the codec.
    pub(super) fn index(events: Vec<TraceEvent>) -> Result<Self, &'static str> {
        const ORDER: &str = "The encoder returned a block event before its frame or superblock.";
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

/// Writes one sidecar and returns its length.
pub(super) fn write(writer: impl Write, manifest: &[u8], records: &Records) -> io::Result<u64> {
    let invalid = |message: &'static str| io::Error::new(io::ErrorKind::InvalidData, message);
    let header = SidecarHeader {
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
    Ok(out.bytes + digest.len() as u64)
}

fn stopped() -> io::Error {
    io::Error::other("The read was stopped.")
}

/// Hashes `limit` bytes of `reader`, or all bytes to its end.
fn hash(
    reader: &mut impl Read,
    hash: &mut Sha256,
    limit: Option<u64>,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<u64> {
    let mut buffer = [0; 16 * 1024];
    let mut done = 0;
    loop {
        if cancelled() {
            return Err(stopped());
        }
        let want = limit.map_or(buffer.len() as u64, |limit| {
            (limit - done).min(buffer.len() as u64)
        });
        // `want` is at most the buffer length.
        #[allow(clippy::cast_possible_truncation)]
        let count = match reader.read(&mut buffer[..want as usize]) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hash.update(&buffer[..count]);
        done += count as u64;
    }
    match limit {
        Some(limit) if done != limit => Err(io::ErrorKind::UnexpectedEof.into()),
        _ => Ok(done),
    }
}

/// The length and SHA-256 digest of all bytes of `file`.
///
/// # Errors
/// A read error, or an error when `cancelled` returns true.
pub fn digest(mut file: &File, cancelled: &dyn Fn() -> bool) -> io::Result<FileDigest> {
    file.seek(SeekFrom::Start(0))?;
    let mut sha = Sha256::new();
    let bytes = hash(&mut file, &mut sha, None, cancelled)?;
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
    let file = File::open(path)?;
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

/// An open sidecar whose length, digest and manifest are checked.
#[derive(Debug)]
pub struct Sidecar {
    file: File,
    header: SidecarHeader,
    manifest: TraceManifest,
    bytes: u64,
}

impl Sidecar {
    /// Opens `path` and checks its header, length, digest and manifest.
    ///
    /// # Errors
    /// [`TraceRefusal::Unreadable`] when the file cannot be read or the read
    /// was stopped, [`TraceRefusal::UnknownSchema`] for another schema, and
    /// [`TraceRefusal::Corrupt`] in all other cases.
    pub fn open(path: &Path, cancelled: &dyn Fn() -> bool) -> Result<Self, TraceRefusal> {
        let mut file = open_regular(path).map_err(|error| unreadable("the trace file", &error))?;
        let metadata = file
            .metadata()
            .map_err(|error| unreadable("the trace file", &error))?;
        let mut encoded = [0; HEADER_BYTES];
        file.read_exact(&mut encoded)
            .map_err(|error| truncated(&error))?;
        let header = SidecarHeader::decode(&encoded)?;
        if metadata.len() != header.file_bytes() {
            return Err(TraceRefusal::corrupt(
                "The trace file does not have the length that its header says.",
            ));
        }
        // The header check bounds this allocation.
        let mut manifest = vec![0; header.manifest_bytes as usize];
        file.read_exact(&mut manifest)
            .map_err(|error| truncated(&error))?;
        let mut sha = Sha256::new();
        sha.update(encoded);
        sha.update(&manifest);
        let rest = header.digest_offset() - header.frames_offset();
        hash(&mut file, &mut sha, Some(rest), cancelled).map_err(|error| truncated(&error))?;
        let mut recorded = [0; DIGEST_BYTES];
        file.read_exact(&mut recorded)
            .map_err(|error| truncated(&error))?;
        if sha.finalize().as_slice() != recorded {
            return Err(TraceRefusal::corrupt(
                "The trace file does not match its digest.",
            ));
        }

        let not_json = |_| TraceRefusal::corrupt("The manifest of the trace is not valid.");
        let schema: Schema = serde_json::from_slice(&manifest).map_err(not_json)?;
        if schema.schema != TRACE_SCHEMA_VERSION {
            return Err(TraceRefusal::UnknownSchema {
                found: schema.schema,
            });
        }
        let manifest: TraceManifest = serde_json::from_slice(&manifest).map_err(not_json)?;
        if !manifest.request.is_valid()
            || manifest.counts.events() != header.events
            || manifest.counts.frames != header.frames
            || manifest.counts.superblocks != header.superblocks
        {
            return Err(TraceRefusal::corrupt(
                "The manifest of the trace does not agree with its header.",
            ));
        }
        Ok(Self {
            file,
            header,
            manifest,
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

    /// Reads `count` records of `N` bytes from the part at `offset`, which
    /// has `total` records.
    fn records<const N: usize, T, E>(
        &mut self,
        (offset, total): (u64, u64),
        (first, count): (u64, u32),
        decode: impl Fn(&[u8; N]) -> Result<T, E>,
    ) -> Result<Vec<T>, TraceRefusal> {
        let end = first
            .checked_add(u64::from(count))
            .filter(|end| *end <= total)
            .ok_or_else(|| TraceRefusal::corrupt("A record range is outside the trace."))?;
        let read = |error: io::Error| truncated(&error);
        self.file
            .seek(SeekFrom::Start(offset + first * N as u64))
            .map_err(read)?;
        let mut reader = io::BufReader::new(&self.file);
        let mut record = [0; N];
        (first..end)
            .map(|_| {
                reader.read_exact(&mut record).map_err(read)?;
                decode(&record)
                    .map_err(|_| TraceRefusal::corrupt("A record of the trace is not valid."))
            })
            .collect()
    }

    /// The table of frame codings, in coding order. The header limit bounds
    /// its length.
    ///
    /// # Errors
    /// [`TraceRefusal::Unreadable`] or [`TraceRefusal::Corrupt`].
    pub fn frames(&mut self) -> Result<Vec<FrameEntry>, TraceRefusal> {
        let header = self.header;
        // The header check bounds the count far below `u32::MAX`.
        let count = u32::try_from(header.frames).unwrap_or(u32::MAX);
        self.records::<FRAME_ENTRY_BYTES, _, _>(
            (header.frames_offset(), header.frames),
            (0, count),
            FrameEntry::decode,
        )
    }

    /// `count` superblock entries from entry `first`. A [`FrameEntry`] names
    /// the entries of its coding.
    ///
    /// # Errors
    /// [`TraceRefusal::Unreadable`] or [`TraceRefusal::Corrupt`].
    pub fn superblocks(
        &mut self,
        first: u64,
        count: u32,
    ) -> Result<Vec<SuperblockEntry>, TraceRefusal> {
        let header = self.header;
        self.records::<SUPERBLOCK_ENTRY_BYTES, _, _>(
            (header.superblocks_offset(), header.superblocks),
            (first, count),
            SuperblockEntry::decode,
        )
    }

    /// `count` events from event `first`, at most [`MAX_EVENTS_PER_READ`].
    ///
    /// # Errors
    /// [`TraceRefusal::Unreadable`] or [`TraceRefusal::Corrupt`].
    pub fn events(&mut self, first: u64, count: u32) -> Result<Vec<TraceEvent>, TraceRefusal> {
        if count > MAX_EVENTS_PER_READ {
            return Err(TraceRefusal::corrupt(
                "A record range is over the read limit.",
            ));
        }
        let header = self.header;
        self.records::<EVENT_BYTES, _, _>(
            (header.events_offset(), header.events),
            (first, count),
            TraceEvent::decode,
        )
    }

    /// Decodes each record, and checks that the tables and the manifest
    /// counts describe the events.
    ///
    /// # Errors
    /// [`TraceRefusal::Unreadable`] or [`TraceRefusal::Corrupt`].
    pub fn check(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), TraceRefusal> {
        self.verified(cancelled).map(drop)
    }

    /// The records after the checks of [`Self::check`]. The header limits
    /// bound their number.
    pub(super) fn verified(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Records, TraceRefusal> {
        let mut events = Vec::new();
        let total = self.header.events;
        while (events.len() as u64) < total {
            if cancelled() {
                return Err(unreadable("the trace file", &stopped()));
            }
            let first = events.len() as u64;
            // The read limit bounds the difference.
            let count = u32::try_from(total - first)
                .unwrap_or(u32::MAX)
                .min(MAX_EVENTS_PER_READ);
            events.append(&mut self.events(first, count)?);
        }
        let expected = Records::index(events).map_err(TraceRefusal::corrupt)?;
        let superblocks = u32::try_from(self.header.superblocks).unwrap_or(u32::MAX);
        if expected.counts != self.manifest.counts
            || expected.frames != self.frames()?
            || expected.superblocks != self.superblocks(0, superblocks)?
        {
            return Err(TraceRefusal::corrupt(
                "The tables of the trace do not describe its events.",
            ));
        }
        Ok(expected)
    }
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
/// output, read in the same pass as its digest.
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
    let mut sidecar = Sidecar::open(&path(&job.sidecar, "the trace file")?, cancelled)?;
    let records = sidecar.verified(cancelled)?;
    let (output, units) = open_regular(&path(&job.output, "the output")?)
        .and_then(|file| output_units(&file, cancelled))
        .map_err(|error| unreadable("the output", &error))?;
    let source = fs::metadata(path(&job.source, "the source")?)
        .map_err(|error| unreadable("the source", &error))?;
    sidecar.manifest.attaches_to(&TraceEvidence {
        output: &output,
        source: SourceFingerprint::of(&source),
        job,
        engine,
    })?;
    Ok(Decisions::new(
        TraceSummary::new(job.sidecar.clone(), sidecar.bytes, &sidecar.manifest),
        records,
        units,
    ))
}
