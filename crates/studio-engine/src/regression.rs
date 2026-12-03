// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Local, bounded baseline import and serialization.

use std::io::{self, Read};
use std::path::Path;

use studio_domain::compare::baseline::{Baseline, BaselineError};
use thiserror::Error;

use crate::source;

const MAX_BASELINE_BYTES: usize = 64 * 1024;

/// A baseline could not be read, validated or serialized.
#[derive(Debug, Error)]
pub enum BaselineFileError {
    /// The input is not a small regular file.
    #[error("Select a regular baseline file of at most {MAX_BASELINE_BYTES} bytes.")]
    FileLimit,
    /// The file could not be read.
    #[error("Cannot read the baseline. {0}")]
    Io(#[from] io::Error),
    /// The JSON does not match the baseline file format.
    #[error("The baseline JSON is invalid. {0}")]
    Json(#[from] serde_json::Error),
    /// The baseline has an invalid value.
    #[error(transparent)]
    Policy(#[from] BaselineError),
}

/// Reads one versioned baseline. A missing file returns `Ok(None)`.
///
/// # Errors
/// The file is not a small regular file or has invalid JSON or policy fields.
pub fn read_baseline(path: &Path) -> Result<Option<Baseline>, BaselineFileError> {
    let file = match source::open_verified(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let before = file.metadata()?;
    if !before.is_file() || before.len() > MAX_BASELINE_BYTES as u64 {
        return Err(BaselineFileError::FileLimit);
    }
    let stamp = source::FileChangeStamp::of(&before);
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_BASELINE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BASELINE_BYTES {
        return Err(BaselineFileError::FileLimit);
    }
    let after = file.metadata()?;
    if before.len() != bytes.len() as u64
        || after.len() != before.len()
        || after.modified()? != before.modified()?
        || source::FileChangeStamp::of(&after) != stamp
    {
        return Err(io::Error::other("The baseline changed during the read.").into());
    }
    let baseline: Baseline = serde_json::from_slice(&bytes)?;
    baseline.validate()?;
    Ok(Some(baseline))
}

/// Serializes a validated baseline for local publication.
///
/// # Errors
/// The baseline is invalid or its encoded form exceeds the file size limit.
pub fn encode_baseline(baseline: &Baseline) -> Result<Vec<u8>, BaselineFileError> {
    baseline.validate()?;
    let mut bytes = serde_json::to_vec(baseline)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_BASELINE_BYTES {
        return Err(BaselineFileError::FileLimit);
    }
    Ok(bytes)
}
