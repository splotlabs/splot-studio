// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Correspondence between two verified captures. Event indices address one
//! side only. A matching event identifies a region and stage, never causality.

use serde::{Deserialize, Serialize};

use super::difference::{Allocation, Difference};
use super::query::{TraceCoding, TraceEventRow, TraceQuery};
use super::record::{TraceCommittedData, TraceEvent};
use super::{FileDigest, TraceAssociation, TraceRequest};
use crate::blocks::BlockRect;

/// Rate in 1/256 bit, distortion in squared sample units and Q16 lambda.
/// Stage, planes and the optional luma energy penalty affect comparability.
pub const COST_SCHEMA: u32 = 1;

/// Facts captured with the encode. No source path or tool path is exported.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// Digest of the entire input file.
    pub source: FileDigest,
    /// Source sample geometry and depth.
    pub format: crate::compare::metrics::PictureFormat,
    /// Frame clock of the input.
    pub frame_rate: crate::job::Rational,
    /// Only the native Y4M reader decodes the same handle that Studio hashes.
    pub reader: crate::job::SourceReader,
    /// Recorded units and stage semantics.
    pub cost_schema: u32,
}

/// Keep the selected event and one page of counterparts inside a control message.
pub const MAX_MATCHES: u32 = 8;

/// Ordered sidecar digests from the original job reports. Each digest covers
/// the manifest, both index tables and all event records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairId {
    /// Digest for the first job.
    pub a: [u8; 32],
    /// Digest for the second job.
    pub b: [u8; 32],
}

/// Two recorded jobs to check in one inspection process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    /// Expected digests, in job order.
    pub id: PairId,
    /// First run.
    pub a: TraceAssociation,
    /// Second run.
    pub b: TraceAssociation,
}

/// Paths checked by the inspection process. Keep these local to the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairFiles {
    /// File key of the verified native input.
    pub source: crate::job::WirePath,
    /// File key of the verified output.
    pub output: crate::job::WirePath,
}

/// Verified scope of two traces. A pair admits only the current codec and
/// trace schema, with the same preprocessing and cost definitions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairSummary {
    /// Identity that subsequent queries must name.
    pub id: PairId,
    /// Digest of the source file shared by both runs.
    pub source: FileDigest,
    /// Video stream selected in that source.
    pub video_stream: u32,
    /// Number of source frames in each verified output.
    pub output_frames: u64,
    /// Visible luma rectangle of the common source grid.
    pub picture: BlockRect,
    /// Canonical input and output paths in A, B order.
    pub files: [PairFiles; 2],
    /// Output identities in A, B order.
    pub outputs: [FileDigest; 2],
    /// Capture scope and limits in A, B order.
    pub requests: [TraceRequest; 2],
    /// Exact measuring codec revision for both traces.
    pub codec_revision: String,
}

/// Select the side whose local index the query uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// First job.
    A,
    /// Second job.
    B,
}

/// A read in one checked pair. Replacing the pair invalidates old queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairQuery {
    /// Pair returned by the association.
    pub id: PairId,
    /// Side containing the selected record.
    pub side: Side,
    /// Local navigation or region correspondence.
    pub read: Read,
}

/// What the reader requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "read", rename_all = "snake_case")]
pub enum Read {
    /// Navigate the source trace, including all recode attempts.
    Browse {
        /// A bounded query in that trace.
        query: TraceQuery,
    },
    /// Locate a stable selection after a filter change or a new verification.
    Around {
        /// Index in the superblock table.
        superblock: u64,
        /// Criteria for the new list.
        filter: super::query::TraceEventFilter,
        /// Original event number.
        event: u64,
    },
    /// Return a page of codings for one display frame on this side.
    History {
        /// Source frame number.
        display_index: u64,
        /// First attempt, from zero.
        first: u64,
        /// Number of attempts to return, from one to eight.
        count: u32,
    },
    /// Find counterparts in the other trace.
    Match {
        /// Index of the selected event on this side.
        event: u64,
        /// First match, from zero.
        first: u64,
        /// Number of matches to return, at most eight.
        count: u32,
    },
}

/// Why a selected event has or lacks a counterpart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Correspondence {
    /// One or more observations at the same stage on the source region.
    Matched,
    /// No corresponding node or observation in the other recorded tree.
    Unmatched,
    /// The other capture does not cover this frame, kind or region.
    NotCaptured,
    /// This attempt was replaced. Its decisions never reached the output.
    Recoded,
}

/// One counterpart. Preserve the full coded rectangle as well as the shared area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Match {
    /// A local event index and the exact recorded decision.
    pub row: TraceEventRow,
    /// Common visible luma samples, absent for frame events.
    pub overlap: Option<BlockRect>,
    /// Differences from the selected record.
    pub difference: Difference,
    /// Committed leaves at the first shared sample in this tree, selected side
    /// first. A leaf can have different geometry from the trial and its peer.
    pub leaves: [Option<TraceEventRow>; 2],
}

/// Bounded result. The coding on each side keeps its original attempt,
/// packet and byte range. Multiple hits are observations at a common stage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchPage {
    /// Original request.
    pub query: PairQuery,
    /// Coding containing the selection, including any replaced attempt.
    pub coding: TraceCoding,
    /// Event chosen on this side.
    pub selected: TraceEventRow,
    /// Other committed coding of the same source frame, when present.
    pub other: Option<TraceCoding>,
    /// Measured changes from this committed coding to the other.
    pub allocation: Option<Allocation>,
    /// Effective luma energy percentages, selected side first. Absent if uncertain.
    pub psy_rd: [Option<u8>; 2],
    /// Other modes at this node excluded for a different stage or plane set.
    pub incompatible_modes: u64,
    /// Interpretation of the complete set of matches.
    pub correspondence: Correspondence,
    /// Total matches across all pages.
    pub total: u64,
    /// Local records in the other trace's order.
    pub matches: Vec<Match>,
}

/// How two observations align on the verified source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alignment {
    /// Committed frames.
    Frame,
    /// Comparable search nodes or overlapping committed leaves.
    Region(BlockRect),
    /// The mode's plane set or approximation level differs.
    IncompatibleMode,
}

/// Match trials only at the same complete search node. Committed leaves
/// can instead cover the visible region with several different partitions.
/// The caller has already matched the source frame and capture scope.
#[must_use]
pub fn counterpart(
    selected: &TraceEvent,
    candidate: &TraceEvent,
    common: BlockRect,
) -> Option<Alignment> {
    use TraceEvent::{Committed, Frame, Mode, Partition, Superblock};
    let exact = match (selected, candidate) {
        (Frame(_), Frame(_)) => {
            return Some(Alignment::Frame);
        }
        (Superblock(_), Superblock(_)) | (Partition(_), Partition(_)) | (Mode(_), Mode(_)) => true,
        (Committed(a), Committed(b)) => match (a.data, b.data) {
            (TraceCommittedData::Block(_), TraceCommittedData::Block(_)) => false,
            (TraceCommittedData::Partition(_), TraceCommittedData::Partition(_)) => true,
            _ => return None,
        },
        _ => return None,
    };
    let a = selected.block()?;
    let b = candidate.block()?;
    if a.tree != b.tree || (exact && a.coded != b.coded) {
        return None;
    }
    let overlap = a.coded.intersection(b.coded)?.intersection(common)?;
    if let (Mode(x), Mode(y)) = (selected, candidate)
        && (x.stage != y.stage || x.planes != y.planes)
    {
        return Some(Alignment::IncompatibleMode);
    }
    Some(Alignment::Region(overlap))
}
