// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! VMAF perceptual quality models, measurement policies and score values.
//!
//! Approved C04.1 contract (#290): static `libvmaf` v3.2.1 (`BSD-2-Clause-Patent`)
//! with local SHA-256-verified JSON models and explicit SDR sample-domain
//! validation. No network download, silent resampling, depth conversion or
//! tone mapping is ever performed.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{MetricRefusal, MetricRow, PictureFormat};
use crate::compare::SampleDomain;

/// The request and result schema when VMAF is requested.
pub const VMAF_METRICS_SCHEMA: u32 = 3;

/// The smallest visible luma width and height accepted for VMAF v0.6.1 models.
/// Empirical probing of `libvmaf` v3.2.1 showed `SIGBUS` at 16 x 16 and
/// unstable scores below 34 x 34.
pub const VMAF_MINIMUM_LUMA_SIDE: u32 = 34;

/// Bitmask disabling every SIMD instruction set in `libvmaf` v3.2.1 (bits 0..5:
/// SSE2/NEON, SSE3/SSSE3, SSE4.1, AVX2, AVX512, AVX512ICL).
pub const VMAF_SCALAR_CPUMASK: u64 = 63;

/// Maximum worker threads a single VMAF context may use.
pub const VMAF_MAX_THREADS: u32 = 8;

/// Maximum byte length of a local pinned JSON model file.
pub const VMAF_MAX_MODEL_BYTES: usize = 256 * 1024;

/// Maximum pairs one VMAF measurement covers, bounding `libvmaf` internal
/// feature-collector storage and pending engine rows.
pub const VMAF_MAX_PAIRS: u64 = 65_536;

/// Maximum total byte budget for a `libvmaf` preallocated luma picture pool.
pub const VMAF_MAX_POOL_BYTES: usize = 256 * 1024 * 1024;

/// Maximum rows with VMAF scores one protocol message carries.
pub const MAX_VMAF_ROWS_PER_MESSAGE: usize = 192;

/// A pinned upstream `Netflix/vmaf` v3.2.1 SDR model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VmafModel {
    /// Standard 1080p HDTV at 3H (`vmaf_v0.6.1.json`).
    #[serde(rename = "vmaf_v0.6.1")]
    VmafV061,
    /// Codec-evaluation 1080p HDTV at 3H with No Enhancement Gain (`vmaf_v0.6.1neg.json`).
    #[serde(rename = "vmaf_v0.6.1neg")]
    VmafV061Neg,
    /// Standard 2160p 4KTV at 1.5H (`vmaf_4k_v0.6.1.json`).
    #[serde(rename = "vmaf_4k_v0.6.1")]
    Vmaf4kV061,
    /// Codec-evaluation 2160p 4KTV at 1.5H with No Enhancement Gain (`vmaf_4k_v0.6.1neg.json`).
    #[serde(rename = "vmaf_4k_v0.6.1neg")]
    Vmaf4kV061Neg,
}

impl VmafModel {
    /// Every pinned model in deterministic display order.
    pub const ALL: [Self; 4] = [
        Self::VmafV061,
        Self::VmafV061Neg,
        Self::Vmaf4kV061,
        Self::Vmaf4kV061Neg,
    ];

    /// Stable machine identifier.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::VmafV061 => "vmaf_v0.6.1",
            Self::VmafV061Neg => "vmaf_v0.6.1neg",
            Self::Vmaf4kV061 => "vmaf_4k_v0.6.1",
            Self::Vmaf4kV061Neg => "vmaf_4k_v0.6.1neg",
        }
    }

    /// Human display name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::VmafV061 => "VMAF v0.6.1 (1080p @ 3H)",
            Self::VmafV061Neg => "VMAF v0.6.1 NEG (1080p @ 3H)",
            Self::Vmaf4kV061 => "VMAF 4K v0.6.1 (2160p @ 1.5H)",
            Self::Vmaf4kV061Neg => "VMAF 4K v0.6.1 NEG (2160p @ 1.5H)",
        }
    }

    /// Upstream JSON file name under the local models directory.
    #[must_use]
    pub const fn filename(self) -> &'static str {
        match self {
            Self::VmafV061 => "vmaf_v0.6.1.json",
            Self::VmafV061Neg => "vmaf_v0.6.1neg.json",
            Self::Vmaf4kV061 => "vmaf_4k_v0.6.1.json",
            Self::Vmaf4kV061Neg => "vmaf_4k_v0.6.1neg.json",
        }
    }

    /// Pinned SHA-256 hex digest from `Netflix/vmaf` v3.2.1.
    #[must_use]
    pub const fn sha256(self) -> &'static str {
        match self {
            Self::VmafV061 => "5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3",
            Self::VmafV061Neg => "1fcda193aaa2a3136471b7516b3c5dc344546c05fcde2d58609f8c60a2387392",
            Self::Vmaf4kV061 => "73b187001309703c89d57cf58baab01660bd11e4ea6fac62bc064c5f5da6dac8",
            Self::Vmaf4kV061Neg => {
                "f92048bf94401a5b915f551eb248709275c61df5f20d062a3ae010dcf4d4e8fc"
            }
        }
    }

    /// Calibrated display and viewing-distance condition for this model.
    #[must_use]
    pub const fn viewing_condition(self) -> &'static str {
        match self {
            Self::VmafV061 => "1080p HDTV at 3H",
            Self::VmafV061Neg => "1080p HDTV at 3H (No Enhancement Gain)",
            Self::Vmaf4kV061 => "2160p 4KTV at 1.5H",
            Self::Vmaf4kV061Neg => "2160p 4KTV at 1.5H (No Enhancement Gain)",
        }
    }

    /// Enhancement gain behavior of the model.
    #[must_use]
    pub const fn enhancement_gain(self) -> &'static str {
        match self {
            Self::VmafV061 | Self::Vmaf4kV061 => "enabled",
            Self::VmafV061Neg | Self::Vmaf4kV061Neg => {
                "disabled (adm_enhn_gain_limit=1.0, vif_enhn_gain_limit=1.0)"
            }
        }
    }

    /// Whether `format` meets the minimum visible luma geometry for this model.
    #[must_use]
    pub const fn supports(self, format: &PictureFormat) -> bool {
        format.width >= VMAF_MINIMUM_LUMA_SIDE && format.height >= VMAF_MINIMUM_LUMA_SIDE
    }

    /// Full measurement policy metadata for reports and UI inspection.
    #[must_use]
    pub const fn policy(self, format: &PictureFormat, cpumask: u64, threads: u32) -> VmafPolicy {
        VmafPolicy {
            model_id: self.id(),
            model_name: self.name(),
            model_file: self.filename(),
            model_sha256: self.sha256(),
            viewing_condition: self.viewing_condition(),
            enhancement_gain: self.enhancement_gain(),
            score_range: [0.0, 100.0],
            bit_depth: format.bit_depth,
            width: format.width,
            height: format.height,
            evaluated_planes: "y",
            preprocessing: "None. Use the native visible luma plane with no crop, scale, depth conversion, colour conversion or tone mapping.",
            hdr_policy: "SDR models only. Refuse HDR (PQ/HLG), linear, log and SMPTE 428 transfers.",
            grain_policy: "Under Skip, decoder film grain is omitted. Under Apply, film grain must be applied on both outputs or signaled on neither.",
            pooling: "mean, harmonic_mean (N / sum(1/(s+1)) - 1), min, max",
            subsample: 1,
            cpumask,
            threads,
            gpu_enabled: false,
        }
    }
}

const fn default_vmaf_threads() -> u32 {
    1
}

/// Requested VMAF model and deterministic execution parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmafRequest {
    /// Selected pinned model.
    pub model: VmafModel,
    /// CPU SIMD restriction bitmask (`0` = runtime SIMD, `63` = scalar C reference).
    #[serde(default)]
    pub cpumask: u64,
    /// Worker thread count in `1..=VMAF_MAX_THREADS`.
    #[serde(default = "default_vmaf_threads")]
    pub threads: u32,
}

impl VmafRequest {
    /// Default request for `model` using runtime SIMD (`cpumask = 0`) and one thread.
    #[must_use]
    pub const fn new(model: VmafModel) -> Self {
        Self {
            model,
            cpumask: 0,
            threads: 1,
        }
    }

    /// Checks execution bounds.
    ///
    /// # Errors
    /// Returns a fixed reason when `threads` or `cpumask` is outside supported bounds.
    pub const fn validate(&self) -> Result<(), &'static str> {
        if self.threads == 0 || self.threads > VMAF_MAX_THREADS {
            return Err("VMAF thread count must be between 1 and 8.");
        }
        if self.cpumask > VMAF_SCALAR_CPUMASK {
            return Err("VMAF cpumask contains unsupported bits.");
        }
        Ok(())
    }
}

/// Complete serialized policy of a VMAF measurement.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct VmafPolicy {
    /// Stable model identifier.
    pub model_id: &'static str,
    /// Display name.
    pub model_name: &'static str,
    /// Local JSON model file name.
    pub model_file: &'static str,
    /// Pinned SHA-256 hex digest of the JSON model file.
    pub model_sha256: &'static str,
    /// Display and viewing-distance condition.
    pub viewing_condition: &'static str,
    /// Enhancement gain behavior.
    pub enhancement_gain: &'static str,
    /// Model output score bounds.
    pub score_range: [f64; 2],
    /// Measured native bit depth.
    pub bit_depth: u8,
    /// Measured visible luma width.
    pub width: u32,
    /// Measured visible luma height.
    pub height: u32,
    /// Planes read by the model.
    pub evaluated_planes: &'static str,
    /// Preprocessing rule.
    pub preprocessing: &'static str,
    /// HDR refusal rule.
    pub hdr_policy: &'static str,
    /// Film-grain rule.
    pub grain_policy: &'static str,
    /// Temporal pooling formulas.
    pub pooling: &'static str,
    /// Frame subsampling factor (always 1: every aligned pair is scored).
    pub subsample: u32,
    /// CPU SIMD restriction bitmask.
    pub cpumask: u64,
    /// Worker thread count.
    pub threads: u32,
    /// GPU acceleration flag (always false).
    pub gpu_enabled: bool,
}

/// Static `libvmaf` build identity embedded into the engine executable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmafBuildIdentity {
    /// Pinned upstream Git tag (for example `v3.2.1`).
    pub source_tag: String,
    /// SHA-256 hex digest of the upstream source archive.
    pub source_archive_sha256: String,
    /// SHA-256 hex digest of the linked static `libvmaf` archive verified at build time.
    pub library_sha256: String,
    /// Version string returned by `vmaf_version()` (for example `3.2.0`).
    pub library_version: String,
}

/// Exact runtime and verified model identity bound to a completed VMAF run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmafRuntimeIdentity {
    /// Static `libvmaf` build identity.
    pub build: VmafBuildIdentity,
    /// Model executed.
    pub model: VmafModel,
    /// SHA-256 hex digest verified from the local model bytes before loading.
    pub model_sha256: String,
    /// CPU SIMD restriction bitmask used.
    pub cpumask: u64,
    /// Effective worker thread count used (may be capped by pool byte budget).
    pub threads: u32,
}

/// VMAF availability reported by the engine handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmafCapability {
    /// True when static `libvmaf` is linked and at least one pinned model verifies.
    pub available: bool,
    /// Build identity when `libvmaf` is linked into this engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<VmafBuildIdentity>,
    /// Pinned local models present and verified by SHA-256.
    #[serde(default)]
    pub available_models: Vec<VmafModel>,
    /// Actionable reason when VMAF or models are unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// A finite VMAF score in the interval `[0.0, 100.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct VmafScore(f64);

// Construction rejects NaN, so equality is reflexive.
impl Eq for VmafScore {}

impl VmafScore {
    /// The score value in `[0.0, 100.0]`.
    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

/// The value is not a finite VMAF score in `[0.0, 100.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("A VMAF score must be finite and between 0 and 100.")]
pub struct VmafScoreError;

impl TryFrom<f64> for VmafScore {
    type Error = VmafScoreError;

    fn try_from(value: f64) -> Result<Self, Self::Error> {
        if (0.0..=100.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(VmafScoreError)
        }
    }
}

impl From<VmafScore> for f64 {
    fn from(score: VmafScore) -> Self {
        score.value()
    }
}

/// Pooled temporal aggregates of per-frame VMAF scores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmafPooledScores {
    /// Minimum per-frame score.
    pub min: VmafScore,
    /// Maximum per-frame score.
    pub max: VmafScore,
    /// Arithmetic mean of per-frame scores.
    pub mean: VmafScore,
    /// Shifted harmonic mean matching `libvmaf`: `N / sum(1 / (s + 1)) - 1`.
    pub harmonic_mean: VmafScore,
}

impl VmafPooledScores {
    /// Computes all four temporal pools from `rows`.
    ///
    /// Returns `None` when `rows` is empty or any row lacks a valid VMAF score.
    #[must_use]
    #[allow(clippy::cast_precision_loss)] // A measurement covers at most 2^20 pairs.
    pub fn of(rows: &[MetricRow]) -> Option<Self> {
        if rows.is_empty() {
            return None;
        }
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        let mut sum = 0.0_f64;
        let mut inv_sum = 0.0_f64;
        for row in rows {
            let value = row.vmaf?.value();
            min = min.min(value);
            max = max.max(value);
            sum += value;
            inv_sum += 1.0 / (value + 1.0);
        }
        let count = rows.len() as f64;
        let mean = (sum / count).clamp(0.0, 100.0);
        let harmonic_mean = (count / inv_sum - 1.0).clamp(0.0, 100.0);
        Some(Self {
            min: VmafScore::try_from(min).ok()?,
            max: VmafScore::try_from(max).ok()?,
            mean: VmafScore::try_from(mean).ok()?,
            harmonic_mean: VmafScore::try_from(harmonic_mean).ok()?,
        })
    }

    /// Checks mathematical ordering between the four temporal pools.
    ///
    /// Rejects corrupted or fabricated pools such as `min > max` or `mean`
    /// outside `[min, max]` while allowing tiny floating-point rounding slack.
    #[must_use]
    pub fn is_consistent(self) -> bool {
        const EPS: f64 = 1e-9;
        let min = self.min.value();
        let max = self.max.value();
        let mean = self.mean.value();
        let hm = self.harmonic_mean.value();
        min <= max + EPS
            && mean + EPS >= min
            && mean <= max + EPS
            && hm + EPS >= min
            && hm <= mean + EPS
    }
}

/// Whether an H.273 transfer characteristic code is accepted for SDR VMAF models.
///
/// Refuses HDR (16 = PQ, 18 = HLG), linear (8), log (9, 10), SMPTE 428 (17)
/// and any unassigned code. Accepts `None` (unspecified) and standard SDR codes.
#[must_use]
pub const fn is_supported_vmaf_transfer(transfer: Option<u8>) -> bool {
    matches!(transfer, None | Some(1 | 2 | 4 | 5 | 6 | 7 | 13 | 14 | 15))
}

/// Validates that `domain` satisfies the SDR and minimum-geometry contract for `model`.
///
/// # Errors
/// Returns [`MetricRefusal::VmafSize`] when visible luma is below 34 x 34 or
/// [`MetricRefusal::VmafUnsupportedTransfer`] when the declared transfer is HDR or non-SDR.
pub const fn check_vmaf_domain(
    model: VmafModel,
    domain: &SampleDomain,
) -> Result<(), MetricRefusal> {
    if crate::samples::raw_storage(domain.bit_depth).is_none() {
        return Err(MetricRefusal::Unsupported);
    }
    let format = PictureFormat::of(domain);
    if !model.supports(&format) {
        return Err(MetricRefusal::VmafSize {
            minimum: VMAF_MINIMUM_LUMA_SIDE,
        });
    }
    if let Some(transfer) = domain.transfer
        && !is_supported_vmaf_transfer(Some(transfer))
    {
        return Err(MetricRefusal::VmafUnsupportedTransfer { transfer });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::ChromaLayout;

    fn sdr_domain(width: u32, height: u32, transfer: Option<u8>) -> SampleDomain {
        SampleDomain {
            width,
            height,
            bit_depth: 10,
            chroma: ChromaLayout::Yuv420,
            primaries: Some(1),
            transfer,
            matrix: Some(1),
            full_range: Some(false),
            chroma_position: Some((1, 1)),
            film_grain: false,
        }
    }

    #[test]
    fn domain_check_enforces_minimum_size_and_refuses_hdr() {
        assert_eq!(
            check_vmaf_domain(VmafModel::VmafV061, &sdr_domain(34, 34, Some(1))),
            Ok(())
        );
        assert_eq!(
            check_vmaf_domain(VmafModel::VmafV061, &sdr_domain(64, 48, None)),
            Ok(())
        );
        assert_eq!(
            check_vmaf_domain(VmafModel::VmafV061, &sdr_domain(33, 48, Some(1))),
            Err(MetricRefusal::VmafSize { minimum: 34 })
        );
        assert_eq!(
            check_vmaf_domain(VmafModel::VmafV061, &sdr_domain(64, 16, Some(1))),
            Err(MetricRefusal::VmafSize { minimum: 34 })
        );
        for transfer in [8, 9, 10, 16, 17, 18] {
            assert_eq!(
                check_vmaf_domain(VmafModel::VmafV061, &sdr_domain(64, 48, Some(transfer))),
                Err(MetricRefusal::VmafUnsupportedTransfer { transfer })
            );
        }
    }

    #[test]
    fn pooled_scores_match_libvmaf_harmonic_mean_formula() -> Result<(), VmafScoreError> {
        // Pinned one-bad-frame-8bit-vmaf_v0.6.1 per-frame scores from c04-vmaf-reference.
        let values = [97.428_443, 100.0, 6.498_809, 100.0];
        let rows: Vec<MetricRow> = values
            .into_iter()
            .enumerate()
            .map(|(idx, score)| {
                Ok(MetricRow {
                    a: idx as u64,
                    b: idx as u64,
                    sse: [0; 3],
                    structural: None,
                    vmaf: Some(VmafScore::try_from(score)?),
                })
            })
            .collect::<Result<_, VmafScoreError>>()?;
        let pooled = VmafPooledScores::of(&rows).ok_or(VmafScoreError)?;
        assert!((pooled.min.value() - 6.498_809).abs() < 1e-6);
        assert!((pooled.max.value() - 100.0).abs() < 1e-6);
        assert!((pooled.mean.value() - 75.981_813).abs() < 1e-6);
        assert!((pooled.harmonic_mean.value() - 23.492_372).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn score_rejects_out_of_range_and_nonfinite() {
        assert!(VmafScore::try_from(-0.01).is_err());
        assert!(VmafScore::try_from(100.01).is_err());
        assert!(VmafScore::try_from(f64::NAN).is_err());
        assert!(VmafScore::try_from(f64::INFINITY).is_err());
        assert!(VmafScore::try_from(0.0).is_ok());
        assert!(VmafScore::try_from(100.0).is_ok());
    }

    #[test]
    fn request_validation_bounds_threads_and_cpumask() {
        let mut req = VmafRequest::new(VmafModel::VmafV061Neg);
        assert!(req.validate().is_ok());
        req.cpumask = VMAF_SCALAR_CPUMASK;
        req.threads = VMAF_MAX_THREADS;
        assert!(req.validate().is_ok());
        req.threads = 0;
        assert!(req.validate().is_err());
        req.threads = VMAF_MAX_THREADS + 1;
        assert!(req.validate().is_err());
        req.threads = 1;
        req.cpumask = VMAF_SCALAR_CPUMASK + 1;
        assert!(req.validate().is_err());
    }
}
