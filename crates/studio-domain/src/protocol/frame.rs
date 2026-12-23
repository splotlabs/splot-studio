// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Writes and reads the framed messages and the binary data that follows them.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{Envelope, Event, MAX_MESSAGE_BYTES, PROTOCOL_VERSION, ProtocolError, lists};
use crate::blocks::wire::{read_records, write_records};
use crate::blocks::{CcsoBranch, ResidualInput, SampleOperation};
use crate::compare::PairHeader;
use crate::preview::{MAX_PICTURE_BYTES, PictureHeader};

/// The envelope fields that must be readable at every protocol version.
#[derive(Deserialize)]
struct Header {
    protocol_version: u32,
}

/// Writes one frame and flushes it.
///
/// # Errors
/// Returns [`ProtocolError::InvalidLength`] when the encoded message exceeds
/// [`MAX_MESSAGE_BYTES`](super::MAX_MESSAGE_BYTES), or [`ProtocolError::Io`] when the stream fails.
pub fn write_message<T: Serialize>(
    writer: &mut impl Write,
    envelope: &Envelope<T>,
) -> Result<(), ProtocolError> {
    write_header(writer, envelope)?;
    writer.flush()?;
    Ok(())
}

pub(super) fn write_header<T: Serialize>(
    writer: &mut impl Write,
    envelope: &Envelope<T>,
) -> Result<(), ProtocolError> {
    let body = serde_json::to_vec(envelope)?;
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength { len });
    }
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&body)?;
    Ok(())
}

/// Writes an inspect event, followed by the records of a block map, by the
/// symbols of an entropy capture, by the list of another event or by any exact
/// stage samples.
///
/// # Errors
/// Returns an error for invalid records or stage data, an oversized header, or
/// an I/O failure.
pub fn write_inspect_event(
    writer: &mut impl Write,
    envelope: &Envelope<Event>,
) -> Result<(), ProtocolError> {
    if lists::write(writer, envelope)? {
        return Ok(());
    }
    if let Event::AnalysisBlocksReady { document, evidence } = &envelope.body
        && evidence.query.kind.has_list()
    {
        if !evidence.matches(evidence.query) {
            return Err(ProtocolError::InvalidBlockRecords);
        }
        // This kind has no evidence other than its list.
        let header = crate::blocks::BlockEvidence {
            query: evidence.query,
            frame: evidence.frame,
            coverage: evidence.coverage,
            replayed_through: evidence.replayed_through,
            records: Vec::new(),
            coefficients: None,
            stages: Vec::new(),
            operation: None,
            entropy: evidence
                .entropy
                .as_ref()
                .map(crate::blocks::EntropyEvidence::without_symbols),
        };
        write_header(
            writer,
            &Envelope::new(
                envelope.request_id,
                Event::AnalysisBlocksReady {
                    document: *document,
                    evidence: Box::new(header),
                },
            ),
        )?;
        match &evidence.entropy {
            Some(capture) => write_records(writer, &capture.symbols)?,
            None => write_records(writer, &evidence.records)?,
        }
        writer.flush()?;
        return Ok(());
    }
    if let Event::AnalysisBlocksReady { evidence, .. } = &envelope.body
        && (!evidence.stages.is_empty()
            || evidence.operation.is_some()
            || matches!(
                evidence.query.kind,
                crate::blocks::BlockEvidenceKind::Explain(..)
            ))
    {
        if !evidence.matches(evidence.query) {
            return Err(ProtocolError::InvalidStageSamples);
        }
        let mut samples: Vec<_> = evidence
            .stages
            .iter()
            .flat_map(crate::stages::StageSamples::native_bytes)
            .collect();
        if let Some(operation) = evidence.operation.as_deref() {
            append_inputs(&mut samples, operation);
        }
        write_header(writer, envelope)?;
        writer.write_all(&samples)?;
        writer.flush()?;
        return Ok(());
    }
    write_message(writer, envelope)
}

fn append_inputs(bytes: &mut Vec<u8>, operation: &SampleOperation) {
    match operation {
        SampleOperation::Prediction(p) => {
            bytes.extend(p.operands.iter().flat_map(|o| o.value.to_le_bytes()));
        }
        SampleOperation::Reconstruction {
            prediction,
            residual,
        } => {
            bytes.extend(prediction.to_le_bytes());
            if let ResidualInput::Applied { value } = residual {
                bytes.extend(value.to_le_bytes());
            }
        }
        SampleOperation::Ccso { input, branch } => {
            bytes.extend(input.to_le_bytes());
            if let CcsoBranch::Applied(t) = branch {
                bytes.extend(t.luma.iter().flat_map(|o| o.value.to_le_bytes()));
            }
        }
        SampleOperation::Dct(_) | SampleOperation::SkippedResidual { .. } => {}
    }
}

fn read_inputs(
    reader: &mut impl Read,
    operation: &mut SampleOperation,
) -> Result<(), ProtocolError> {
    let mut sample = || -> Result<u16, ProtocolError> {
        let mut bytes = [0; 2];
        read_payload(reader, &mut bytes)?;
        Ok(u16::from_le_bytes(bytes))
    };
    match operation {
        SampleOperation::Prediction(p) => {
            for operand in &mut p.operands {
                operand.value = sample()?;
            }
        }
        SampleOperation::Reconstruction {
            prediction,
            residual,
        } => {
            *prediction = sample()?;
            if let ResidualInput::Applied { value } = residual {
                let mut bytes = [0; 4];
                read_payload(reader, &mut bytes)?;
                *value = i32::from_le_bytes(bytes);
            }
        }
        SampleOperation::Ccso { input, branch } => {
            *input = sample()?;
            if let CcsoBranch::Applied(t) = branch {
                for operand in &mut t.luma {
                    operand.value = sample()?;
                }
            }
        }
        SampleOperation::Dct(_) | SampleOperation::SkippedResidual { .. } => {}
    }
    Ok(())
}

/// Reads one frame's body. `Ok(None)` is a clean end of stream between frames.
///
/// # Errors
/// Returns [`ProtocolError::Truncated`] when the stream ends inside a frame,
/// [`ProtocolError::InvalidLength`] before allocating for a bad length, or
/// [`ProtocolError::Io`] when the stream fails.
pub fn read_frame(reader: &mut impl Read) -> Result<Option<Vec<u8>>, ProtocolError> {
    let mut prefix = [0_u8; 4];
    let mut filled = 0;
    while filled < prefix.len() {
        match reader.read(&mut prefix[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(ProtocolError::Truncated),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    let len = u32::from_le_bytes(prefix);
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength { len });
    }
    // `len` is at most MAX_MESSAGE_BYTES, so this allocation is bounded.
    let mut body = vec![0_u8; len as usize];
    reader.read_exact(&mut body).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ProtocolError::Truncated,
        _ => ProtocolError::Io(e),
    })?;
    Ok(Some(body))
}

/// Decodes a frame body, checking the protocol version before the body.
///
/// # Errors
/// Returns [`ProtocolError::IncompatibleVersion`] when the peer's version
/// differs, or [`ProtocolError::Malformed`] for anything else unreadable,
/// including a message type this build does not know.
pub fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<Envelope<T>, ProtocolError> {
    let header: Header = serde_json::from_slice(frame)?;
    if header.protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::IncompatibleVersion {
            theirs: header.protocol_version,
        });
    }
    Ok(serde_json::from_slice(frame)?)
}

/// Reads and decodes one message. `Ok(None)` is a clean end of stream.
///
/// # Errors
/// See [`read_frame`] and [`decode`].
pub fn read_message<T: DeserializeOwned>(
    reader: &mut impl Read,
) -> Result<Option<Envelope<T>>, ProtocolError> {
    read_frame(reader)?.map(|frame| decode(&frame)).transpose()
}

/// Writes an [`Event::Picture`] frame followed by its pixels, then flushes.
///
/// # Errors
/// Returns [`ProtocolError::InvalidPicture`] when the header's size is out of
/// range or `pixels` is not exactly the length it promises, before anything
/// is written; otherwise see [`write_message`].
pub fn write_picture(
    writer: &mut impl Write,
    request_id: u64,
    picture: PictureHeader,
    pixels: &[u8],
) -> Result<(), ProtocolError> {
    check_pixels(&picture, pixels)?;
    write_pixels(
        writer,
        &Envelope::new(request_id, Event::Picture { picture }),
        pixels,
    )
}

/// Writes an [`Event::PlaybackThumbnail`] frame as [`write_picture`] writes a
/// picture.
///
/// # Errors
/// See [`write_picture`].
pub fn write_thumbnail(
    writer: &mut impl Write,
    request_id: u64,
    picture: PictureHeader,
    pixels: &[u8],
) -> Result<(), ProtocolError> {
    check_pixels(&picture, pixels)?;
    write_pixels(
        writer,
        &Envelope::new(request_id, Event::PlaybackThumbnail { picture }),
        pixels,
    )
}

fn check_pixels(picture: &PictureHeader, pixels: &[u8]) -> Result<(), ProtocolError> {
    if picture.payload_len().map(|len| len as usize) != Some(pixels.len()) {
        return Err(ProtocolError::InvalidPicture {
            width: picture.width,
            height: picture.height,
            bytes: pixels.len(),
        });
    }
    Ok(())
}

fn write_pixels(
    writer: &mut impl Write,
    envelope: &Envelope<Event>,
    pixels: &[u8],
) -> Result<(), ProtocolError> {
    let body = serde_json::to_vec(envelope)?;
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    if len == 0 || len > MAX_MESSAGE_BYTES {
        return Err(ProtocolError::InvalidLength { len });
    }
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(&body)?;
    writer.write_all(pixels)?;
    writer.flush()?;
    Ok(())
}

/// Writes an [`Event::ComparePictures`] frame followed by its pixels, then
/// flushes. `pixels` holds the pictures of side A, side B and the
/// difference, in that order.
///
/// # Errors
/// Returns [`ProtocolError::InvalidPicture`] when a size is out of range or
/// `pixels` is not exactly the length the header promises, before anything
/// is written; otherwise see [`write_message`].
pub fn write_compare_pictures(
    writer: &mut impl Write,
    request_id: u64,
    pictures: PairHeader,
    pixels: &[u8],
) -> Result<(), ProtocolError> {
    let total = pictures
        .payload_lens()
        .map(|lens| lens.iter().sum::<u32>() as usize);
    if total != Some(pixels.len()) {
        return Err(invalid_pair(pixels.len()));
    }
    let envelope = Envelope::new(request_id, Event::ComparePictures { pictures });
    write_header(writer, &envelope)?;
    writer.write_all(pixels)?;
    writer.flush()?;
    Ok(())
}

const fn invalid_pair(bytes: usize) -> ProtocolError {
    ProtocolError::InvalidPicture {
        width: 0,
        height: 0,
        bytes,
    }
}

/// An event and its pixels: those of an [`Event::Picture`] or an
/// [`Event::PlaybackThumbnail`], or those of all
/// pictures of an [`Event::ComparePictures`] in the order of its header.
pub type EventFrame = (Envelope<Event>, Option<Vec<u8>>);

/// Reads one event and its binary payload, if any.
/// Read engine output with this function to consume pictures, block records,
/// entropy symbols, other lists and stage samples. `Ok(None)` is a clean
/// end of stream.
///
/// # Errors
/// Returns [`ProtocolError::InvalidPicture`] before allocating for a picture
/// whose size is out of range, [`ProtocolError::InvalidStageSamples`] for
/// invalid stage data, [`ProtocolError::InvalidBlockRecords`] for records that
/// their query cannot return, [`ProtocolError::InvalidList`] for another list
/// that disagrees with its event, or [`ProtocolError::Truncated`] for an
/// incomplete payload.
/// For other errors see [`read_message`].
pub fn read_event(reader: &mut impl Read) -> Result<Option<EventFrame>, ProtocolError> {
    let Some(mut envelope) = read_message::<Event>(reader)? else {
        return Ok(None);
    };
    lists::read(reader, &mut envelope.body)?;
    if let Event::AnalysisBlocksReady { evidence, .. } = &mut envelope.body {
        let lengths = evidence
            .stage_lengths()
            .ok_or(ProtocolError::InvalidStageSamples)?;
        if evidence.query.kind.has_list() {
            // `stage_lengths` checked the query and thus its budget.
            let limit = u64::from(evidence.query.max_events);
            match &mut evidence.entropy {
                Some(capture) if capture.symbols.is_empty() => {
                    capture.symbols = read_records(reader, limit)?;
                }
                None if evidence.records.is_empty() => {
                    evidence.records = read_records(reader, limit)?;
                }
                _ => return Err(ProtocolError::InvalidBlockRecords),
            }
        }
        for (stage, count) in evidence.stages.iter_mut().zip(lengths) {
            let mut raw = vec![0; count * 4];
            read_payload(reader, &mut raw)?;
            stage.samples = raw
                .as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(i32::from_le_bytes)
                .collect();
            if !stage.values_are_valid() {
                return Err(ProtocolError::InvalidStageSamples);
            }
        }
        if let Some(operation) = evidence.operation.as_deref_mut() {
            read_inputs(reader, operation)?;
        }
        if evidence.operation.is_some() && !evidence.matches(evidence.query) {
            return Err(ProtocolError::InvalidStageSamples);
        }
    }
    if let Event::ComparePictures { pictures } = &envelope.body {
        let lens = pictures.payload_lens().ok_or(invalid_pair(0))?;
        // The sum is at most MAX_PAIR_BYTES, so this allocation is bounded.
        let mut pixels = vec![0_u8; lens.iter().sum::<u32>() as usize];
        read_payload(reader, &mut pixels)?;
        return Ok(Some((envelope, Some(pixels))));
    }
    let (Event::Picture { picture } | Event::PlaybackThumbnail { picture }) = &envelope.body else {
        return Ok(Some((envelope, None)));
    };
    let len = picture
        .payload_len()
        .filter(|len| *len <= MAX_PICTURE_BYTES)
        .ok_or(ProtocolError::InvalidPicture {
            width: picture.width,
            height: picture.height,
            bytes: 0,
        })?;
    // `len` is at most MAX_PICTURE_BYTES, so this allocation is bounded.
    let mut pixels = vec![0_u8; len as usize];
    read_payload(reader, &mut pixels)?;
    Ok(Some((envelope, Some(pixels))))
}

pub(crate) fn read_payload(reader: &mut impl Read, bytes: &mut [u8]) -> Result<(), ProtocolError> {
    reader.read_exact(bytes).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => ProtocolError::Truncated,
        _ => ProtocolError::Io(e),
    })
}
