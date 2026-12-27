// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Studio encoder output uses a bounded random-access index and emits one
//! picture per temporal unit: the highest embedded layer. Documents stream framed units in order and
//! replay from the start when no session can continue to the requested ordinal.

mod replay;

use std::fmt::Display;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use studio_domain::number;

use splot_core::ivf::{IvfError, IvfHeader, IvfWarning, is_ivf, parse_ivf_header};
use splot_core::types::ObuType;
use splot_decode::{
    DataProps, DecodeError, DecodeLimits, Decoder, FrameDelay, ObuLocation, Picture, SendStatus,
};
use splot_parser::{FramingError, Obu, Parser, RandomAccessKind, UnitReader};
use studio_domain::analysis::SourceDigest;
use studio_domain::job::{SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{
    ColorMatrix, GrainPolicy, MediaTime, OutputEvent, PictureFailure, PictureStage, SourceRef,
};

use self::replay::DocumentInput;
use super::document::{DocumentPicture, History};
use super::{Context, Decoded, Outcome, Stopped};
use crate::inspect::document::{HashReader, Thumbnails};
use crate::output::FileId;
use crate::source::{self, FileChangeStamp, Selection};
use crate::stream::{
    self, Enclosing, MAX_DOCUMENT_UNITS as MAX_UNITS, MAX_UNIT_BYTES, PREVIEW_DECODE_THREADS,
};

/// Maximum read between cancellation checks while feeding a temporal unit.
const READ_CHUNK_BYTES: usize = 1 << 20;

/// One temporal unit in the file.
#[derive(Debug, Clone, Copy)]
struct Unit {
    offset: u64,
    len: usize,
    /// The IVF timestamp; unused for Annex B.
    pts: u64,
    random_access: bool,
    /// The display order hint of the picture that the unit outputs, when its
    /// sequence can output pictures in another order than it codes them.
    order_hint: Option<u32>,
    /// A closed loop key or a restricted switch frame: no order hint before it
    /// counts for the units from here.
    restarts_order: bool,
}

/// A decoder positioned in the file.
struct Session {
    decoder: Decoder,
    grain: GrainPolicy,
    /// The next unit to send.
    next_send: usize,
    /// The display index of the next picture.
    next_out: u64,
    history: History,
    drained: bool,
    document: Option<DocumentInput>,
}

/// An open output file.
pub struct ResultPictures {
    path: PathBuf,
    fingerprint: SourceFingerprint,
    id: FileId,
    /// Present for a document, whose identity must match analysis.
    document: Option<FileChangeStamp>,
    pub(super) thumbnails: Option<Arc<Thumbnails>>,
    verified_bytes: u64,
    selection: LayerDecodeSelection,
    file: File,
    units: Vec<Unit>,
    /// The unit that gives each picture, in display order.
    shown: Vec<usize>,
    /// Why the index stopped early.
    damaged: Option<Damage>,
    count: Option<u64>,
    /// IVF seconds per timestamp tick as `(num, den)`.
    ivf_time_base: Option<(u32, u32)>,
    /// Frames per second from the source, for `.obu`.
    source_rate: Option<(u32, u32)>,
    matrix: Option<ColorMatrix>,
    session: Option<Session>,
    buffer: Vec<u8>,
}

fn unreadable(message: impl Into<String>) -> Stopped {
    Stopped::unavailable(PictureFailure::Unreadable, message)
}

fn changed() -> Stopped {
    Stopped::unavailable(
        PictureFailure::SourceChanged,
        "The document changed. Open it again in Analyze.",
    )
}

impl DocumentPicture {
    pub(super) fn from_output(
        verified_bytes: u64,
        ivf_time_base: Option<(u32, u32)>,
        index: u64,
        picture: Picture,
    ) -> Outcome<Self> {
        let file_offset = |location: ObuLocation| {
            location
                .user_data
                .checked_add(location.offset.get())
                .filter(|absolute| *absolute < verified_bytes)
                .ok_or_else(|| {
                    unreadable("The decoder returned an OBU outside the verified bytes.")
                })
        };
        let provenance = picture.provenance();
        let props = picture.props();
        // Preview submits a complete packet. The index submits each temporal
        // unit of it.
        let Enclosing {
            before: delta,
            len: unit_len,
            shared,
        } = Enclosing::from_duration(props.duration);
        let unit_offset = props
            .user_data
            .checked_sub(delta)
            .ok_or_else(|| unreadable("Invalid document packet offset."))?;
        if props.user_data != provenance.display.user_data
            || provenance.display.offset.get() >= unit_len.saturating_sub(delta)
            || unit_offset
                .checked_add(unit_len)
                .is_none_or(|end| end > verified_bytes)
        {
            return Err(unreadable(
                "The decoder returned an invalid display location.",
            ));
        }
        // The packet time belongs to a picture only when the packet holds one unit.
        let time = ivf_time_base.filter(|_| !shared).and_then(|(num, den)| {
            let pts = u64::from_ne_bytes(props.pts.to_ne_bytes());
            Some(MediaTime {
                num: pts.checked_mul(u64::from(num))?,
                den: u64::from(den),
            })
        });
        let interval = picture
            .content_interpretation()
            .and_then(|content| content.timing_info)
            .filter(|timing| timing.equal_picture_interval && timing.time_scale != 0)
            .and_then(|timing| {
                let ticks = u64::from(timing.num_ticks_per_picture_minus_1?) + 1;
                let num = u64::from(timing.num_units_in_display_tick).checked_mul(ticks)?;
                (num != 0).then_some(MediaTime {
                    num,
                    den: u64::from(timing.time_scale),
                })
            });
        let output = OutputEvent {
            ordinal: index,
            unit_offset,
            unit_len,
            coded_offset: Some(file_offset(provenance.coded)?),
            showing_offset: Some(file_offset(provenance.display)?),
            sequence_offset: Some(file_offset(provenance.sequence_header)?),
            extended_layer: picture.extended_layer_id().get(),
            embedded_layer: picture.embedded_layer_id().get(),
            temporal_layer: picture.temporal_layer_id().get(),
            interval,
        };
        Ok(DocumentPicture {
            picture,
            output,
            time,
        })
    }
}

impl ResultPictures {
    /// Opens the file for preview. Verifies document bytes or indexes Studio
    /// encoder output. A matching source supplies colour and Annex B timing.
    pub fn open(
        path: &WirePath,
        reference: Option<&SourceRef>,
        document: Option<(SourceFingerprint, &SourceDigest)>,
        context: &Context<'_>,
    ) -> Outcome<Self> {
        let path = path.to_path_buf().map_err(|e| unreadable(e.to_string()))?;
        let inspect_error = |error| unreadable(format!("Cannot inspect the preview file. {error}"));
        let open_error = |error| unreadable(format!("Cannot open the output. {error}"));
        let (file, metadata) = if let Some((expected, _)) = document {
            source::open_accepted(&path, expected, source::open_verified).map_err(|error| {
                match error {
                    source::Accepted::Changed => changed(),
                    source::Accepted::Unreadable(error) => open_error(error),
                }
            })?
        } else {
            let named = std::fs::metadata(&path).map_err(open_error)?;
            if !named.is_file() {
                return Err(unreadable("The preview path must name a regular file."));
            }
            let file = source::read_options().open(&path).map_err(open_error)?;
            let metadata = file.metadata().map_err(inspect_error)?;
            if !metadata.is_file() {
                return Err(unreadable("The preview file must be a regular file."));
            }
            (file, metadata)
        };
        let fingerprint = SourceFingerprint::of(&metadata);
        let reader = file
            .try_clone()
            .map_err(|e| unreadable(format!("Cannot read the preview file. {e}")))?;
        let id = FileId::of_file(&file, &path).map_err(inspect_error)?;
        let (index, document, verified_bytes) = if let Some((_, digest)) = document {
            if digest.bytes > fingerprint.len {
                return Err(changed());
            }
            let stamp = FileChangeStamp::of(&metadata);
            source::still_verified(&path, &id, fingerprint, &file, stamp)
                .map_err(Stopped::from_stop)?;
            let header =
                verify_document_bytes(reader, digest, digest.bytes < fingerprint.len, context);
            let header = changed_first(
                header,
                source::still_verified(&path, &id, fingerprint, &file, stamp)
                    .map_err(Stopped::from_stop),
            )?;
            if header.is_some_and(|header| header.fourcc != *b"AV02") {
                return Err(Stopped::unavailable(
                    PictureFailure::Unsupported,
                    "Preview supports only AV02 IVF files.",
                ));
            }
            let time_base = header
                .map(|header| (header.timebase_numerator, header.timebase_denominator))
                .filter(|(num, den)| *num != 0 && *den != 0);
            (
                (Vec::new(), None, time_base, LayerDecodeSelection::Default),
                Some(stamp),
                digest.bytes,
            )
        } else {
            (index(reader), None, fingerprint.len)
        };
        let (units, damaged, ivf_time_base, selection) = index;
        let shown = display_order(&units);
        let (matrix, source_rate) = reference.map_or((None, None), facts_of);
        Ok(Self {
            path,
            fingerprint,
            id,
            document,
            thumbnails: None,
            verified_bytes,
            selection,
            file,
            units,
            shown,
            damaged,
            count: None,
            ivf_time_base,
            source_rate,
            matrix,
            session: None,
            buffer: Vec::new(),
        })
    }

    pub(super) fn with_layer_selection(
        mut self,
        selection: LayerDecodeSelection,
        digest: &SourceDigest,
    ) -> Self {
        if self.verified_bytes == self.fingerprint.len {
            self.thumbnails = Thumbnails::open(digest, selection).map(Arc::new);
        }
        self.selection = selection;
        self
    }

    /// Releases the decoder and its input buffer. The index stays.
    pub fn rest(&mut self) {
        self.session = None;
        self.buffer = Vec::new();
    }

    pub(super) fn replay_file(&mut self) -> Outcome<(File, u64)> {
        if self.document.is_none() || self.verified_bytes != self.fingerprint.len {
            return Err(unreadable(
                "Wait for Studio to verify the complete document.",
            ));
        }
        // A cloned file shares the cursor. Discard buffered playback before replay.
        self.rest();
        Ok((
            self.file
                .try_clone()
                .map_err(|e| unreadable(e.to_string()))?,
            self.verified_bytes,
        ))
    }

    pub fn choose_grain(&mut self, grain: GrainPolicy) {
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.grain != grain)
        {
            self.rest();
        }
    }

    /// A single picture answers a changed output as unreadable, so the next
    /// request opens it again.
    pub fn check(&self) -> Outcome<()> {
        self.check_as(PictureFailure::Unreadable)
    }

    /// The end of a pair row answers a changed or removed output as a change.
    pub fn check_row(&self) -> Outcome<()> {
        self.check_as(PictureFailure::SourceChanged)
    }

    /// Only a missing path, another file or another fingerprint is a change
    /// of an output that is not a document. Another stat error is unreadable.
    fn check_as(&self, change: PictureFailure) -> Outcome<()> {
        if let Some(stamp) = self.document {
            return source::still_verified(
                &self.path,
                &self.id,
                self.fingerprint,
                &self.file,
                stamp,
            )
            .map_err(Stopped::from_stop);
        }
        match FileId::with_metadata(&self.path).map_err(source::accepted_error) {
            Ok((id, now)) if id == self.id && SourceFingerprint::of(&now) == self.fingerprint => {
                Ok(())
            }
            Ok(_) => Err(Stopped::unavailable(
                change,
                "the output file changed; open it again",
            )),
            Err(source::Accepted::Changed) => Err(Stopped::unavailable(
                change,
                "the output is gone; open it again",
            )),
            Err(source::Accepted::Unreadable(error)) => {
                Err(unreadable(format!("Cannot inspect the output. {error}")))
            }
        }
    }

    /// The check of a document that another thread decodes.
    pub(super) fn document_check(&self) -> Outcome<impl Fn() -> Outcome<()> + use<>> {
        let file = self
            .file
            .try_clone()
            .map_err(|e| unreadable(format!("Cannot read the preview file. {e}")))?;
        let (path, id) = (self.path.clone(), self.id.clone());
        let (fingerprint, stamp) = (self.fingerprint, self.document);
        Ok(move || {
            stamp.map_or(Ok(()), |stamp| {
                source::still_verified(&path, &id, fingerprint, &file, stamp)
                    .map_err(Stopped::from_stop)
            })
        })
    }

    /// The outputs that the decoder session gave.
    #[cfg(test)]
    pub fn decoded(&self) -> Option<u64> {
        self.session.as_ref().map(|session| session.next_out)
    }

    pub const fn is_document(&self) -> bool {
        self.document.is_some()
    }

    pub fn frame_count(&self) -> Option<u64> {
        if self.is_document() {
            self.count
        } else {
            self.damaged.is_none().then_some(self.units.len() as u64)
        }
    }

    pub const fn matrix(&self) -> Option<ColorMatrix> {
        self.matrix
    }

    pub fn time(&self, index: u64) -> Option<MediaTime> {
        if let Some((num, den)) = self.ivf_time_base {
            let shown = |i: &usize| self.units.get(*i);
            let at = usize::try_from(index).ok();
            let unit = at.and_then(|i| self.shown.get(i)).and_then(shown);
            // Past the last unit, timing continues one tick per frame.
            let pts = unit.map_or_else(
                || {
                    let last = self.shown.last().and_then(shown).map_or(0, |u| u.pts);
                    last.saturating_add(
                        index
                            .saturating_add(1)
                            .saturating_sub(self.units.len() as u64),
                    )
                },
                |unit| unit.pts,
            );
            return (den > 0).then(|| MediaTime {
                num: pts.saturating_mul(u64::from(num)),
                den: u64::from(den),
            });
        }
        let (num, den) = self.source_rate?;
        (num > 0).then(|| MediaTime {
            num: index.saturating_mul(u64::from(den)),
            den: u64::from(num),
        })
    }

    pub fn second(&self) -> u64 {
        let rate = self
            .ivf_time_base
            .map(|(num, den)| (den, num))
            .or(self.source_rate)
            .unwrap_or((30, 1));
        (u64::from(rate.0) + u64::from(rate.1) / 2) / u64::from(rate.1.max(1))
    }

    pub fn seek(&mut self, context: &Context<'_>, index: u64, grain: GrainPolicy) -> Outcome<()> {
        let document = self.is_document();
        let start = if document {
            if self.count.is_some_and(|count| index >= count) {
                return Err(super::out_of_range(index, self.count));
            }
            // An arbitrary access point need not restore the sequence, layer,
            // or external-header state. Start at byte zero for a fresh session.
            0
        } else {
            self.encoded_seek_start(index)?
        };
        if let Some(session) = self.session.as_mut() {
            session.history.stop_replay();
            if document && session.grain == grain && session.history.seek(index) {
                return Ok(());
            }
        }
        let reusable = self.session.as_ref().is_some_and(|session| {
            session.grain == grain
                && (document || !session.drained)
                && session.next_out <= index
                && session.next_out >= start as u64
        });
        if !reusable {
            let input = if document {
                Some(DocumentInput::open(
                    &self.file,
                    self.verified_bytes,
                    self.fingerprint.len,
                    context,
                )?)
            } else {
                None
            };
            let reuse = self.session.take().filter(|session| session.grain == grain);
            let decoder = if let Some(mut session) = reuse {
                session.decoder.flush();
                session.decoder
            } else {
                let decoder = if document {
                    // Playback also sends, converts and draws each picture. A
                    // decoder on all processors delays that work.
                    // Limit read-ahead separately so larger pools do not pin more pictures.
                    let processors = std::thread::available_parallelism().map_or(1, usize::from);
                    let threads = std::env::var("ZZ_THREADS")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or((processors * 2 / 3).clamp(1, 16));
                    let delay = FrameDelay::from_count_or_auto(threads.min(8));
                    stream::selected_settings(threads, DecodeLimits::DEFAULT, grain, self.selection)
                        .and_then(|settings| Decoder::new(settings.with_frame_delay(delay)))
                } else {
                    stream::selected_settings(
                        PREVIEW_DECODE_THREADS,
                        DecodeLimits::DEFAULT,
                        grain,
                        self.selection,
                    )
                    .and_then(Decoder::new)
                };
                decoder.map_err(|e| decode_failure(document, 0, DecodePosition::Output, &e))?
            };
            self.session = Some(Session {
                decoder,
                grain,
                next_send: start,
                next_out: start as u64,
                history: History::default(),
                drained: false,
                document: input,
            });
        }
        while let Some(at) = self
            .session
            .as_ref()
            .map(|s| s.next_out)
            .filter(|at| *at < index)
        {
            if document {
                context.progress(PictureStage::Replay, at, Some(index));
            }
            if self.next(context)?.is_none() {
                return Err(super::out_of_range(index, self.frame_count()));
            }
        }
        Ok(())
    }

    fn encoded_seek_start(&self, index: u64) -> Outcome<usize> {
        let at = usize::try_from(index).unwrap_or(usize::MAX);
        if at >= self.units.len() {
            return Err(match &self.damaged {
                Some(damage) => unreadable(format!(
                    "frame {} is past the readable part of the file: {}",
                    number(index),
                    damage.message
                )),
                None => super::out_of_range(index, self.frame_count()),
            });
        }
        // No unit moves across a closed loop key in display order.
        self.units[..=at]
            .iter()
            .rposition(|unit| unit.random_access)
            .ok_or_else(|| {
                unreadable(format!(
                    "there is no key frame at or before frame {}",
                    number(index)
                ))
            })
    }

    pub fn next(&mut self, context: &Context<'_>) -> Outcome<Option<(u64, Decoded)>> {
        context.check()?;
        if let Some(picture) = self.session.as_mut().and_then(|s| s.history.next()) {
            return Ok(Some((picture.output.ordinal, Decoded::Document(picture))));
        }
        let Some((index, picture)) = self.picture(context)? else {
            return Ok(None);
        };
        let decoded = if self.is_document() {
            let picture = Arc::new(DocumentPicture::from_output(
                self.verified_bytes,
                self.ivf_time_base,
                index,
                picture,
            )?);
            if let Some(session) = &mut self.session {
                session.history.keep(&picture);
            }
            Decoded::Document(picture)
        } else {
            Decoded::Picture(Box::new(picture))
        };
        Ok(Some((index, decoded)))
    }

    /// The session's next picture in display order; `None` at the end.
    fn picture(&mut self, context: &Context<'_>) -> Outcome<Option<(u64, Picture)>> {
        let decoded = self.decode_next(context);
        if matches!(decoded, Err(Stopped::Unavailable(..))) {
            self.session = None;
            if self.is_document() {
                self.check()?;
            }
        }
        decoded
    }

    fn decode_next(&mut self, context: &Context<'_>) -> Outcome<Option<(u64, Picture)>> {
        let document = self.is_document();
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        loop {
            context.check()?;
            let next = if session
                .document
                .as_ref()
                .is_some_and(|input| input.damage().is_some())
            {
                // An incomplete framing scan does not establish end of stream.
                session.decoder.wait_picture()
            } else {
                session.decoder.get_picture()
            };
            if let Some(picture) = next.map_err(|e| {
                decode_failure(document, session.next_out, DecodePosition::Output, &e)
            })? {
                let index = session.next_out;
                if !document {
                    let unit = usize::try_from(index)
                        .ok()
                        .and_then(|i| self.shown.get(i))
                        .map(|&unit| unit as u64);
                    let found = picture.props().user_data;
                    if unit != Some(found) {
                        return Err(unreadable(format!(
                            "the decoder returned the picture of temporal unit {} where frame \
                             {} was due; the stream does not show one frame per temporal unit",
                            number(found),
                            number(index)
                        )));
                    }
                }
                session.next_out += 1;
                return Ok(Some((index, picture)));
            }
            if let Some(input) = session.document.as_mut() {
                let decoder = &mut session.decoder;
                if let Some(damage) = input.damage() {
                    return Err(Stopped::unavailable(damage.code, damage.message.clone()));
                }
                if session.drained {
                    self.count = Some(session.next_out);
                    return Ok(None);
                }
                match input.feed(decoder, context) {
                    Ok(true) => {}
                    Ok(false) => {
                        if input.damage().is_none() {
                            decoder.drain();
                            session.drained = true;
                        }
                    }
                    Err(stopped) => {
                        // Cancellation during a read can leave framing midway
                        // through a unit. A new session must replay it.
                        self.session = None;
                        return Err(stopped);
                    }
                }
                continue;
            }
            let Some(unit) = self.units.get(session.next_send).copied() else {
                if session.drained {
                    return Ok(None);
                }
                session.decoder.drain();
                session.drained = true;
                continue;
            };
            context.check()?;
            self.buffer.resize(unit.len, 0);
            self.file
                .seek(SeekFrom::Start(unit.offset))
                .map_err(|e| unreadable(format!("Cannot seek the preview file. {e}")))?;
            read_unit(&mut self.file, &mut self.buffer, context)?;
            let token = session.next_send as u64;
            let props = DataProps::default().with_user_data(token);
            context.check()?;
            match session
                .decoder
                .send_data(&self.buffer, props)
                .map_err(|e| decode_failure(document, token, DecodePosition::Unit, &e))?
            {
                SendStatus::Accepted => session.next_send += 1,
                // `get_picture` now waits for a picture.
                SendStatus::Full => {}
            }
        }
    }
}

fn read_unit(reader: &mut impl Read, buffer: &mut [u8], context: &Context<'_>) -> Outcome<()> {
    for chunk in buffer.chunks_mut(READ_CHUNK_BYTES) {
        context.check()?;
        reader
            .read_exact(chunk)
            .map_err(|e| unreadable(format!("Cannot read the preview file. {e}")))?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum DecodePosition {
    Output,
    Unit,
}

fn decode_failure(
    document: bool,
    at: u64,
    position: DecodePosition,
    error: &DecodeError,
) -> Stopped {
    if !document {
        return unreadable(format!(
            "the output does not decode at frame {}: {error}",
            number(at)
        ));
    }
    let code = match error {
        DecodeError::InvalidOperatingPointSelection { .. }
        | DecodeError::Limit { .. }
        | DecodeError::UnsupportedStructure { .. }
        | DecodeError::UnsupportedFeature { .. } => PictureFailure::Unsupported,
        _ => PictureFailure::Unreadable,
    };
    let position = match position {
        DecodePosition::Output => "output",
        DecodePosition::Unit => "temporal unit",
    };
    Stopped::unavailable(
        code,
        format!("Cannot decode the document at {position} {at}. {error}"),
    )
}

/// The matrix and frame rate of the result's source, when it is still the
/// file it names.
fn facts_of(reference: &SourceRef) -> (Option<ColorMatrix>, Option<(u32, u32)>) {
    let Ok(path) = reference.path.to_path_buf() else {
        return (None, None);
    };
    let opened = source::open(
        &path,
        Selection {
            fingerprint: Some(reference.fingerprint),
            video_stream: Some(reference.video_stream),
        },
    );
    opened.map_or((None, None), |source| {
        (source.matrix, Some(source.header.frame_rate))
    })
}

struct Damage {
    code: PictureFailure,
    message: String,
}

type Index = (
    Vec<Unit>,
    Option<Damage>,
    Option<(u32, u32)>,
    LayerDecodeSelection,
);

/// A change found after a read wins over the result of the read. Then the
/// read result, with its stop, wins over a file that cannot be inspected.
fn changed_first<T>(read: Outcome<T>, after: Outcome<()>) -> Outcome<T> {
    if let Err(changed @ Stopped::Unavailable(PictureFailure::SourceChanged, _)) = after {
        return Err(changed);
    }
    let read = read?;
    after.map(|()| read)
}

fn verify_document_bytes(
    file: File,
    digest: &SourceDigest,
    partial: bool,
    context: &Context<'_>,
) -> Outcome<Option<IvfHeader>> {
    let reader = ScanReader {
        context,
        inner: file.take(digest.bytes),
        completed: 0,
        total: digest.bytes,
    };
    // Any legal IVF file header fits within this buffer. Hash these
    // bytes with the rest of the verified scope before exposing them.
    let mut reader = HashReader::new(reader);
    let verify_error = |e| {
        context
            .check()
            .err()
            .unwrap_or_else(|| unreadable(format!("Cannot verify the document bytes. {e}")))
    };
    let mut header = Vec::new();
    reader
        .by_ref()
        .take(u64::from(u16::MAX))
        .read_to_end(&mut header)
        .map_err(verify_error)?;
    let header = is_ivf(&header).then(|| parse_ivf_header(&header));
    io::copy(&mut reader, &mut io::sink()).map_err(verify_error)?;
    if &reader.finish() != digest {
        return Err(changed());
    }
    match header.transpose() {
        Ok(header) => Ok(header),
        Err(IvfError::TruncatedHeader { .. }) if partial => Err(partial_coverage(digest.bytes)),
        Err(e) => Err(unreadable(format!("Cannot parse the preview file. {e}"))),
    }
}

/// Check cancellation between local reads, including reads inside one unit.
struct ScanReader<'a, R> {
    context: &'a Context<'a>,
    inner: R,
    completed: u64,
    total: u64,
}

impl<R: Read> Read for ScanReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.context
            .check()
            .map_err(|_| io::Error::other("Preview request ended."))?;
        let chunk = buffer.len().min(64 << 10);
        let count = self.inner.read(&mut buffer[..chunk])?;
        self.completed += count as u64;
        self.context
            .progress(PictureStage::Scan, self.completed, Some(self.total));
        Ok(count)
    }
}

/// Parses `unit`. A decoder that starts at its `random_access` gives all the
/// pictures from there. An open loop key has leading pictures that need
/// earlier frames.
fn indexed(parser: &mut Parser, unit: &splot_parser::Unit<'_>) -> Unit {
    let mut switched = false;
    // The reader accepts only units whose OBUs all parse.
    let output = parser
        .obus(unit.bytes, unit.offset)
        .flatten()
        .filter_map(|(obu, facts)| {
            let frame = facts.frame.filter(|frame| frame.output == Some(true))?;
            let core = frame.core()?;
            switched |= core.restricted_prediction_switch == Some(true);
            Some((obu.header.extended_layer_id, core.display_order_hint()?))
        })
        .last();
    let order_hint = output.and_then(|(layer, hint)| {
        let general = &parser.active_sequence(layer)?.header.general;
        (!general.monotonic_output_order_flag).then_some(hint)
    });
    let random_access = parser
        .end_temporal_unit()
        .random_access
        .iter()
        .any(|access| {
            access.kind == RandomAccessKind::ClosedLoopKey && access.is_sufficient() == Some(true)
        });
    Unit {
        offset: unit.offset.get(),
        len: unit.bytes.len(),
        pts: unit.record.map_or(0, |record| record.pts),
        random_access,
        order_hint,
        restarts_order: random_access || switched,
    }
}

/// The indices of `units` in display order. The units of one count of the order
/// hints stay in file order when one of them has no order hint.
fn display_order(units: &[Unit]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..units.len()).collect();
    for group in order.chunk_by_mut(|_, &next| !units[next].restarts_order) {
        if group.iter().all(|&i| units[i].order_hint.is_some()) {
            group.sort_by_key(|&i| units[i].order_hint);
        }
    }
    order
}

/// Reads the file's framing: the temporal units, why reading stopped early
/// (if it did), the IVF time base, and the selection that gives one picture
/// for each unit.
fn index(file: impl Read) -> Index {
    let mut reader = UnitReader::with_max_unit_bytes(BufReader::new(file), MAX_UNIT_BYTES);
    let mut parser = Parser::new();
    let mut units: Vec<Unit> = Vec::new();
    let mut highest = 0;
    let damaged = loop {
        if units.len() >= MAX_UNITS {
            break Some(Damage {
                code: PictureFailure::Unsupported,
                message: format!("Preview can read at most {MAX_UNITS} temporal units."),
            });
        }
        let unit = match reader.next_unit() {
            Ok(Some(unit)) => unit,
            Ok(None) => break reader.ivf_warning().map(ivf_damage),
            Err(error) => {
                let too_large = matches!(error, FramingError::UnitTooLarge { .. });
                break Some(framing_damage(&error, too_large));
            }
        };
        let delimiter = |obu: &Obu<'_>| obu.header.obu_type == ObuType::TemporalDelimiter;
        if unit.record.is_none() && !unit.obus().flatten().take(1).any(|obu| delimiter(&obu)) {
            break Some(Damage {
                code: PictureFailure::Unreadable,
                message: format!(
                    "the unit at byte {} does not start with a temporal delimiter",
                    unit.offset.get()
                ),
            });
        }
        for obu in unit.obus().flatten() {
            highest = highest.max(obu.header.embedded_layer_id.get());
        }
        units.push(indexed(&mut parser, &unit));
    };
    let time_base = reader
        .ivf_header()
        .map(|header| (header.timebase_numerator, header.timebase_denominator));
    let damaged = damaged.or_else(|| units.is_empty().then(empty_stream));
    let selection = match highest {
        0 => LayerDecodeSelection::Default,
        id => LayerDecodeSelection::EmbeddedLayer { id },
    };
    (units, damaged, time_base, selection)
}

fn empty_stream() -> Damage {
    Damage {
        code: PictureFailure::Unreadable,
        message: "The preview file contains no temporal units.".into(),
    }
}

fn ivf_damage(warning: &IvfWarning) -> Damage {
    Damage {
        code: PictureFailure::Unreadable,
        message: format!("The IVF file is damaged ({}).", warning.rule_id()),
    }
}

fn framing_damage(error: &dyn Display, too_large: bool) -> Damage {
    Damage {
        code: if too_large {
            PictureFailure::Unsupported
        } else {
            PictureFailure::Unreadable
        },
        message: format!("Cannot parse the preview file. {error}"),
    }
}

fn partial_message(end: u64) -> String {
    format!("Analyze verified only the first {end} bytes. Preview stops at that boundary.")
}

fn partial_coverage(end: u64) -> Stopped {
    Stopped::unavailable(PictureFailure::PartialCoverage, partial_message(end))
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::num::NonZeroU32;

    use splot_encode::{Config, Encoder, FrameType, Preset, SourceFrame};
    use studio_domain::settings::OutputKind;

    use super::*;
    use crate::output::PacketSink;

    #[test]
    fn a_change_after_a_read_wins_then_a_stop_then_an_unreadable_file() {
        let refused = || Err::<(), _>(unreadable("Cannot inspect the file."));
        let failed_read = Err::<(), _>(unreadable("Cannot verify the document bytes."));
        assert!(matches!(
            changed_first(failed_read, Err(changed())),
            Err(Stopped::Unavailable(PictureFailure::SourceChanged, _))
        ));
        assert!(matches!(
            changed_first::<()>(Err(Stopped::Superseded), refused()),
            Err(Stopped::Superseded)
        ));
        assert!(matches!(
            changed_first(Ok(()), refused()),
            Err(Stopped::Unavailable(PictureFailure::Unreadable, message))
                if message == "Cannot inspect the file."
        ));
    }

    /// Nine 16x16 frames with key frames every four, in both formats; the
    /// key frames the encoder reports.
    fn encoded(kind: OutputKind) -> (Vec<u8>, Vec<u64>) {
        let mut config = Config::new(16, 16);
        config.keyint = NonZeroU32::new(4).unwrap_or(NonZeroU32::MIN);
        config.preset = Preset::new(10).unwrap_or_default();
        let mut sink =
            PacketSink::new(kind, Vec::new(), &config).unwrap_or_else(|_| unreachable!());
        let mut keys = Vec::new();
        let mut encoder = Encoder::new(config.clone()).unwrap_or_else(|_| unreachable!());
        for index in 0..10_u16 {
            if index < 9 {
                let planes = [vec![index * 20; 256], vec![128; 64], vec![128; 64]];
                let frame = SourceFrame::new(&config, u64::from(index), planes);
                assert!(frame.and_then(|f| encoder.send_frame(f)).is_ok());
            } else {
                assert!(encoder.flush().is_ok());
            }
            while let Ok(Some(packet)) = encoder.receive_packet() {
                if packet.frame_type == FrameType::Key {
                    keys.push(packet.pts);
                }
                assert!(sink.write(&packet).is_ok());
            }
        }
        (sink.finish().unwrap_or_default(), keys)
    }

    #[test]
    fn a_superseded_request_stops_reading_a_temporal_unit() {
        use super::super::{Request, Shared};

        struct CancellingRead<'a> {
            shared: &'a Shared,
            reads: usize,
        }

        impl Read for CancellingRead<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.reads += 1;
                self.shared.submit(2, Request::Stop);
                buffer.fill(0);
                Ok(buffer.len())
            }
        }

        let shared = Shared::default();
        let mut reader = CancellingRead {
            shared: &shared,
            reads: 0,
        };
        let context = Context {
            shared: &shared,
            serial: 0,
            request_id: 1,
            generation: 1,
            next_progress: std::cell::Cell::default(),
        };
        let mut buffer = vec![0; READ_CHUNK_BYTES * 2];
        assert!(matches!(
            read_unit(&mut reader, &mut buffer, &context),
            Err(Stopped::Superseded)
        ));
        assert_eq!(reader.reads, 1);
    }

    #[test]
    fn preview_stops_at_the_verified_prefix_of_a_sparse_three_gib_file()
    -> Result<(), Box<dyn std::error::Error>> {
        for kind in [OutputKind::Ivf, OutputKind::Av2AnnexB] {
            let (bytes, _) = encoded(kind);
            let (units, ..) = index(bytes.as_slice());
            let fourth = units.get(3).ok_or("Missing fourth temporal unit.")?;
            let end = usize::try_from(fourth.offset)? + fourth.len;
            let mut source = tempfile::NamedTempFile::new()?;
            source.write_all(&bytes)?;
            source.as_file().set_len(3 << 30)?;
            let source = source.into_temp_path();
            let path = WirePath::from_path(&source);
            let fingerprint = SourceFingerprint::of(&std::fs::metadata(&source)?);
            let mut hash = HashReader::new(&bytes[..end]);
            io::copy(&mut hash, &mut io::sink())?;
            let digest = hash.finish();
            let shared = super::super::Shared::default();
            let context = Context {
                shared: &shared,
                request_id: 1,
                generation: 1,
                serial: 0,
                next_progress: std::cell::Cell::default(),
            };
            let mut wrong_digest = digest.clone();
            wrong_digest.sha256 = "0".repeat(64);
            assert!(matches!(
                ResultPictures::open(&path, None, Some((fingerprint, &wrong_digest)), &context),
                Err(Stopped::Unavailable(PictureFailure::SourceChanged, _))
            ));
            let mut pictures =
                ResultPictures::open(&path, None, Some((fingerprint, &digest)), &context)
                    .map_err(|e| format!("{e:?}"))?;
            pictures
                .seek(&context, 0, GrainPolicy::Apply)
                .map_err(|e| format!("{e:?}"))?;

            // The fourth IVF unit has a complete record. For Annex B the
            // prefix does not establish the boundary of its last unit.
            let covered: u64 = if kind == OutputKind::Ivf { 4 } else { 3 };
            for ordinal in 0..covered {
                let output = pictures
                    .decode_next(&context)
                    .map_err(|e| format!("{e:?}"))?;
                assert_eq!(output.map(|(index, _)| index), Some(ordinal));
            }
            assert!(matches!(
                pictures.decode_next(&context),
                Err(Stopped::Unavailable(PictureFailure::PartialCoverage, message))
                    if message.contains("Analyze verified only")
            ));
            assert!(
                pictures
                    .session
                    .as_ref()
                    .is_some_and(|session| !session.drained)
            );
            assert_eq!(pictures.frame_count(), None);
        }
        Ok(())
    }

    #[test]
    fn document_replay_crosses_the_encoded_result_index_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        use splot_core::ivf::{IVF_FRAME_HEADER_SIZE, parse_ivf_header, write_ivf_header};

        let (bytes, _) = encoded(OutputKind::Ivf);
        let mut header = parse_ivf_header(&bytes)?;
        let start = usize::from(header.header_len);
        header.frame_count += u32::try_from(MAX_UNITS)?;
        let mut source = tempfile::NamedTempFile::new()?;
        write_ivf_header(&mut source, &header)?;
        for _ in 0..(MAX_UNITS / 1024) {
            source.write_all(&[0; IVF_FRAME_HEADER_SIZE * 1024])?;
        }
        source.write_all(&bytes[start..])?;
        let mut hash = HashReader::new(File::open(source.path())?);
        io::copy(&mut hash, &mut io::sink())?;
        let digest = hash.finish();
        let source = source.into_temp_path();
        let path = WirePath::from_path(&source);
        let fingerprint = SourceFingerprint::of(&std::fs::metadata(&source)?);
        let shared = super::super::Shared::default();
        let context = Context {
            shared: &shared,
            request_id: 1,
            generation: 1,
            serial: 0,
            next_progress: std::cell::Cell::default(),
        };
        let mut pictures =
            ResultPictures::open(&path, None, Some((fingerprint, &digest)), &context)
                .map_err(|e| format!("{e:?}"))?;
        assert!(pictures.units.is_empty());
        for ordinal in [0, 8, 0] {
            pictures
                .seek(&context, ordinal, GrainPolicy::Apply)
                .map_err(|e| format!("{e:?}"))?;
            let Some((index, Decoded::Document(decoded))) =
                pictures.next(&context).map_err(|e| format!("{e:?}"))?
            else {
                return Err("Missing document picture.".into());
            };
            assert_eq!(index, ordinal);
            assert_eq!(decoded.output.ordinal, ordinal);
            if ordinal == 0 {
                assert_eq!(
                    decoded.output.unit_offset,
                    (start + (MAX_UNITS + 1) * IVF_FRAME_HEADER_SIZE) as u64
                );
            }
        }
        Ok(())
    }

    #[test]
    fn the_index_finds_every_key_frame() -> Result<(), Box<dyn std::error::Error>> {
        for kind in [OutputKind::Ivf, OutputKind::Av2AnnexB] {
            let (bytes, keys) = encoded(kind);
            assert!(keys.len() >= 3, "{keys:?}");
            let mut file = tempfile::tempfile()?;
            file.write_all(&bytes)?;
            file.seek(SeekFrom::Start(0))?;
            let (units, damaged, time_base, _) = index(file);
            assert!(damaged.is_none());
            assert_eq!(units.len(), 9);
            let found: Vec<u64> = (0_u64..)
                .zip(&units)
                .filter_map(|(i, unit)| unit.random_access.then_some(i))
                .collect();
            assert_eq!(found, keys, "{kind:?}");
            assert_eq!(time_base.is_some(), kind == OutputKind::Ivf);
            // The units tile the file after the IVF headers.
            let total: usize = units.iter().map(|u| u.len).sum();
            let headers = if kind == OutputKind::Ivf {
                32 + 12 * 9
            } else {
                0
            };
            assert_eq!(total + headers, bytes.len());
        }
        Ok(())
    }
}
