// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::io::Write;
use std::path::Path;

/// Annex B temporal delimiter followed by padding OBUs with 1 MiB payloads.
pub fn write(path: &Path, count: u64) {
    let mut file = std::fs::File::create(path).unwrap_or_else(|e| unreachable!("{e}"));
    let mut padding = vec![0; (1 << 20) + 4];
    padding[..4].copy_from_slice(&[0x81, 0x80, 0x40, 0x64]);
    file.write_all(&[0x01, 0x08])
        .unwrap_or_else(|e| unreachable!("{e}"));
    for _ in 0..count {
        file.write_all(&padding)
            .unwrap_or_else(|e| unreachable!("{e}"));
    }
}
