// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Source samples for the c02-cli-regression vector.

use std::io;
use std::path::Path;

/// Write the 8-bit or 10-bit source, with an optional +1 at output 1, Y(0,0).
pub fn write_source(path: &Path, depth: u8, frames: usize, delta: bool) -> io::Result<()> {
    let chroma = if depth == 8 { "420" } else { "420p10" };
    let mut data = format!("YUV4MPEG2 W64 H64 F30:1 Ip A1:1 C{chroma}\n").into_bytes();
    let shift = depth - 8;
    for frame in 0..frames {
        data.extend_from_slice(b"FRAME\n");
        for (samples, value) in [(4096, 64_u16), (1024, 96), (1024, 128)] {
            for i in 0..samples {
                let mut sample = value << shift;
                if delta && frame == 1 && samples == 4096 && i == 0 {
                    sample += 1;
                }
                let bytes = sample.to_le_bytes();
                data.extend_from_slice(&bytes[..usize::from(depth.div_ceil(8))]);
            }
        }
    }
    std::fs::write(path, data)
}
