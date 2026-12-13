// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Timestamp shift used by both the header API and the compiled Compare workspace.

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn reset_pair(dir: &Path, depth: u8) -> Result<(PathBuf, PathBuf), Box<dyn Error>> {
    let original = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../tests/fixtures/c01-reference-layout/c01-reference-layout-{depth}bit.ivf"
    ));
    let mut b = fs::read(original)?;
    let size = if depth == 8 { 218 } else { 441 };
    let mut a = b[..32 + size].to_vec();
    a[24..28].copy_from_slice(&5_u32.to_le_bytes());
    let mut at = 32;
    for tick in 1_u64..=4 {
        let len = u32::from_le_bytes(b[at..at + 4].try_into()?);
        b[at + 4..at + 12].copy_from_slice(&tick.to_le_bytes());
        at += 12 + usize::try_from(len)?;
    }
    assert_eq!(at, b.len());
    a.extend_from_slice(&b[32..]);
    let paths = (dir.join("reset.ivf"), dir.join("original.ivf"));
    fs::write(&paths.0, a)?;
    fs::write(&paths.1, b)?;
    Ok(paths)
}
