// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Source samples for the c02-cli-regression vector.

use std::io;
use std::path::Path;

/// Write the 8-bit or 10-bit source, with an optional +1 at output 1, Y(0,0).
pub fn write_source(path: &Path, depth: u8, frames: usize, delta: bool) -> io::Result<()> {
    write_clip(path, depth, frames, 64, 64, delta)
}

/// Write one 352 × 352 source picture with constant planes.
pub fn write_flat_structural_source(path: &Path, depth: u8, luma: u16) -> io::Result<()> {
    write_clip(path, depth, 1, 352, luma, false)
}

fn write_clip(
    path: &Path,
    depth: u8,
    frames: usize,
    size: usize,
    luma: u16,
    delta: bool,
) -> io::Result<()> {
    let chroma = if depth == 8 { "420" } else { "420p10" };
    let mut data = format!("YUV4MPEG2 W{size} H{size} F30:1 Ip A1:1 C{chroma}\n").into_bytes();
    let shift = depth - 8;
    let y_samples = size * size;
    for frame in 0..frames {
        data.extend_from_slice(b"FRAME\n");
        for (samples, value) in [(y_samples, luma), (y_samples / 4, 96), (y_samples / 4, 128)] {
            for i in 0..samples {
                let mut sample = value << shift;
                if delta && frame == 1 && samples == y_samples && i == 0 {
                    sample += 1;
                }
                let bytes = sample.to_le_bytes();
                data.extend_from_slice(&bytes[..usize::from(depth.div_ceil(8))]);
            }
        }
    }
    std::fs::write(path, data)
}
