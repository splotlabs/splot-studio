// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Verification of the finished temporary file, before it is published.
//!
//! Every pass re-reads the file from the start through the real Splot APIs,
//! one temporal unit at a time, and stops at the next read once the job is
//! cancelled. Verification checks container/stream framing, Splot conformance
//! validation (`splot-validate`), and a full reference decode (`splot-decode`).

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

use splot_core::annexb::AnnexBObuCursor;
use splot_core::span::ByteOffset;
use splot_core::stream_reader::{ReaderError, StreamUnit, TemporalUnitReader};
use splot_core::types::ObuType;
use splot_decode::{DataProps, Decoder, DecoderSettings, Picture, SendStatus};
use splot_encode::Config;
use splot_parser::UnitReader;
use splot_validate::Validator;
use studio_domain::job::{Check, CheckKind, CheckOutcome};
use studio_domain::settings::OutputKind;

use crate::job::Stop;

/// What the file must contain.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    /// The encoder configuration of the job.
    pub config: &'a Config,
    /// The output format.
    pub kind: OutputKind,
    /// Frames the encoder returned.
    pub frames: u64,
}

/// Runs every check on `file`, the job's finished temporary file.
///
/// # Errors
/// [`Stop::Cancelled`], or an output failure when the file cannot be read
/// again. A failed check is a [`CheckOutcome::Failed`], not an error.
pub fn run(file: &File, expected: Expected<'_>, cancel: &AtomicBool) -> Result<Vec<Check>, Stop> {
    let structure = structure(file, expected, cancel)?;
    let decode = splot_decode(file, expected, cancel)?;
    Ok(vec![
        Check {
            kind: CheckKind::Structure,
            outcome: structure,
        },
        Check {
            kind: CheckKind::SplotDecode,
            outcome: decode,
        },
    ])
}

/// Framing and counts with Splot's streaming demuxer, then the Splot
/// conformance validator. The validator's rules are not complete AV2
/// conformance coverage.
fn structure(
    file: &File,
    expected: Expected<'_>,
    cancel: &AtomicBool,
) -> Result<CheckOutcome, Stop> {
    if let Err(detail) = framing(file, expected, cancel)? {
        return Ok(failed(detail));
    }
    let report = match Validator::new(false).validate_reader(reader(file, cancel)?) {
        Ok(report) => report,
        Err(_) if cancel.load(Ordering::Relaxed) => return Err(Stop::Cancelled),
        Err(e) => {
            return Ok(failed(format!(
                "the validator could not read the file: {e}"
            )));
        }
    };
    if let Some(error) = report.errors().next() {
        return Ok(failed(format!(
            "the validator reports {} error(s), first {}: {}",
            report.errors().count(),
            error.rule_id,
            error.message
        )));
    }
    Ok(CheckOutcome::Passed)
}

/// `Ok(Err(detail))` when the framing is wrong.
fn framing(
    file: &File,
    expected: Expected<'_>,
    cancel: &AtomicBool,
) -> Result<Result<(), String>, Stop> {
    let mut reader = TemporalUnitReader::new(reader(file, cancel)?);
    let mut units = TemporalUnits::default();
    let mut times = Timestamps::new(expected);
    loop {
        let unit = match reader.next_unit() {
            Ok(Some(unit)) => unit,
            Ok(None) => break,
            Err(ReaderError::Io(_)) if cancel.load(Ordering::Relaxed) => {
                return Err(Stop::Cancelled);
            }
            Err(e) => return Ok(Err(format!("the stream does not parse: {e}"))),
        };
        let pushed = match (expected.kind, unit) {
            (
                OutputKind::Ivf,
                StreamUnit::IvfFrame {
                    index,
                    pts,
                    payload_offset,
                    payload,
                },
            ) => {
                // One record per temporal unit, each showing one frame.
                let mut record = TemporalUnits::default();
                times
                    .push(index as u64, pts)
                    .and_then(|()| record.push_all(payload, payload_offset))
                    .and_then(|()| match record.count {
                        1 => {
                            units.count += 1;
                            Ok(())
                        }
                        n => Err(format!("holds {n} temporal units")),
                    })
                    .map_err(|detail| format!("IVF frame {} {detail}", index + 1))
            }
            (OutputKind::Av2AnnexB, StreamUnit::AnnexBObu { offset, bytes }) => {
                units.push_all(bytes, offset)
            }
            (_, StreamUnit::IvfWarning(warning)) => {
                Err(format!("IVF warning {}", warning.rule_id()))
            }
            (kind, _) => Err(format!("the file is not {}", kind.label())),
        };
        if let Err(detail) = pushed {
            return Ok(Err(detail));
        }
    }
    if expected.kind == OutputKind::Ivf {
        let config = expected.config.coded();
        let Some(header) = reader.ivf_header() else {
            return Ok(Err("the IVF file has no frames".into()));
        };
        let found = (
            header.fourcc,
            (u32::from(header.width), u32::from(header.height)),
            (header.timebase_denominator, header.timebase_numerator),
        );
        let wanted = (*b"AV02", (config.width, config.height), config.frame_rate);
        // The upstream writer leaves the header frame count at zero; the
        // records are counted instead.
        if found != wanted {
            return Ok(Err(format!(
                "IVF header {found:?} differs from the expected {wanted:?}"
            )));
        }
    }
    if units.count != expected.frames {
        return Ok(Err(format!(
            "{} temporal units for {} encoded frames",
            units.count, expected.frames
        )));
    }
    Ok(Ok(()))
}

/// The timestamps of the IVF records. Each one is the display index of a frame.
struct Timestamps {
    frames: u64,
    /// With implicit output the records are in coding order: the timestamps
    /// found. Without it, record N has timestamp N.
    coding_order: Option<HashSet<u64>>,
}

impl Timestamps {
    fn new(expected: Expected<'_>) -> Self {
        let resolved = expected.config.resolve();
        Self {
            frames: expected.frames,
            coding_order: resolved
                .is_ok_and(|config| config.normal.params.implicit_output)
                .then(HashSet::new),
        }
    }

    /// Accepts each timestamp below the frame count one time. The count of the
    /// records then shows that none is missing.
    fn push(&mut self, index: u64, pts: u64) -> Result<(), String> {
        let accepted = match &mut self.coding_order {
            Some(found) => pts < self.frames && found.insert(pts),
            None => pts == index,
        };
        accepted
            .then_some(())
            .ok_or_else(|| format!("has pts {pts}"))
    }
}

/// Counts temporal units in a run of OBUs, which must open with a temporal
/// delimiter. No OBU types beyond the delimiter are interpreted here: a unit
/// that holds no frame is the validator's finding.
#[derive(Debug, Default)]
struct TemporalUnits {
    count: u64,
}

impl TemporalUnits {
    /// Adds every OBU of `bytes`, which start at `offset` in the file.
    fn push_all(&mut self, bytes: &[u8], offset: ByteOffset) -> Result<(), String> {
        let mut cursor = AnnexBObuCursor::new(bytes, offset);
        while let Some(obu) = cursor
            .next_obu()
            .map_err(|e| format!("OBU near byte {}: {e}", offset.get()))?
        {
            if obu.header.obu_type == ObuType::TemporalDelimiter {
                self.count += 1;
            } else if self.count == 0 {
                return Err("does not start with a temporal delimiter".into());
            }
        }
        Ok(())
    }
}

/// A full decode with `splot-decode`. Each frame must give one picture for
/// each embedded layer, with the coded size of that frame. The samples are
/// discarded.
fn splot_decode(
    file: &File,
    expected: Expected<'_>,
    cancel: &AtomicBool,
) -> Result<CheckOutcome, Stop> {
    let decoded = decode_pictures(reader(file, cancel)?, expected.config, cancel);
    if cancel.load(Ordering::Relaxed) {
        return Err(Stop::Cancelled);
    }
    let layers = u64::from(expected.config.embedded_layers.max(1));
    Ok(match decoded {
        Err(detail) => failed(detail),
        Ok(pictures) if pictures != expected.frames.saturating_mul(layers) => failed(format!(
            "decoded {pictures} pictures for {} frames of {layers} embedded layer(s)",
            expected.frames
        )),
        Ok(_) => CheckOutcome::Passed,
    })
}

/// The number of pictures, when each one is the picture that `config` codes there.
fn decode_pictures(reader: impl Read, config: &Config, cancel: &AtomicBool) -> Result<u64, String> {
    let failed = |e| format!("decoding failed: {e}");
    let mut decoder = Decoder::new(DecoderSettings::default())
        .map_err(|e| format!("cannot start the decoder: {e}"))?;
    let mut units = UnitReader::new(reader);
    let mut pictures = 0;
    while let Some(unit) = units
        .next_unit()
        .map_err(|e| format!("the stream does not parse: {e}"))?
    {
        while decoder
            .send_data(unit.bytes, DataProps::default())
            .map_err(failed)?
            == SendStatus::Full
        {
            if let Some(picture) = decoder.get_picture().map_err(failed)? {
                check_picture(&picture, config, pictures)?;
                pictures += 1;
            }
        }
    }
    decoder.drain();
    while !cancel.load(Ordering::Relaxed)
        && let Some(picture) = decoder.get_picture().map_err(failed)?
    {
        check_picture(&picture, config, pictures)?;
        pictures += 1;
    }
    Ok(pictures)
}

/// Checks the picture at `index` in output order: its layer, visible size and
/// sample format. With implicit output, the order of the temporal units is
/// the coding order, so a picture can come from another unit.
fn check_picture(picture: &Picture, config: &Config, index: u64) -> Result<(), String> {
    let layers = u64::from(config.embedded_layers.max(1));
    let (frame, layer) = (index / layers, index % layers);
    let (width, height) =
        visible_size(config, frame).ok_or("The expected visible frame size is invalid.")?;
    let found = (
        u64::from(picture.embedded_layer_id().get()),
        (picture.width() as u64, picture.height() as u64),
        (picture.bit_depth(), picture.pixel_format()),
    );
    let wanted = (
        layer,
        (u64::from(width), u64::from(height)),
        (config.bit_depth, config.chroma),
    );
    if found == wanted {
        return Ok(());
    }
    Err(format!(
        "picture {}: (layer, size, format) {found:?} differs from the expected {wanted:?}",
        index + 1
    ))
}

/// The visible luma size of display frame `frame`: the coded size after
/// resize, without the cropped edges.
fn visible_size(config: &Config, frame: u64) -> Option<(u32, u32)> {
    let mut coded = config.coded();
    if !config.resize_schedule.is_empty() {
        let at = usize::try_from(frame % config.resize_schedule.len() as u64).ok()?;
        let denominator = u32::from(*config.resize_schedule.get(at)?);
        // The encoder scales each side by 8 / denominator, rounded.
        let scale =
            |side: u32| Some(((side * 8 + denominator / 2).checked_div(denominator)?).max(1));
        (coded.width, coded.height) = (scale(coded.width)?, scale(coded.height)?);
    }
    let Some(crop) = coded.crop else {
        return Some((coded.width, coded.height));
    };
    let width = coded
        .width
        .checked_sub(crop.left)?
        .checked_sub(crop.right)?;
    let height = coded
        .height
        .checked_sub(crop.top)?
        .checked_sub(crop.bottom)?;
    Some((width, height))
}

/// `file` from its start, buffered, failing reads once `cancel` is set.
fn reader<'a>(file: &File, cancel: &'a AtomicBool) -> Result<Cancellable<'a>, Stop> {
    // `try_clone` shares the cursor, so the passes run one after another.
    let file = file
        .try_clone()
        .and_then(|mut file| file.seek(SeekFrom::Start(0)).map(|_| file))
        .map_err(|e| crate::output::output(format!("cannot reread the output: {e}")))?;
    Ok(Cancellable {
        inner: BufReader::new(file),
        cancel,
    })
}

struct Cancellable<'a> {
    inner: BufReader<File>,
    cancel: &'a AtomicBool,
}

impl Read for Cancellable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        self.inner.read(buf)
    }
}

fn failed(detail: impl Into<String>) -> CheckOutcome {
    CheckOutcome::Failed {
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_display_indices_and_only_implicit_output_can_reorder_them() {
        let mut config = Config::new(64, 32);
        let accepts = |config: &Config, pts: &[u64]| {
            let mut times = Timestamps::new(Expected {
                config,
                kind: OutputKind::Ivf,
                frames: 5,
            });
            (0..)
                .zip(pts)
                .all(|(index, &pts)| times.push(index, pts).is_ok())
        };
        assert!(accepts(&config, &[0, 1, 2, 3, 4]));
        assert!(!accepts(&config, &[0, 4, 2, 1, 3]));
        for (name, value) in [("mini_gop_size", "4"), ("implicit_output", "true")] {
            config.preset_overrides.push((name.into(), value.into()));
        }
        assert!(accepts(&config, &[0, 4, 2, 1, 3]));
        assert!(!accepts(&config, &[0, 4, 2, 2]), "repeated");
        // A missing timestamp makes another one unknown or repeated.
        assert!(!accepts(&config, &[0, 5]), "unknown");
    }
}
