// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Safe VMAF model verification, capability reporting and measurement driver.
//!
//! Model files are always local, pinned by exact filename and SHA-256 digest,
//! opened nonblocking without following symlinks, validated on the opened file
//! descriptor under a strict byte ceiling, and never downloaded from the network.

#[cfg(vmaf_linked)]
mod ffi;

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use studio_domain::analysis::AnalysisFailure;
use studio_domain::compare::metrics::{
    VMAF_MAX_MODEL_BYTES, VmafBuildIdentity, VmafCapability, VmafModel, VmafPooledScores,
    VmafRequest, VmafRuntimeIdentity, VmafScore,
};

use crate::inspect::document::Refusal;
use crate::picture::Plane;

/// Explicit directory override for local pinned VMAF JSON model files.
pub const MODELS_DIR_ENV: &str = "SPLOT_STUDIO_VMAF_MODELS_DIR";

/// Development opt-in set by `.cargo/config.toml` so `cargo test` and `cargo run`
/// can find pinned models under `native/vmaf/out/<target>/models`.
pub const DEV_VMAF_ENV: &str = "SPLOT_STUDIO_DEV_VMAF";

/// Returns the static `libvmaf` build identity when linked into this engine.
#[must_use]
#[allow(clippy::unnecessary_wraps)] // Returns `None` when `vmaf_linked` is off.
pub fn build_identity() -> Option<VmafBuildIdentity> {
    #[cfg(vmaf_linked)]
    {
        Some(VmafBuildIdentity {
            source_tag: env!("SPLOT_VMAF_SOURCE_TAG").to_owned(),
            source_archive_sha256: env!("SPLOT_VMAF_ARCHIVE_SHA256").to_owned(),
            library_sha256: env!("SPLOT_VMAF_LIBRARY_SHA256").to_owned(),
            library_version: ffi::library_version(),
        })
    }
    #[cfg(not(vmaf_linked))]
    {
        None
    }
}

/// Reports VMAF runtime and verified local model availability for the handshake.
#[must_use]
pub fn capability() -> VmafCapability {
    let Some(runtime) = build_identity() else {
        return VmafCapability {
            available: false,
            runtime: None,
            available_models: Vec::new(),
            unavailable_reason: Some(
                "VMAF runtime is not linked into this engine build. MSE, PSNR, SSIM and MS-SSIM remain available."
                    .to_owned(),
            ),
        };
    };

    let mut available_models = Vec::new();
    let mut first_error = None;
    for model in VmafModel::ALL {
        match load_verified_model_bytes(model) {
            Ok(_) => available_models.push(model),
            Err(error) => {
                if first_error.is_none() {
                    first_error = Some(error.message);
                }
            }
        }
    }
    let available = !available_models.is_empty();
    let unavailable_reason = if available { None } else { first_error };
    VmafCapability {
        available,
        runtime: Some(runtime),
        available_models,
        unavailable_reason,
    }
}

/// Searches for the directory holding pinned local VMAF model JSON files.
///
/// Order:
/// 1. `SPLOT_STUDIO_VMAF_MODELS_DIR` if explicitly set.
/// 2. `<exe_dir>/vmaf/models` (Linux/Windows package layout).
/// 3. `<exe_dir>/../Resources/vmaf/models` (macOS `.app` bundle layout).
/// 4. Only when `SPLOT_STUDIO_DEV_VMAF=1`: `<repo>/native/vmaf/out/<target>/models`.
fn resolve_models_dir() -> Result<PathBuf, Refusal> {
    if let Some(override_dir) = std::env::var_os(MODELS_DIR_ENV) {
        let dir = PathBuf::from(override_dir);
        if dir.is_dir() {
            return Ok(dir);
        }
        return Err(Refusal::new(
            AnalysisFailure::Missing,
            format!(
                "VMAF model directory ({MODELS_DIR_ENV}) does not exist. MSE, PSNR, SSIM and MS-SSIM remain available."
            ),
        ));
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for candidate in [
            dir.join("vmaf").join("models"),
            dir.join("..").join("Resources").join("vmaf").join("models"),
        ] {
            if candidate.is_dir() {
                return Ok(candidate);
            }
        }
    }

    if std::env::var_os(DEV_VMAF_ENV).is_some_and(|value| value == "1")
        && let Some(target) = option_env!("SPLOT_VMAF_TARGET")
    {
        let dev_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../native/vmaf/out")
            .join(target)
            .join("models");
        if dev_dir.is_dir() {
            return Ok(dev_dir);
        }
    }

    Err(Refusal::new(
        AnalysisFailure::Missing,
        "Pinned VMAF model files were not found. MSE, PSNR, SSIM and MS-SSIM remain available.",
    ))
}

fn open_regular_model(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let flags = rustix::fs::OFlags::NONBLOCK | rustix::fs::OFlags::NOFOLLOW;
        options.custom_flags(i32::from_ne_bytes(flags.bits().to_ne_bytes()));
    }
    options.open(path)
}

/// Opens the pinned local file for `model` without following symlinks or
/// blocking on FIFOs, validates the opened descriptor, and verifies SHA-256.
pub(super) fn load_verified_model_bytes(model: VmafModel) -> Result<Vec<u8>, Refusal> {
    let dir = resolve_models_dir()?;
    let path = dir.join(model.filename());
    let file = open_regular_model(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Refusal::new(
                AnalysisFailure::Missing,
                format!(
                    "Pinned VMAF model {} ({}) is missing. MSE, PSNR, SSIM and MS-SSIM remain available.",
                    model.id(),
                    model.filename()
                ),
            )
        } else {
            Refusal::new(
                AnalysisFailure::Unsupported,
                format!("Cannot open VMAF model {}: {error}", model.filename()),
            )
        }
    })?;

    let meta = file.metadata().map_err(|error| {
        Refusal::new(
            AnalysisFailure::Io,
            format!("Cannot inspect VMAF model {}: {error}", model.filename()),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            format!(
                "VMAF model {} must be a regular local file.",
                model.filename()
            ),
        ));
    }
    if meta.len() > VMAF_MAX_MODEL_BYTES as u64 {
        return Err(Refusal::new(
            AnalysisFailure::LimitReached,
            format!(
                "VMAF model {} exceeds the {VMAF_MAX_MODEL_BYTES}-byte limit.",
                model.filename()
            ),
        ));
    }

    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(VMAF_MAX_MODEL_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            Refusal::new(
                AnalysisFailure::Io,
                format!("Cannot read VMAF model {}: {error}", model.filename()),
            )
        })?;
    if bytes.len() > VMAF_MAX_MODEL_BYTES {
        return Err(Refusal::new(
            AnalysisFailure::LimitReached,
            format!(
                "VMAF model {} exceeds the {VMAF_MAX_MODEL_BYTES}-byte limit.",
                model.filename()
            ),
        ));
    }

    let actual_sha = sha256_hex(&bytes);
    if actual_sha != model.sha256() {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            format!(
                "VMAF model {} failed SHA-256 verification (corrupt or wrong model file).",
                model.filename()
            ),
        ));
    }
    Ok(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Active VMAF measurement runner used by `inspect::metrics`.
pub(super) struct Runner {
    #[cfg(vmaf_linked)]
    session: ffi::Session,
    runtime: VmafRuntimeIdentity,
}

impl Runner {
    /// Verifies the pinned model and initializes a bounded `libvmaf` session.
    pub(super) fn start(
        request: VmafRequest,
        width: u32,
        height: u32,
        bit_depth: u8,
    ) -> Result<Self, Refusal> {
        request
            .validate()
            .map_err(|message| Refusal::new(AnalysisFailure::InvalidRequest, message))?;
        #[cfg(not(vmaf_linked))]
        {
            let _ = (width, height, bit_depth);
            Err(Refusal::new(
                AnalysisFailure::Unsupported,
                "VMAF runtime is not linked into this engine build. MSE, PSNR, SSIM and MS-SSIM remain available.",
            ))
        }
        #[cfg(vmaf_linked)]
        {
            let build = build_identity().ok_or_else(|| {
                Refusal::new(
                    AnalysisFailure::Unsupported,
                    "VMAF runtime build identity is unavailable.",
                )
            })?;
            let model_bytes = load_verified_model_bytes(request.model)?;
            let session = ffi::Session::new(
                request.model,
                &model_bytes,
                width,
                height,
                bit_depth,
                request.cpumask,
                request.threads,
            )
            .map_err(map_ffi_error)?;
            let runtime = VmafRuntimeIdentity {
                build,
                model: request.model,
                model_sha256: request.model.sha256().to_owned(),
                cpumask: request.cpumask,
                threads: session.effective_threads(),
            };
            Ok(Self { session, runtime })
        }
    }

    pub(super) fn push_pair(
        &mut self,
        ref_luma: &Plane<'_>,
        dist_luma: &Plane<'_>,
    ) -> Result<(), Refusal> {
        #[cfg(vmaf_linked)]
        {
            self.session
                .push_pair(ref_luma, dist_luma)
                .map_err(map_ffi_error)
        }
        #[cfg(not(vmaf_linked))]
        {
            let _ = (self, ref_luma, dist_luma);
            Err(Refusal::new(
                AnalysisFailure::Unsupported,
                "VMAF runtime is not linked into this engine build.",
            ))
        }
    }

    pub(super) fn finish(
        self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Vec<VmafScore>, VmafPooledScores, VmafRuntimeIdentity), Refusal> {
        #[cfg(vmaf_linked)]
        {
            let (scores, pooled) = self.session.finish(cancelled).map_err(map_ffi_error)?;
            Ok((scores, pooled, self.runtime))
        }
        #[cfg(not(vmaf_linked))]
        {
            let _ = (self.runtime, cancelled);
            Err(Refusal::new(
                AnalysisFailure::Unsupported,
                "VMAF runtime is not linked into this engine build.",
            ))
        }
    }
}

#[cfg(vmaf_linked)]
fn map_ffi_error(error: ffi::FfiError) -> Refusal {
    match error {
        ffi::FfiError::Cancelled => {
            Refusal::new(AnalysisFailure::Cancelled, "The measurement was stopped.")
        }
        ffi::FfiError::Limit(message) => Refusal::new(AnalysisFailure::LimitReached, message),
        ffi::FfiError::Runtime(message) => Refusal::new(AnalysisFailure::Unsupported, message),
    }
}

#[cfg(all(test, vmaf_linked))]
mod tests {
    use super::*;
    use studio_domain::compare::metrics::VMAF_SCALAR_CPUMASK;

    #[test]
    fn pool_budget_scales_threads_down_and_refuses_exhaustion()
    -> Result<(), Box<dyn std::error::Error>> {
        // 1920x1080 10-bit aligned luma is ~4.15 MiB per picture.
        let (threads, pics) =
            ffi::bounded_pool(1920, 1080, 10, 8, 64 * 1024 * 1024).map_err(|e| format!("{e:?}"))?;
        assert!((1..8).contains(&threads));
        assert_eq!(pics, (threads + 1) * 2 + 1);

        // Tight budget smaller than 5 pictures must refuse with Limit.
        let err = ffi::bounded_pool(1920, 1080, 10, 1, 1024 * 1024);
        assert!(matches!(err, Err(ffi::FfiError::Limit(_))));
        Ok(())
    }

    #[test]
    fn session_cancels_cleanly_without_flush_and_refuses_small_pool()
    -> Result<(), Box<dyn std::error::Error>> {
        let bytes = load_verified_model_bytes(VmafModel::VmafV061)
            .map_err(|r| format!("missing dev model: {}", r.message))?;
        let small_pool = ffi::Session::with_pool_budget(
            VmafModel::VmafV061,
            &bytes,
            64,
            48,
            8,
            VMAF_SCALAR_CPUMASK,
            2,
            1024,
        );
        assert!(matches!(small_pool, Err(ffi::FfiError::Limit(_))));

        // Create a multi-threaded session, push 2 frames, and drop without flushing.
        let mut session = ffi::Session::new(VmafModel::VmafV061, &bytes, 64, 48, 8, 0, 4)
            .map_err(|e| format!("{e:?}"))?;
        let data = vec![64_u8; 64 * 48];
        let plane = Plane::new(crate::picture::Samples::Narrow(&data), 0, 64, 64, 48)
            .ok_or("valid plane")?;
        session
            .push_pair(&plane, &plane)
            .map_err(|e| format!("{e:?}"))?;
        session
            .push_pair(&plane, &plane)
            .map_err(|e| format!("{e:?}"))?;
        drop(session);
        Ok(())
    }
}
