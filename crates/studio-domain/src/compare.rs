// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Comparison sessions: paired inputs, sample-domain compatibility, exact
//! output alignment and configuration differences.
//!
//! A [`ComparisonSetup`] names two immutable inputs and the policy the user
//! chose. Side B is always an AV2 stream. Side A is another AV2 stream or the
//! source that the encode job of side B read. It can also be an independently
//! produced sample file with an explicit layout and alignment policy.
//!
//! The engine describes each side as [`SideFacts`]. [`ComparisonSession::resolve`]
//! checks the facts against the encode provenance and refuses a pair whose
//! files no longer match their job. All later results are pure functions of
//! the session:
//!
//! - [`ComparisonSession::compatibility`] says whether sample values can be
//!   compared without a conversion. No conversion is supported.
//! - [`ComparisonSession::alignment`] maps decoder output ordinals of side A
//!   to those of side B. It never uses a coded frame index.
//! - [`ComparisonSession::configuration`] lists the settings that differ.
//! - [`ComparisonSession::identity`] is the key of all evidence computed for
//!   the session. Evidence is valid only while the key is equal.
//!
//! A [`Position`] selects one row of the alignment. [`PairedOutput`] and
//! [`PairHeader`] carry the pictures of one row between the app and the
//! preview process.

use std::fmt;

mod align;
pub mod baseline;
pub mod canvas;
mod config;
pub mod headers;
pub mod metrics;
mod pictures;
pub mod playback;
mod position;
pub mod rd;
mod reference;
pub mod regions;
pub mod scan;
pub mod task;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use self::align::{
    AlignmentRefusal, Clock, ClockBuilder, ClockFault, ClockRun, MAX_ALIGNMENT_SEGMENTS,
    MAX_CLOCK_RUNS, Mapping, Segment, Track, align_by_offset, align_by_timestamps,
};
pub use self::config::{
    ConfigCell, ConfigComparison, ConfigDifference, ConfigPair, ConfigRow, compare_configuration,
};
pub use self::pictures::{
    DifferenceDisplay, DifferenceHeader, MAX_DIFFERENCE_GAIN, MAX_PAIR_BYTES, PairContent,
    PairHeader, PairedOutput, SideRefusal,
};
pub use self::playback::{
    ASSUMED_PLAYBACK_RATE, ComparePlayRequest, DEFAULT_MIN_DISPLAY_INTERVAL_MS,
    MAX_BUFFERED_DECODED_PER_SIDE, MAX_DISPLAY_QUEUE_PAIRS, MAX_MIN_DISPLAY_INTERVAL_MS,
    MAX_PENDING_REQUESTS_PER_SIDE, PairClockSource, PairDropPolicy, PairPlaybackEndReason,
    PairPlaybackPolicy, PairPlaybackState, PairSchedule, PairScheduler, SchedulerStep, SideFetch,
    UnmatchedTailPolicy, WaitingSide,
};
pub use self::position::Position;
pub use self::reference::{
    ExternalReference, RawReferenceLayout, ReferenceEndianness, ReferenceFormat, ReferencePlane,
};

use crate::analysis::SourceDigest;
use crate::job::{
    ChromaLayout, JobPurpose, JobReport, JobSpec, PublishedFile, Rational, SourceFingerprint,
    WirePath,
};
use crate::layers::LayerDecodeSelection;
use crate::options::{EffectiveOption, OptionRequest, OptionValue};
use crate::preview::{GrainPolicy, SourceRef};
use crate::protocol::OptionsIdentity;

/// The schema of comparison values and of the evidence keyed by them.
pub const COMPARE_SCHEMA: u32 = 1;

/// One side of a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// The reference side.
    A,
    /// The result side.
    B,
}

impl Side {
    /// The side compared with this one.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::A => "A",
            Self::B => "B",
        })
    }
}

/// What a completed encode job recorded about the stream it published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncodeProvenance {
    /// The source the job read.
    pub source: SourceRef,
    /// The option schema and codec revision of the job. Historical jobs have none.
    pub codec: Option<OptionsIdentity>,
    /// The settings the job requested. A missing key inherits its value.
    pub requested: OptionRequest,
    /// The effective policy of the job. Empty when the job did not record it.
    pub effective: Vec<EffectiveOption>,
    /// The number of frames the job read and encoded.
    pub frames: u64,
    /// The size of the published file in bytes.
    pub bytes: u64,
    /// The published file as the engine read it. Absent for a job of an
    /// older engine: then only the size and the picture count at the stream
    /// default identify it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PublishedFile>,
}

impl EncodeProvenance {
    /// The provenance of a completed encode. A first-pass job publishes no stream.
    #[must_use]
    pub fn of(job: &JobSpec, report: &JobReport, policy: &[EffectiveOption]) -> Option<Self> {
        (job.purpose == JobPurpose::Encode).then(|| Self {
            source: SourceRef {
                path: job.source.clone(),
                fingerprint: job.fingerprint,
                video_stream: job.video_stream,
            },
            codec: job.identity.clone(),
            requested: job.settings.clone(),
            effective: policy.to_vec(),
            frames: report.frames,
            bytes: report.bytes,
            file: report.published.as_deref().cloned(),
        })
    }

    /// The number of embedded layers that the job coded for each frame.
    fn embedded_layers(&self) -> u8 {
        self.effective
            .iter()
            .find(|option| option.key == "embedded_layers")
            .and_then(|option| match option.value {
                OptionValue::Integer(layers) => u8::try_from(layers).ok(),
                _ => None,
            })
            .unwrap_or(1)
            .max(1)
    }

    /// The selection that gives one picture for each frame of the job: the
    /// embedded layer with the best quality, when the job coded more than one.
    #[must_use]
    pub fn selection(&self) -> LayerDecodeSelection {
        match self.embedded_layers() {
            1 => LayerDecodeSelection::Default,
            layers => LayerDecodeSelection::EmbeddedLayer { id: layers - 1 },
        }
    }

    /// Whether `facts`, read at `selection`, describe the file this job
    /// published: the same content and, at the stream default that the
    /// verification of the job decoded, one picture for each embedded layer
    /// of each frame.
    /// Another operating point can give another number. A job that
    /// recorded no digest is checked by the size and the picture count, so
    /// only at the stream default; see [`Self::checkable`].
    #[must_use]
    pub fn published(&self, selection: LayerDecodeSelection, facts: &SideFacts) -> bool {
        let same = match &self.file {
            Some(file) => facts.digest.as_ref() == Some(&file.digest),
            None => facts.fingerprint.len == self.bytes,
        };
        self.checkable(selection)
            && same
            && (selection != LayerDecodeSelection::Default
                || facts.outputs == self.frames.checked_mul(u64::from(self.embedded_layers())))
    }

    /// Whether Studio can check a file read at `selection` against this
    /// job. The size of a job that recorded no digest identifies its file
    /// only with the picture count of the stream default.
    #[must_use]
    pub fn checkable(&self, selection: LayerDecodeSelection) -> bool {
        self.file.is_some() || selection == LayerDecodeSelection::Default
    }
}

/// One AV2 stream of a comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamInput {
    /// The local file. It is never modified.
    pub path: WirePath,
    /// The decoder operating point that gives output ordinals their meaning.
    #[serde(default)]
    pub selection: LayerDecodeSelection,
    /// The encode job that published this file, when one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encode: Option<Box<EncodeProvenance>>,
}

impl StreamInput {
    /// Whether `other` names the same file with the same encode job. The
    /// decoder selection does not change which file a job published.
    #[must_use]
    pub fn same_stream(&self, other: &Self) -> bool {
        self.path == other.path && self.encode == other.encode
    }
}

/// Side A of a comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reference {
    /// The source that the encode job of side B read.
    EncodeSource,
    /// Another AV2 stream.
    Stream(StreamInput),
    /// A local sample file supplied as the reference.
    External(ExternalReference),
}

/// How output ordinals of side A map to those of side B.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AlignmentBasis {
    /// Both sides present the frames of one source in the order the encode job read them.
    Provenance,
    /// Outputs with equal exact presentation timestamps match.
    Timestamps,
    /// A user assumption: output `n` of side A matches output `n + offset` of side B.
    AssumedOffset {
        /// The index offset from side A to side B.
        offset: i64,
    },
}

/// The inputs and the policy of one comparison. Edits change this value only.
/// The encode jobs it names stay immutable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparisonSetup {
    /// Side A.
    pub a: Reference,
    /// Side B.
    pub b: StreamInput,
    /// The film grain policy for all stream sides.
    #[serde(default)]
    pub grain: GrainPolicy,
    /// The alignment policy.
    pub basis: AlignmentBasis,
}

/// What the engine reads to describe one side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DescribeInput {
    /// A source, probed again and checked against its fingerprint.
    Source {
        /// The source.
        source: SourceRef,
    },
    /// A supplied reference, checked against its declared layout.
    Reference {
        /// The local sample file and layout.
        reference: ExternalReference,
    },
    /// An AV2 stream, decoded once from its first byte to its last.
    Stream {
        /// The local file.
        path: WirePath,
        /// The decoder operating point.
        selection: LayerDecodeSelection,
    },
}

impl DescribeInput {
    /// The local file this input names.
    #[must_use]
    pub const fn path(&self) -> &WirePath {
        match self {
            Self::Source { source } => &source.path,
            Self::Reference { reference } => &reference.path,
            Self::Stream { path, .. } => path,
        }
    }

    /// The local file this input names, to change.
    pub const fn path_mut(&mut self) -> &mut WirePath {
        match self {
            Self::Source { source } => &mut source.path,
            Self::Reference { reference } => &mut reference.path,
            Self::Stream { path, .. } => path,
        }
    }
}

/// The canonical paths of the files of side A and side B that one read
/// opened, as [`SideFacts::file`]. `None` for a side that the read did not
/// resolve.
pub type SideFiles = [Option<WirePath>; 2];

impl ComparisonSetup {
    /// A setup with the default alignment policy for its inputs: provenance
    /// when both sides come from one source, otherwise timestamps.
    #[must_use]
    pub fn new(a: Reference, b: StreamInput) -> Self {
        let mut setup = Self {
            a,
            b,
            grain: GrainPolicy::default(),
            basis: AlignmentBasis::Timestamps,
        };
        if setup.common_source().is_some() {
            setup.basis = AlignmentBasis::Provenance;
        }
        setup
    }

    /// What the engine must read for `side`.
    ///
    /// # Errors
    /// [`PairingRefusal::NoEncode`] when side A is the encode source and side B
    /// has no encode provenance.
    pub fn describe(&self, side: Side) -> Result<DescribeInput, PairingRefusal> {
        let stream = |input: &StreamInput| DescribeInput::Stream {
            path: input.path.clone(),
            selection: input.selection,
        };
        match (side, &self.a) {
            (Side::B, _) => Ok(stream(&self.b)),
            (Side::A, Reference::Stream(input)) => Ok(stream(input)),
            (Side::A, Reference::External(reference)) => Ok(DescribeInput::Reference {
                reference: reference.clone(),
            }),
            (Side::A, Reference::EncodeSource) => self
                .b
                .encode
                .as_ref()
                .map(|encode| DescribeInput::Source {
                    source: encode.source.clone(),
                })
                .ok_or(PairingRefusal::NoEncode),
        }
    }

    /// The encode provenance of `side`, when its stream has one.
    #[must_use]
    pub fn encode(&self, side: Side) -> Option<&EncodeProvenance> {
        match (side, &self.a) {
            (Side::B, _) => self.b.encode.as_deref(),
            (Side::A, Reference::Stream(input)) => input.encode.as_deref(),
            (Side::A, Reference::EncodeSource | Reference::External(_)) => None,
        }
    }

    /// The one source both sides present, when their provenance proves it.
    #[must_use]
    pub fn common_source(&self) -> Option<&SourceRef> {
        let b = &self.b.encode.as_ref()?.source;
        match &self.a {
            Reference::EncodeSource => Some(b),
            Reference::External(_) => None,
            Reference::Stream(input) => {
                let a = &input.encode.as_ref()?.source;
                (a == b).then_some(b)
            }
        }
    }
}

/// The sample format and declared interpretation of all outputs of one side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleDomain {
    /// Visible luma width.
    pub width: u32,
    /// Visible luma height.
    pub height: u32,
    /// Bits per sample.
    pub bit_depth: u8,
    /// The chroma layout.
    pub chroma: ChromaLayout,
    /// H.273 colour primaries, when declared.
    pub primaries: Option<u8>,
    /// H.273 transfer characteristics, when declared.
    pub transfer: Option<u8>,
    /// H.273 matrix coefficients, when declared.
    pub matrix: Option<u8>,
    /// Full range when true and limited range when false, when declared.
    pub full_range: Option<bool>,
    /// AV2 chroma sample position codes for the top and bottom field, when declared.
    pub chroma_position: Option<(u32, u32)>,
    /// The stream signals film grain for at least one output. False for a source.
    pub film_grain: bool,
}

impl SampleDomain {
    /// Whether the declared domains of two sides allow a native comparison.
    fn compatibility(
        self,
        b: Self,
        grain: GrainPolicy,
        reference_grain: Option<GrainPolicy>,
    ) -> Compatibility {
        let grain_a = reference_grain
            .map_or(self.film_grain && grain == GrainPolicy::Apply, |policy| {
                policy == GrainPolicy::Apply
            });
        let grain_b = if reference_grain.is_some() && !b.film_grain {
            grain_a
        } else {
            b.film_grain && grain == GrainPolicy::Apply
        };
        sample_compatibility(self, b, grain_a, grain_b)
    }
}

/// What the engine read from one side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideFacts {
    /// Binds the header of an external Y4M reference to its whole-file digest.
    /// Used only during measurement preflight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y4m_header_proof: Option<[u8; 32]>,
    /// The canonical path of the file that the engine read. The engine
    /// resolves the path first and reads the file at the resolved path, so
    /// every other fact here is about this file. `None` when the engine did
    /// not resolve the path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<WirePath>,
    /// The file as it was read.
    pub fingerprint: SourceFingerprint,
    /// SHA-256 of the whole file, when the engine hashed it.
    pub digest: Option<SourceDigest>,
    /// The number of outputs in display order. `None` when a source cannot
    /// count its frames without decoding.
    pub outputs: Option<u64>,
    /// The sample domain. `None` when the format changes inside the stream.
    pub domain: Option<SampleDomain>,
    /// The presentation clock.
    pub clock: Clock,
    /// The operating points that the stream declares, in the order of their
    /// first declaration, then each embedded layer of a stream that has more
    /// than one, at most [`MAX_OPERATING_POINTS`]. Empty for a source.
    pub operating_points: Vec<LayerDecodeSelection>,
}

/// The most declared operating points that the read of a stream keeps.
pub const MAX_OPERATING_POINTS: usize = 64;

/// Why a pair of inputs cannot become a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PairingRefusal {
    /// Side A is the encode source, but side B has no encode job.
    #[error("Side B has no recorded encode job. Studio cannot identify its source.")]
    NoEncode,
    /// The source no longer matches the fingerprint its encode job recorded.
    #[error("The source changed after the encode. Studio cannot verify it.")]
    SourceChanged,
    /// The stream is not the file its encode job published.
    #[error("The file of side {0} is not the file its encode job published.")]
    ResultChanged(Side),
    /// The stream is read at another operating point than the stream
    /// default, and its encode job recorded only the size of its file.
    #[error(
        "Side {0} comes from an older encode job. Studio cannot check the file of an older \
         encode job at another operating point."
    )]
    OlderJob(Side),
    /// The engine did not count the outputs of a stream.
    #[error("The output count of side {0} is unknown.")]
    Uncounted(Side),
    /// The engine did not verify the reference identity and layout.
    #[error("Read the complete reference file and its layout again.")]
    UnverifiedReference,
}

/// The inputs that evidence was computed from, and the policy it used.
/// Evidence is valid only for a session with an equal identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceIdentity {
    /// [`COMPARE_SCHEMA`].
    pub schema: u32,
    /// The Splot revision of the engine that described both sides.
    pub codec_revision: String,
    /// Side A.
    pub a: InputIdentity,
    /// Side B.
    pub b: InputIdentity,
    /// The film grain policy.
    pub grain: GrainPolicy,
    /// The alignment policy.
    pub basis: AlignmentBasis,
}

/// The identity of one input of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputIdentity {
    /// The file and the selected track or layers.
    pub input: DescribeInput,
    /// The file as the engine read it.
    pub fingerprint: SourceFingerprint,
    /// SHA-256 of the whole file, when the engine hashed it.
    pub digest: Option<SourceDigest>,
}

/// A property that both sides must share for an exact sample comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainProperty {
    /// Visible luma width.
    Width,
    /// Visible luma height.
    Height,
    /// Bits per sample.
    BitDepth,
    /// Chroma layout.
    Chroma,
    /// Colour primaries.
    Primaries,
    /// Transfer characteristics.
    Transfer,
    /// Matrix coefficients.
    Matrix,
    /// Full or limited range.
    Range,
    /// Chroma sample position.
    ChromaPosition,
    /// Whether the samples include synthesized film grain under the session policy.
    Grain,
}

/// Why sample values cannot be compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum DomainMismatch {
    /// The sample format changes inside the stream of this side.
    FormatVaries(Side),
    /// Both sides state this property and the values differ.
    Differs(DomainProperty),
}

/// Whether sample values of matched outputs can be compared. No conversion,
/// crop, scale or depth change is applied in either case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Compatibility {
    /// Code values can be compared as they are.
    Exact {
        /// Colour properties that at least one side does not declare. They
        /// do not change code values.
        undeclared: Vec<DomainProperty>,
    },
    /// Numerical comparison is unavailable.
    Refused {
        /// Every mismatch found.
        reasons: Vec<DomainMismatch>,
    },
}

/// Compare native sample domains under the recorded film grain policy.
#[must_use]
pub fn compare_sample_domains(
    a: Option<SampleDomain>,
    b: Option<SampleDomain>,
    grain: GrainPolicy,
) -> Compatibility {
    compare_with_reference_grain(a, b, grain, None)
}

fn compare_with_reference_grain(
    a: Option<SampleDomain>,
    b: Option<SampleDomain>,
    grain: GrainPolicy,
    reference_grain: Option<GrainPolicy>,
) -> Compatibility {
    let (Some(a), Some(b)) = (a, b) else {
        let reasons = [(Side::A, a), (Side::B, b)]
            .into_iter()
            .filter(|(_, domain)| domain.is_none())
            .map(|(side, _)| DomainMismatch::FormatVaries(side))
            .collect();
        return Compatibility::Refused { reasons };
    };
    a.compatibility(b, grain, reference_grain)
}

/// A pair of inputs with the facts the engine read from them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonSession {
    /// The inputs and policy. [`Self::edit_setup`] changes them.
    pub setup: ComparisonSetup,
    /// The Splot revision of the engine that described both sides.
    pub codec_revision: String,
    /// What the engine read from side A.
    pub a: SideFacts,
    /// What the engine read from side B.
    pub b: SideFacts,
    alignment: Result<Mapping, AlignmentRefusal>,
    timestamps_agree: Option<bool>,
}

impl ComparisonSession {
    /// Checks the facts of both sides against the setup.
    ///
    /// # Errors
    /// When the source or a result no longer matches its encode job, Studio
    /// cannot check a result against its job, or a stream has no output count.
    pub fn resolve(
        setup: ComparisonSetup,
        codec_revision: String,
        a: SideFacts,
        b: SideFacts,
    ) -> Result<Self, PairingRefusal> {
        let published = |side, input: &StreamInput, facts: &SideFacts| {
            if facts.outputs.is_none() {
                return Err(PairingRefusal::Uncounted(side));
            }
            match &input.encode {
                Some(encode) if !encode.checkable(input.selection) => {
                    Err(PairingRefusal::OlderJob(side))
                }
                Some(encode) if !encode.published(input.selection, facts) => {
                    Err(PairingRefusal::ResultChanged(side))
                }
                _ => Ok(()),
            }
        };
        published(Side::B, &setup.b, &b)?;
        // Only the header of an external Y4M reference has a proof.
        let y4m_reference = matches!(
            &setup.a,
            Reference::External(ExternalReference {
                format: ReferenceFormat::Y4m,
                ..
            })
        );
        if b.y4m_header_proof.is_some() || (a.y4m_header_proof.is_some() && !y4m_reference) {
            return Err(PairingRefusal::UnverifiedReference);
        }
        match &setup.a {
            Reference::Stream(input) => published(Side::A, input, &a)?,
            Reference::External(_) => {
                // The engine hashes every byte, counts at least one frame,
                // and gives a constant rate or no clock.
                let constant = match &a.clock {
                    Clock::Absent => true,
                    Clock::Exact { tick, .. } => {
                        a.clock
                            == Clock::constant(Rational {
                                num: tick.den,
                                den: tick.num,
                            })
                    }
                    Clock::Unusable { .. } => false,
                };
                if a.digest
                    .as_ref()
                    .is_none_or(|digest| digest.bytes != a.fingerprint.len)
                    || a.outputs.is_none_or(|outputs| outputs == 0)
                    || a.domain.is_none()
                    || !a.operating_points.is_empty()
                    || !constant
                {
                    return Err(PairingRefusal::UnverifiedReference);
                }
            }
            Reference::EncodeSource => {
                let encode = setup.b.encode.as_ref().ok_or(PairingRefusal::NoEncode)?;
                // A source that counts its frames must still hold the frames the job read.
                if a.fingerprint != encode.source.fingerprint
                    || a.outputs.is_some_and(|frames| frames != encode.frames)
                {
                    return Err(PairingRefusal::SourceChanged);
                }
            }
        }
        let mut session = Self {
            setup,
            codec_revision,
            a,
            b,
            alignment: Ok(Mapping::default()),
            timestamps_agree: None,
        };
        session.align();
        Ok(session)
    }

    /// Changes the policy and maps the outputs again.
    pub fn edit_setup(&mut self, edit: impl FnOnce(&mut ComparisonSetup)) {
        edit(&mut self.setup);
        self.align();
    }

    /// Maps the outputs once: the mapping can be as long as the streams, and
    /// each view of the session reads it.
    fn align(&mut self) {
        self.alignment = self.mapping();
        let exact = |side| matches!(self.facts(side).clock, Clock::Exact { .. });
        self.timestamps_agree = (exact(Side::A) && exact(Side::B)).then(|| {
            self.setup.basis == AlignmentBasis::Timestamps && self.alignment.is_ok()
                || align_by_timestamps(self.track(Side::A), self.track(Side::B))
                    .is_ok_and(|timed| self.alignment.as_ref() == Ok(&timed))
        });
    }

    /// The facts of `side`.
    #[must_use]
    pub const fn facts(&self, side: Side) -> &SideFacts {
        match side {
            Side::A => &self.a,
            Side::B => &self.b,
        }
    }

    /// The number of outputs of `side`. For the encode source this is the
    /// number of frames the job read.
    #[must_use]
    pub fn outputs(&self, side: Side) -> u64 {
        match (side, &self.setup.a, &self.setup.b.encode) {
            (Side::A, Reference::EncodeSource, Some(encode)) => encode.frames,
            _ => self.facts(side).outputs.unwrap_or(0),
        }
    }

    /// The canonical paths of the files that the engine read for side A
    /// and side B. The record of changed files keys the evidence of this
    /// session by them.
    #[must_use]
    pub fn files(&self) -> SideFiles {
        [self.a.file.clone(), self.b.file.clone()]
    }

    /// The key of all evidence computed for this session. `None` only for a
    /// session that [`Self::resolve`] did not make.
    #[must_use]
    pub fn identity(&self) -> Option<EvidenceIdentity> {
        let input = |side| {
            let facts = self.facts(side);
            Some(InputIdentity {
                input: self.setup.describe(side).ok()?,
                fingerprint: facts.fingerprint,
                digest: facts.digest.clone(),
            })
        };
        Some(EvidenceIdentity {
            schema: COMPARE_SCHEMA,
            codec_revision: self.codec_revision.clone(),
            a: input(Side::A)?,
            b: input(Side::B)?,
            grain: self.setup.grain,
            basis: self.setup.basis,
        })
    }

    /// Whether the declared or selected samples of this side include film grain.
    #[must_use]
    pub fn includes_grain(&self, side: Side) -> bool {
        if let (Side::A, Reference::External(reference)) = (side, &self.setup.a) {
            return reference.grain == GrainPolicy::Apply;
        }
        self.setup.grain == GrainPolicy::Apply
            && self
                .facts(side)
                .domain
                .is_some_and(|domain| domain.film_grain)
    }

    /// Whether sample values of matched outputs can be compared as they are.
    #[must_use]
    pub fn compatibility(&self) -> Compatibility {
        let reference_grain = match &self.setup.a {
            Reference::External(reference) => Some(reference.grain),
            _ => None,
        };
        compare_with_reference_grain(
            self.a.domain,
            self.b.domain,
            self.setup.grain,
            reference_grain,
        )
    }

    fn track(&self, side: Side) -> Track<'_> {
        Track {
            outputs: self.outputs(side),
            clock: &self.facts(side).clock,
        }
    }

    /// The mapping of output ordinals under the session's basis.
    ///
    /// # Errors
    /// When the basis cannot map the outputs. The user must then choose
    /// another basis.
    pub fn alignment(&self) -> Result<&Mapping, AlignmentRefusal> {
        self.alignment.as_ref().map_err(|refusal| *refusal)
    }

    fn mapping(&self) -> Result<Mapping, AlignmentRefusal> {
        let (a, b) = (self.track(Side::A), self.track(Side::B));
        match self.setup.basis {
            AlignmentBasis::Provenance if self.setup.common_source().is_none() => {
                Err(AlignmentRefusal::NoProvenance)
            }
            // The frame order of the job maps only the pictures that the job
            // encoded. Another operating point can give other pictures.
            AlignmentBasis::Provenance => match [Side::A, Side::B].into_iter().find(|side| {
                self.setup
                    .encode(*side)
                    .is_some_and(|encode| self.facts(*side).outputs != Some(encode.frames))
            }) {
                Some(side) => Err(AlignmentRefusal::OtherOutputs(side)),
                None => Ok(align_by_offset(a.outputs, b.outputs, 0)),
            },
            AlignmentBasis::Timestamps => align_by_timestamps(a, b),
            AlignmentBasis::AssumedOffset { offset } => {
                Ok(align_by_offset(a.outputs, b.outputs, offset))
            }
        }
    }

    /// Whether exact timestamps give the same mapping as the session's
    /// basis. `None` when a side has no usable timestamps.
    #[must_use]
    pub const fn timestamps_agree(&self) -> Option<bool> {
        self.timestamps_agree
    }

    /// The differences between the recorded settings of both sides.
    #[must_use]
    pub fn configuration(&self) -> ConfigComparison {
        match (self.setup.encode(Side::A), self.setup.encode(Side::B)) {
            (Some(a), Some(b)) => ConfigComparison::Known(Box::new(compare_configuration(a, b))),
            (a, b) => ConfigComparison::Unknown {
                a: a.is_some(),
                b: b.is_some(),
            },
        }
    }

    /// Builds a paired playback schedule over this session's verified alignment
    /// and side clocks.
    ///
    /// # Errors
    /// Returns a human-readable explanation when the session has no usable
    /// alignment or the playback parameters are invalid.
    pub fn playback_schedule(
        &self,
        assumed_rate: Rational,
        policy: PairPlaybackPolicy,
    ) -> Result<PairSchedule, String> {
        let mapping = self.alignment().map_err(|refusal| refusal.to_string())?;
        PairSchedule::new(
            mapping.clone(),
            self.a.clock.clone(),
            self.b.clock.clone(),
            self.setup.basis,
            assumed_rate,
            policy,
        )
        .map_err(str::to_owned)
    }
}

/// Compares two observed sample domains under their selected grain variants.
#[must_use]
pub fn sample_compatibility(
    a: SampleDomain,
    b: SampleDomain,
    grain_a: bool,
    grain_b: bool,
) -> Compatibility {
    let fixed = [
        (DomainProperty::Width, a.width == b.width),
        (DomainProperty::Height, a.height == b.height),
        (DomainProperty::BitDepth, a.bit_depth == b.bit_depth),
        (DomainProperty::Chroma, a.chroma == b.chroma),
        (DomainProperty::Grain, grain_a == grain_b),
    ];
    let declared = [
        (DomainProperty::Primaries, same(a.primaries, b.primaries)),
        (DomainProperty::Transfer, same(a.transfer, b.transfer)),
        (DomainProperty::Matrix, same(a.matrix, b.matrix)),
        (DomainProperty::Range, same(a.full_range, b.full_range)),
        (
            DomainProperty::ChromaPosition,
            same(a.chroma_position, b.chroma_position),
        ),
    ];
    let reasons: Vec<_> = fixed
        .into_iter()
        .map(|(property, equal)| (property, Some(equal)))
        .chain(declared)
        .filter(|(_, equal)| *equal == Some(false))
        .map(|(property, _)| DomainMismatch::Differs(property))
        .collect();
    if reasons.is_empty() {
        Compatibility::Exact {
            undeclared: declared
                .into_iter()
                .filter(|(_, equal)| equal.is_none())
                .map(|(property, _)| property)
                .collect(),
        }
    } else {
        Compatibility::Refused { reasons }
    }
}

/// `Some(equal)` when both sides declare the value, `None` otherwise.
fn same<T: PartialEq>(a: Option<T>, b: Option<T>) -> Option<bool> {
    Some(a? == b?)
}

#[cfg(test)]
mod tests;
