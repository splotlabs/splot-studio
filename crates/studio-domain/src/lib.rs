// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `studio-domain` — values shared by the Splot Studio app and engine.
//!
//! Requested encoder [`settings`], [`job`] values, [`preview`] pictures,
//! read-only [`analysis`] documents and the versioned control [`protocol`] the
//! app and engine speak over inherited pipes. This crate holds values and pure
//! policy only: no Slint, codec, `FFmpeg`, SQL or process-management types.
//!
//! Licensed under `PolyForm` Noncommercial 1.0.0; commercial use requires a
//! separate written license from Bartosz Tomczyk.

#![forbid(unsafe_code)]

pub mod analysis;
pub mod benchmark;
pub mod blocks;
pub mod buffer;
pub mod compare;
pub mod export;
pub mod extraction;
pub mod file_key;
pub mod identity;
pub mod job;
pub mod layers;
pub mod options;
pub mod preview;
pub mod protocol;
pub mod reduction;
pub mod references;
pub mod samples;
pub mod settings;
pub mod stages;
pub mod statistics;
pub mod syntax;
pub mod task;
pub mod timeline;
pub mod trace;
pub mod validation;

/// The number of the picture or frame at a zero-based index. A number that a
/// person reads starts at 1. Only a value named index starts at 0.
#[must_use]
pub const fn number(index: u64) -> u64 {
    index.saturating_add(1)
}

/// ZZ temporary trace.
pub fn zz(tag: &str, n: u64) {
    use std::io::Write as _;
    static F: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    if let Some(f) = F.get_or_init(|| {
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(std::env::var_os("ZZ")?)
            .ok()
    }) {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros();
        let _ = (&*f).write_all(format!("{t} {tag} {n}\n").as_bytes());
    }
}
