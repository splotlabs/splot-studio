// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Narrow, reviewed C FFI boundary to static `libvmaf` v3.2.1 (#290, #291).
//!
//! Only this module opts out of `#[deny(unsafe_code)]`. All raw pointers stay
//! private inside RAII wrappers (`Model`, `Session`), and every luma plane copy
//! is bounds-checked against the allocated `VmafPicture` geometry and stride.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::io::Write as _;
use std::ptr;

use studio_domain::compare::metrics::{
    VMAF_MAX_POOL_BYTES, VMAF_MINIMUM_LUMA_SIDE, VmafModel, VmafPooledScores, VmafScore,
};
use tempfile::NamedTempFile;

use crate::picture::{Plane, Samples};

const VMAF_LOG_LEVEL_NONE: c_int = 0;
const VMAF_PIX_FMT_YUV400P: c_int = 4;
const VMAF_MODEL_FLAGS_DEFAULT: u64 = 0;

const VMAF_POOL_METHOD_MIN: c_int = 1;
const VMAF_POOL_METHOD_MAX: c_int = 2;
const VMAF_POOL_METHOD_MEAN: c_int = 3;
const VMAF_POOL_METHOD_HARMONIC_MEAN: c_int = 4;

/// Matches `libvmaf` `DATA_ALIGN` in `picture.c` for pool byte estimation.
const VMAF_ROW_ALIGN: usize = 32;

#[repr(C)]
struct VmafContext {
    _private: [u8; 0],
}

#[repr(C)]
struct VmafModelHandle {
    _private: [u8; 0],
}

#[repr(C)]
struct VmafConfiguration {
    log_level: c_int,
    n_threads: c_uint,
    n_subsample: c_uint,
    cpumask: u64,
    gpumask: u64,
}

#[repr(C)]
struct VmafModelConfig {
    name: *const c_char,
    flags: u64,
}

#[repr(C)]
struct VmafPicParams {
    w: c_uint,
    h: c_uint,
    bpc: c_uint,
    pix_fmt: c_int,
}

#[repr(C)]
struct VmafPictureConfiguration {
    pic_params: VmafPicParams,
    pic_cnt: c_uint,
}

#[repr(C)]
struct VmafPicture {
    pix_fmt: c_int,
    bpc: c_uint,
    w: [c_uint; 3],
    h: [c_uint; 3],
    stride: [isize; 3],
    data: [*mut c_void; 3],
    ref_ptr: *mut c_void,
    priv_ptr: *mut c_void,
}

impl Default for VmafPicture {
    fn default() -> Self {
        Self {
            pix_fmt: 0,
            bpc: 0,
            w: [0; 3],
            h: [0; 3],
            stride: [0; 3],
            data: [ptr::null_mut(); 3],
            ref_ptr: ptr::null_mut(),
            priv_ptr: ptr::null_mut(),
        }
    }
}

unsafe extern "C" {
    fn vmaf_version() -> *const c_char;
    fn vmaf_init(vmaf: *mut *mut VmafContext, cfg: VmafConfiguration) -> c_int;
    fn vmaf_model_load_from_path(
        model: *mut *mut VmafModelHandle,
        cfg: *mut VmafModelConfig,
        path: *const c_char,
    ) -> c_int;
    fn vmaf_model_destroy(model: *mut VmafModelHandle);
    fn vmaf_use_features_from_model(vmaf: *mut VmafContext, model: *mut VmafModelHandle) -> c_int;
    fn vmaf_preallocate_pictures(vmaf: *mut VmafContext, cfg: VmafPictureConfiguration) -> c_int;
    fn vmaf_fetch_preallocated_picture(vmaf: *mut VmafContext, pic: *mut VmafPicture) -> c_int;
    fn vmaf_picture_unref(pic: *mut VmafPicture) -> c_int;
    fn vmaf_read_pictures(
        vmaf: *mut VmafContext,
        ref_pic: *mut VmafPicture,
        dist_pic: *mut VmafPicture,
        index: c_uint,
    ) -> c_int;
    fn vmaf_score_at_index(
        vmaf: *mut VmafContext,
        model: *mut VmafModelHandle,
        score: *mut f64,
        index: c_uint,
    ) -> c_int;
    fn vmaf_score_pooled(
        vmaf: *mut VmafContext,
        model: *mut VmafModelHandle,
        pool_method: c_int,
        score: *mut f64,
        index_low: c_uint,
        index_high: c_uint,
    ) -> c_int;
    fn vmaf_close(vmaf: *mut VmafContext) -> c_int;
}

/// Errors returned by the `libvmaf` FFI boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FfiError {
    /// The caller stopped the measurement.
    Cancelled,
    /// A frame geometry or picture-pool byte budget exceeds supported limits.
    Limit(String),
    /// A model file or runtime call failed.
    Runtime(String),
}

/// Returns the version string compiled into `libvmaf` (for example `"3.2.0"`).
pub(super) fn library_version() -> String {
    // SAFETY: `vmaf_version()` returns a static null-terminated C string.
    let ptr = unsafe { vmaf_version() };
    if ptr.is_null() {
        return "unknown".to_owned();
    }
    // SAFETY: `ptr` is non-null and points to a static null-terminated string.
    unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned()
}

/// Computes the byte footprint of one `YUV400P` luma `VmafPicture` and the
/// bounded thread count whose pool fits `budget_bytes`.
pub(super) fn bounded_pool(
    width: u32,
    height: u32,
    bit_depth: u8,
    requested_threads: u32,
    budget_bytes: usize,
) -> Result<(u32, u32), FfiError> {
    let bytes_per_sample = if bit_depth > 8 { 2_usize } else { 1_usize };
    let aligned_width = (width as usize)
        .checked_add(VMAF_ROW_ALIGN - 1)
        .map(|v| v & !(VMAF_ROW_ALIGN - 1))
        .ok_or_else(|| FfiError::Limit("VMAF picture stride overflowed.".to_owned()))?;
    let row_bytes = aligned_width
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| FfiError::Limit("VMAF picture row size overflowed.".to_owned()))?;
    let pic_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| FfiError::Limit("VMAF picture size overflowed.".to_owned()))?;
    if pic_bytes == 0 {
        return Err(FfiError::Limit("VMAF picture has zero bytes.".to_owned()));
    }

    let max_pics = budget_bytes / pic_bytes;
    let pool_count = |threads: u32| (threads + 1) * 2 + 1;
    let mut threads = requested_threads.max(1);
    while threads > 1 && (pool_count(threads) as usize) > max_pics {
        threads -= 1;
    }
    let pics = pool_count(threads);
    if (pics as usize) > max_pics {
        return Err(FfiError::Limit(format!(
            "VMAF picture pool requires {} bytes, exceeding the {} byte budget.",
            pic_bytes.saturating_mul(pics as usize),
            budget_bytes
        )));
    }
    Ok((threads, pics))
}

struct OwnedModel {
    ptr: *mut VmafModelHandle,
}

impl OwnedModel {
    /// Loads a model strictly from already SHA-256-verified bytes via an
    /// exclusive temporary file removed as soon as `libvmaf` finishes parsing.
    fn from_verified_bytes(model: VmafModel, bytes: &[u8]) -> Result<Self, FfiError> {
        let mut temp = NamedTempFile::new().map_err(|error| {
            FfiError::Runtime(format!("Cannot stage verified VMAF model: {error}"))
        })?;
        temp.write_all(bytes).map_err(|error| {
            FfiError::Runtime(format!("Cannot write verified VMAF model: {error}"))
        })?;
        temp.flush().map_err(|error| {
            FfiError::Runtime(format!("Cannot flush verified VMAF model: {error}"))
        })?;

        let path_str = temp.path().to_str().ok_or_else(|| {
            FfiError::Runtime("Temporary VMAF model path is not valid UTF-8.".to_owned())
        })?;
        let c_path = CString::new(path_str)
            .map_err(|_| FfiError::Runtime("Temporary VMAF model path contains NUL.".to_owned()))?;
        let c_name = CString::new(model.id())
            .map_err(|_| FfiError::Runtime("Model name contains NUL.".to_owned()))?;

        let mut cfg = VmafModelConfig {
            name: c_name.as_ptr(),
            flags: VMAF_MODEL_FLAGS_DEFAULT,
        };
        let mut handle: *mut VmafModelHandle = ptr::null_mut();
        // SAFETY: `handle`, `cfg` (with live `c_name`), and `c_path` are valid
        // for the duration of `vmaf_model_load_from_path`.
        let err =
            unsafe { vmaf_model_load_from_path(&raw mut handle, &raw mut cfg, c_path.as_ptr()) };
        drop(temp);
        if err != 0 || handle.is_null() {
            return Err(FfiError::Runtime(format!(
                "libvmaf rejected model {} (code {err}).",
                model.id()
            )));
        }
        Ok(Self { ptr: handle })
    }
}

impl Drop for OwnedModel {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was returned by `vmaf_model_load_from_path` and
            // is destroyed once here after any `VmafContext` referencing it is closed.
            unsafe { vmaf_model_destroy(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

struct OwnedContext {
    ptr: *mut VmafContext,
}

impl Drop for OwnedContext {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` was initialized by `vmaf_init` and is closed once.
            // Calling `vmaf_close` without flushing safely drains and destroys
            // worker threads on cancellation.
            let _ = unsafe { vmaf_close(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

/// Active `libvmaf` measurement session with bounded luma picture pool.
///
/// Field drop order is significant: `ctx` drops BEFORE `model` so `vmaf_close`
/// completes before `vmaf_model_destroy`.
pub(super) struct Session {
    ctx: OwnedContext,
    model: OwnedModel,
    width: u32,
    height: u32,
    bit_depth: u8,
    effective_threads: u32,
    pushed: u32,
    flushed: bool,
}

impl Session {
    pub(super) fn new(
        model_id: VmafModel,
        verified_model_bytes: &[u8],
        width: u32,
        height: u32,
        bit_depth: u8,
        cpumask: u64,
        requested_threads: u32,
    ) -> Result<Self, FfiError> {
        Self::with_pool_budget(
            model_id,
            verified_model_bytes,
            width,
            height,
            bit_depth,
            cpumask,
            requested_threads,
            VMAF_MAX_POOL_BYTES,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn with_pool_budget(
        model_id: VmafModel,
        verified_model_bytes: &[u8],
        width: u32,
        height: u32,
        bit_depth: u8,
        cpumask: u64,
        requested_threads: u32,
        pool_budget_bytes: usize,
    ) -> Result<Self, FfiError> {
        if width < VMAF_MINIMUM_LUMA_SIDE || height < VMAF_MINIMUM_LUMA_SIDE {
            return Err(FfiError::Limit(format!(
                "VMAF requires visible luma at least {VMAF_MINIMUM_LUMA_SIDE} x {VMAF_MINIMUM_LUMA_SIDE}."
            )));
        }
        if !matches!(bit_depth, 8 | 10) {
            return Err(FfiError::Runtime(format!(
                "VMAF supports 8-bit and 10-bit native planes, got {bit_depth}."
            )));
        }
        let (effective_threads, pic_cnt) = bounded_pool(
            width,
            height,
            bit_depth,
            requested_threads,
            pool_budget_bytes,
        )?;

        let model = OwnedModel::from_verified_bytes(model_id, verified_model_bytes)?;
        let cfg = VmafConfiguration {
            log_level: VMAF_LOG_LEVEL_NONE,
            n_threads: effective_threads,
            n_subsample: 0,
            cpumask,
            gpumask: 1, // Disable CUDA/GPU unconditionally.
        };
        let mut raw_ctx: *mut VmafContext = ptr::null_mut();
        // SAFETY: `raw_ctx` is a valid out-pointer for `vmaf_init`.
        let err = unsafe { vmaf_init(&raw mut raw_ctx, cfg) };
        if err != 0 || raw_ctx.is_null() {
            return Err(FfiError::Runtime(format!(
                "libvmaf vmaf_init failed (code {err})."
            )));
        }
        let ctx = OwnedContext { ptr: raw_ctx };

        // SAFETY: `ctx.ptr` and `model.ptr` are valid live handles.
        let err = unsafe { vmaf_use_features_from_model(ctx.ptr, model.ptr) };
        if err != 0 {
            return Err(FfiError::Runtime(format!(
                "libvmaf feature registration failed (code {err})."
            )));
        }

        let pic_cfg = VmafPictureConfiguration {
            pic_params: VmafPicParams {
                w: width,
                h: height,
                bpc: u32::from(bit_depth),
                pix_fmt: VMAF_PIX_FMT_YUV400P,
            },
            pic_cnt,
        };
        // SAFETY: `ctx.ptr` is initialized and `pic_cfg` has validated geometry.
        let err = unsafe { vmaf_preallocate_pictures(ctx.ptr, pic_cfg) };
        if err != 0 {
            return Err(FfiError::Limit(format!(
                "libvmaf picture pool allocation failed (code {err})."
            )));
        }

        Ok(Self {
            ctx,
            model,
            width,
            height,
            bit_depth,
            effective_threads,
            pushed: 0,
            flushed: false,
        })
    }

    pub(super) const fn effective_threads(&self) -> u32 {
        self.effective_threads
    }

    /// Copies one aligned pair of visible luma planes into preallocated
    /// `VmafPicture`s and submits them to `libvmaf`.
    pub(super) fn push_pair(
        &mut self,
        ref_luma: &Plane<'_>,
        dist_luma: &Plane<'_>,
    ) -> Result<(), FfiError> {
        if self.flushed {
            return Err(FfiError::Runtime(
                "Cannot push VMAF frames after flushing.".to_owned(),
            ));
        }
        let expected = (self.width as usize, self.height as usize);
        if ref_luma.size() != expected || dist_luma.size() != expected {
            return Err(FfiError::Runtime(
                "Luma plane geometry does not match the VMAF session.".to_owned(),
            ));
        }

        let mut ref_pic = self.fetch_picture()?;
        let mut dist_pic = match self.fetch_picture() {
            Ok(pic) => pic,
            Err(error) => {
                unref_picture(&mut ref_pic);
                return Err(error);
            }
        };

        if let Err(error) = copy_luma_into_picture(ref_luma, self.bit_depth, &mut ref_pic)
            .and_then(|()| copy_luma_into_picture(dist_luma, self.bit_depth, &mut dist_pic))
        {
            unref_picture(&mut ref_pic);
            unref_picture(&mut dist_pic);
            return Err(error);
        }

        let index = self.pushed;
        // SAFETY: `self.ctx.ptr` is live, and both `ref_pic` and `dist_pic`
        // were fetched from this context's pool and populated within bounds.
        // On success `libvmaf` takes ownership and unrefs both pictures.
        let err =
            unsafe { vmaf_read_pictures(self.ctx.ptr, &raw mut ref_pic, &raw mut dist_pic, index) };
        if err != 0 {
            // `libvmaf` may leave pictures unreferenced on early validation error.
            if !ref_pic.ref_ptr.is_null() {
                unref_picture(&mut ref_pic);
            }
            if !dist_pic.ref_ptr.is_null() {
                unref_picture(&mut dist_pic);
            }
            return Err(FfiError::Runtime(format!(
                "libvmaf vmaf_read_pictures failed at pair {index} (code {err})."
            )));
        }
        self.pushed = self
            .pushed
            .checked_add(1)
            .ok_or_else(|| FfiError::Limit("VMAF frame count overflowed.".to_owned()))?;
        Ok(())
    }

    /// Flushes `libvmaf`, reads every per-frame score and cross-checks all four
    /// pooled aggregates, stopping promptly if `cancelled()` becomes true.
    pub(super) fn finish(
        mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Vec<VmafScore>, VmafPooledScores), FfiError> {
        if self.pushed == 0 {
            return Err(FfiError::Runtime(
                "No pairs were submitted to VMAF.".to_owned(),
            ));
        }
        if cancelled() {
            return Err(FfiError::Cancelled);
        }
        self.flushed = true;
        // SAFETY: Passing NULL for both `ref` and `dist` flushes feature extractors.
        let err = unsafe { vmaf_read_pictures(self.ctx.ptr, ptr::null_mut(), ptr::null_mut(), 0) };
        if err != 0 {
            return Err(FfiError::Runtime(format!(
                "libvmaf flush failed (code {err})."
            )));
        }
        if cancelled() {
            return Err(FfiError::Cancelled);
        }

        let count = self.pushed;
        let mut scores = Vec::with_capacity(count as usize);
        for idx in 0..count {
            if cancelled() {
                return Err(FfiError::Cancelled);
            }
            let mut raw = 0.0_f64;
            // SAFETY: `self.ctx.ptr` is flushed and `self.model.ptr` is live.
            let err =
                unsafe { vmaf_score_at_index(self.ctx.ptr, self.model.ptr, &raw mut raw, idx) };
            if err != 0 {
                return Err(FfiError::Runtime(format!(
                    "libvmaf score lookup failed at pair {idx} (code {err})."
                )));
            }
            let score = VmafScore::try_from(raw).map_err(|_| {
                FfiError::Runtime(format!(
                    "libvmaf produced out-of-range score {raw} at pair {idx}."
                ))
            })?;
            scores.push(score);
        }

        let last = count - 1;
        let pool = |method| {
            if cancelled() {
                return Err(FfiError::Cancelled);
            }
            self.pooled_score(method, last)
        };
        let pooled = VmafPooledScores {
            min: pool(VMAF_POOL_METHOD_MIN)?,
            max: pool(VMAF_POOL_METHOD_MAX)?,
            mean: pool(VMAF_POOL_METHOD_MEAN)?,
            harmonic_mean: pool(VMAF_POOL_METHOD_HARMONIC_MEAN)?,
        };
        drop(self);
        if cancelled() {
            return Err(FfiError::Cancelled);
        }
        Ok((scores, pooled))
    }

    fn fetch_picture(&mut self) -> Result<VmafPicture, FfiError> {
        let mut pic = VmafPicture::default();
        // SAFETY: `self.ctx.ptr` has a preallocated picture pool.
        let err = unsafe { vmaf_fetch_preallocated_picture(self.ctx.ptr, &raw mut pic) };
        if err != 0 || pic.data[0].is_null() {
            return Err(FfiError::Limit(format!(
                "libvmaf picture pool exhausted (code {err})."
            )));
        }
        Ok(pic)
    }

    fn pooled_score(&self, method: c_int, last: c_uint) -> Result<VmafScore, FfiError> {
        let mut raw = 0.0_f64;
        // SAFETY: `self.ctx.ptr` is flushed and `0..=last` are valid indices.
        let err = unsafe {
            vmaf_score_pooled(self.ctx.ptr, self.model.ptr, method, &raw mut raw, 0, last)
        };
        if err != 0 {
            return Err(FfiError::Runtime(format!(
                "libvmaf pooled score (method {method}) failed (code {err})."
            )));
        }
        VmafScore::try_from(raw).map_err(|_| {
            FfiError::Runtime(format!(
                "libvmaf produced out-of-range pooled score {raw} (method {method})."
            ))
        })
    }
}

fn unref_picture(pic: &mut VmafPicture) {
    // SAFETY: `pic` was obtained from `vmaf_fetch_preallocated_picture`.
    let _ = unsafe { vmaf_picture_unref(pic) };
}

fn copy_luma_into_picture(
    plane: &Plane<'_>,
    bit_depth: u8,
    pic: &mut VmafPicture,
) -> Result<(), FfiError> {
    let width = pic.w[0] as usize;
    let height = pic.h[0] as usize;
    let stride = usize::try_from(pic.stride[0])
        .map_err(|_| FfiError::Runtime("libvmaf returned negative luma stride.".to_owned()))?;
    let bytes_per_sample = if bit_depth > 8 { 2_usize } else { 1_usize };
    let row_bytes = width
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| FfiError::Runtime("Luma row size overflowed.".to_owned()))?;
    if pic.data[0].is_null() || stride < row_bytes || plane.size() != (width, height) {
        return Err(FfiError::Runtime(
            "VmafPicture luma buffer does not match expected geometry.".to_owned(),
        ));
    }
    let total_bytes = stride
        .checked_mul(height)
        .ok_or_else(|| FfiError::Runtime("VmafPicture buffer size overflowed.".to_owned()))?;
    // SAFETY: `pic.data[0]` points to `stride * height` aligned writable bytes
    // owned exclusively by `pic` until `vmaf_read_pictures` is called.
    let dst = unsafe { std::slice::from_raw_parts_mut(pic.data[0].cast::<u8>(), total_bytes) };

    let peak = (1_u16 << bit_depth) - 1;
    for y in 0..height {
        let row = plane
            .row(y)
            .ok_or_else(|| FfiError::Runtime("Source plane row is out of bounds.".to_owned()))?;
        match row {
            Samples::Narrow(src_row) => {
                if bit_depth != 8 {
                    return Err(FfiError::Runtime(
                        "8-bit sample buffer passed to 10-bit VMAF session.".to_owned(),
                    ));
                }
                let dst_row = &mut dst[y * stride..y * stride + width];
                dst_row.copy_from_slice(src_row);
            }
            Samples::Wide(src_row) if bit_depth == 8 => {
                let dst_row = &mut dst[y * stride..y * stride + width];
                for (out, &sample) in dst_row.iter_mut().zip(src_row) {
                    *out = u8::try_from(sample).map_err(|_| {
                        FfiError::Runtime("8-bit luma sample exceeds 255.".to_owned())
                    })?;
                }
            }
            Samples::Wide(src_row) => {
                let dst_row = &mut dst[y * stride..y * stride + width * 2];
                let (chunks, _) = dst_row.as_chunks_mut::<2>();
                for (chunk, &sample) in chunks.iter_mut().zip(src_row) {
                    if sample > peak {
                        return Err(FfiError::Runtime(format!(
                            "10-bit luma sample {sample} exceeds peak {peak}."
                        )));
                    }
                    *chunk = sample.to_ne_bytes();
                }
            }
        }
    }
    Ok(())
}
