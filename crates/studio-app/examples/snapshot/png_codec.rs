// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Pure-Rust lossless 8-bit RGB PNG encoder, decoder, and SHA-256 helper for
//! deterministic visual regression captures.
//!
//! Avoids external image dependencies and bypasses Slint's path-keyed image
//! cache so verification tests read exact on-disk pixels.

#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write as _};
use std::path::Path;

use ring::digest::{SHA256, digest};
use slint::{Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const IHDR_HEADER_BYTES: usize = 33;
const MAX_DIMENSION: u32 = 4_096;
const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;
const HASH_BITS: usize = 15;
const HASH_SIZE: usize = 1 << HASH_BITS;
const HASH_MASK: usize = HASH_SIZE - 1;
const WINDOW_SIZE: usize = 32_768;
const MAX_MATCH: usize = 258;
const MIN_MATCH: usize = 3;
const MAX_CHAIN_STEPS: usize = 16;

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_LEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// Contiguous 8-bit RGB image buffer (`width * height * 3` bytes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbImage {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Row-major `R, G, B` pixel bytes.
    pub data: Vec<u8>,
}

impl RgbImage {
    /// Builds a validated RGB image buffer.
    pub fn new(width: u32, height: u32, data: Vec<u8>) -> Result<Self, String> {
        let expected = expected_byte_len(width, height)?;
        if data.len() != expected {
            return Err(format!(
                "RGB buffer length {} does not match {width}x{height} ({expected} bytes)",
                data.len()
            ));
        }
        Ok(Self {
            width,
            height,
            data,
        })
    }

    /// Converts a software-rendered `Rgb8Pixel` slice into an [`RgbImage`].
    #[allow(dead_code)]
    pub fn from_rgb8_pixels(width: u32, height: u32, pixels: &[Rgb8Pixel]) -> Result<Self, String> {
        let pixel_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .ok_or_else(|| format!("image dimensions overflow: {width}x{height}"))?;
        if pixels.len() != pixel_count {
            return Err(format!(
                "pixel slice length {} does not match {width}x{height} ({pixel_count} pixels)",
                pixels.len()
            ));
        }
        let mut data = Vec::with_capacity(pixel_count * 3);
        for pixel in pixels {
            data.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
        }
        Self::new(width, height, data)
    }

    /// Converts a `SharedPixelBuffer<Rgba8Pixel>` snapshot into an opaque RGB image.
    #[allow(dead_code)]
    pub fn from_rgba8_buffer(pixels: &SharedPixelBuffer<Rgba8Pixel>) -> Result<Self, String> {
        let slice = pixels.as_slice();
        let mut data = Vec::with_capacity(slice.len() * 3);
        for pixel in slice {
            data.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
        }
        Self::new(pixels.width(), pixels.height(), data)
    }

    /// Returns the `[r, g, b]` triple at `(x, y)`.
    #[allow(dead_code)]
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 3] {
        let stride = usize::try_from(self.width).unwrap_or(0) * 3;
        let offset = usize::try_from(y).unwrap_or(0) * stride + usize::try_from(x).unwrap_or(0) * 3;
        if let Some(rgb) = self.data.get(offset..offset + 3) {
            [rgb[0], rgb[1], rgb[2]]
        } else {
            [0, 0, 0]
        }
    }
}

/// Computes the lowercase hexadecimal SHA-256 digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let hash = digest(&SHA256, bytes);
    let mut out = String::with_capacity(hash.as_ref().len() * 2);
    for byte in hash.as_ref() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Encodes `image` as a deterministic, lossless 8-bit RGB PNG byte stream.
pub fn encode_png(image: &RgbImage) -> Result<Vec<u8>, String> {
    let expected = expected_byte_len(image.width, image.height)?;
    if image.data.len() != expected {
        return Err(format!(
            "cannot encode malformed RGB image: got {} bytes, expected {expected}",
            image.data.len()
        ));
    }
    let filtered = filter_scanlines(image)?;
    let compressed = zlib_compress_fixed(&filtered)?;

    let mut out = Vec::with_capacity(64 + compressed.len());
    out.extend_from_slice(&PNG_SIGNATURE);

    let mut ihdr = [0_u8; 13];
    ihdr[0..4].copy_from_slice(&image.width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&image.height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB color type
    ihdr[10] = 0; // DEFLATE compression
    ihdr[11] = 0; // adaptive filter method
    ihdr[12] = 0; // non-interlaced
    write_chunk(&mut out, *b"IHDR", &ihdr)?;
    write_chunk(&mut out, *b"IDAT", &compressed)?;
    write_chunk(&mut out, *b"IEND", &[])?;
    Ok(out)
}

/// Encodes and writes `image` to `path`, creating parent directories as needed.
pub fn write_png(path: &Path, image: &RgbImage) -> Result<Vec<u8>, String> {
    let encoded = encode_png(image)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create directory {}: {e}", parent.display()))?;
    }
    fs::write(path, &encoded).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(encoded)
}

/// Encodes and writes `image` to a brand-new file at `path` (`create_new`),
/// refusing to follow pre-existing symlinks or overwrite an existing file.
#[allow(dead_code)]
pub fn write_png_exclusive(path: &Path, image: &RgbImage) -> Result<Vec<u8>, String> {
    let encoded = encode_png(image)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(&encoded)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    file.flush()
        .map_err(|e| format!("cannot flush {}: {e}", path.display()))?;
    Ok(encoded)
}

/// Reads and validates only the PNG signature and `IHDR` chunk from `path`
/// without reading or decompressing `IDAT` payloads.
#[allow(dead_code)]
pub fn read_png_dimensions(path: &Path) -> Result<(u32, u32), String> {
    let mut file =
        fs::File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut header = [0_u8; IHDR_HEADER_BYTES];
    file.read_exact(&mut header)
        .map_err(|e| format!("cannot read PNG header of {}: {e}", path.display()))?;
    parse_png_dimensions(&header).map_err(|e| format!("{}: {e}", path.display()))
}

/// Validates the PNG signature and leading `IHDR` chunk header + CRC in `bytes`
/// without decompressing `IDAT`.
#[allow(dead_code)]
pub fn parse_png_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    if bytes.len() < IHDR_HEADER_BYTES || bytes[..8] != PNG_SIGNATURE {
        return Err("invalid PNG signature or truncated IHDR".into());
    }
    let len = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let chunk_type = &bytes[12..16];
    if chunk_type != b"IHDR" || len != 13 {
        return Err(format!(
            "expected 13-byte leading IHDR chunk, got {:?} (len={len})",
            String::from_utf8_lossy(chunk_type)
        ));
    }
    let payload = &bytes[16..29];
    let expected_crc = u32::from_be_bytes([bytes[29], bytes[30], bytes[31], bytes[32]]);
    let actual_crc = crc32_chunk(chunk_type, payload);
    if actual_crc != expected_crc {
        return Err(format!(
            "PNG CRC mismatch in chunk \"IHDR\": expected {expected_crc:#010x}, got {actual_crc:#010x}"
        ));
    }
    parse_ihdr(payload)
}

/// Reads and decodes an 8-bit RGB PNG file from disk.
#[allow(dead_code)]
pub fn read_png(path: &Path) -> Result<RgbImage, String> {
    let bytes = fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    decode_png(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Decodes a lossless 8-bit RGB PNG byte stream, validating signature, CRCs,
/// zlib checksum, and scanline filters.
#[allow(dead_code)]
pub fn decode_png(bytes: &[u8]) -> Result<RgbImage, String> {
    if bytes.len() < PNG_SIGNATURE.len() || bytes[..8] != PNG_SIGNATURE {
        return Err("invalid PNG signature".into());
    }
    let mut pos = 8_usize;
    let mut dims: Option<(u32, u32)> = None;
    let mut idat = Vec::new();
    let mut seen_iend = false;

    while pos < bytes.len() {
        if pos + 12 > bytes.len() {
            return Err("truncated PNG chunk header".into());
        }
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
        let len = usize::try_from(len).map_err(|_| "PNG chunk length overflows usize")?;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start
            .checked_add(len)
            .ok_or("PNG chunk length overflow")?;
        let crc_end = data_end.checked_add(4).ok_or("PNG chunk CRC overflow")?;
        if crc_end > bytes.len() {
            return Err("truncated PNG chunk payload".into());
        }
        let payload = &bytes[data_start..data_end];
        let expected_crc = u32::from_be_bytes([
            bytes[data_end],
            bytes[data_end + 1],
            bytes[data_end + 2],
            bytes[data_end + 3],
        ]);
        let actual_crc = crc32_chunk(chunk_type, payload);
        if actual_crc != expected_crc {
            return Err(format!(
                "PNG CRC mismatch in chunk {:?}: expected {expected_crc:#010x}, got {actual_crc:#010x}",
                String::from_utf8_lossy(chunk_type)
            ));
        }

        match chunk_type {
            b"IHDR" => {
                if dims.is_some() {
                    return Err("duplicate IHDR chunk".into());
                }
                dims = Some(parse_ihdr(payload)?);
            }
            b"IDAT" => {
                if dims.is_none() {
                    return Err("IDAT before IHDR".into());
                }
                idat.extend_from_slice(payload);
            }
            b"IEND" => {
                if !payload.is_empty() {
                    return Err("non-empty IEND chunk".into());
                }
                seen_iend = true;
                break;
            }
            _ => {}
        }
        pos = crc_end;
    }

    if !seen_iend {
        return Err("missing IEND chunk".into());
    }
    let (width, height) = dims.ok_or("missing IHDR chunk")?;
    let expected_raw = expected_byte_len(width, height)?
        .checked_add(usize::try_from(height).map_err(|_| "height overflow")?)
        .ok_or("scanline buffer size overflow")?;
    let inflated = zlib_decompress(&idat, expected_raw)?;
    let rgb = unfilter_scanlines(width, height, &inflated)?;
    RgbImage::new(width, height, rgb)
}

fn expected_byte_len(width: u32, height: u32) -> Result<usize, String> {
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(format!(
            "invalid image dimensions {width}x{height} (max {MAX_DIMENSION}x{MAX_DIMENSION})"
        ));
    }
    let w = usize::try_from(width).map_err(|_| "width overflow")?;
    let h = usize::try_from(height).map_err(|_| "height overflow")?;
    let bytes = w
        .checked_mul(h)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| format!("image dimensions overflow: {width}x{height}"))?;
    if bytes > MAX_DECODED_BYTES {
        return Err(format!(
            "decoded RGB buffer for {width}x{height} ({bytes} bytes) exceeds {MAX_DECODED_BYTES}-byte limit"
        ));
    }
    Ok(bytes)
}

#[allow(dead_code)]
fn parse_ihdr(payload: &[u8]) -> Result<(u32, u32), String> {
    if payload.len() != 13 {
        return Err(format!("invalid IHDR length {}", payload.len()));
    }
    let width = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let height = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
    let bit_depth = payload[8];
    let color_type = payload[9];
    let compression = payload[10];
    let filter = payload[11];
    let interlace = payload[12];
    if bit_depth != 8 || color_type != 2 || compression != 0 || filter != 0 || interlace != 0 {
        return Err(format!(
            "unsupported PNG format (bit_depth={bit_depth}, color_type={color_type}, compression={compression}, filter={filter}, interlace={interlace}); expected 8-bit non-interlaced RGB"
        ));
    }
    let _ = expected_byte_len(width, height)?;
    Ok((width, height))
}

fn write_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], payload: &[u8]) -> Result<(), String> {
    let len = u32::try_from(payload.len()).map_err(|_| "PNG chunk exceeds u32::MAX bytes")?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(payload);
    let crc = crc32_chunk(&chunk_type, payload);
    out.extend_from_slice(&crc.to_be_bytes());
    Ok(())
}

fn filter_scanlines(image: &RgbImage) -> Result<Vec<u8>, String> {
    let width = usize::try_from(image.width).map_err(|_| "width overflow")?;
    let height = usize::try_from(image.height).map_err(|_| "height overflow")?;
    let stride = width.checked_mul(3).ok_or("scanline stride overflow")?;
    let mut out = Vec::with_capacity((stride + 1) * height);
    let mut candidate = vec![0_u8; stride];
    let mut best_row = vec![0_u8; stride];

    for row in 0..height {
        let start = row * stride;
        let curr = &image.data[start..start + stride];
        let prev = (row > 0).then(|| &image.data[start - stride..start]);

        let mut best_filter = 0_u8;
        let mut best_score = usize::MAX;

        for filter_type in [0_u8, 1_u8, 2_u8, 4_u8] {
            let mut score = 0_usize;
            for i in 0..stride {
                let raw = curr[i];
                let left = if i >= 3 { curr[i - 3] } else { 0 };
                let up = prev.map_or(0, |p| p[i]);
                let up_left = if i >= 3 {
                    prev.map_or(0, |p| p[i - 3])
                } else {
                    0
                };
                let encoded = match filter_type {
                    0 => raw,
                    1 => raw.wrapping_sub(left),
                    2 => raw.wrapping_sub(up),
                    _ => raw.wrapping_sub(paeth(left, up, up_left)),
                };
                candidate[i] = encoded;
                score += usize::from(i8::from_be_bytes([encoded]).unsigned_abs());
            }
            if score < best_score {
                best_score = score;
                best_filter = filter_type;
                best_row.copy_from_slice(&candidate);
            }
        }
        out.push(best_filter);
        out.extend_from_slice(&best_row);
    }
    Ok(out)
}

#[allow(dead_code)]
fn unfilter_scanlines(width: u32, height: u32, raw: &[u8]) -> Result<Vec<u8>, String> {
    let width = usize::try_from(width).map_err(|_| "width overflow")?;
    let height = usize::try_from(height).map_err(|_| "height overflow")?;
    let stride = width.checked_mul(3).ok_or("scanline stride overflow")?;
    let expected = (stride + 1)
        .checked_mul(height)
        .ok_or("filtered scanline length overflow")?;
    if raw.len() != expected {
        return Err(format!(
            "inflated PNG data length {} does not match expected {expected}",
            raw.len()
        ));
    }
    let mut rgb = vec![0_u8; stride * height];
    for row in 0..height {
        let src_start = row * (stride + 1);
        let filter = raw[src_start];
        let src = &raw[src_start + 1..src_start + 1 + stride];
        let dst_start = row * stride;
        for i in 0..stride {
            let x = src[i];
            let a = if i >= 3 { rgb[dst_start + i - 3] } else { 0 };
            let b = if row > 0 {
                rgb[dst_start - stride + i]
            } else {
                0
            };
            let c = if row > 0 && i >= 3 {
                rgb[dst_start - stride + i - 3]
            } else {
                0
            };
            let reconstructed = match filter {
                0 => x,
                1 => x.wrapping_add(a),
                2 => x.wrapping_add(b),
                3 => {
                    let avg = u16::from(a) + u16::from(b);
                    let half = u8::try_from(avg / 2).unwrap_or(0);
                    x.wrapping_add(half)
                }
                4 => x.wrapping_add(paeth(a, b, c)),
                other => return Err(format!("unknown PNG scanline filter {other}")),
            };
            rgb[dst_start + i] = reconstructed;
        }
    }
    Ok(rgb)
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a_i, b_i, c_i) = (i32::from(a), i32::from(b), i32::from(c));
    let p = a_i + b_i - c_i;
    let pa = (p - a_i).abs();
    let pb = (p - b_i).abs();
    let pc = (p - c_i).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn crc32_chunk(chunk_type: &[u8], payload: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &byte in chunk_type.iter().chain(payload.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a = 1_u32;
    let mut b = 0_u32;
    for chunk in bytes.chunks(5552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD_ADLER;
        b %= MOD_ADLER;
    }
    (b << 16) | a
}

struct BitWriter {
    out: Vec<u8>,
    bit_buf: u64,
    bit_count: u32,
}

impl BitWriter {
    fn new(capacity: usize) -> Self {
        Self {
            out: Vec::with_capacity(capacity),
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn write_bits(&mut self, value: u32, bits: u32) {
        self.bit_buf |= u64::from(value) << self.bit_count;
        self.bit_count += bits;
        while self.bit_count >= 8 {
            self.out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
    }

    fn write_reversed(&mut self, value: u32, bits: u32) {
        let reversed = value.reverse_bits() >> (32 - bits);
        self.write_bits(reversed, bits);
    }

    fn write_fixed_literal(&mut self, symbol: u16) {
        let sym = u32::from(symbol);
        if sym <= 143 {
            self.write_reversed(0x30 + sym, 8);
        } else if sym <= 255 {
            self.write_reversed(0x190 + (sym - 144), 9);
        } else if sym <= 279 {
            self.write_reversed(sym - 256, 7);
        } else {
            self.write_reversed(0xC0 + (sym - 280), 8);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bit_count > 0 {
            self.out.push((self.bit_buf & 0xFF) as u8);
        }
        self.out
    }
}

fn hash3(input: &[u8], pos: usize) -> usize {
    let v = (usize::from(input[pos]) << 10)
        ^ (usize::from(input[pos + 1]) << 5)
        ^ usize::from(input[pos + 2]);
    v & HASH_MASK
}

fn length_code(len: usize) -> Result<(u16, u32, u32), String> {
    let len_u16 = u16::try_from(len).map_err(|_| "match length overflow")?;
    for (idx, (&base, &extra)) in LEN_BASE.iter().zip(LEN_EXTRA.iter()).enumerate() {
        let max = if idx + 1 < LEN_BASE.len() {
            LEN_BASE[idx + 1] - 1
        } else {
            258
        };
        if len_u16 >= base && len_u16 <= max {
            let sym = u16::try_from(257 + idx).map_err(|_| "length symbol overflow")?;
            return Ok((sym, u32::from(len_u16 - base), u32::from(extra)));
        }
    }
    Err(format!("invalid DEFLATE match length {len}"))
}

fn distance_code(dist: usize) -> Result<(u32, u32, u32), String> {
    let dist_u16 = u16::try_from(dist).map_err(|_| "match distance overflow")?;
    for (idx, (&base, &extra)) in DIST_BASE.iter().zip(DIST_EXTRA.iter()).enumerate() {
        let max = if idx + 1 < DIST_BASE.len() {
            DIST_BASE[idx + 1] - 1
        } else {
            32_768
        };
        if dist_u16 >= base && dist_u16 <= max {
            let sym = u32::try_from(idx).map_err(|_| "distance symbol overflow")?;
            return Ok((sym, u32::from(dist_u16 - base), u32::from(extra)));
        }
    }
    Err(format!("invalid DEFLATE match distance {dist}"))
}

fn zlib_compress_fixed(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut writer = BitWriter::new(input.len() / 8 + 64);
    // Zlib header: CM=8 (DEFLATE), CINFO=7 (32K window), FLEVEL=0, FCHECK valid.
    writer.out.extend_from_slice(&[0x78, 0x01]);
    // Final block (1), fixed Huffman (01 -> LSB-first bits 0b01 = 1).
    writer.write_bits(1, 1);
    writer.write_bits(1, 2);

    let mut head = vec![usize::MAX; HASH_SIZE];
    let mut prev = vec![usize::MAX; WINDOW_SIZE];
    let mut pos = 0_usize;

    while pos < input.len() {
        let mut best_len = 0_usize;
        let mut best_dist = 0_usize;

        if pos + MIN_MATCH <= input.len() {
            let h = hash3(input, pos);
            let mut candidate = head[h];
            prev[pos & (WINDOW_SIZE - 1)] = candidate;
            head[h] = pos;

            let max_len = MAX_MATCH.min(input.len() - pos);
            let mut steps = 0_usize;
            while candidate != usize::MAX && steps < MAX_CHAIN_STEPS {
                let dist = pos - candidate;
                if dist == 0 || dist > WINDOW_SIZE {
                    break;
                }
                if input[candidate] == input[pos]
                    && input[candidate + best_len.min(max_len - 1)]
                        == input[pos + best_len.min(max_len - 1)]
                {
                    let mut len = 0_usize;
                    while len < max_len && input[candidate + len] == input[pos + len] {
                        len += 1;
                    }
                    if len > best_len {
                        best_len = len;
                        best_dist = dist;
                        if best_len == max_len {
                            break;
                        }
                    }
                }
                let next = prev[candidate & (WINDOW_SIZE - 1)];
                if next >= candidate {
                    break;
                }
                candidate = next;
                steps += 1;
            }
        }

        if best_len >= MIN_MATCH {
            let (sym, extra_val, extra_bits) = length_code(best_len)?;
            writer.write_fixed_literal(sym);
            if extra_bits > 0 {
                writer.write_bits(extra_val, extra_bits);
            }
            let (dist_sym, dist_extra, dist_bits) = distance_code(best_dist)?;
            writer.write_reversed(dist_sym, 5);
            if dist_bits > 0 {
                writer.write_bits(dist_extra, dist_bits);
            }
            let end = (pos + best_len).min(input.len());
            for advance in (pos + 1)..end {
                if advance + MIN_MATCH <= input.len() {
                    let h = hash3(input, advance);
                    prev[advance & (WINDOW_SIZE - 1)] = head[h];
                    head[h] = advance;
                }
            }
            pos += best_len;
        } else {
            writer.write_fixed_literal(u16::from(input[pos]));
            pos += 1;
        }
    }

    writer.write_fixed_literal(256); // end-of-block
    let mut out = writer.finish();
    out.extend_from_slice(&adler32(input).to_be_bytes());
    Ok(out)
}

#[allow(dead_code)]
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u64,
    bit_count: u32,
}

#[allow(dead_code)]
impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_count: 0,
        }
    }

    fn ensure(&mut self, bits: u32) -> Result<(), String> {
        while self.bit_count < bits {
            let Some(&byte) = self.data.get(self.pos) else {
                return Err("unexpected end of DEFLATE stream".into());
            };
            self.bit_buf |= u64::from(byte) << self.bit_count;
            self.bit_count += 8;
            self.pos += 1;
        }
        Ok(())
    }

    fn read_bits(&mut self, bits: u32) -> Result<u32, String> {
        if bits == 0 {
            return Ok(0);
        }
        self.ensure(bits)?;
        let mask = (1_u64 << bits) - 1;
        let value = u32::try_from(self.bit_buf & mask).map_err(|_| "bit read overflow")?;
        self.bit_buf >>= bits;
        self.bit_count -= bits;
        Ok(value)
    }

    fn align_byte(&mut self) {
        let discard = self.bit_count % 8;
        self.bit_buf >>= discard;
        self.bit_count -= discard;
    }

    fn read_exact_bytes(&mut self, len: usize) -> Result<Vec<u8>, String> {
        self.align_byte();
        let mut out = Vec::with_capacity(len);
        while out.len() < len && self.bit_count >= 8 {
            out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_count -= 8;
        }
        let rem = len - out.len();
        let end = self
            .pos
            .checked_add(rem)
            .ok_or("DEFLATE stored block overflow")?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or("truncated DEFLATE stored block")?;
        out.extend_from_slice(slice);
        self.pos = end;
        Ok(out)
    }
}

#[allow(dead_code)]
struct HuffmanTable {
    max_bits: u32,
    counts: [u32; 16],
    symbols: Vec<u16>,
}

#[allow(dead_code)]
impl HuffmanTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0_u32; 16];
        let mut max_bits = 0_u32;
        for &len in lengths {
            if len > 15 {
                return Err(format!("Huffman code length {len} exceeds 15"));
            }
            if len > 0 {
                counts[usize::from(len)] += 1;
                max_bits = max_bits.max(u32::from(len));
            }
        }
        if max_bits == 0 {
            return Err("empty Huffman tree".into());
        }
        let mut left = 1_i32;
        for &count in counts.iter().skip(1) {
            left = (left << 1) - i32::try_from(count).unwrap_or(i32::MAX);
            if left < 0 {
                return Err("oversubscribed Huffman tree".into());
            }
        }
        let mut offsets = [0_usize; 16];
        let mut total = 0_usize;
        for bits in 1..=15 {
            offsets[bits] = total;
            total += usize::try_from(counts[bits]).map_err(|_| "Huffman count overflow")?;
        }
        let mut symbols = vec![0_u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let idx = offsets[usize::from(len)];
                symbols[idx] = u16::try_from(sym).map_err(|_| "Huffman symbol overflow")?;
                offsets[usize::from(len)] += 1;
            }
        }
        Ok(Self {
            max_bits,
            counts,
            symbols,
        })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code = 0_i32;
        let mut first = 0_i32;
        let mut index = 0_i32;
        for bits in 1..=self.max_bits {
            let bit = i32::try_from(reader.read_bits(1)?).map_err(|_| "bit overflow")?;
            code = (code << 1) | bit;
            let count = i32::try_from(self.counts[bits as usize]).unwrap_or(0);
            if code - count < first {
                let pos = usize::try_from(index + (code - first))
                    .map_err(|_| "Huffman index underflow")?;
                return self
                    .symbols
                    .get(pos)
                    .copied()
                    .ok_or_else(|| "Huffman symbol out of range".into());
            }
            index += count;
            first = (first + count) << 1;
        }
        Err("invalid Huffman code in DEFLATE stream".into())
    }
}

#[allow(dead_code)]
fn fixed_tables() -> Result<(HuffmanTable, HuffmanTable), String> {
    let mut lit_len = [0_u8; 288];
    for item in &mut lit_len[0..=143] {
        *item = 8;
    }
    for item in &mut lit_len[144..=255] {
        *item = 9;
    }
    for item in &mut lit_len[256..=279] {
        *item = 7;
    }
    for item in &mut lit_len[280..=287] {
        *item = 8;
    }
    let dist = [5_u8; 32];
    Ok((
        HuffmanTable::from_lengths(&lit_len)?,
        HuffmanTable::from_lengths(&dist)?,
    ))
}

#[allow(dead_code)]
fn dynamic_tables(reader: &mut BitReader<'_>) -> Result<(HuffmanTable, HuffmanTable), String> {
    let hlit = usize::try_from(reader.read_bits(5)? + 257).map_err(|_| "HLIT overflow")?;
    let hdist = usize::try_from(reader.read_bits(5)? + 1).map_err(|_| "HDIST overflow")?;
    let hclen = usize::try_from(reader.read_bits(4)? + 4).map_err(|_| "HCLEN overflow")?;
    let mut cl_lengths = [0_u8; 19];
    for &idx in CODE_LEN_ORDER.iter().take(hclen) {
        cl_lengths[idx] = u8::try_from(reader.read_bits(3)?).map_err(|_| "code length overflow")?;
    }
    let cl_table = HuffmanTable::from_lengths(&cl_lengths)?;
    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let sym = cl_table.decode(reader)?;
        match sym {
            0..=15 => lengths.push(u8::try_from(sym).unwrap_or(0)),
            16 => {
                let prev = *lengths
                    .last()
                    .ok_or("DEFLATE repeat code 16 with no previous length")?;
                let repeat = usize::try_from(reader.read_bits(2)? + 3)
                    .map_err(|_| "repeat count overflow")?;
                lengths.resize(lengths.len() + repeat, prev);
            }
            17 => {
                let repeat = usize::try_from(reader.read_bits(3)? + 3)
                    .map_err(|_| "repeat count overflow")?;
                lengths.resize(lengths.len() + repeat, 0);
            }
            18 => {
                let repeat = usize::try_from(reader.read_bits(7)? + 11)
                    .map_err(|_| "repeat count overflow")?;
                lengths.resize(lengths.len() + repeat, 0);
            }
            other => return Err(format!("invalid code length symbol {other}")),
        }
    }
    if lengths.len() != total {
        return Err("DEFLATE dynamic code length table overran HLIT + HDIST".into());
    }
    let lit_table = HuffmanTable::from_lengths(&lengths[..hlit])?;
    let dist_table = HuffmanTable::from_lengths(&lengths[hlit..])?;
    Ok((lit_table, dist_table))
}

#[allow(dead_code)]
fn decode_huffman_block(
    reader: &mut BitReader<'_>,
    lit_table: &HuffmanTable,
    dist_table: &HuffmanTable,
    out: &mut Vec<u8>,
    max_len: usize,
) -> Result<(), String> {
    loop {
        let sym = lit_table.decode(reader)?;
        match sym.cmp(&256) {
            std::cmp::Ordering::Less => {
                if out.len() >= max_len {
                    return Err("DEFLATE stream exceeded expected scanline byte count".into());
                }
                out.push(u8::try_from(sym).unwrap_or(0));
            }
            std::cmp::Ordering::Equal => return Ok(()),
            std::cmp::Ordering::Greater => {
                let len_idx = usize::from(sym - 257);
                let &base_len = LEN_BASE
                    .get(len_idx)
                    .ok_or_else(|| format!("invalid DEFLATE length symbol {sym}"))?;
                let extra_len_bits = u32::from(LEN_EXTRA[len_idx]);
                let length = usize::from(base_len)
                    + usize::try_from(reader.read_bits(extra_len_bits)?)
                        .map_err(|_| "length overflow")?;

                let dist_sym = usize::from(dist_table.decode(reader)?);
                let &base_dist = DIST_BASE
                    .get(dist_sym)
                    .ok_or_else(|| format!("invalid DEFLATE distance symbol {dist_sym}"))?;
                let extra_dist_bits = u32::from(DIST_EXTRA[dist_sym]);
                let distance = usize::from(base_dist)
                    + usize::try_from(reader.read_bits(extra_dist_bits)?)
                        .map_err(|_| "distance overflow")?;

                if distance == 0 || distance > out.len() {
                    return Err(format!(
                        "DEFLATE back-reference distance {distance} exceeds output length {}",
                        out.len()
                    ));
                }
                if out.len().saturating_add(length) > max_len {
                    return Err("DEFLATE match exceeded expected scanline byte count".into());
                }
                for _ in 0..length {
                    let byte = out[out.len() - distance];
                    out.push(byte);
                }
            }
        }
    }
}

#[allow(dead_code)]
fn zlib_decompress(data: &[u8], expected_len: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("truncated zlib stream".into());
    }
    let cmf = data[0];
    let flg = data[1];
    if (cmf & 0x0F) != 8 {
        return Err(format!(
            "unsupported zlib compression method {}",
            cmf & 0x0F
        ));
    }
    if ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
        return Err("invalid zlib header checksum".into());
    }
    if (flg & 0x20) != 0 {
        return Err("preset zlib dictionaries are not supported".into());
    }
    let deflate_slice = &data[2..data.len() - 4];
    let expected_adler = u32::from_be_bytes([
        data[data.len() - 4],
        data[data.len() - 3],
        data[data.len() - 2],
        data[data.len() - 1],
    ]);

    let mut reader = BitReader::new(deflate_slice);
    let mut out = Vec::with_capacity(expected_len);
    loop {
        let bfinal = reader.read_bits(1)?;
        let btype = reader.read_bits(2)?;
        match btype {
            0 => {
                let header = reader.read_exact_bytes(4)?;
                let len = u16::from_le_bytes([header[0], header[1]]);
                let nlen = u16::from_le_bytes([header[2], header[3]]);
                if len != !nlen {
                    return Err("corrupt DEFLATE stored block length".into());
                }
                let block = reader.read_exact_bytes(usize::from(len))?;
                if out.len().saturating_add(block.len()) > expected_len {
                    return Err("DEFLATE stored block exceeded expected scanline byte count".into());
                }
                out.extend_from_slice(&block);
            }
            1 => {
                let (lit, dist) = fixed_tables()?;
                decode_huffman_block(&mut reader, &lit, &dist, &mut out, expected_len)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut reader)?;
                decode_huffman_block(&mut reader, &lit, &dist, &mut out, expected_len)?;
            }
            other => return Err(format!("invalid DEFLATE block type {other}")),
        }
        if bfinal != 0 {
            break;
        }
    }

    let actual_adler = adler32(&out);
    if actual_adler != expected_adler {
        return Err(format!(
            "zlib Adler-32 mismatch: expected {expected_adler:#010x}, got {actual_adler:#010x}"
        ));
    }
    Ok(out)
}
