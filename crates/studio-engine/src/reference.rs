// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Reads native reference samples from one verified, read-only file.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use studio_domain::number;

use sha2::{Digest, Sha256};
use splot_encode::y4m::{Y4mChromaSiting, Y4mColorRange, Y4mHeader, Y4mReader};
use splot_encode::{ChromaSamplePosition, MAX_FRAME_DIMENSION};
use studio_domain::analysis::SourceDigest;
use studio_domain::compare::metrics::{MAX_METRIC_PAIRS, PictureFormat};
use studio_domain::compare::{
    Clock, ExternalReference, RawReferenceLayout, ReferenceFormat, SampleDomain, SideFacts,
};
use studio_domain::job::{ChromaLayout, Rational, SourceFingerprint};
use studio_domain::preview::{GrainPolicy, MediaTime, SamplePlane};
use studio_domain::samples::{Operation, Samples, raw_storage};

use crate::inspect::document::{Checked, HashReader};
use crate::output::FileId;
use crate::source::{self, FileChangeStamp};

const MAX_HEADER_BYTES: u64 = 4097;
const MAX_FRAME_BYTES: u64 = 64 * 1024 * 1024;
// Random access keeps at most 2 MiB of group digests.
const MAX_RECORD_GROUPS: u64 = 65_536;
// Keep two pages so stepping back across a group boundary can reuse proofs.
const PROOF_PAGES: usize = 2;
const RECORDS_PER_PAGE: usize = 128;
const FRAME_MARKER: &[u8; 6] = b"FRAME\n";
const INCOMPLETE_FRAME: Error = Error::Layout("The Y4M file has an incomplete frame record.");
const NO_FRAME: Error = Error::Layout("Select a reference file with at least one complete frame.");
const PLANES: [SamplePlane; 3] = [SamplePlane::Y, SamplePlane::U, SamplePlane::V];

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("Select an absolute path on a local disk for the reference file.")]
    Path,
    #[error("Select a regular reference file.")]
    FileType,
    #[error("Cannot read the reference file. {0}")]
    Read(#[from] io::Error),
    #[error("Cannot read the Y4M header. {0}")]
    Y4m(#[from] splot_encode::y4m::Y4mError),
    #[error("{0}")]
    Layout(&'static str),
    #[error("The reference layout changed. Read the comparison again.")]
    MeasurementLayout,
    #[error("The reference file changed. Read the comparison again.")]
    Changed,
    #[error("Studio stopped the reference read.")]
    Cancelled,
    #[error("Reference output {} is outside the file.", number(*.0))]
    Ordinal(u64),
    #[error(
        "Reference output {} has a sample above the declared bit depth. Check the sample layout.",
        number(*.0)
    )]
    Sample(u64),
}

struct Geometry {
    format: PictureFormat,
    row_bytes: [u64; 3],
    frame_bytes: u64,
    header_bytes: u64,
    header_sha256: [u8; 32],
    marker: bool,
}

impl Geometry {
    fn new(
        domain: &SampleDomain,
        header_bytes: u64,
        marker: bool,
        rows: Option<[u64; 3]>,
    ) -> Result<Self, Error> {
        let format = PictureFormat::of(domain);
        if Samples::planar(format.bit_depth, format.chroma)
            .check(Operation::Compare)
            .is_err()
        {
            return Err(Error::Layout("Select 8-bit or 10-bit reference samples."));
        }
        let dimensions = 1..=MAX_FRAME_DIMENSION;
        if !dimensions.contains(&format.width) || !dimensions.contains(&format.height) {
            return Err(Error::Layout(
                "The reference dimensions are outside the supported range.",
            ));
        }
        let bytes = u64::from(format.bit_depth.div_ceil(8));
        let sizes = format.plane_sizes();
        let visible = sizes.map(|(w, _)| u64::from(w) * bytes);
        let row_bytes = rows.unwrap_or(visible);
        let mut frame_bytes = 0_u64;
        for ((row, visible), (_, h)) in row_bytes.into_iter().zip(visible).zip(sizes) {
            if row < visible || row % bytes != 0 {
                return Err(Error::Layout(
                    "Set each reference stride to a whole number of samples that holds the visible row.",
                ));
            }
            frame_bytes = row
                .checked_mul(u64::from(h))
                .and_then(|plane_bytes| frame_bytes.checked_add(plane_bytes))
                .filter(|&frame_bytes| frame_bytes <= MAX_FRAME_BYTES)
                .ok_or(Error::Layout("A reference frame exceeds the 64 MiB limit."))?;
        }
        Ok(Self {
            format,
            row_bytes,
            frame_bytes,
            header_bytes,
            header_sha256: [0; 32],
            marker,
        })
    }

    // A frame line with tags adds bytes to this minimum record size.
    fn record_bytes(&self) -> u64 {
        self.frame_bytes
            + if self.marker {
                FRAME_MARKER.len() as u64
            } else {
                0
            }
    }

    fn offset(&self, ordinal: u64) -> u64 {
        // A validated file fits in u64, and the caller bounds the ordinal.
        self.header_bytes + ordinal * self.record_bytes()
    }

    fn skip_record(&self, reader: &mut impl Read, row: &mut Vec<u8>) -> Result<u64, Error> {
        let header_bytes = if self.marker {
            read_frame_header(reader, row)?
        } else {
            0
        };
        if io::copy(&mut reader.take(self.frame_bytes), &mut io::sink())? != self.frame_bytes {
            return Err(INCOMPLETE_FRAME);
        }
        Ok(header_bytes + self.frame_bytes)
    }

    /// Reads one record. `remaining` is the number of bytes from the start
    /// of the record to the end of its file or of its indexed span.
    fn read_record(
        &self,
        reader: &mut impl Read,
        ordinal: u64,
        remaining: u64,
        row: &mut Vec<u8>,
        mut output: Option<&mut [Vec<u16>; 3]>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<u64, Error> {
        let header_bytes = if self.marker {
            let header_bytes = read_frame_header(reader, row)?;
            // A FRAME line with tags is longer than the marker. Refuse a
            // short record before its rows are read.
            if remaining.saturating_sub(header_bytes) < self.frame_bytes {
                return Err(INCOMPLETE_FRAME);
            }
            header_bytes
        } else {
            0
        };
        let bytes = usize::from(self.format.bit_depth.div_ceil(8));
        let peak = self.format.peak();
        for (i, ((w, h), stride)) in self
            .format
            .plane_sizes()
            .into_iter()
            .zip(self.row_bytes)
            .enumerate()
        {
            let row_len = w as usize * bytes;
            row.resize(row_len, 0);
            let pad = stride - row_len as u64;
            let mut out = output.as_mut().map(|planes| &mut planes[i]);
            if let Some(plane) = &mut out {
                plane.reserve(w as usize * h as usize);
            }
            for _ in 0..h {
                if cancelled() {
                    return Err(Error::Cancelled);
                }
                reader.read_exact(row).map_err(|error| {
                    if self.marker {
                        frame_read_error(error)
                    } else {
                        Error::Read(error)
                    }
                })?;
                if bytes == 2 {
                    let (words, _) = row.as_chunks::<2>();
                    let samples = words.iter().copied().map(u16::from_le_bytes);
                    if samples.clone().any(|sample| u32::from(sample) > peak) {
                        return Err(Error::Sample(ordinal));
                    }
                    if let Some(plane) = &mut out {
                        plane.extend(samples);
                    }
                } else if let Some(plane) = &mut out {
                    plane.extend(row.iter().copied().map(u16::from));
                }
                if pad != 0 && io::copy(&mut (&mut *reader).take(pad), &mut io::sink())? != pad {
                    return Err(Error::Layout("The reference file ends inside a plane."));
                }
            }
        }
        Ok(header_bytes + self.frame_bytes)
    }
}

fn frame_read_error(error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::UnexpectedEof {
        INCOMPLETE_FRAME
    } else {
        Error::Read(error)
    }
}

fn read_frame_header(reader: &mut impl Read, tags: &mut Vec<u8>) -> Result<u64, Error> {
    let mut marker = [0; FRAME_MARKER.len()];
    reader.read_exact(&mut marker).map_err(frame_read_error)?;
    let prefix_bytes = marker.len() as u64;
    match &marker {
        FRAME_MARKER => return Ok(prefix_bytes),
        b"FRAME " => {}
        _ => {
            return Err(Error::Layout(
                "Each Y4M frame must start with a FRAME line.",
            ));
        }
    }
    tags.clear();
    let mut byte = [0];
    loop {
        if prefix_bytes + tags.len() as u64 == MAX_HEADER_BYTES {
            return Err(Error::Layout(
                "A Y4M FRAME line exceeds the 4097-byte limit.",
            ));
        }
        reader.read_exact(&mut byte).map_err(frame_read_error)?;
        if byte == *b"\n" {
            break;
        }
        tags.push(byte[0]);
    }
    for tag in tags.split(|&byte| byte == b' ') {
        if tag.len() < 2 || !tag.iter().all(u8::is_ascii_graphic) {
            return Err(Error::Layout("The Y4M FRAME line contains an invalid tag."));
        }
        if !tag.starts_with(b"X") || tag.starts_with(b"XYSCSS=") || tag.starts_with(b"XCOLORRANGE=")
        {
            return Err(Error::Layout(
                "Use only metadata tags that preserve the sample layout in Y4M FRAME lines.",
            ));
        }
    }
    Ok(prefix_bytes + tags.len() as u64 + 1)
}

fn raw(
    layout: &RawReferenceLayout,
    grain: GrainPolicy,
) -> Result<(SampleDomain, Geometry, Option<Rational>, u64), Error> {
    // Assigned CICP values from ITU-T H.273 (07/2024). Code 2 means unspecified.
    if !matches!(layout.primaries, None | Some(1 | 2 | 4..=12 | 22)) {
        return Err(Error::Layout(
            "Use an assigned H.273 color primaries code or null.",
        ));
    }
    if !matches!(layout.transfer, None | Some(1 | 2 | 4..=18)) {
        return Err(Error::Layout(
            "Use an assigned H.273 transfer characteristics code or null.",
        ));
    }
    if !matches!(layout.matrix, None | Some(0..=2 | 4..=17)) {
        return Err(Error::Layout(
            "Use an assigned H.273 matrix coefficients code or null.",
        ));
    }
    let domain = SampleDomain {
        width: layout.width,
        height: layout.height,
        bit_depth: layout.sample_format.bit_depth,
        chroma: layout.sample_format.chroma,
        primaries: layout.primaries.filter(|&value| value != 2),
        transfer: layout.transfer.filter(|&value| value != 2),
        matrix: layout.matrix.filter(|&value| value != 2),
        full_range: layout.full_range,
        chroma_position: layout.chroma_position,
        film_grain: grain == GrainPolicy::Apply,
    };
    if raw_storage(domain.bit_depth) != Some((layout.storage_bits, layout.endianness)) {
        return Err(Error::Layout(
            "Use 8-bit bytes or 10-bit samples in 16-bit little-endian words.",
        ));
    }
    let format = PictureFormat::of(&domain);
    if layout.planes.len() != format.planes() {
        return Err(Error::Layout(
            "The plane count does not match the reference chroma layout.",
        ));
    }
    let mut rows = [0; 3];
    for (i, plane) in layout.planes.iter().enumerate() {
        if plane.name != PLANES[i] || (plane.width, plane.height) != format.plane_sizes()[i] {
            return Err(Error::Layout(
                "List Y, U and V in order with the dimensions for the declared chroma layout.",
            ));
        }
        rows[i] = plane.row_bytes;
    }
    let geometry = Geometry::new(&domain, 0, false, Some(rows))?;
    if layout.frame_bytes != geometry.frame_bytes {
        return Err(Error::Layout(
            "Set frame_bytes to the sum of the stored plane sizes.",
        ));
    }
    let size = geometry
        .frame_bytes
        .checked_mul(layout.frames)
        .filter(|&size| size != 0)
        .ok_or(Error::Layout(
            "Set a positive frame count that fits the reference file size.",
        ))?;
    if layout
        .frame_rate
        .is_some_and(|rate| rate.num == 0 || rate.den == 0)
    {
        return Err(Error::Layout(
            "Use a positive reference frame rate or declare the rate unknown.",
        ));
    }
    if let Some((top, bottom)) = domain.chroma_position {
        let max = match domain.chroma {
            ChromaLayout::Yuv420 => ChromaSamplePosition::Bottom as u32,
            ChromaLayout::Yuv422 => ChromaSamplePosition::Center as u32,
            _ => {
                return Err(Error::Layout(
                    "This reference layout has no subsampled chroma position.",
                ));
            }
        };
        if top != bottom || top > max {
            return Err(Error::Layout(
                "Set a valid progressive chroma position for the reference layout.",
            ));
        }
    }
    Ok((domain, geometry, layout.frame_rate, size))
}

/// Whether the layout meets the same requirements used when Studio imports it.
pub(crate) fn supports_raw_layout(layout: &RawReferenceLayout) -> bool {
    raw(layout, GrainPolicy::Skip).is_ok()
}

/// Returns the chroma siting of the C and XYSCSS tags. Only one tag of the pair can declare it.
fn check_y4m_extension(line: &[u8], header: &Y4mHeader) -> Result<Option<Y4mChromaSiting>, Error> {
    // Y4mReader prefers C. Omit C from this parse to read the XYSCSS declaration.
    let mut extension = line
        .strip_suffix(b"\n")
        .unwrap_or(line)
        .split(|&byte| byte == b' ')
        .filter(|tag| !tag.starts_with(b"C"))
        .collect::<Vec<_>>()
        .join(&b' ');
    extension.push(b'\n');
    let parsed = Y4mReader::new_for_samples(extension.as_slice())?;
    let alternative = parsed.header();
    let disagree = || Error::Layout("The Y4M C and XYSCSS tags disagree.");
    if (header.format, header.bit_depth) != (alternative.format, alternative.bit_depth) {
        return Err(disagree());
    }
    match (header.chroma_siting, alternative.chroma_siting) {
        (Some(color), Some(extended)) if color != extended => Err(disagree()),
        (color, extended) => Ok(color.or(extended)),
    }
}

// Include the whole-file identity so a proof from another description cannot
// authorize an early layout refusal for a file with the same header.
fn header_proof(digest: &SourceDigest, header_sha256: [u8; 32]) -> [u8; 32] {
    Sha256::new()
        .chain_update(digest.sha256.as_bytes())
        .chain_update(digest.bytes.to_be_bytes())
        .chain_update(header_sha256)
        .finalize()
        .into()
}

fn y4m(
    reader: &mut impl BufRead,
    grain: GrainPolicy,
    expected_header: Option<(&SourceDigest, [u8; 32])>,
) -> Result<(SampleDomain, Geometry, Option<Rational>), Error> {
    let mut line = Vec::new();
    reader.take(MAX_HEADER_BYTES).read_until(b'\n', &mut line)?;
    let header_sha256 = Sha256::digest(&line).into();
    if expected_header.is_some_and(|(digest, proof)| header_proof(digest, header_sha256) != proof) {
        return Err(Error::Changed);
    }
    let parsed = Y4mReader::new_for_samples(line.as_slice())?;
    let header = parsed.header();
    let (mut color, mut extended, mut range) = (None, None, None);
    let mut keys = 0_u8;
    for (tag, value) in parsed.tags() {
        let duplicate = match (tag, value) {
            ('C', value) => color.replace(value).is_some(),
            ('X', value) if value.starts_with("YSCSS=") => extended.replace(&value[6..]).is_some(),
            ('X', value) if value.starts_with("COLORRANGE=") => range.replace(value).is_some(),
            ('X', value)
                if !value.is_empty() && value.as_bytes().iter().all(u8::is_ascii_graphic) =>
            {
                false
            }
            ('W' | 'H' | 'F' | 'A' | 'I', _) => {
                let key = match tag {
                    'W' => 1,
                    'H' => 2,
                    'F' => 4,
                    'A' => 8,
                    _ => 16,
                };
                let duplicate = keys & key != 0;
                keys |= key;
                duplicate
            }
            _ => return Err(Error::Layout("The Y4M header contains an unsupported tag.")),
        };
        if duplicate {
            return Err(Error::Layout("Remove duplicate tags from the Y4M header."));
        }
    }
    if color.or(extended).is_none() {
        return Err(Error::Layout(
            "Declare the chroma layout and bit depth in the Y4M header.",
        ));
    }
    let mut chroma_siting = header.chroma_siting;
    if color
        .zip(extended)
        .is_some_and(|(c, x)| !c.eq_ignore_ascii_case(x))
    {
        chroma_siting = check_y4m_extension(&line, header)?;
    }
    if header.interlace != 'p' {
        return Err(Error::Layout(
            "Declare progressive scan with Ip in the Y4M header.",
        ));
    }
    let (aspect_num, aspect_den) = header.aspect;
    if (aspect_num == 0) != (aspect_den == 0) {
        return Err(Error::Layout("The Y4M pixel aspect ratio is invalid."));
    }
    if aspect_num != aspect_den {
        return Err(Error::Layout("Use a Y4M reference with square pixels."));
    }
    if range.is_some() && header.color_range.is_none() {
        return Err(Error::Layout(
            "Use FULL or LIMITED in the Y4M XCOLORRANGE tag.",
        ));
    }
    let chroma_position = match chroma_siting {
        Some(Y4mChromaSiting::Mpeg2) => Some(ChromaSamplePosition::Left as u32),
        Some(Y4mChromaSiting::Jpeg) => Some(ChromaSamplePosition::Center as u32),
        None => None,
        Some(Y4mChromaSiting::PalDv) => {
            return Err(Error::Layout(
                "Y4M PAL-DV chroma siting cannot share one position for both chroma planes.",
            ));
        }
    };
    let domain = SampleDomain {
        width: header.width,
        height: header.height,
        bit_depth: header.bit_depth,
        chroma: source::chroma(header.format),
        primaries: None,
        transfer: None,
        matrix: None,
        full_range: header.color_range.map(|range| range == Y4mColorRange::Full),
        chroma_position: chroma_position.map(|position| (position, position)),
        film_grain: grain == GrainPolicy::Apply,
    };
    let rate = match header.frame_rate {
        (0, 0) => None,
        (num, den) => Some(Rational { num, den }),
    };
    let mut geometry = Geometry::new(&domain, line.len() as u64, true, None)?;
    geometry.header_sha256 = header_sha256;
    Ok((domain, geometry, rate))
}

/// Compares the producer's grain policy with the decoder output variant.
/// A picture without signaled grain has the same samples under either policy.
pub(crate) fn check_pair(
    reference: SampleDomain,
    picture: &splot_decode::Picture,
) -> Result<(), &'static str> {
    use splot_decode::FilmGrainState;
    use studio_domain::compare::{Compatibility, sample_compatibility};

    let decoded = crate::inspect::compare::picture_domain(picture)
        .ok_or("Studio cannot read the sample domain of side B.")?;
    let decoded_grain = match picture.film_grain_state() {
        FilmGrainState::Applied => true,
        FilmGrainState::Pending => false,
        FilmGrainState::None => reference.film_grain,
    };
    match sample_compatibility(reference, decoded, reference.film_grain, decoded_grain) {
        Compatibility::Exact { .. } => Ok(()),
        Compatibility::Refused { .. } => {
            Err("The reference and the AV2 output have incompatible sample domains.")
        }
    }
}

fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        path.is_absolute()
            && matches!(
                path.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            )
    }
    #[cfg(not(windows))]
    path.is_absolute()
}

struct RecordDigests {
    records_per_group: u64,
    hashes: Vec<[u8; 32]>,
    // Only tagged Y4M needs an offset per group. These offsets use at most 512 KiB.
    offsets: Option<Vec<u64>>,
}

impl RecordDigests {
    fn new(max_frames: u64) -> Self {
        let records_per_group = max_frames.div_ceil(MAX_RECORD_GROUPS).max(1);
        Self {
            records_per_group,
            hashes: Vec::new(),
            offsets: None,
        }
    }

    fn range(&self, group: u64, frames: u64) -> Range<u64> {
        let first = group * self.records_per_group;
        let last = first + (frames - first).min(self.records_per_group);
        first..last
    }
}

enum RecordIndex {
    Groups(RecordDigests),
    Selected(Vec<SelectedRecord>),
}

#[derive(Clone, Copy)]
struct SelectedRecord {
    ordinal: u64,
    offset: u64,
    bytes: u64,
    digest: [u8; 32],
}

// A test read gate holds a reference or stream read at its first read, before it can end.
#[cfg(test)]
std::thread_local! {
    pub(crate) static REPORT_FIRST_PROGRESS: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

// Refuse a payload that cannot hold one record before the scan reads it.
fn record_payload(geometry: &Geometry, file_bytes: u64) -> Result<u64, Error> {
    match file_bytes.checked_sub(geometry.header_bytes) {
        None => Err(Error::Changed),
        Some(0) => Err(NO_FRAME),
        Some(payload) if payload < geometry.record_bytes() => Err(INCOMPLETE_FRAME),
        Some(payload) => Ok(payload),
    }
}

fn index_records(
    geometry: &Geometry,
    file_bytes: u64,
    buffer: &mut impl Read,
    row: &mut Vec<u8>,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(RecordDigests, u64), Error> {
    let payload = record_payload(geometry, file_bytes)?;
    let mut offset = geometry.header_bytes;
    let max_frames = payload / geometry.record_bytes();
    let mut records = RecordDigests::new(max_frames);
    let max_groups = usize::try_from(max_frames.div_ceil(records.records_per_group))
        .map_err(|_| Error::Changed)?;
    let mut frames = 0;
    let mut sent = Instant::now();
    while offset < file_bytes {
        let start = offset;
        // This hash sees the same bytes as the full-file hash, after buffering.
        let mut record = HashReader::new(&mut *buffer);
        for _ in 0..records.records_per_group {
            let bytes = geometry.read_record(
                &mut record,
                frames,
                file_bytes - offset,
                row,
                None,
                cancelled,
            )?;
            offset += bytes;
            frames += 1;
            #[cfg(test)]
            let report_first = REPORT_FIRST_PROGRESS.replace(false);
            #[cfg(not(test))]
            let report_first = false;
            if report_first || sent.elapsed() >= Duration::from_millis(200) {
                progress(offset, file_bytes);
                sent = Instant::now();
            }
            if offset == file_bytes {
                break;
            }
        }
        // Reconstruct earlier group offsets when the first tagged group ends.
        if offset != geometry.offset(frames) {
            let group = records.hashes.len() as u64;
            let starts = records.offsets.get_or_insert_with(|| {
                let mut starts = Vec::with_capacity(max_groups);
                starts.extend(
                    (0..group).map(|group| geometry.offset(group * records.records_per_group)),
                );
                starts
            });
            starts.push(start);
        }
        records.hashes.push(record.finish_bytes().0);
    }
    Ok((records, frames))
}

// The whole-file hash sees the same bytes as these records. Keep only the
// requested digests and offsets. The index is at most 56 MiB per measurement.
fn index_selected_records(
    geometry: &Geometry,
    file_bytes: u64,
    buffer: &mut impl Read,
    row: &mut Vec<u8>,
    cancelled: &dyn Fn() -> bool,
    ordinals: &mut dyn Iterator<Item = u64>,
    maximum: u64,
) -> Result<(Vec<SelectedRecord>, u64), Error> {
    record_payload(geometry, file_bytes)?;
    let mut ordinals = ordinals.peekable();
    let mut records = Vec::new();
    let mut offset = geometry.header_bytes;
    let mut frames = 0;
    while offset < file_bytes {
        let remaining = file_bytes - offset;
        let bytes = if ordinals.peek() == Some(&frames) {
            if records.len() as u64 >= maximum {
                return Err(Error::Layout("Select fewer reference outputs."));
            }
            ordinals.next();
            let mut record = HashReader::new(&mut *buffer);
            let bytes =
                geometry.read_record(&mut record, frames, remaining, row, None, cancelled)?;
            records.push(SelectedRecord {
                ordinal: frames,
                offset,
                bytes,
                digest: record.finish_bytes().0,
            });
            bytes
        } else {
            geometry.read_record(buffer, frames, remaining, row, None, cancelled)?
        };
        offset += bytes;
        frames += 1;
    }
    if let Some(ordinal) = ordinals.next() {
        return Err(Error::Ordinal(ordinal));
    }
    Ok((records, frames))
}

impl RecordIndex {
    fn build(
        geometry: &Geometry,
        file_bytes: u64,
        buffer: &mut impl Read,
        row: &mut Vec<u8>,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u64, u64),
        selected: Option<&mut dyn Iterator<Item = u64>>,
    ) -> Result<(Self, u64), Error> {
        if let Some(ordinals) = selected {
            let (records, frames) = index_selected_records(
                geometry,
                file_bytes,
                buffer,
                row,
                cancelled,
                ordinals,
                MAX_METRIC_PAIRS,
            )?;
            Ok((Self::Selected(records), frames))
        } else {
            let (records, frames) =
                index_records(geometry, file_bytes, buffer, row, cancelled, progress)?;
            Ok((Self::Groups(records), frames))
        }
    }
}

/// The parts of the reference descriptor that can be checked without opening a file.
pub(crate) struct Input {
    path: PathBuf,
    grain: GrainPolicy,
    raw_layout: Option<(SampleDomain, Geometry, Option<Rational>, u64)>,
}

impl Input {
    pub(crate) fn new(reference: &ExternalReference) -> Result<Self, Error> {
        let path = reference.path.to_path_buf().map_err(|_| Error::Path)?;
        if !local_path(&path) {
            return Err(Error::Path);
        }
        let raw_layout = match &reference.format {
            ReferenceFormat::Raw(layout) => Some(raw(layout, reference.grain)?),
            ReferenceFormat::Y4m => None,
        };
        Ok(Self {
            path,
            grain: reference.grain,
            raw_layout,
        })
    }
}

fn accepted(error: source::Accepted) -> Error {
    match error {
        source::Accepted::Changed => Error::Changed,
        source::Accepted::Unreadable(error) => Error::Read(error),
    }
}

/// Opens the reference file at `path`. An accepted file, with an `expected`
/// fingerprint, follows [`source::open_accepted`]. Windows does not open a
/// directory, so the path also tells a new file of another type.
fn open_reference(
    path: &Path,
    expected: Option<SourceFingerprint>,
) -> Result<(File, std::fs::Metadata), Error> {
    if let Some(expected) = expected {
        return source::open_accepted(path, expected, source::open_verified).map_err(accepted);
    }
    let file = source::open_verified(path).map_err(|error| {
        if std::fs::metadata(path).is_ok_and(|metadata| !metadata.is_file()) {
            Error::FileType
        } else {
            Error::Read(error)
        }
    })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(Error::FileType);
    }
    Ok((file, metadata))
}

/// A reference file that opened and then was refused. Its bytes gave no
/// reader, but the caller can still see that the file changed later.
pub(crate) struct Opened {
    file: File,
    path: PathBuf,
    id: FileId,
    stamp: FileChangeStamp,
    fingerprint: SourceFingerprint,
}

impl Opened {
    pub(crate) fn unchanged(&self) -> Result<(), Error> {
        source::verified_file(
            &self.path,
            &self.id,
            self.fingerprint,
            &self.file,
            self.stamp,
        )
        .map_err(accepted)
    }
}

pub(crate) struct Reader {
    file: Option<File>,
    path: PathBuf,
    id: FileId,
    stamp: FileChangeStamp,
    fingerprint: SourceFingerprint,
    digest: SourceDigest,
    domain: SampleDomain,
    geometry: Geometry,
    records: RecordIndex,
    proof_pages: VecDeque<Vec<SelectedRecord>>,
    rate: Option<Rational>,
    frames: u64,
    row: Vec<u8>,
}

impl Reader {
    pub(crate) fn open(
        reference: &ExternalReference,
        expected: Option<(SourceFingerprint, &SourceDigest)>,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Self, Error> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        Self::open_indexed(
            Input::new(reference)?,
            expected,
            None,
            cancelled,
            progress,
            None,
            |_| Ok(()),
        )
        .map_err(|(error, _)| error)
    }

    /// A refusal comes with the file, if it opened: the measurement checks
    /// the file again after its last read of the other side.
    pub(crate) fn open_for_measurement(
        reference: Input,
        expected: (SourceFingerprint, &SourceDigest),
        y4m_header_proof: Option<[u8; 32]>,
        cancelled: &dyn Fn() -> bool,
        ordinals: &mut dyn Iterator<Item = u64>,
        accepts_layout: impl Fn(SampleDomain) -> bool,
    ) -> Result<Self, (Error, Option<Box<Opened>>)> {
        Self::open_indexed(
            reference,
            Some(expected),
            y4m_header_proof,
            cancelled,
            &mut |_, _| {},
            Some(ordinals),
            |domain| {
                accepts_layout(domain)
                    .then_some(())
                    .ok_or(Error::MeasurementLayout)
            },
        )
    }

    fn open_indexed(
        reference: Input,
        expected: Option<(SourceFingerprint, &SourceDigest)>,
        y4m_header_proof: Option<[u8; 32]>,
        cancelled: &dyn Fn() -> bool,
        progress: &mut dyn FnMut(u64, u64),
        selected: Option<&mut dyn Iterator<Item = u64>>,
        check_layout: impl Fn(SampleDomain) -> Result<(), Error>,
    ) -> Result<Self, (Error, Option<Box<Opened>>)> {
        let unopened = |error| (error, None);
        if cancelled() {
            return Err(unopened(Error::Cancelled));
        }
        let Input {
            path,
            grain,
            raw_layout,
        } = reference;
        if let Some(parsed) = &raw_layout {
            check_layout(parsed.0).map_err(unopened)?;
        }
        let (file, metadata) =
            open_reference(&path, expected.map(|(expected, _)| expected)).map_err(unopened)?;
        let id = FileId::of_file(&file, &path).map_err(|error| unopened(error.into()))?;
        let mut opened = Opened {
            file,
            path,
            id,
            stamp: FileChangeStamp::of(&metadata),
            fingerprint: SourceFingerprint::of(&metadata),
        };
        let fingerprint = opened.fingerprint;
        let mut row = Vec::new();
        // A refusal after this line leaves the file with the caller.
        let indexed: Result<_, Error> = (|| {
            if let Some((_, _, _, size)) = &raw_layout
                && *size != fingerprint.len
            {
                return Err(Error::Layout(
                    "The file length does not match the reference layout. Check the frame count and strides.",
                ));
            }
            let expected = expected.map(|(_, digest)| digest);
            let mut hashed = HashReader::new(Checked::new(
                (&mut opened.file).take(fingerprint.len),
                cancelled,
            ));
            let mut buffer = BufReader::new(&mut hashed);
            let parsed: Result<_, Error> = (|| {
                let (domain, geometry, rate) = if let Some((domain, geometry, rate, _)) = raw_layout
                {
                    (domain, geometry, rate)
                } else {
                    let expected_header = expected.zip(y4m_header_proof);
                    let parsed = y4m(&mut buffer, grain, expected_header)?;
                    check_layout(parsed.0)?;
                    parsed
                };
                let (records, frames) = RecordIndex::build(
                    &geometry,
                    fingerprint.len,
                    &mut buffer,
                    &mut row,
                    cancelled,
                    progress,
                    selected,
                )?;
                Ok((domain, geometry, records, rate, frames))
            })();
            let header_refusal = y4m_header_proof.is_some()
                && matches!(parsed, Err(Error::MeasurementLayout | Error::Changed));
            let rest = if parsed.is_err() && !header_refusal && expected.is_some() && !cancelled() {
                // A changed file can fail layout validation before its digest is complete.
                io::copy(&mut buffer, &mut io::sink())
            } else {
                Ok(0)
            };
            let digest = hashed.finish();
            let parts = settle(
                opened.unchanged(),
                cancelled(),
                rest,
                header_refusal || expected.is_none_or(|want| *want == digest),
                parsed,
            )?;
            if digest.bytes != fingerprint.len {
                return Err(Error::Changed);
            }
            Ok((digest, parts))
        })();
        match indexed {
            Ok((digest, (domain, geometry, records, rate, frames))) => Ok(Self {
                file: Some(opened.file),
                path: opened.path,
                id: opened.id,
                stamp: opened.stamp,
                fingerprint,
                digest,
                domain,
                geometry,
                records,
                proof_pages: VecDeque::new(),
                rate,
                frames,
                row,
            }),
            Err(error) => Err((error, Some(Box::new(opened)))),
        }
    }

    pub(crate) fn facts(&self) -> SideFacts {
        SideFacts {
            y4m_header_proof: self
                .geometry
                .marker
                .then(|| header_proof(&self.digest, self.geometry.header_sha256)),
            fingerprint: self.fingerprint,
            digest: Some(self.digest.clone()),
            outputs: Some(self.frames),
            domain: Some(self.domain),
            clock: self.rate.map_or(Clock::Absent, Clock::constant),
            operating_points: Vec::new(),
            file: None,
        }
    }

    pub(crate) const fn domain(&self) -> SampleDomain {
        self.domain
    }

    pub(crate) const fn format(&self) -> PictureFormat {
        self.geometry.format
    }

    pub(crate) const fn frames(&self) -> u64 {
        self.frames
    }

    pub(crate) fn time(&self, ordinal: u64) -> Option<MediaTime> {
        let rate = self.rate?;
        Some(MediaTime {
            num: ordinal.checked_mul(u64::from(rate.den))?,
            den: u64::from(rate.num),
        })
    }

    pub(crate) fn second(&self) -> u64 {
        self.rate.map_or(0, |rate| u64::from(rate.num / rate.den))
    }

    /// Releases the handle while the preview worker has no active request.
    pub(crate) fn release(&mut self) {
        self.file = None;
    }

    #[cfg(test)]
    pub(crate) const fn has_open_file(&self) -> bool {
        self.file.is_some()
    }

    /// Reopens the file for a request. Each used record still needs authentication.
    pub(crate) fn resume(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
        let result = self.reopen(cancelled);
        self.discard_changed_proofs(&result);
        result
    }

    fn reopen(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if self.file.is_none() {
            let (file, _) = open_reference(&self.path, Some(self.fingerprint))?;
            if FileId::of_file(&file, &self.path)? != self.id {
                return Err(Error::Changed);
            }
            self.file = Some(file);
        }
        self.unchanged()?;
        self.verify_header(cancelled)
    }

    pub(crate) fn unchanged(&self) -> Result<(), Error> {
        match &self.file {
            Some(file) => {
                source::verified_file(&self.path, &self.id, self.fingerprint, file, self.stamp)
            }
            // A released reader has no handle. The path must still name the
            // verified file; the next resume checks its bytes again.
            None => source::same_file(&self.path, &self.id, self.fingerprint),
        }
        .map_err(accepted)
    }

    fn verify_header(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
        let len = self.geometry.header_bytes;
        if len == 0 {
            return Ok(());
        }
        let file = self.file.as_mut().ok_or(Error::Changed)?;
        file.seek(SeekFrom::Start(0))?;
        let mut hashed = HashReader::new(Checked::new(file.take(len), cancelled));
        let read = io::copy(&mut hashed, &mut io::sink());
        let found = hashed.finish_bytes();
        settle(
            self.unchanged(),
            cancelled(),
            read,
            found == (self.geometry.header_sha256, len),
            Ok(()),
        )
    }

    /// Checks the byte range that authorizes a cached picture or sample.
    pub(crate) fn verify_record(
        &mut self,
        ordinal: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        self.read_picture_record(ordinal, None, cancelled)
    }

    fn groups(&self) -> Result<&RecordDigests, Error> {
        match &self.records {
            RecordIndex::Groups(groups) => Ok(groups),
            RecordIndex::Selected(_) => Err(Error::Changed),
        }
    }

    fn group_span(&self, group: u64) -> Result<Range<u64>, Error> {
        let groups = self.groups()?;
        if let Some(offsets) = &groups.offsets {
            let index = usize::try_from(group).map_err(|_| Error::Changed)?;
            let start = *offsets.get(index).ok_or(Error::Changed)?;
            let end = offsets
                .get(index + 1)
                .copied()
                .unwrap_or(self.fingerprint.len);
            Ok(start..end)
        } else {
            let ordinals = groups.range(group, self.frames);
            Ok(self.geometry.offset(ordinals.start)..self.geometry.offset(ordinals.end))
        }
    }

    fn read_picture_record(
        &mut self,
        ordinal: u64,
        output: Option<&mut [Vec<u16>; 3]>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        let result = self.authenticate_picture_record(ordinal, output, cancelled);
        self.discard_changed_proofs(&result);
        result
    }

    fn discard_changed_proofs(&mut self, result: &Result<(), Error>) {
        if matches!(result, Err(Error::Changed)) {
            self.proof_pages.clear();
        }
    }

    fn authenticate_picture_record(
        &mut self,
        ordinal: u64,
        mut output: Option<&mut [Vec<u16>; 3]>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        if ordinal >= self.frames {
            return Err(Error::Ordinal(ordinal));
        }
        self.unchanged()?;
        self.verify_header(cancelled)?;
        if let Some(record) = self.proof_pages.iter().rev().find_map(|page| {
            let at = usize::try_from(ordinal.checked_sub(page.first()?.ordinal)?).ok()?;
            page.get(at).copied()
        }) {
            return self.read_selected_record(record, output, cancelled);
        }

        let groups = self.groups()?;
        let tagged = groups.offsets.is_some();
        let group = ordinal / groups.records_per_group;
        let range = groups.range(group, self.frames);
        let span = self.group_span(group)?;
        let length = span.end - span.start;
        let group_index = usize::try_from(group).map_err(|_| Error::Changed)?;
        let hash = *groups.hashes.get(group_index).ok_or(Error::Changed)?;
        if range.end - range.start == 1 {
            let record = SelectedRecord {
                ordinal,
                offset: span.start,
                bytes: length,
                digest: hash,
            };
            return self.read_selected_record(record, output, cancelled);
        }

        let file = self.file.as_mut().ok_or(Error::Changed)?;
        file.seek(SeekFrom::Start(span.start))?;
        let mut group = HashReader::new(BufReader::new(Checked::new(file.take(length), cancelled)));
        // A page miss must still authenticate the coarse group. For large
        // groups keep only the page that contains the requested ordinal.
        let cap = RECORDS_PER_PAGE as u64;
        let start = range.start + (ordinal - range.start) / cap * cap;
        let count = (range.end - start).min(cap);
        let mut records = Vec::with_capacity(usize::try_from(count).map_err(|_| Error::Changed)?);
        let parsed = (|| {
            let mut offset = span.start;
            if tagged {
                for _ in range.start..start {
                    offset += self.geometry.skip_record(&mut group, &mut self.row)?;
                }
            } else {
                let prefix = self.geometry.record_bytes() * (start - range.start);
                offset += io::copy(&mut (&mut group).take(prefix), &mut io::sink())?;
            }
            for at in start..start + count {
                let mut record = HashReader::new(&mut group);
                let bytes = if at == ordinal && output.is_some() {
                    self.geometry.read_record(
                        &mut record,
                        at,
                        span.end - offset,
                        &mut self.row,
                        output.take(),
                        cancelled,
                    )?
                } else {
                    self.geometry.skip_record(&mut record, &mut self.row)?
                };
                records.push(SelectedRecord {
                    ordinal: at,
                    offset,
                    bytes,
                    digest: record.finish_bytes().0,
                });
                offset += bytes;
            }
            Ok::<(), Error>(())
        })();
        let rest = io::copy(&mut group, &mut io::sink());
        let found = group.finish_bytes();
        // Never keep record proofs from a group with different bytes.
        settle(
            self.unchanged(),
            cancelled(),
            rest,
            found == (hash, length),
            parsed,
        )?;
        if self.proof_pages.len() == PROOF_PAGES {
            self.proof_pages.pop_front();
        }
        self.proof_pages.push_back(records);
        Ok(())
    }

    pub(crate) fn read_at(
        &mut self,
        ordinal: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<[Vec<u16>; 3], Error> {
        let mut planes = std::array::from_fn(|_| Vec::new());
        self.read_picture_record(ordinal, Some(&mut planes), cancelled)?;
        Ok(planes)
    }

    /// Reads a selected record and verifies the exact bytes used for samples.
    pub(crate) fn read_measurement_at(
        &mut self,
        ordinal: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<[Vec<u16>; 3], Error> {
        if cancelled() {
            return Err(Error::Cancelled);
        }
        let RecordIndex::Selected(records) = &self.records else {
            return Err(Error::Ordinal(ordinal));
        };
        let index = records
            .binary_search_by_key(&ordinal, |record| record.ordinal)
            .map_err(|_| Error::Ordinal(ordinal))?;
        let record = records[index];
        self.unchanged()?;
        let mut planes = std::array::from_fn(|_| Vec::new());
        self.read_selected_record(record, Some(&mut planes), cancelled)?;
        Ok(planes)
    }

    fn read_selected_record(
        &mut self,
        record: SelectedRecord,
        output: Option<&mut [Vec<u16>; 3]>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        let file = self.file.as_mut().ok_or(Error::Changed)?;
        file.seek(SeekFrom::Start(record.offset))?;
        let mut hashed = HashReader::new(BufReader::new(Checked::new(
            file.take(record.bytes),
            cancelled,
        )));
        let parsed = if output.is_some() {
            self.geometry
                .read_record(
                    &mut hashed,
                    record.ordinal,
                    record.bytes,
                    &mut self.row,
                    output,
                    cancelled,
                )
                .map(|_| ())
        } else {
            Ok(())
        };
        // A changed frame can fail parsing. Authenticate its complete bytes
        // before reporting a layout or sample error.
        let rest = io::copy(&mut hashed, &mut io::sink());
        let found = hashed.finish_bytes();
        settle(
            self.unchanged(),
            cancelled(),
            rest,
            found == (record.digest, record.bytes),
            parsed,
        )
    }

    /// Checks every byte before a measurement or scan publishes trusted evidence.
    pub(crate) fn verify_contents(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), Error> {
        self.unchanged()?;
        let file = self.file.as_mut().ok_or(Error::Changed)?;
        file.seek(SeekFrom::Start(0))?;
        let length = self.fingerprint.len;
        let mut hashed = HashReader::new(Checked::new(file.take(length), cancelled));
        let read = io::copy(&mut hashed, &mut io::sink());
        let digest = hashed.finish();
        settle(
            self.unchanged(),
            cancelled(),
            read,
            digest == self.digest,
            Ok(()),
        )
    }
}

/// Ends every hashed reference read in one order. A changed file wins over
/// a stop, a stop over a read error, and different bytes over a file that
/// cannot be inspected and over the parse result, because a changed file
/// can fail to parse. A change that the parse found, such as another Y4M
/// header, is a changed file.
fn settle<T>(
    unchanged: Result<(), Error>,
    cancelled: bool,
    read: io::Result<u64>,
    same_bytes: bool,
    parsed: Result<T, Error>,
) -> Result<T, Error> {
    if matches!(unchanged, Err(Error::Changed)) || matches!(parsed, Err(Error::Changed)) {
        return Err(Error::Changed);
    }
    if cancelled {
        return Err(Error::Cancelled);
    }
    read?;
    if !same_bytes {
        return Err(Error::Changed);
    }
    unchanged?;
    parsed
}

// Model a write that the operating system did not report. Keep the original record digests.
#[cfg(test)]
pub(crate) fn replace_bytes(
    reader: &mut Reader,
    offset: u64,
    bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;

    reader.release();
    let before = std::fs::metadata(&reader.path)?.modified()?;
    let mut writer = File::options().write(true).open(&reader.path)?;
    writer.seek(SeekFrom::Start(offset))?;
    writer.write_all(bytes)?;
    writer.set_modified(before)?;
    drop(writer);
    reader.stamp = FileChangeStamp::of(&std::fs::metadata(&reader.path)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Cursor;

    use studio_domain::compare::ReferenceEndianness;
    use studio_domain::job::WirePath;

    use super::*;

    #[test]
    fn refuses_nonlocal_reference_paths() {
        for path in ["samples.yuv", "https://example.test/samples.yuv"] {
            assert!(!local_path(Path::new(path)));
        }
        #[cfg(windows)]
        for path in [
            r"\\server\share\samples.yuv",
            r"\\?\UNC\server\share\samples.yuv",
            r"\\.\PhysicalDrive0",
        ] {
            assert!(!local_path(Path::new(path)));
        }
    }

    #[test]
    fn refuses_ambiguous_y4m_layouts() {
        for header in [
            "W2 H2 F24:1 Ip",
            "W2 H2 F24:1 C420",
            "W2 H2 F24:1 It C420",
            "W2 H2 F24:1 Ip C420 C444",
            "W2 H2 F24:1 Ip C420 XYSCSS=420P10",
            "W2 H2 F24:1 Ip C420jpeg XYSCSS=420P10",
            "W2 H2 F24:1 Ip C420jpeg XYSCSS=420MPEG2",
            "W2 H2 F24:1 Ip C420 XYSCSS=422P8",
            "W2 H2 F24:1 Ip A8:9 C420",
            "W2 H2 F24:1 Ip A0:1 C420",
            "W2 H2 F24:1 Ip C420 XCOLORRANGE=FULL XCOLORRANGE=LIMITED",
            "W2 H2 F24:1 Ip C420 XCOLORRANGE=UNKNOWN",
            "W2 H2 F24:1 Ip C420 XYSCSS=420P8 XYSCSS=420P8",
            "W2 H2 F24:1 Ip C420 XYSCSS=INVALID",
            "W2 H2 F24:1 Ip C420 X",
            "W2 H2 F24:1 Ip C420 XNOTE=bad\tvalue",
            "W2 H2 F24:1 Ip C420 XNOTE=\u{00e9}",
            "W2 H2 F24:1 Ip C420paldv",
        ] {
            let bytes = format!("YUV4MPEG2 {header} XNOTE=ok\n");
            let result = y4m(&mut Cursor::new(bytes), GrainPolicy::Skip, None);
            assert!(result.is_err(), "{header}");
        }
    }

    #[test]
    fn y4m_preserves_declared_and_unknown_siting() -> Result<(), Error> {
        for (tags, position) in [
            ("C420jpeg XYSCSS=420JPEG", Some((1, 1))),
            ("XYSCSS=420JPEG", Some((1, 1))),
            // Only one tag of the pair declares a position.
            ("C420jpeg XYSCSS=420P8", Some((1, 1))),
            ("C420 XYSCSS=420MPEG2", Some((0, 0))),
            ("C420mpeg2", Some((0, 0))),
            ("C420", None),
            ("A0:0 C420 XYSCSS=420P8", None),
            ("A2:2 XYSCSS=420P8 C420", None),
            ("Cmono XYSCSS=MONO8", None),
            ("C420p10", None),
        ] {
            let header = format!("YUV4MPEG2 W2 H2 F30000:1001 Ip {tags}\n");
            let (domain, _, rate) = y4m(&mut Cursor::new(header), GrainPolicy::Skip, None)?;
            assert_eq!(domain.chroma_position, position, "{tags}");
            assert_eq!(domain.matrix, None);
            assert_eq!(domain.full_range, None);
            assert_eq!(
                rate,
                Some(Rational {
                    num: 30_000,
                    den: 1001
                })
            );
        }
        Ok(())
    }

    const RAW_10_BIT_LAYOUT: &str = r#"{
            "width": 3, "height": 1,
            "sample_format": {"bit_depth": 10, "chroma": "monochrome"},
            "storage_bits": 16, "endianness": "little",
            "planes": [{"name": "y", "width": 3, "height": 1, "row_bytes": 8}],
            "frame_bytes": 8, "frames": 2, "frame_rate": null,
            "primaries": null, "transfer": null, "matrix": null,
            "full_range": null, "chroma_position": null
        }"#;

    #[test]
    fn raw_stride_cancellation_and_exact_words() -> Result<(), Box<dyn std::error::Error>> {
        let json = RAW_10_BIT_LAYOUT;
        assert!(
            serde_json::from_str::<RawReferenceLayout>(&json.replace("\"full_range\": null, ", ""))
                .is_err()
        );
        let extra_format_field = json.replace(
            r#""chroma": "monochrome""#,
            r#""chroma": "monochrome", "packing": "msb""#,
        );
        assert!(serde_json::from_str::<RawReferenceLayout>(&extra_format_field).is_err());
        let extra_rate_field = json.replace(
            r#""frame_rate": null"#,
            r#""frame_rate": {"num": 24, "den": 1, "start": 10}"#,
        );
        assert!(serde_json::from_str::<RawReferenceLayout>(&extra_rate_field).is_err());
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("samples.yuv");
        std::fs::write(
            &path,
            [1, 0, 0, 1, 255, 3, 255, 255, 7, 0, 1, 1, 1, 2, 255, 255],
        )?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(serde_json::from_str(json)?),
        };
        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        assert_eq!(reader.facts().clock, Clock::Absent);
        assert_eq!(
            reader.read_at(1, &|| false)?,
            [vec![7, 257, 513], vec![], vec![]]
        );
        assert_eq!(
            reader.read_at(0, &|| false)?,
            [vec![1, 256, 1023], vec![], vec![]]
        );
        assert!(matches!(
            reader.read_at(2, &|| false),
            Err(Error::Ordinal(2))
        ));
        assert!(matches!(reader.read_at(1, &|| true), Err(Error::Cancelled)));
        drop(reader);

        let ReferenceFormat::Raw(mut layout) = reference.format else {
            return Err("The test requires a raw descriptor.".into());
        };
        let stride = 2 * 1024 * 1024;
        layout.planes[0].row_bytes = stride;
        layout.frame_bytes = stride;
        layout.frames = 1;
        File::options().write(true).open(&path)?.set_len(stride)?;
        let reference = ExternalReference {
            format: ReferenceFormat::Raw(layout),
            ..reference
        };
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() >= 5
        };
        assert!(matches!(
            Reader::open(&reference, None, &cancelled, &mut |_, _| {}),
            Err(Error::Cancelled)
        ));
        Ok(())
    }

    #[test]
    fn preview_authenticates_the_requested_record_and_can_check_the_full_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("grouped.yuv");
        let mut layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        layout.frames = MAX_RECORD_GROUPS + 1;
        File::create_new(&path)?.set_len(layout.frames * layout.frame_bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(layout),
        };
        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        assert_eq!(reader.groups()?.records_per_group, 2);
        assert!(reader.groups()?.hashes.len() as u64 <= MAX_RECORD_GROUPS);
        assert_eq!(reader.read_at(0, &|| false)?[0], [0; 3]);
        replace_bytes(&mut reader, 16, &[1])?;
        reader.resume(&|| false)?;
        // Frame 2 is outside the active proof page.
        reader.verify_record(0, &|| false)?;
        assert_eq!(reader.read_at(0, &|| false)?[0], [0; 3]);
        assert!(matches!(
            reader.verify_contents(&|| false),
            Err(Error::Changed)
        ));

        // The page can authorize either frame. The warm check reads only the named frame.
        replace_bytes(&mut reader, 8, &[1])?;
        reader.resume(&|| false)?;
        reader.verify_record(0, &|| false)?;
        assert_eq!(reader.read_at(0, &|| false)?[0], [0; 3]);
        assert!(matches!(reader.read_at(1, &|| false), Err(Error::Changed)));
        assert!(reader.proof_pages.is_empty());

        // Restore the neighbor so the first frame can populate the page again.
        replace_bytes(&mut reader, 8, &[0])?;
        reader.resume(&|| false)?;
        reader.verify_record(1, &|| false)?;
        // The last two bytes of the first frame are raw row padding.
        replace_bytes(&mut reader, 7, &[1])?;
        reader.resume(&|| false)?;
        assert!(matches!(
            reader.verify_record(0, &|| false),
            Err(Error::Changed)
        ));
        Ok(())
    }

    #[test]
    fn adjacent_and_cached_tagged_frames_use_exact_proofs() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("grouped.y4m");
        let header = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\n";
        let first = b"FRAME XNOTE=one\n\x00\x00\x00\x00";
        let second = b"FRAME XNOTE=second\n\x01\x02\x03\x04";
        let mut bytes = header.to_vec();
        bytes.extend(first);
        let offset = bytes.len() as u64;
        bytes.extend(second);
        for _ in 1..MAX_RECORD_GROUPS {
            bytes.extend(b"FRAME\n\x00\x00\x00\x00");
        }
        std::fs::write(&path, bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        assert_eq!(reader.read_at(0, &|| false)?[0], [0; 4]);
        let record = reader.proof_pages[0][1];
        assert_eq!((record.offset, record.bytes), (offset, second.len() as u64));

        // Two short records occupy the same bytes as the first tagged record.
        let replacement = b"FRAME\nabcdFRAME\nwxyz";
        assert_eq!(replacement.len(), first.len());
        replace_bytes(&mut reader, header.len() as u64, replacement)?;
        reader.resume(&|| false)?;
        assert_eq!(reader.read_at(1, &|| false)?[0], [1, 2, 3, 4]);
        reader.verify_record(1, &|| false)?;
        assert!(matches!(
            reader.verify_contents(&|| false),
            Err(Error::Changed)
        ));
        let mut edited = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        assert_eq!(edited.frames(), reader.frames() + 1);
        assert_eq!(edited.read_at(1, &|| false)?[0], [119, 120, 121, 122]);
        assert_eq!(edited.read_at(2, &|| false)?[0], [1, 2, 3, 4]);
        drop(edited);
        assert!(matches!(
            reader.verify_record(1, &|| true),
            Err(Error::Cancelled)
        ));

        // A same-size edit in the selected marker changes no sample values.
        replace_bytes(&mut reader, offset + 12, b"S")?;
        reader.resume(&|| false)?;
        assert!(matches!(
            reader.verify_record(1, &|| false),
            Err(Error::Changed)
        ));
        assert!(reader.proof_pages.is_empty());
        replace_bytes(&mut reader, offset + 12, b"s")?;
        replace_bytes(&mut reader, header.len() as u64, first)?;
        reader.resume(&|| false)?;
        reader.verify_record(1, &|| false)?;
        replace_bytes(&mut reader, offset + record.bytes - 1, &[5])?;
        reader.resume(&|| false)?;
        assert!(matches!(reader.read_at(1, &|| false), Err(Error::Changed)));
        Ok(())
    }

    #[test]
    fn large_groups_keep_only_bounded_pages_from_authenticated_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("grouped.yuv");
        let mut layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        layout.frames = (3 * RECORDS_PER_PAGE) as u64;
        let bytes = vec![0; usize::try_from(layout.frames * layout.frame_bytes)?];
        std::fs::write(&path, &bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(layout),
        };
        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        reader.records = RecordIndex::Groups(RecordDigests {
            records_per_group: reader.frames(),
            hashes: vec![Sha256::digest(&bytes).into()],
            offsets: None,
        });
        let page = RECORDS_PER_PAGE as u64;
        reader.verify_record(0, &|| false)?;
        reader.release();
        reader.resume(&|| false)?;
        reader.verify_record(page + 1, &|| false)?;
        assert_eq!(reader.proof_pages.len(), PROOF_PAGES);
        assert!(
            reader
                .proof_pages
                .iter()
                .all(|proof| proof.len() == RECORDS_PER_PAGE)
        );
        reader.verify_record(page * 2, &|| false)?;
        assert_eq!(reader.proof_pages[0][0].ordinal, page);
        assert_eq!(reader.proof_pages[1][0].ordinal, page * 2);

        let cancelled = Cell::new(0);
        let stop = || {
            cancelled.set(cancelled.get() + 1);
            cancelled.get() >= 4
        };
        assert!(matches!(
            reader.verify_record(0, &stop),
            Err(Error::Cancelled)
        ));
        assert_eq!(reader.proof_pages[0][0].ordinal, page);
        assert_eq!(reader.proof_pages[1][0].ordinal, page * 2);

        // A replacement with identical bytes cannot inherit the proof pages.
        reader.release();
        std::fs::rename(&path, directory.path().join("original.yuv"))?;
        std::fs::write(&path, &bytes)?;
        assert!(matches!(reader.resume(&|| false), Err(Error::Changed)));
        assert!(reader.proof_pages.is_empty());
        Ok(())
    }

    #[test]
    fn measurement_authenticates_selected_records_across_groups()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("selected.yuv");
        let mut layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        layout.frames = MAX_RECORD_GROUPS + 1;
        File::create_new(&path)?.set_len(layout.frames * layout.frame_bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(layout),
        };
        let facts = Reader::open(&reference, None, &|| false, &mut |_, _| {})?.facts();
        let expected = (
            facts.fingerprint,
            facts.digest.as_ref().ok_or("Expected a digest.")?,
        );
        let mut reader = Reader::open_for_measurement(
            Input::new(&reference)?,
            expected,
            None,
            &|| false,
            &mut [0, 2, MAX_RECORD_GROUPS].into_iter(),
            |_| true,
        )
        .map_err(|(error, _)| error)?;
        let RecordIndex::Selected(records) = &reader.records else {
            return Err("Expected selected records.".into());
        };
        assert_eq!(records.len(), 3);
        assert!(matches!(
            reader.read_measurement_at(1, &|| false),
            Err(Error::Ordinal(1))
        ));

        // A write in the first group cannot affect a selected frame in it.
        // Final verification must still detect the change.
        replace_bytes(&mut reader, 8, &[1])?;
        reader.resume(&|| false)?;
        for ordinal in [0, 2, MAX_RECORD_GROUPS] {
            assert_eq!(reader.read_measurement_at(ordinal, &|| false)?[0], [0; 3]);
        }
        assert!(matches!(
            reader.verify_contents(&|| false),
            Err(Error::Changed)
        ));
        Ok(())
    }

    /// A payload that the scan must not read.
    struct Unread;

    impl Read for Unread {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("The scan read the payload."))
        }
    }

    /// The first record is complete. The FRAME line of the second record has
    /// a tag, and its rows are one byte short. The scan refuses the record
    /// after the FRAME line. It does not read the rows.
    #[test]
    fn a_short_later_tagged_record_is_refused_after_its_frame_line()
    -> Result<(), Box<dyn std::error::Error>> {
        let layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        let (_, geometry, _, _) = raw(&layout, GrainPolicy::Skip)?;
        let geometry = Geometry {
            header_bytes: 27,
            marker: true,
            ..geometry
        };
        let mut lines = b"FRAME\n".to_vec();
        lines.resize(lines.len() + usize::try_from(geometry.frame_bytes)?, 0);
        lines.extend_from_slice(b"FRAME XNOTE=a\n");
        let file_bytes = geometry.header_bytes + lines.len() as u64 + geometry.frame_bytes - 1;
        let mut row = Vec::new();
        let all = index_records(
            &geometry,
            file_bytes,
            &mut Cursor::new(&lines).chain(Unread),
            &mut row,
            &|| false,
            &mut |_, _| {},
        );
        let selected = index_selected_records(
            &geometry,
            file_bytes,
            &mut Cursor::new(&lines).chain(Unread),
            &mut row,
            &|| false,
            &mut [0, 1].into_iter(),
            2,
        );
        let expected = Some(INCOMPLETE_FRAME.to_string());
        assert_eq!(all.err().map(|e| e.to_string()), expected);
        assert_eq!(selected.err().map(|e| e.to_string()), expected);
        Ok(())
    }

    #[test]
    fn a_payload_shorter_than_one_record_is_refused_before_the_scan()
    -> Result<(), Box<dyn std::error::Error>> {
        let layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        let (_, geometry, _, _) = raw(&layout, GrainPolicy::Skip)?;
        let geometry = Geometry {
            header_bytes: 27,
            marker: true,
            ..geometry
        };
        let mut row = Vec::new();
        // A header-only file and a single frame that is one byte short.
        for (file_bytes, expected) in [
            (geometry.offset(0), NO_FRAME),
            (geometry.offset(1) - 1, INCOMPLETE_FRAME),
        ] {
            let all = index_records(
                &geometry,
                file_bytes,
                &mut Unread,
                &mut row,
                &|| false,
                &mut |_, _| {},
            );
            let selected = index_selected_records(
                &geometry,
                file_bytes,
                &mut Unread,
                &mut row,
                &|| false,
                &mut [0].into_iter(),
                1,
            );
            assert_eq!(all.err().map(|e| e.to_string()), Some(expected.to_string()));
            assert_eq!(
                selected.err().map(|e| e.to_string()),
                Some(expected.to_string())
            );
        }
        Ok(())
    }

    #[test]
    fn measurement_index_checks_the_selection_limit_and_cancellation()
    -> Result<(), Box<dyn std::error::Error>> {
        let layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        let (_, geometry, _, _) = raw(&layout, GrainPolicy::Skip)?;
        let mut row = Vec::new();
        let data = [0; 16];
        let index = |row: &mut Vec<u8>, cancelled: &dyn Fn() -> bool, maximum| {
            index_selected_records(
                &geometry,
                16,
                &mut Cursor::new(data),
                row,
                cancelled,
                &mut [0, 1].into_iter(),
                maximum,
            )
        };
        assert!(matches!(
            index(&mut row, &|| false, 1),
            Err(Error::Layout(_))
        ));
        let calls = Cell::new(0);
        let cancel_second = || {
            calls.set(calls.get() + 1);
            calls.get() == 2
        };
        assert!(matches!(
            index(&mut row, &cancel_second, 2),
            Err(Error::Cancelled)
        ));
        assert_eq!(index(&mut row, &|| false, 2)?.0.len(), 2);
        Ok(())
    }

    #[test]
    fn measurement_rejects_changed_tags_in_a_selected_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("selected.y4m");
        let prefix =
            b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME XNOTE=unselected\n\x01\x02\x03\x04FRAME XNOTE=";
        let mut bytes = prefix.to_vec();
        bytes.extend_from_slice(b"old\n\x05\x06\x07\x08FRAME\n\x09\x0a\x0b\x0c");
        std::fs::write(&path, bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let facts = Reader::open(&reference, None, &|| false, &mut |_, _| {})?.facts();
        let expected = (
            facts.fingerprint,
            facts.digest.as_ref().ok_or("Expected a digest.")?,
        );
        let mut reader = Reader::open_for_measurement(
            Input::new(&reference)?,
            expected,
            None,
            &|| false,
            &mut [1, 2].into_iter(),
            |_| true,
        )
        .map_err(|(error, _)| error)?;
        let mut unchanged = Reader::open_for_measurement(
            Input::new(&reference)?,
            expected,
            None,
            &|| false,
            &mut [1, 2].into_iter(),
            |_| true,
        )
        .map_err(|(error, _)| error)?;
        assert_eq!(
            unchanged.read_measurement_at(1, &|| false)?[0],
            [5, 6, 7, 8]
        );
        assert_eq!(
            unchanged.read_measurement_at(2, &|| false)?[0],
            [9, 10, 11, 12]
        );
        drop(unchanged);

        replace_bytes(&mut reader, prefix.len() as u64, b"new")?;
        reader.resume(&|| false)?;
        assert!(matches!(
            reader.read_measurement_at(1, &|| false),
            Err(Error::Changed)
        ));
        Ok(())
    }

    #[test]
    fn locates_and_authenticates_tagged_y4m_records() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("tagged.y4m");
        let header = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono XNOTE=yes XYSCSS=MONO8 XCOLORRANGE=FULL\n";
        let mut bytes = header.to_vec();
        bytes.extend_from_slice(b"FRAME\n\x01\x02\x03\x04");
        bytes.extend_from_slice(b"FRAME\n\x05\x06\x07\x08");
        let tag_value = bytes.len() + b"FRAME XNOTE=".len();
        bytes.extend_from_slice(b"FRAME XNOTE=ok\n\x09\x0a\x0b\x0c");
        bytes.extend_from_slice(b"FRAME XNOTE=another XTAKE=2\n\x0d\x0e\x0f\x10");
        for _ in 4..=MAX_RECORD_GROUPS {
            bytes.extend_from_slice(b"FRAME\n\x00\x00\x00\x00");
        }
        std::fs::write(&path, bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };

        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        assert_eq!(reader.frames(), MAX_RECORD_GROUPS + 1);
        assert_eq!(reader.domain().full_range, Some(true));
        assert!(reader.groups()?.hashes.len() as u64 <= MAX_RECORD_GROUPS);
        assert_eq!(reader.groups()?.records_per_group, 2);
        assert_eq!(reader.read_at(3, &|| false)?[0], [13, 14, 15, 16]);
        assert_eq!(reader.read_at(2, &|| false)?[0], [9, 10, 11, 12]);
        assert_eq!(reader.read_at(0, &|| false)?[0], [1, 2, 3, 4]);

        replace_bytes(&mut reader, tag_value as u64, b"no")?;
        reader.resume(&|| false)?;
        assert_eq!(reader.read_at(1, &|| false)?[0], [5, 6, 7, 8]);
        reader.verify_record(3, &|| false)?;
        assert!(matches!(
            reader.verify_record(2, &|| false),
            Err(Error::Changed)
        ));
        // A fresh page cannot authenticate a changed group.
        assert!(matches!(reader.read_at(3, &|| false), Err(Error::Changed)));
        let stream_note = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono XNOTE=".len();
        replace_bytes(&mut reader, stream_note as u64, b"new")?;
        assert!(matches!(reader.resume(&|| false), Err(Error::Changed)));
        Ok(())
    }

    #[test]
    fn distinguishes_unsupported_y4m_frame_tags_from_truncation()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("bad-frame.y4m");
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let header = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\n";
        for frame in [
            b"FRAME Itii\n\x01\x02\x03\x04".as_slice(),
            b"FRAME XYSCSS=420P8\n\x01\x02\x03\x04",
            b"FRAME XCOLORRANGE=FULL\n\x01\x02\x03\x04",
        ] {
            std::fs::write(&path, [header.as_slice(), frame].concat())?;
            assert!(matches!(
                Reader::open(&reference, None, &|| false, &mut |_, _| {}),
                Err(Error::Layout(message)) if message.contains("preserve the sample layout")
            ));
        }
        for frame in [
            b"FRAME XNOTE=ok".as_slice(),
            b"FRAME XNOTE=ok\n\x01\x02\x03",
            b"FRAME\n\x01\x02\x03",
        ] {
            std::fs::write(&path, [header.as_slice(), frame].concat())?;
            assert!(matches!(
                Reader::open(&reference, None, &|| false, &mut |_, _| {}),
                Err(Error::Layout(
                    "The Y4M file has an incomplete frame record."
                ))
            ));
        }
        let mut oversized = b"FRAME XNOTE=".to_vec();
        oversized.resize(usize::try_from(MAX_HEADER_BYTES)?, b'a');
        oversized.push(b'\n');
        std::fs::write(&path, [header.as_slice(), &oversized].concat())?;
        assert!(matches!(
            Reader::open(&reference, None, &|| false, &mut |_, _| {}),
            Err(Error::Layout(message)) if message.contains("exceeds")
        ));
        Ok(())
    }

    #[test]
    fn changed_y4m_header_rejects_reuse_with_unchanged_frame_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("reference.y4m");
        let before = b"YUV4MPEG2 W2 H2 F24:1 Ip C420\nFRAME\n\x00\x00\x00\x00\x00\x00";
        std::fs::write(&path, before)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        assert!(reader.groups()?.offsets.is_none());
        let rate = before
            .windows(5)
            .position(|bytes| bytes == b"F24:1")
            .ok_or("Find the F tag.")?;
        replace_bytes(&mut reader, u64::try_from(rate)?, b"F25:1")?;
        assert!(matches!(reader.resume(&|| false), Err(Error::Changed)));
        Ok(())
    }

    #[test]
    fn rejects_raw_descriptor_errors_without_hashing_an_expected_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("samples.yuv");
        std::fs::write(&path, [0; 16])?;
        let layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(layout.clone()),
        };
        let facts = Reader::open(&reference, None, &|| false, &mut |_, _| {})?.facts();
        let digest = facts.digest.as_ref().ok_or("Read the reference digest.")?;
        let expected = Some((facts.fingerprint, digest));
        // A hash of the file would find this digest different and give Changed.
        let other = SourceDigest {
            sha256: "00".repeat(32),
            bytes: 16,
        };
        let refused = |layout: RawReferenceLayout| {
            let invalid = ExternalReference {
                format: ReferenceFormat::Raw(layout),
                ..reference.clone()
            };
            Reader::open(
                &invalid,
                Some((facts.fingerprint, &other)),
                &|| false,
                &mut |_, _| {},
            )
        };
        for invalid in [
            RawReferenceLayout {
                endianness: ReferenceEndianness::Big,
                ..layout.clone()
            },
            RawReferenceLayout {
                frames: 0,
                ..layout.clone()
            },
            RawReferenceLayout {
                frames: u64::MAX,
                ..layout.clone()
            },
        ] {
            assert!(matches!(refused(invalid), Err(Error::Layout(_))));
        }
        // A valid descriptor for another length is refused after the open, before a hash.
        let shorter = RawReferenceLayout {
            frames: 1,
            ..layout
        };
        assert!(matches!(
            refused(shorter),
            Err(Error::Layout(message)) if message.starts_with("The file length does not match")
        ));

        // A sample error can still be evidence of changed contents.
        let modified = std::fs::metadata(&path)?.modified()?;
        let mut changed = [0; 16];
        changed[1] = 4;
        std::fs::write(&path, changed)?;
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(modified)?;
        assert_eq!(
            SourceFingerprint::of(&std::fs::metadata(&path)?),
            facts.fingerprint
        );
        assert!(matches!(
            Reader::open(&reference, expected, &|| false, &mut |_, _| {}),
            Err(Error::Changed)
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_folder_search_leaves_a_reference_unreadable()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir()?;
        let folder = directory.path().join("folder");
        std::fs::create_dir(&folder)?;
        let path = folder.join("reference.y4m");
        std::fs::write(
            &path,
            b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x01\x02\x03\x04",
        )?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        let facts = reader.facts();
        let digest = facts.digest.as_ref().ok_or("Read the reference digest.")?;
        let search =
            |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode));
        search(0o000)?;
        // A privileged user searches the folder anyway.
        let refused = std::fs::metadata(&path).is_err();
        let checked = reader.unchanged();
        let reopened = Reader::open(
            &reference,
            Some((facts.fingerprint, digest)),
            &|| false,
            &mut |_, _| {},
        );
        search(0o700)?;
        if refused {
            assert!(matches!(checked, Err(Error::Read(_))), "{checked:?}");
            assert!(matches!(reopened, Err(Error::Read(_))));
        }
        assert!(reader.unchanged().is_ok());

        // A stop during the read wins over a stat that becomes refused.
        let mut reader = reader;
        let stopped = reader.verify_contents(&|| {
            assert!(search(0o000).is_ok());
            true
        });
        let refused = std::fs::metadata(&path).is_err();
        search(0o700)?;
        if refused {
            assert!(matches!(stopped, Err(Error::Cancelled)), "{stopped:?}");
        }
        Ok(())
    }

    #[test]
    fn a_released_reader_is_changed_only_by_a_replacement() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("reference.y4m");
        let bytes = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x01\x02\x03\x04";
        std::fs::write(&path, bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        reader.release();
        assert!(reader.unchanged().is_ok());
        let replacement = directory.path().join("replacement.y4m");
        std::fs::write(&replacement, bytes)?;
        std::fs::rename(&replacement, &path)?;
        assert!(matches!(reader.unchanged(), Err(Error::Changed)));
        Ok(())
    }

    #[test]
    fn a_settled_read_reports_a_change_then_a_stop_then_an_unreadable_file() {
        let unreadable = || {
            Err(Error::Read(io::Error::from(
                io::ErrorKind::PermissionDenied,
            )))
        };
        let layout = || Err::<(), _>(Error::Layout("A layout refusal."));
        assert!(matches!(
            settle(unreadable(), true, Ok(0), true, layout()),
            Err(Error::Cancelled)
        ));
        assert!(matches!(
            settle(unreadable(), false, Ok(0), false, layout()),
            Err(Error::Changed)
        ));
        assert!(matches!(
            settle(unreadable(), false, Ok(0), true, layout()),
            Err(Error::Read(_))
        ));
        assert!(matches!(
            settle(Err(Error::Changed), true, Ok(0), true, Ok(())),
            Err(Error::Changed)
        ));
        assert!(matches!(
            settle(Ok(()), true, Ok(0), true, Err::<(), _>(Error::Changed)),
            Err(Error::Changed)
        ));
    }

    /// The header of the file is not the header that the proof names. A
    /// stop that arrives after the header parse does not hide that change.
    #[test]
    fn a_stop_does_not_hide_a_y4m_header_change_that_the_parse_found()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("reference.y4m");
        std::fs::write(
            &path,
            b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x01\x02\x03\x04",
        )?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let facts = Reader::open(&reference, None, &|| false, &mut |_, _| {})?.facts();
        let digest = facts.digest.as_ref().ok_or("Read the reference digest.")?;
        let open = |cancelled: &dyn Fn() -> bool| {
            Reader::open_for_measurement(
                Input::new(&reference)?,
                (facts.fingerprint, digest),
                Some([0; 32]),
                cancelled,
                &mut std::iter::once(0),
                |_| true,
            )
            .map(|_| ())
            .map_err(|(error, _)| error)
        };
        // The entry check and the read of the header pass. Then the stop arrives.
        let checks = Cell::new(0);
        let stop_after_the_header = || {
            checks.set(checks.get() + 1);
            checks.get() > 2
        };
        assert!(matches!(open(&stop_after_the_header), Err(Error::Changed)));
        assert_eq!(checks.get(), 3);
        assert!(matches!(open(&|| true), Err(Error::Cancelled)));
        Ok(())
    }

    #[test]
    fn an_expected_reference_distinguishes_unreadable_from_missing_or_replaced()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("reference.y4m");
        std::fs::write(
            &path,
            b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x01\x02\x03\x04",
        )?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let facts = Reader::open(&reference, None, &|| false, &mut |_, _| {})?.facts();
        let digest = facts.digest.as_ref().ok_or("Read the reference digest.")?;
        let expected = Some((facts.fingerprint, digest));
        #[cfg(windows)]
        {
            let producer = File::options().write(true).open(&path)?;
            let refused = Reader::open(&reference, expected, &|| false, &mut |_, _| {});
            assert!(matches!(refused, Err(Error::Read(_))));
            drop(producer);
            let actual = Reader::open(&reference, expected, &|| false, &mut |_, _| {})?.facts();
            assert_eq!(actual, facts);
        }
        // A file that does not open is unreadable only while it is still the accepted one.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))?;
            // A privileged user opens the file anyway.
            if File::open(&path).is_err() {
                let refused = Reader::open(&reference, expected, &|| false, &mut |_, _| {});
                assert!(matches!(refused, Err(Error::Read(_))));
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
                std::fs::write(&path, b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\n")?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))?;
                let refused = Reader::open(&reference, expected, &|| false, &mut |_, _| {});
                assert!(matches!(refused, Err(Error::Changed)));
            }
        }
        std::fs::remove_file(&path)?;
        assert!(matches!(
            Reader::open(&reference, expected, &|| false, &mut |_, _| {}),
            Err(Error::Changed)
        ));
        // Unix opens a directory and checks the handle. Windows refuses the open.
        std::fs::create_dir(&path)?;
        assert!(matches!(
            Reader::open(&reference, None, &|| false, &mut |_, _| {}),
            Err(Error::FileType)
        ));
        assert!(matches!(
            Reader::open_for_measurement(
                Input::new(&reference)?,
                (facts.fingerprint, digest),
                None,
                &|| false,
                &mut std::iter::once(0),
                |_| true,
            ),
            Err((Error::Changed, _))
        ));
        std::fs::remove_dir(&path)?;

        // Unix refuses to open a socket, as Windows refuses a directory. An
        // accepted reference that a socket replaced changed, also while the
        // preview handle is closed.
        #[cfg(unix)]
        {
            let other = directory.path().join("other.y4m");
            std::fs::write(
                &other,
                b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x01\x02\x03\x04",
            )?;
            let mut reader = Reader::open(
                &ExternalReference {
                    path: WirePath::from_path(&other),
                    ..reference.clone()
                },
                None,
                &|| false,
                &mut |_, _| {},
            )?;
            reader.release();
            std::fs::remove_file(&other)?;
            let _other = std::os::unix::net::UnixListener::bind(&other)?;
            assert!(matches!(reader.resume(&|| false), Err(Error::Changed)));

            let _socket = std::os::unix::net::UnixListener::bind(&path)?;
            assert!(matches!(
                Reader::open(&reference, None, &|| false, &mut |_, _| {}),
                Err(Error::FileType)
            ));
            assert!(matches!(
                Reader::open(&reference, expected, &|| false, &mut |_, _| {}),
                Err(Error::Changed)
            ));
        }
        Ok(())
    }

    // Windows denies the replacement while the verified handle is open.
    #[cfg(unix)]
    #[test]
    fn a_stop_during_a_read_does_not_hide_a_replaced_file() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = tempfile::tempdir()?;
        let spare = directory.path().join("spare");
        // Replace the file at stop check `at`, and stop from that check on.
        let replace_at = |path: &Path, at: u32| {
            let path = path.to_path_buf();
            let spare = spare.clone();
            let calls = Cell::new(0);
            move || {
                calls.set(calls.get() + 1);
                if calls.get() == at {
                    assert!(std::fs::copy(&path, &spare).is_ok());
                    assert!(std::fs::rename(&spare, &path).is_ok());
                }
                calls.get() >= at
            }
        };

        let raw = directory.path().join("grouped.yuv");
        let mut layout: RawReferenceLayout = serde_json::from_str(RAW_10_BIT_LAYOUT)?;
        layout.frames = MAX_RECORD_GROUPS + 1;
        std::fs::write(
            &raw,
            vec![0; usize::try_from(layout.frames * layout.frame_bytes)?],
        )?;
        let raw = ExternalReference {
            path: WirePath::from_path(&raw),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(layout),
        };
        let raw_path = raw.path.to_path_buf()?;
        let open = |reference: &ExternalReference| {
            Reader::open(reference, None, &|| false, &mut |_, _| {})
        };
        // The index read after the two entry checks.
        let index = Reader::open(&raw, None, &replace_at(&raw_path, 3), &mut |_, _| {});
        assert!(matches!(index, Err(Error::Changed)));
        // A coarse group read after the entry check.
        let group = open(&raw)?.read_at(0, &replace_at(&raw_path, 2));
        assert!(matches!(group, Err(Error::Changed)));
        // A record read from a proof page after the entry check.
        let mut reader = open(&raw)?;
        reader.read_at(0, &|| false)?;
        let record = reader.read_at(1, &replace_at(&raw_path, 2));
        assert!(matches!(record, Err(Error::Changed)));
        let contents = open(&raw)?.verify_contents(&replace_at(&raw_path, 1));
        assert!(matches!(contents, Err(Error::Changed)));

        let y4m = directory.path().join("reference.y4m");
        std::fs::write(
            &y4m,
            b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x01\x02\x03\x04",
        )?;
        let y4m = ExternalReference {
            path: WirePath::from_path(&y4m),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        // The header check after the entry check.
        let header = open(&y4m)?.resume(&replace_at(&y4m.path.to_path_buf()?, 2));
        assert!(matches!(header, Err(Error::Changed)));
        Ok(())
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn verified_reference_rejects_replacement() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("reference.y4m");
        let bytes = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x01\x02\x03\x04";
        std::fs::write(&path, bytes)?;
        let reference = ExternalReference {
            path: WirePath::from_path(&path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        };
        let mut reader = Reader::open(&reference, None, &|| false, &mut |_, _| {})?;
        let path_b = directory.path().join("replacement.y4m");
        std::fs::write(&path_b, bytes)?;
        let replacement = std::fs::rename(&path_b, &path);
        #[cfg(unix)]
        {
            replacement?;
            assert!(matches!(reader.read_at(0, &|| false), Err(Error::Changed)));
        }
        #[cfg(windows)]
        {
            assert!(replacement.is_err());
            assert_eq!(reader.read_at(0, &|| false)?[0], [1, 2, 3, 4]);
            drop(reader);
            std::fs::rename(&path_b, &path)?;
        }
        Ok(())
    }
}
