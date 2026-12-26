// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Encoder decision traces: the capture request of a job, the sidecar that
//! holds the events, and the rule that attaches a sidecar to an encode.
//!
//! A trace is off unless the job asks for it. The encoder records what its
//! search already has. A value that the encoder did not record is absent.
//!
//! # Sidecar file
//!
//! The engine writes one file next to the output, named by [`sidecar_path`].
//! All integers are little-endian.
//!
//! | Part | Size |
//! | --- | --- |
//! | [`SidecarHeader`] | [`HEADER_BYTES`] |
//! | [`TraceManifest`] as UTF-8 JSON | `manifest_bytes` |
//! | [`record::FrameEntry`] table | `frames` x [`record::FRAME_ENTRY_BYTES`] |
//! | [`record::SuperblockEntry`] table | `superblocks` x [`record::SUPERBLOCK_ENTRY_BYTES`] |
//! | [`record::TraceEvent`] records | `events` x [`record::EVENT_BYTES`] |
//! | SHA-256 of all bytes before it | [`DIGEST_BYTES`] |
//!
//! The header fixes the offset of each part. A reader finds one frame through
//! its table entry, and one superblock of that frame through the entries that
//! the frame names. It reads no other record.
//!
//! # Truncation
//!
//! The first event that does not fit a budget stops the capture. The trace
//! has no later event, and later frames are not traced. [`TraceStatus`] and
//! [`TraceManifest::dropped_events`] say that this happened.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::blocks::BlockRect;
use crate::job::{SourceFingerprint, WirePath};
use crate::options::{EffectiveOption, OptionRequest, OptionValue};
use crate::protocol::{BuildIdentity, OptionsIdentity};

pub mod difference;
pub mod pair;
pub mod query;
pub mod record;

/// Original trace with metadata-only source identity.
pub const LEGACY_TRACE_SCHEMA: u32 = 1;
/// The schema that this build writes. Schema 2 added a source digest and a
/// declared cost domain to the manifest. Schema 3 added
/// [`record::TraceStage::Estimated`].
pub const TRACE_SCHEMA_VERSION: u32 = 3;
/// The schemas that this build reads.
pub const TRACE_SCHEMAS: RangeInclusive<u32> = LEGACY_TRACE_SCHEMA..=TRACE_SCHEMA_VERSION;
/// The extension that [`sidecar_path`] adds to the output file name.
pub const TRACE_EXTENSION: &str = "splot-trace";
/// The first bytes of a sidecar.
pub const MAGIC: [u8; 8] = *b"SPLTRACE";
/// The size of [`SidecarHeader`].
pub const HEADER_BYTES: usize = 40;
/// The size of the SHA-256 digest at the end of a sidecar.
pub const DIGEST_BYTES: usize = 32;
/// The largest manifest that a reader accepts.
pub const MAX_MANIFEST_BYTES: u32 = 1024 * 1024;

/// The largest event budget of a request.
pub const MAX_TRACE_EVENTS: u32 = 131_072;
/// The event budget of [`TraceRequest::default`].
pub const DEFAULT_TRACE_EVENTS: u32 = 16_384;
/// The smallest memory budget of a request.
pub const MIN_TRACE_BYTES: u64 = 64 * 1024;
/// The largest memory budget of a request.
pub const MAX_TRACE_BYTES: u64 = 64 * 1024 * 1024;
/// The memory budget of [`TraceRequest::default`].
pub const DEFAULT_TRACE_BYTES: u64 = 4 * 1024 * 1024;

/// The effective options that [`TraceManifest::preprocessing`] copies.
pub const PREPROCESSING_KEYS: [&str; 9] = [
    "crop",
    "denoise_noise_level",
    "film_grain",
    "film_grain_block_size",
    "film_grain_overlap",
    "film_grain_update",
    "preset.tf_frames",
    "preset.tf_strength",
    "resize_denominator",
];

/// The path of the sidecar of the output file `destination`.
#[must_use]
pub fn sidecar_path(destination: &Path) -> PathBuf {
    let mut name = OsString::from(destination.as_os_str());
    name.push(".");
    name.push(TRACE_EXTENSION);
    PathBuf::from(name)
}

/// The block events that a capture records. Frame events are always recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceKinds {
    /// Partition shapes that a node search considered.
    pub partition_trials: bool,
    /// Rate-distortion trials of leaf candidates.
    pub mode_trials: bool,
    /// The nodes that the output codes.
    pub committed_blocks: bool,
}

/// The capture that a job asks for. It is not an encoder setting: the encoder
/// writes the same output with and without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceRequest {
    /// The input index of the first traced frame.
    pub first_frame: u64,
    /// The number of traced frames, in input order.
    pub frame_count: u64,
    /// Only blocks that overlap this rectangle of coded luma samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<BlockRect>,
    /// The block events to record.
    pub kinds: TraceKinds,
    /// The most events to record.
    pub max_events: u32,
    /// The most memory for the recorded events, in bytes. The encoder uses
    /// more memory than this while it codes a traced frame.
    pub max_bytes: u64,
}

impl Default for TraceRequest {
    fn default() -> Self {
        Self {
            first_frame: 0,
            frame_count: 1,
            region: None,
            kinds: TraceKinds {
                partition_trials: true,
                mode_trials: true,
                committed_blocks: true,
            },
            max_events: DEFAULT_TRACE_EVENTS,
            max_bytes: DEFAULT_TRACE_BYTES,
        }
    }
}

impl TraceRequest {
    /// Checks the frame range, the region and both budgets.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.frame_count > 0
            && self.first_frame.checked_add(self.frame_count).is_some()
            && self.region.is_none_or(BlockRect::is_valid)
            && (1..=MAX_TRACE_EVENTS).contains(&self.max_events)
            && (MIN_TRACE_BYTES..=MAX_TRACE_BYTES).contains(&self.max_bytes)
    }

    /// The largest sidecar that this request can make, in bytes. The
    /// engine writes and reads no sidecar with more than `max_events`
    /// events. Each event has one record and at most one table entry, and a
    /// frame entry is the larger entry. The header, the largest manifest and the digest are added.
    /// `max_bytes` limits the memory of the encoder, not the file.
    #[must_use]
    pub const fn max_sidecar_bytes(&self) -> u64 {
        let per_event = (record::EVENT_BYTES + record::FRAME_ENTRY_BYTES) as u64;
        HEADER_BYTES as u64
            + MAX_MANIFEST_BYTES as u64
            + self.max_events as u64 * per_event
            + DIGEST_BYTES as u64
    }
}

/// Why a capture did not record every event of its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TraceStop {
    /// An event did not fit the event budget or the memory budget.
    Budget,
    /// The encoder could not store or derive an event.
    CaptureFailed,
    /// The encoder failed or was cancelled.
    EncodeFailed,
    /// The encode ended before the encoder committed every selected frame.
    Unfinished,
    /// The encoder coded no selected frame.
    NoFrame,
}

/// Whether a trace has every event of its request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "stop", rename_all = "snake_case")]
pub enum TraceStatus {
    /// The trace has every event of the request.
    Complete,
    /// The trace has the events recorded before the stop.
    Partial(TraceStop),
    /// The trace has no event.
    Dropped(TraceStop),
}

/// The number of records of each kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceCounts {
    /// Codings of frames, replaced codings included.
    pub frames: u64,
    /// Codings that the encoder replaced with a coarser one.
    pub recoded: u64,
    /// Superblock searches.
    pub superblocks: u64,
    /// Partition trials.
    pub partition_trials: u64,
    /// Mode trials.
    pub mode_trials: u64,
    /// Nodes that the output codes.
    pub committed_nodes: u64,
}

impl TraceCounts {
    /// Adds `event` to its count.
    pub fn add(&mut self, event: &record::TraceEvent) {
        use record::{TraceEvent, TraceFrameOutcome};
        match event {
            TraceEvent::Frame(frame) => {
                self.frames += 1;
                self.recoded += u64::from(frame.outcome == TraceFrameOutcome::Recoded);
            }
            TraceEvent::Superblock(_) => self.superblocks += 1,
            TraceEvent::Partition(_) => self.partition_trials += 1,
            TraceEvent::Mode(_) => self.mode_trials += 1,
            TraceEvent::Committed(_) => self.committed_nodes += 1,
        }
    }

    /// The number of event records. A loaded manifest is untrusted: the sum
    /// saturates, and a reader compares it with the bounded header count.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.frames
            .saturating_add(self.superblocks)
            .saturating_add(self.partition_trials)
            .saturating_add(self.mode_trials)
            .saturating_add(self.committed_nodes)
    }
}

/// The size and SHA-256 digest of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileDigest {
    /// Lowercase hexadecimal SHA-256 of all bytes.
    pub sha256: String,
    /// File length in bytes.
    pub bytes: u64,
}

/// The encode that a sidecar belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceIdentity {
    /// The output file, read after the encoder finished it.
    pub output: FileDigest,
    /// The frames in the output.
    pub output_frames: u64,
    /// The source file that the job read. Not a content hash.
    pub source: SourceFingerprint,
    /// The video stream of the source.
    pub video_stream: u32,
    /// The requested encoder settings of the job.
    pub settings: OptionRequest,
    /// The option schema and the codec revision of the engine.
    pub options: OptionsIdentity,
}

/// How a capture treats an event that does not fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruncationPolicy {
    /// The first event that does not fit stops the capture. Later frames are
    /// not traced.
    StopAtFirstOverflow,
}

/// The JSON part of a sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TraceManifest {
    /// [`TRACE_SCHEMA_VERSION`] of the writer.
    pub schema: u32,
    /// Source and cost identity for paired inspection. Absent in schema 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing: Option<pair::Binding>,
    /// The engine that wrote the sidecar.
    pub engine: BuildIdentity,
    /// The encode that the sidecar belongs to.
    pub identity: TraceIdentity,
    /// The effective encoder options of the job.
    pub effective: Vec<EffectiveOption>,
    /// The effective options of [`PREPROCESSING_KEYS`]: they change the
    /// samples that the search reads or the output shows. A trace has no
    /// samples.
    pub preprocessing: BTreeMap<String, OptionValue>,
    /// The capture that the job asked for.
    pub request: TraceRequest,
    /// Whether the events are all the events of the request.
    pub status: TraceStatus,
    /// What the capture did with an event that did not fit.
    pub truncation: TruncationPolicy,
    /// The records in the sidecar.
    pub counts: TraceCounts,
    /// Events of traced codings that the capture did not record.
    pub dropped_events: u64,
}

/// What Studio shows of a sidecar. It fits a control message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceSummary {
    /// Digest of the sidecar body from the writing job, for paired inspection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_digest: Option<[u8; DIGEST_BYTES]>,
    /// The sidecar file.
    pub sidecar: WirePath,
    /// The schema of the sidecar.
    pub schema: u32,
    /// The capture that the job asked for.
    pub request: TraceRequest,
    /// Whether the events are all the events of the request.
    pub status: TraceStatus,
    /// The records in the sidecar.
    pub counts: TraceCounts,
    /// Events of traced codings that the capture did not record.
    pub dropped_events: u64,
    /// The size of the sidecar in bytes.
    pub bytes: u64,
    /// The output file that the sidecar names.
    pub output: FileDigest,
    /// The codec revision that the sidecar names.
    pub codec_revision: String,
}

impl TraceSummary {
    /// The summary of the sidecar `sidecar` of `bytes` bytes with `manifest`.
    #[must_use]
    pub fn new(
        sidecar: WirePath,
        bytes: u64,
        manifest: &TraceManifest,
        digest: [u8; DIGEST_BYTES],
    ) -> Self {
        Self {
            record_digest: manifest.pairing.as_ref().map(|_| digest),
            sidecar,
            schema: manifest.schema,
            request: manifest.request,
            status: manifest.status,
            counts: manifest.counts,
            dropped_events: manifest.dropped_events,
            bytes,
            output: manifest.identity.output.clone(),
            codec_revision: manifest.identity.options.codec_revision.clone(),
        }
    }
}

/// What a job that asked for a trace reports. The encode succeeded in both cases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum TraceOutcome {
    /// The sidecar is next to the output. Its status can be partial.
    Written {
        /// The published sidecar.
        summary: Box<TraceSummary>,
    },
    /// The engine wrote no sidecar.
    NotWritten {
        /// Why not.
        reason: String,
    },
}

/// The encode that a sidecar must name before Studio shows it as evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceAssociation {
    /// The sidecar file.
    pub sidecar: WirePath,
    /// The output file of the job.
    pub output: WirePath,
    /// The source file of the job.
    pub source: WirePath,
    /// The source that the job recorded.
    pub fingerprint: SourceFingerprint,
    /// The video stream that the job recorded.
    pub video_stream: u32,
    /// The requested encoder settings of the job.
    pub settings: OptionRequest,
    /// The option schema and codec revision that the job recorded.
    pub options: OptionsIdentity,
}

/// Why a sidecar is not evidence for an encode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum TraceRefusal {
    /// A file could not be read, or the check was stopped.
    Unreadable {
        /// What failed.
        message: String,
    },
    /// The sidecar is not a complete, unchanged sidecar.
    Corrupt {
        /// What is wrong.
        message: String,
    },
    /// The capture can be read individually but cannot be paired.
    Incompatible {
        /// The requirement for paired inspection.
        message: String,
    },
    /// The sidecar has a schema that this build does not read.
    UnknownSchema {
        /// The schema in the sidecar.
        found: u32,
    },
    /// The sidecar names an output with other bytes.
    WrongOutput,
    /// The sidecar names another source, or the source changed.
    WrongSource,
    /// The sidecar names other encoder settings.
    WrongConfiguration,
    /// The sidecar names another codec revision or option schema.
    WrongCodec {
        /// The codec revision in the sidecar.
        found: String,
    },
}

impl TraceRefusal {
    /// A refusal of a sidecar that is not well formed.
    pub fn corrupt(message: impl Into<String>) -> Self {
        Self::Corrupt {
            message: message.into(),
        }
    }
}

/// The facts that [`TraceManifest::attaches_to`] compares with a manifest.
#[derive(Debug, Clone, Copy)]
pub struct TraceEvidence<'a> {
    /// The output file as it is now.
    pub output: &'a FileDigest,
    /// The source file as it is now.
    pub source: SourceFingerprint,
    /// The job that the sidecar must name.
    pub job: &'a TraceAssociation,
    /// The option schema and codec revision of the engine that reads.
    pub engine: &'a OptionsIdentity,
}

impl TraceManifest {
    /// Checks that the manifest names exactly this output (by digest),
    /// source (by size and modification time only), configuration and codec.
    ///
    /// # Errors
    /// The first difference, in the order of [`TraceRefusal`].
    pub fn attaches_to(&self, evidence: &TraceEvidence<'_>) -> Result<(), TraceRefusal> {
        let identity = &self.identity;
        let job = evidence.job;
        if !TRACE_SCHEMAS.contains(&self.schema) {
            return Err(TraceRefusal::UnknownSchema { found: self.schema });
        }
        if identity.output != *evidence.output {
            return Err(TraceRefusal::WrongOutput);
        }
        if identity.source != job.fingerprint
            || identity.video_stream != job.video_stream
            || evidence.source != job.fingerprint
        {
            return Err(TraceRefusal::WrongSource);
        }
        if identity.settings != job.settings {
            return Err(TraceRefusal::WrongConfiguration);
        }
        if identity.options != job.options || identity.options != *evidence.engine {
            return Err(TraceRefusal::WrongCodec {
                found: identity.options.codec_revision.clone(),
            });
        }
        Ok(())
    }
}

/// The fixed first part of a sidecar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SidecarHeader {
    /// Schema of both header and manifest.
    pub schema: u32,
    /// The length of the manifest in bytes.
    pub manifest_bytes: u32,
    /// The number of [`record::FrameEntry`] values.
    pub frames: u64,
    /// The number of [`record::SuperblockEntry`] values.
    pub superblocks: u64,
    /// The number of event records.
    pub events: u64,
}

impl SidecarHeader {
    /// The header bytes.
    #[must_use]
    pub fn encode(&self) -> [u8; HEADER_BYTES] {
        let mut bytes = [0; HEADER_BYTES];
        bytes[..8].copy_from_slice(&MAGIC);
        bytes[8..12].copy_from_slice(&self.schema.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.manifest_bytes.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.frames.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.superblocks.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.events.to_le_bytes());
        bytes
    }

    /// Reads a header and bounds each count before a reader allocates.
    ///
    /// # Errors
    /// [`TraceRefusal::Corrupt`] for other magic bytes or a count over its
    /// limit, and [`TraceRefusal::UnknownSchema`] for another version.
    pub fn decode(bytes: &[u8; HEADER_BYTES]) -> Result<Self, TraceRefusal> {
        let (magic, rest) = bytes.split_at(8);
        if magic != MAGIC {
            return Err(TraceRefusal::corrupt("The file is not a decision trace."));
        }
        let word = |at: usize| {
            let mut value = [0; 4];
            value.copy_from_slice(&rest[at..at + 4]);
            u32::from_le_bytes(value)
        };
        let long = |at: usize| u64::from(word(at)) | u64::from(word(at + 4)) << 32;
        let schema = word(0);
        let header = Self {
            schema,
            manifest_bytes: word(4),
            frames: long(8),
            superblocks: long(16),
            events: long(24),
        };
        if !TRACE_SCHEMAS.contains(&schema) {
            return Err(TraceRefusal::UnknownSchema { found: schema });
        }
        if header.manifest_bytes == 0
            || header.manifest_bytes > MAX_MANIFEST_BYTES
            || header.events > u64::from(MAX_TRACE_EVENTS)
            || header.frames > header.events
            || header.superblocks > header.events
        {
            return Err(TraceRefusal::corrupt(
                "A size in the header is over its limit.",
            ));
        }
        Ok(header)
    }

    /// The offset of the frame table.
    #[must_use]
    pub const fn frames_offset(&self) -> u64 {
        HEADER_BYTES as u64 + self.manifest_bytes as u64
    }

    /// The offset of the superblock table.
    #[must_use]
    pub const fn superblocks_offset(&self) -> u64 {
        self.frames_offset() + self.frames * record::FRAME_ENTRY_BYTES as u64
    }

    /// The offset of the event records.
    #[must_use]
    pub const fn events_offset(&self) -> u64 {
        self.superblocks_offset() + self.superblocks * record::SUPERBLOCK_ENTRY_BYTES as u64
    }

    /// The offset of the digest: the length of the hashed bytes.
    #[must_use]
    pub const fn digest_offset(&self) -> u64 {
        self.events_offset() + self.events * record::EVENT_BYTES as u64
    }

    /// The length of the whole file.
    #[must_use]
    pub const fn file_bytes(&self) -> u64 {
        self.digest_offset() + DIGEST_BYTES as u64
    }
}

#[cfg(test)]
mod tests;
