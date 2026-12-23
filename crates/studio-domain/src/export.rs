// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Decoded sample export requests and publication results.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::analysis::{Framing, SourceDigest};
use crate::extraction::ExtractionPlan;
use crate::job::{ChromaLayout, Failure, Rational, SourceFingerprint, WirePath};
use crate::reduction::{ReductionPreview, ReductionRequest};
use crate::stages::StageRegion;
use crate::{layers::LayerDecodeSelection, preview::GrainPolicy};

/// At most 256 MiB of native i32 samples plus one status byte per tile.
const MAX_EXPORT_TILES: u64 = 65_536;

/// Cumulative decoder input per stage job, including read-ahead.
const MAX_STAGE_REPLAY_BYTES: u64 = 8 << 30;

impl StageRegion {
    /// Each tile replays the same prefix. Divide the budget equally and
    /// reject a coded offset that cannot fit even before the first replay.
    ///
    /// # Errors
    /// Returns an error if the requested region or prefix exceeds the job limits.
    pub fn export_replay_limit(&self) -> Result<u64, ExportRequestError> {
        let count = self
            .tile_count()
            .filter(|n| *n <= MAX_EXPORT_TILES)
            .ok_or(ExportRequestError::Stage)?;
        let limit = MAX_STAGE_REPLAY_BYTES / count;
        if self.frame.coded_offset >= limit {
            return Err(ExportRequestError::Replay);
        }
        Ok(limit)
    }
}

/// The complete source observed in Analyze.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSource {
    /// The local file to read.
    pub path: WirePath,
    /// The file size and modification time at inspection.
    pub fingerprint: SourceFingerprint,
    /// The verified length and SHA-256 of the complete file.
    pub digest: SourceDigest,
    /// The temporal unit framing from inspection.
    pub framing: Framing,
}

/// Selection in decoder display order under the requested operating point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExportRange {
    /// All output ordinals.
    All,
    /// Two inclusive zero-based endpoints. Equal endpoints select one frame.
    Inclusive {
        /// The first output ordinal.
        first: u64,
        /// The last output ordinal.
        last: u64,
    },
}

/// The exact layer of an output picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportLayer {
    /// The extended layer ID.
    pub extended: u8,
    /// The embedded layer ID.
    pub embedded: u8,
    /// The temporal layer ID.
    pub temporal: u8,
}

/// The expected decoded sample format from the inspected picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportSampleFormat {
    /// Bits per sample, 8 or 10.
    pub bit_depth: u8,
    /// The native chroma layout.
    pub chroma: ChromaLayout,
}

/// What the decoder benchmark does with each measured output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BenchmarkSink {
    /// Release each picture. Separate verification runs hash the samples.
    Null,
    /// Hash the native visible samples during each run.
    Sha256,
}

/// Build that must run the optional decoder stage measurements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileBuild {
    /// Studio engine package version.
    pub engine_version: String,
    /// Full Splot commit reported by the worker.
    pub codec_revision: String,
}

/// Fixed workload for the timed runs and independent hash passes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkSettings {
    /// Action for the selected pictures.
    pub sink: BenchmarkSink,
    /// Requested decoder thread count.
    pub threads: u8,
    /// Timed runs, excluding verification.
    pub repetitions: u8,
    /// Record decoder stages in separate hash passes with this build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileBuild>,
}

/// Elapsed time across runs for the selected outputs, including sink work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkStats {
    /// Median elapsed nanoseconds.
    pub median_ns: u64,
    /// Nearest-rank 95th percentile.
    pub p95_ns: u64,
    /// Median absolute deviation in nanoseconds.
    pub mad_ns: u64,
}

/// Summary retained in Jobs after the worker verifies the published report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkResult {
    /// Distribution for the selected outputs.
    #[serde(flatten)]
    pub stats: BenchmarkStats,
    /// SHA-256 of the JSON bytes. Older jobs have no saved digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_sha256: Option<String>,
}

/// Output format and all destination paths for one export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExportFormat {
    /// A path-free report of repeated decoder measurements.
    Benchmark {
        /// Local JSON file.
        path: WirePath,
        /// Measurement policy.
        settings: BenchmarkSettings,
    },
    /// A smaller case with explicit consent to include media.
    Reproducer {
        /// Original failure and replay policy.
        request: Box<ReductionRequest>,
        /// The exact case that the user approved.
        preview: Box<ReductionPreview>,
        /// Original framing. The stream can be malformed.
        media: WirePath,
        /// Source mapping and validation record.
        mapping: WirePath,
    },
    /// The user confirmed inclusion of all media and metadata in this range.
    Extract {
        /// The preview that the worker must reproduce.
        plan: Box<ExtractionPlan>,
        /// A new stream in the original framing.
        media: WirePath,
        /// The source mapping and verification record.
        mapping: WirePath,
    },
    /// One native plane region at a coded frame boundary.
    Stage {
        /// A single file with the layout and exact sample records.
        path: WirePath,
        /// The selection verified by the stage inspector.
        capture: Box<StageRegion>,
    },
    /// A YUV4MPEG2 stream with a constant frame rate.
    Y4m {
        /// The video file.
        path: WirePath,
    },
    /// Packed decoded planes and a separate layout description.
    Raw {
        /// The decoded sample file.
        samples: WirePath,
        /// The layout and timing description.
        layout: WirePath,
    },
    /// A report of canonical pre-grain decoded sample hashes.
    Hashes {
        /// The hash report file.
        path: WirePath,
    },
}

impl ExportFormat {
    /// Both derivative formats require a durable journal before writing.
    #[must_use]
    pub const fn includes_media_clip(&self) -> bool {
        matches!(self, Self::Extract { .. } | Self::Reproducer { .. })
    }

    /// The files required by this format.
    pub fn destinations(&self) -> impl Iterator<Item = (ExportArtifactKind, &WirePath)> {
        let (first, second) = match self {
            Self::Benchmark { path, .. } => ((ExportArtifactKind::Benchmark, path), None),
            Self::Reproducer { media, mapping, .. } | Self::Extract { media, mapping, .. } => (
                (ExportArtifactKind::Mapping, mapping),
                Some((ExportArtifactKind::Extract, media)),
            ),
            Self::Stage { path, .. } => ((ExportArtifactKind::Stage, path), None),
            Self::Y4m { path } => ((ExportArtifactKind::Video, path), None),
            Self::Raw { samples, layout } => (
                (ExportArtifactKind::Layout, layout),
                Some((ExportArtifactKind::Samples, samples)),
            ),
            Self::Hashes { path } => ((ExportArtifactKind::Hashes, path), None),
        };
        [Some(first), second].into_iter().flatten()
    }
}

/// An immutable request to export media or sample evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportRequest {
    /// The inspected source identity.
    pub source: ExportSource,
    /// The selected output ordinals.
    pub range: ExportRange,
    /// The layer to export, or all layers when absent.
    pub layer: Option<ExportLayer>,
    /// The decoder policy that gives the selected ordinals their meaning.
    #[serde(default)]
    pub selection: LayerDecodeSelection,
    /// The film grain policy.
    pub grain: GrainPolicy,
    /// An explicit rate for unknown timing. Known variable timing still cannot use Y4M.
    pub frame_rate: Option<Rational>,
    /// Decoded layout. A reproducer can fail before the first picture.
    pub expected: Option<ExportSampleFormat>,
    /// The output format and paths.
    pub format: ExportFormat,
}

/// A request field contains an unsupported value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ExportRequestError {
    /// A benchmark needs a bounded workload and every output in the range.
    #[error("Select all layers, 1–64 threads, 3–31 runs and a source of at most 64 MiB.")]
    Benchmark,
    /// The export does not match the preview.
    #[error("Preview the extraction again. Check the source, range and output format.")]
    Extract,
    /// The selection is inconsistent or exceeds the stage replay budget.
    #[error("Select a matching stage region with 65,536 tiles or fewer.")]
    Stage,
    /// Replaying the coded frame for every tile exceeds the input limit.
    #[error("Stage replay exceeds 8 GiB. Select a smaller region or an earlier frame.")]
    Replay,
    /// The request lacks a full source digest.
    #[error("Read the complete source in Analyze before exporting.")]
    Source,
    /// The selection has reversed endpoints.
    #[error("Set the last output at or after the first output.")]
    Range,
    /// A layer ID is outside its range.
    #[error("Select a valid output layer.")]
    Layer,
    /// The expected depth is unsupported.
    #[error("Select an 8-bit or 10-bit output.")]
    BitDepth,
    /// A frame rate component is zero.
    #[error("Specify a positive frame rate.")]
    FrameRate,
    /// The selected hash contract uses pre-grain samples.
    #[error("Turn off film grain to export canonical frame hashes.")]
    HashGrain,
    /// Two outputs name the same path.
    #[error("Select different paths for the two output files.")]
    DuplicateDestination,
}

impl ExtractionPlan {
    fn range(&self) -> Result<ExportRange, ExportRequestError> {
        Ok(ExportRange::Inclusive {
            first: self.first,
            last: self.last_index().ok_or(ExportRequestError::Extract)?,
        })
    }
}

impl ExportRequest {
    /// Freeze the complete preview after the user confirms media inclusion.
    ///
    /// # Errors
    /// Returns an error if the range or source does not match the preview.
    pub fn extract(
        source: ExportSource,
        plan: Box<ExtractionPlan>,
        media: WirePath,
        mapping: WirePath,
    ) -> Result<Self, ExportRequestError> {
        let request = Self {
            source,
            range: plan.range()?,
            layer: None,
            selection: plan.query.selection,
            grain: GrainPolicy::Skip,
            frame_rate: None,
            expected: Some(plan.samples),
            format: ExportFormat::Extract {
                plan,
                media,
                mapping,
            },
        };
        request.validate()?;
        Ok(request)
    }

    /// Captures one coded frame region without selecting any display ordinals.
    #[must_use]
    pub fn stage(source: ExportSource, capture: StageRegion, path: WirePath) -> Self {
        Self {
            source,
            range: ExportRange::All,
            layer: None,
            selection: capture.selection,
            grain: if capture.include_grain {
                GrainPolicy::Apply
            } else {
                GrainPolicy::Skip
            },
            frame_rate: None,
            expected: Some(ExportSampleFormat {
                bit_depth: capture.bit_depth,
                chroma: ChromaLayout::Monochrome,
            }),
            format: ExportFormat::Stage {
                path,
                capture: Box::new(capture),
            },
        }
    }

    /// Checks request fields before file access.
    ///
    /// # Errors
    /// Returns the first invalid request field.
    pub fn validate(&self) -> Result<(), ExportRequestError> {
        let digest = &self.source.digest;
        if digest.bytes == 0
            || digest.bytes != self.source.fingerprint.len
            || digest.sha256.len() != 64
            || !digest
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(ExportRequestError::Source);
        }
        if matches!(self.range, ExportRange::Inclusive { first, last } if first > last) {
            return Err(ExportRequestError::Range);
        }
        if self
            .layer
            .is_some_and(|layer| layer.extended > 30 || layer.embedded > 7 || layer.temporal > 3)
        {
            return Err(ExportRequestError::Layer);
        }
        if let ExportFormat::Reproducer {
            request,
            preview,
            media,
            mapping,
        } = &self.format
        {
            if media == mapping {
                return Err(ExportRequestError::DuplicateDestination);
            }
            if self.source != request.source
                || !request.supported()
                || !preview.matches(request)
                || self.expected.is_some()
                || self.range != ExportRange::All
                || self.layer.is_some()
                || self.frame_rate.is_some()
                || self.selection != LayerDecodeSelection::Default
                || self.grain != GrainPolicy::Skip
            {
                return Err(ExportRequestError::Extract);
            }
            return Ok(());
        }
        let expected = self.expected.ok_or(ExportRequestError::BitDepth)?;
        if crate::samples::raw_storage(expected.bit_depth).is_none() {
            return Err(ExportRequestError::BitDepth);
        }
        if self
            .frame_rate
            .is_some_and(|rate| rate.num == 0 || rate.den == 0)
        {
            return Err(ExportRequestError::FrameRate);
        }
        self.check_format(expected)
    }

    fn check_format(&self, expected: ExportSampleFormat) -> Result<(), ExportRequestError> {
        let digest = &self.source.digest;
        match &self.format {
            ExportFormat::Benchmark { settings, .. }
                if !(1..=64).contains(&settings.threads)
                    || !(3..=31).contains(&settings.repetitions)
                    || self.layer.is_some()
                    || self.frame_rate.is_some()
                    || digest.bytes > 64 << 20 =>
            {
                Err(ExportRequestError::Benchmark)
            }
            ExportFormat::Extract {
                plan,
                media,
                mapping,
            } => {
                if media == mapping {
                    return Err(ExportRequestError::DuplicateDestination);
                }
                if !plan.matches(plan.query, digest)
                    || (self.source.framing == Framing::Ivf) != plan.ivf_tick.is_some()
                    || self.range != plan.range()?
                    || self.selection != plan.query.selection
                    || expected != plan.samples
                    || self.grain != GrainPolicy::Skip
                    || self.layer.is_some()
                    || self.frame_rate.is_some()
                {
                    return Err(ExportRequestError::Extract);
                }
                Ok(())
            }
            ExportFormat::Stage { capture, .. } => {
                capture.export_replay_limit()?;
                if &capture.digest != digest
                    || capture.codec_revision.is_empty()
                    || capture.bit_depth != expected.bit_depth
                    || expected.chroma != ChromaLayout::Monochrome
                    || self.selection != capture.selection
                    || (self.grain == GrainPolicy::Apply) != capture.include_grain
                    || self.range != ExportRange::All
                    || self.layer.is_some()
                    || self.frame_rate.is_some()
                {
                    return Err(ExportRequestError::Stage);
                }
                Ok(())
            }
            ExportFormat::Hashes { .. } if self.grain != GrainPolicy::Skip => {
                Err(ExportRequestError::HashGrain)
            }
            ExportFormat::Raw { samples, layout } if samples == layout => {
                Err(ExportRequestError::DuplicateDestination)
            }
            _ => Ok(()),
        }
    }
}

/// An output file's role in the batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportArtifactKind {
    /// Decode benchmark JSON report.
    Benchmark,
    /// An IVF or Annex B extract or a labelled reproducer.
    Extract,
    /// The extract's original and new unit identities.
    Mapping,
    /// One native stage region with its layout.
    Stage,
    /// YUV4MPEG2 video.
    Video,
    /// Packed decoded samples.
    Samples,
    /// The raw sample layout description.
    Layout,
    /// The decoded frame hash report.
    Hashes,
}

/// A native file identity: for safe recovery of a temporary output, and
/// for a result that a job published.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportTempIdentity {
    /// Unix device number or Windows volume serial number.
    pub device: u64,
    /// Unix inode number or Windows file index.
    pub inode: u64,
    /// The file creation time, when the filesystem provides it.
    pub created: Option<SystemTime>,
}

impl ExportTempIdentity {
    /// Whether the Windows filesystem reported a usable 64-bit file index.
    ///
    /// MS-FSCC § 2.1.9 reserves zero and all ones for unavailable IDs.
    #[must_use]
    pub const fn is_known_windows_index(index: u64) -> bool {
        index != 0 && index != u64::MAX
    }
}

/// An exclusively created temporary file and its intended destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportTemp {
    /// The file's role.
    pub kind: ExportArtifactKind,
    /// The temporary path created by the worker.
    pub partial: WirePath,
    /// The requested output path.
    pub destination: WirePath,
    /// The identity of the original open temporary file. Preserve the file if absent.
    pub identity: Option<ExportTempIdentity>,
    /// The identity of its original parent. Preserve the file if absent.
    pub parent_identity: Option<ExportTempIdentity>,
}

/// The result of securing the published file name on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportDurability {
    /// Publication and the supported sync checks succeeded.
    Confirmed,
    /// The file was published, but a sync check failed.
    Unconfirmed,
}

/// A file that the worker moved to its destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportArtifact {
    /// The file's role.
    pub kind: ExportArtifactKind,
    /// The final path.
    pub path: WirePath,
    /// The verified file size.
    pub bytes: u64,
    /// The result of the publication sync check.
    pub durability: ExportDurability,
}

/// The current export phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportStage {
    /// Check the source and output paths.
    Checking,
    /// Decode frames or reproduce a selected failure.
    Decoding,
    /// Verify the source and staged files.
    Verifying,
    /// Move the verified files into place.
    Publishing,
}

/// Counts of work actually done by the exporter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportProgress {
    /// Output pictures decoded, or verified tiles for a stage export.
    pub decoded: u64,
    /// Selected pictures, retained units, one stage region or completed timed runs.
    pub exported: u64,
    /// Bytes written to the temporary files.
    pub bytes_written: u64,
}

/// The final result of one export request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExportOutcome {
    /// All requested files were published and synced.
    Completed {
        /// Present only for a complete and verified benchmark.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        benchmark: Option<BenchmarkResult>,
        /// Selected output pictures, retained clip units or one stage region.
        frames: u64,
        /// Every published file.
        files: Vec<ExportArtifact>,
    },
    /// At least one file was published, but the export did not complete.
    Partial {
        /// The verified frame count of the staged export.
        frames: u64,
        /// The files that reached their destinations.
        files: Vec<ExportArtifact>,
        /// Why the export did not complete.
        failure: Failure,
    },
    /// The export failed before it published a file.
    Failed {
        /// Why the export failed.
        failure: Failure,
    },
    /// The export stopped before publication.
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::ExportTempIdentity;

    #[test]
    fn windows_indices_reject_both_unavailable_values() {
        assert!(!ExportTempIdentity::is_known_windows_index(0));
        assert!(!ExportTempIdentity::is_known_windows_index(u64::MAX));
        assert!(ExportTempIdentity::is_known_windows_index(1));
        assert!(ExportTempIdentity::is_known_windows_index(u64::MAX - 1));
    }
}
