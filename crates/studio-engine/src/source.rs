// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Sources: opening read-only, routing, the accepted input contract, and
//! the frames.
//!
//! A file that starts with the Y4M signature is read directly by upstream's
//! [`Y4mReader`]. Any other file is probed and decoded by the [`media`]
//! tools, whose Y4M output on a pipe goes through the same reader and the
//! same contract: 8 or 10 bits, progressive (or unstated) scan, square or
//! unstated pixels, limited (or unstated) range, and a frame size within the
//! byte budget. A source is bound to the [`SourceFingerprint`] the app saw.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Chain, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::ChildStdout;
use std::sync::atomic::AtomicBool;

use splot_encode::y4m::{Y4mColorRange, Y4mError, Y4mHeader, Y4mReader};
use splot_encode::{ChromaSamplePosition, ContentDescription, MAX_FRAME_DIMENSION, PixelFormat};
use studio_domain::job::{
    ChromaLayout, ChromaSiting, Disclosure, FailureCode, Omissions, Rational, SourceColor,
    SourceFacts, SourceFingerprint, SourceReader, VideoTrack, WirePath,
};
use studio_domain::preview::ColorMatrix;

use crate::job::Stop;
use crate::media::seek::{Finder, Start};
use crate::media::{self, decode::Decoder, probe::Probed};
use crate::output::FileId;

/// Bytes of the stream header line read ahead to inspect its tags. Upstream
/// accepts at most 4096 bytes before the newline; a longer line is replayed
/// to it unchanged and rejected there.
const HEADER_SCAN_BYTES: u64 = 8192;

/// A file starting with this is read as Y4M; the upstream reader then
/// requires the full `YUV4MPEG2 ` signature, so a damaged one is reported
/// as invalid Y4M rather than handed to `FFmpeg`.
const SIGNATURE: &[u8; 8] = b"YUV4MPEG";

/// Every frame record starts with this when it carries no frame parameters.
const PLAIN_FRAME_HEADER: &[u8; 6] = b"FRAME\n";

/// The largest working set a job may need, estimated as
/// [`FRAMES_IN_FLIGHT`] packed `u16` frames. About 4096x2160 4:2:0 fits.
pub const MEMORY_BUDGET_BYTES: u64 = 8 << 30;

/// A job's memory high-water mark as a multiple of one packed `u16` frame:
/// the eight-frame lookahead of every pinned preset plus references,
/// filtered copies and analysis planes. Release 1280x720 4:2:0 encodes at
/// presets 6 and 10 peaked at 425 to 483 MB RSS, up to 175 such frames;
/// this adds about a quarter.
pub const FRAMES_IN_FLIGHT: u64 = 224;

/// Where Y4M bytes come from.
#[derive(Debug)]
pub enum Input {
    /// A Y4M file.
    File(File),
    /// The standard output of the decoding `ffmpeg`.
    Pipe(ChildStdout),
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(file) => file.read(buf),
            Self::Pipe(pipe) => pipe.read(buf),
        }
    }
}

/// The Y4M frame reader of an open source.
pub type FrameReader = Y4mReader<Chain<Cursor<Vec<u8>>, BufReader<Input>>>;

/// Which file and stream a job means.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    /// The file the app probed; `None` accepts the file as it is now.
    pub fingerprint: Option<SourceFingerprint>,
    /// The video stream; `None` picks the default one.
    pub video_stream: Option<u32>,
}

/// An open, accepted source.
#[derive(Debug)]
pub struct Source {
    /// The stream header the frames arrive with; for the media route, the
    /// one `ffmpeg` must produce.
    pub header: Y4mHeader,
    /// What the source is, for the app and the job report.
    pub facts: SourceFacts,
    /// The opened file's identity, for the source ≠ destination check.
    pub id: FileId,
    /// The YCbCr matrix the source states; Y4M states none.
    pub matrix: Option<ColorMatrix>,
    /// The colour, range, chroma siting and pixel shape the source states,
    /// for the encoder to write.
    pub content: ContentDescription,
    path: PathBuf,
    identity_file: File,
    stamp: FileChangeStamp,
    frames: Frames,
    /// The index of the frame [`Self::read_frame`] returns next.
    position: u64,
    /// For Y4M: what positioning needs.
    seek: Option<Y4mSeek>,
}

/// The source of a probed media file, before decoding starts.
fn media_source(
    probed: Probed,
    id: FileId,
    path: &Path,
    identity_file: File,
    stamp: FileChangeStamp,
) -> Source {
    Source {
        header: probed.header,
        facts: probed.facts.clone(),
        id,
        matrix: probed.matrix,
        content: probed.content,
        path: path.to_path_buf(),
        identity_file,
        stamp,
        frames: Frames::Media {
            probed: Box::new(probed),
            decoding: None,
            times: None,
        },
        position: 0,
        seek: None,
    }
}

/// A Y4M file reopened at any frame.
#[derive(Debug)]
struct Y4mSeek {
    /// The stream header line, replayed before the frames.
    line: Vec<u8>,
    /// Bytes of one plain frame record, when every record is plain.
    record: Option<u64>,
}

#[derive(Debug)]
enum Frames {
    Y4m(FrameReader),
    /// Probed; [`Source::start`] scans and starts the decoder.
    Media {
        probed: Box<Probed>,
        decoding: Option<Decoding>,
        /// For pictures: how far frames are found, once looked up.
        times: Option<Finder>,
    },
}

#[derive(Debug)]
struct Decoding {
    reader: FrameReader,
    decoder: Option<Decoder>,
    /// The scanned frame count; `None` for an unscanned preview decode,
    /// which reads whatever the decoder delivers.
    expected: Option<u64>,
    read: u64,
}

/// Rewrites `path` to the canonical path of the file that it names now,
/// and returns that path. The app keys its evidence by this path, so read
/// the rewritten path: a later resolve can name another file. A path that
/// names no file stays unchanged, and its read fails as before.
pub(crate) fn resolve(path: &mut WirePath) -> Option<WirePath> {
    resolve_with(path, |path| std::fs::canonicalize(path))
}

/// `resolve` with the canonicalization as a parameter, so that a test can
/// make it fail.
fn resolve_with(
    path: &mut WirePath,
    canonicalize: impl FnOnce(&Path) -> io::Result<PathBuf>,
) -> Option<WirePath> {
    let asked = path.to_path_buf().ok()?;
    let file = match canonicalize(&asked) {
        #[cfg(windows)]
        Ok(file) => plain(file),
        #[cfg(not(windows))]
        Ok(file) => file,
        // Some volumes open a file that canonicalize cannot resolve, for
        // example RAM disks and cloud or network file systems on Windows
        // (rust-lang/rust#48249). Such a file gets the lexical absolute path
        // as its key. Limit: other spellings of that file and links to it
        // are then other files.
        Err(_) if std::fs::metadata(&asked).is_ok() => std::path::absolute(&asked).ok()?,
        Err(_) => return None,
    };
    *path = WirePath::from_path(&file);
    Some(path.clone())
}

/// The plain form of the verbatim path that `canonicalize` gives on
/// Windows, when the plain form names the same file. The media tools and the
/// messages then get the usual form of the path.
#[cfg(windows)]
fn plain(file: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};

    let verbatim = matches!(
        file.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..))
    );
    if !verbatim {
        return file;
    }
    file.to_str()
        .and_then(plain_windows_path)
        .map_or(file, PathBuf::from)
}

/// The plain form of the verbatim Windows path `verbatim`:
/// `\\?\C:\a` gives `C:\a` and `\\?\UNC\server\share\a` gives
/// `\\server\share\a`. `None` when the plain form would not name the
/// same file: Windows removes a trailing dot or space of a component,
/// gives a device for a reserved name, splits at `/`, and limits a plain
/// path to `MAX_PATH`.
#[cfg(any(windows, test))]
fn plain_windows_path(verbatim: &str) -> Option<String> {
    // MAX_PATH less the terminating NUL, in UTF-16 units.
    const LONGEST: usize = 259;
    let (plain, components) = if let Some(rest) = verbatim.strip_prefix(r"\\?\UNC\") {
        (format!(r"\\{rest}"), rest)
    } else {
        let rest = verbatim.strip_prefix(r"\\?\")?;
        let drive = rest.get(..3)?;
        let mut letter = drive.chars();
        let is_drive =
            letter.next().is_some_and(|c| c.is_ascii_alphabetic()) && letter.as_str() == r":\";
        if !is_drive {
            return None;
        }
        (rest.to_owned(), &rest[3..])
    };
    let valid = |component: &str| {
        !component.is_empty()
            && component != "."
            && component != ".."
            && !component.ends_with(['.', ' '])
            && !component
                .chars()
                .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '|' | '?' | '*'))
            && !reserved(component)
    };
    // A drive root has no component after the drive.
    let all_valid = components.is_empty() || components.split('\\').all(valid);
    (all_valid && plain.encode_utf16().count() <= LONGEST).then_some(plain)
}

/// Whether Windows gives a device for the plain path component `name`.
#[cfg(any(windows, test))]
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    match upper.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" => true,
        _ => ["COM", "LPT"].iter().any(|device| {
            upper.strip_prefix(device).is_some_and(|number| {
                matches!(
                    number,
                    "1" | "2"
                        | "3"
                        | "4"
                        | "5"
                        | "6"
                        | "7"
                        | "8"
                        | "9"
                        | "\u{b9}"
                        | "\u{b2}"
                        | "\u{b3}"
                )
            })
        }),
    }
}

/// Opens `path` read-only, routes it, and checks it against the input
/// contract and `selection`. Nothing is decoded yet.
///
/// # Errors
/// [`Stop::Failed`] with [`FailureCode::InvalidSource`],
/// [`FailureCode::UnsupportedSource`], [`FailureCode::TooLarge`],
/// [`FailureCode::SourceChanged`] or [`FailureCode::MediaToolMissing`].
pub fn open(path: &Path, selection: Selection) -> Result<Source, Stop> {
    check_regular_path(path)?;
    let file = read_options()
        .open(path)
        .map_err(|e| invalid(format!("Cannot open the source. {e}")))?;
    open_file(path, selection, file, false)
}

fn check_regular_path(path: &Path) -> Result<(), Stop> {
    // Check before opening because some file types can wait for a writer.
    let metadata = std::fs::metadata(path)
        .map_err(|error| invalid(format!("Cannot inspect the source. {error}")))?;
    if !metadata.is_file() {
        return Err(invalid("Select a regular source file."));
    }
    Ok(())
}

/// Opens the source of an accepted comparison with `open`. A source that is
/// gone or replaced follows [`open_accepted`] and is a change.
pub(crate) fn open_compared(
    path: &Path,
    fingerprint: SourceFingerprint,
    video_stream: u32,
    open: impl FnOnce(&Path) -> io::Result<File>,
) -> Result<Source, Stop> {
    let (file, metadata) = open_accepted(path, fingerprint, open).map_err(|error| match error {
        Accepted::Changed => changed(),
        Accepted::Unreadable(e) => invalid(format!("Cannot open the source. {e}")),
    })?;
    let stamp = FileChangeStamp::of(&metadata);
    compared(path, fingerprint, video_stream, file, stamp, false)
}

/// Opens a compared source for a verified sample read: reuse the file
/// already held for hashing, with the change stamp it had when it was
/// verified, and restrict the reader to native Y4M.
pub(crate) fn open_held(
    path: &Path,
    fingerprint: SourceFingerprint,
    video_stream: u32,
    held: &File,
    stamp: FileChangeStamp,
) -> Result<Source, Stop> {
    let file = held
        .try_clone()
        .map_err(|e| invalid(format!("Cannot open the source. {e}")))?;
    compared(path, fingerprint, video_stream, file, stamp, true)
}

/// Routes the accepted `file`, which had `stamp` when it was accepted.
fn compared(
    path: &Path,
    fingerprint: SourceFingerprint,
    video_stream: u32,
    file: File,
    stamp: FileChangeStamp,
    native_only: bool,
) -> Result<Source, Stop> {
    let selection = Selection {
        fingerprint: Some(fingerprint),
        video_stream: Some(video_stream),
    };
    let id = FileId::of_file(&file, path);
    let held = file.try_clone();
    let routed = open_file(path, selection, file, native_only);
    // Routing reads the file, and the tools read the path. Each can fail or
    // pass because the accepted file changed. The change comes first.
    let checked = match (&id, &held) {
        (Ok(id), Ok(held)) => verified_file(path, id, fingerprint, held, stamp),
        // Without a second handle, the path shows a replacement or a write.
        (Ok(id), Err(_)) => named_file(path, id, fingerprint, Some(stamp)),
        // Without an identity, the path shows another file.
        (Err(_), _) => named_path(path, fingerprint),
    }
    .map_err(accepted_stop);
    match routed {
        Ok(source) => checked.map(|()| source),
        Err(stop) => Err(change_first(checked, stop)),
    }
}

/// The end of a read that failed with `stop`. A change that `checked`
/// shows wins. A file that cannot be inspected keeps `stop`.
pub(crate) fn change_first(checked: Result<(), Stop>, stop: Stop) -> Stop {
    match checked {
        Err(Stop::Failed(failure)) if failure.code == FailureCode::SourceChanged => {
            Stop::Failed(failure)
        }
        _ => stop,
    }
}

/// Routes an open file and checks it against the input contract and
/// `selection`.
fn open_file(
    path: &Path,
    selection: Selection,
    mut file: File,
    native_only: bool,
) -> Result<Source, Stop> {
    let metadata = file
        .metadata()
        .map_err(|e| invalid(format!("Cannot inspect the source. {e}")))?;
    if !metadata.is_file() {
        return Err(invalid("Select a regular source file."));
    }
    let stamp = FileChangeStamp::of(&metadata);
    let id = FileId::of_file(&file, path)
        .map_err(|e| invalid(format!("cannot identify the source: {e}")))?;
    let fingerprint = SourceFingerprint::of(&metadata);
    if selection
        .fingerprint
        .is_some_and(|seen| seen != fingerprint)
    {
        return Err(changed());
    }
    if metadata.len() == 0 {
        return Err(invalid("the source is empty"));
    }
    if native_only {
        file.rewind()
            .map_err(|error| invalid(format!("Cannot read the source. {error}")))?;
    }
    // A second handle for reopening at any frame (it shares the cursor,
    // which every reopening sets).
    let identity_file = file
        .try_clone()
        .map_err(|e| invalid(format!("cannot read the source: {e}")))?;
    let mut buffered = BufReader::new(Input::File(file));
    let starts_y4m = buffered
        .fill_buf()
        .map_err(|e| invalid(format!("cannot read the source: {e}")))?
        .starts_with(SIGNATURE);
    if !starts_y4m {
        if native_only {
            return Err(unsupported(
                "A verified compare scan requires a native Y4M encode source.",
            ));
        }
        let tool = media::tool()?;
        let probed = media::probe::probe(tool, path, fingerprint, selection.video_stream)?;
        return Ok(media_source(probed, id, path, identity_file, stamp));
    }
    if selection.video_stream.is_some_and(|stream| stream != 0) {
        return Err(unsupported("a Y4M file has one video stream, stream 0"));
    }
    let (line, header) = read_header(&mut buffered)?;
    let frame_bytes = check_contract(&header)?;
    let frame_count = frame_count(
        &mut buffered,
        metadata.len(),
        line.len() as u64,
        frame_bytes,
    )?;
    let content = header.content_description();
    let facts = SourceFacts {
        reader: SourceReader::Y4m,
        fingerprint,
        file: None,
        video_stream: 0,
        video_tracks: vec![VideoTrack {
            stream: 0,
            codec: "y4m".to_owned(),
            width: Some(header.width),
            height: Some(header.height),
            attached_picture: false,
        }],
        omissions: Omissions::default(),
        width: header.width,
        height: header.height,
        frame_rate: Rational {
            num: header.frame_rate.0,
            den: header.frame_rate.1,
        },
        pixel_aspect: match header.aspect {
            (0, 0) => None,
            (num, den) => Some(Rational { num, den }),
        },
        bit_depth: header.bit_depth,
        chroma: chroma(header.format),
        color: source_color(&header, &content),
        frame_count,
        disclosures: disclosures(&header),
    };
    let seek = Y4mSeek {
        line: line.clone(),
        record: frame_count.map(|_| PLAIN_FRAME_HEADER.len() as u64 + frame_bytes),
    };
    let reader = Y4mReader::new(Cursor::new(line).chain(buffered)).map_err(header_error)?;
    Ok(Source {
        header,
        facts,
        id,
        matrix: None,
        content,
        path: path.to_path_buf(),
        identity_file,
        stamp,
        frames: Frames::Y4m(reader),
        position: 0,
        seek: Some(seek),
    })
}

/// Describes the colour values that the probe can pass to the encoder.
pub(crate) fn source_color(header: &Y4mHeader, content: &ContentDescription) -> SourceColor {
    let stated = |value| (value != ContentDescription::UNSPECIFIED).then_some(value);
    SourceColor {
        primaries: stated(content.color_primaries),
        transfer: stated(content.transfer_characteristics),
        matrix: stated(content.matrix_coefficients),
        full_range: header.color_range.map(|_| content.full_range),
        chroma_siting: content.chroma_sample_position.map(chroma_siting),
    }
}

const fn chroma_siting(position: ChromaSamplePosition) -> ChromaSiting {
    match position {
        ChromaSamplePosition::Left => ChromaSiting::Left,
        ChromaSamplePosition::Center => ChromaSiting::Center,
        ChromaSamplePosition::TopLeft => ChromaSiting::TopLeft,
        ChromaSamplePosition::Top => ChromaSiting::Top,
        ChromaSamplePosition::BottomLeft => ChromaSiting::BottomLeft,
        ChromaSamplePosition::Bottom => ChromaSiting::Bottom,
    }
}

/// Reads only what [`open`] reads and reports it.
///
/// # Errors
/// As [`open`].
pub fn probe(path: &Path, video_stream: Option<u32>) -> Result<SourceFacts, Stop> {
    open(
        path,
        Selection {
            fingerprint: None,
            video_stream,
        },
    )
    .map(|source| source.facts)
}

impl Source {
    /// Makes the frames readable. For the media route this decodes the
    /// selected stream once to prove its timing, geometry and format (see
    /// [`media::scan`]), then starts the decoder and checks the header it
    /// produces against the probe. Nothing is written.
    ///
    /// # Errors
    /// [`Stop::Cancelled`], or a failure of the scan, the decoder start or
    /// the header check.
    pub fn start(&mut self, cancel: &AtomicBool) -> Result<(), Stop> {
        self.start_media(cancel)
            .map_err(|stop| change_first(self.unchanged(), stop))
    }

    fn start_media(&mut self, cancel: &AtomicBool) -> Result<(), Stop> {
        let Frames::Media {
            probed, decoding, ..
        } = &mut self.frames
        else {
            return Ok(());
        };
        if decoding.is_some() {
            return Ok(());
        }
        let tool = media::tool()?;
        let expected = media::scan::scan(tool, &self.path, probed, cancel)?;
        still_the_same(&self.path, &self.id, self.facts.fingerprint)?;
        *decoding = Some(Decoding::start(
            tool,
            &self.path,
            probed,
            &Start::Count(0),
            Some(expected),
        )?);
        Ok(())
    }

    /// For pictures: makes frame `index` the next one [`Self::read_frame`]
    /// returns, through the same decode path as a job. A Y4M file of plain
    /// frame records is reopened at the frame; any other Y4M file is read
    /// from its first frame. The media route reads ahead through a running
    /// decode when `index` is at most `read_ahead` frames on, and otherwise
    /// restarts `ffmpeg` at the frame, without the scan (so frame counts
    /// are not checked).
    ///
    /// # Errors
    /// As [`Self::read_frame`], or when the decode cannot start.
    pub fn position_at(&mut self, index: u64, read_ahead: u64) -> Result<(), Stop> {
        self.seek_to(index, read_ahead)
            .map_err(|stop| change_first(self.unchanged(), stop))
    }

    fn seek_to(&mut self, index: u64, read_ahead: u64) -> Result<(), Stop> {
        if let Some(seek) = &self.seek {
            let (offset, at) = match seek.record {
                Some(record) => (record.saturating_mul(index), index),
                None if index >= self.position => return self.skip_to(index),
                None => (0, 0),
            };
            let mut file = self
                .identity_file
                .try_clone()
                .map_err(|e| invalid(format!("cannot read the source: {e}")))?;
            file.seek(SeekFrom::Start(seek.line.len() as u64 + offset))
                .map_err(|e| invalid(format!("cannot read the source: {e}")))?;
            let input = Cursor::new(seek.line.clone()).chain(BufReader::new(Input::File(file)));
            self.frames = Frames::Y4m(Y4mReader::new(input).map_err(header_error)?);
            self.position = at;
            return self.skip_to(index);
        }
        let Frames::Media {
            probed,
            decoding,
            times,
        } = &mut self.frames
        else {
            return Ok(());
        };
        let running = decoding.as_ref().is_some_and(|d| d.decoder.is_some());
        if running && index >= self.position && index - self.position <= read_ahead {
            return self.skip_to(index);
        }
        // The old decode is killed and reaped before the new one starts.
        *decoding = None;
        let tool = media::tool()?;
        // Near the start, counting costs no more than a seek would.
        let start = if index > read_ahead {
            times
                .get_or_insert_with(|| Finder::of(tool, &self.path, probed))
                .start(tool, &self.path, probed, index)
        } else {
            Start::Count(index)
        };
        *decoding = Some(Decoding::start(tool, &self.path, probed, &start, None)?);
        self.position = index;
        Ok(())
    }

    /// Reads and drops frames until `index` is next.
    fn skip_to(&mut self, index: u64) -> Result<(), Stop> {
        while self.position < index {
            if self.read_frame()?.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// The index of the frame [`Self::read_frame`] returns next.
    #[must_use]
    pub const fn position(&self) -> u64 {
        self.position
    }

    /// The frame count: the file's for Y4M, the scan's after
    /// [`Self::start`] for the media route.
    #[must_use]
    pub fn frame_count(&self) -> Option<u64> {
        self.facts.frame_count.or(match &self.frames {
            Frames::Media {
                decoding: Some(decoding),
                ..
            } => decoding.expected,
            _ => None,
        })
    }

    /// Kills a running media decode from another thread; a read blocked on
    /// it then fails.
    #[must_use]
    pub fn killer(&self) -> Option<media::process::Killer> {
        match &self.frames {
            Frames::Media {
                decoding:
                    Some(Decoding {
                        decoder: Some(decoder),
                        ..
                    }),
                ..
            } => Some(decoder.killer()),
            _ => None,
        }
    }

    /// Stops a running media decode, releasing its process; positioning
    /// starts a new one.
    pub fn rest(&mut self) {
        if let Frames::Media { decoding, .. } = &mut self.frames {
            *decoding = None;
        }
    }

    /// For the media route: whether pictures find far frames by time
    /// (`Some(true)`) or by counting (`Some(false)`); `None` before the
    /// first far frame was asked for, or for Y4M.
    #[must_use]
    pub fn reads_by_time(&self) -> Option<bool> {
        match &self.frames {
            Frames::Media {
                times: Some(times), ..
            } => Some(matches!(times, Finder::Time(_))),
            _ => None,
        }
    }

    /// Whether the file is still the one opened.
    ///
    /// # Errors
    /// [`FailureCode::SourceChanged`].
    pub fn unchanged(&self) -> Result<(), Stop> {
        still_the_same(&self.path, &self.id, self.facts.fingerprint)
    }

    pub(crate) fn check_verified(&self) -> Result<(), Stop> {
        still_verified(
            &self.path,
            &self.id,
            self.facts.fingerprint,
            &self.identity_file,
            self.stamp,
        )
    }

    /// Reads the actual native source file from its first byte, then restores
    /// the cursor shared with the frame reader.
    pub(crate) fn read_verified<T>(
        &self,
        read: impl FnOnce(&File) -> io::Result<T>,
    ) -> Result<T, Stop> {
        self.check_verified()?;
        let mut file = &self.identity_file;
        let result = (|| {
            let position = file.stream_position()?;
            file.rewind()?;
            let result = read(file);
            file.seek(SeekFrom::Start(position))?;
            result
        })();
        // The check comes before the error of the read: a change wins.
        self.check_verified()?;
        result.map_err(|e| invalid(format!("Cannot read the source. {e}")))
    }

    /// Hash the file already opened. Restore the shared cursor before the
    /// Y4M reader uses the file again.
    pub(crate) fn pass_identity(
        &self,
        cancel: &AtomicBool,
    ) -> Result<crate::artifact::SourceIdentity, Stop> {
        self.unchanged()?;
        let mut file = &self.identity_file;
        let digest = (|| {
            let position = file.stream_position().map_err(hash_io)?;
            file.seek(SeekFrom::Start(0)).map_err(hash_io)?;
            let digest = crate::artifact::hash_source(&mut file, cancel);
            file.seek(SeekFrom::Start(position)).map_err(hash_io)?;
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Stop::Cancelled);
            }
            digest.map_err(hash_io)
        })();
        let sha256 = digest.map_err(|stop| change_first(self.unchanged(), stop))?;
        self.unchanged()?;
        let adapter = match &self.frames {
            Frames::Y4m(_) => None,
            Frames::Media { probed, .. } => {
                let tool = media::tool()?;
                Some(
                    serde_json::to_string(&(
                        &tool.identity,
                        &probed.pix_fmt,
                        probed.repack,
                        probed.time_base,
                    ))
                    .map_err(hash_io)?,
                )
            }
        };
        // The artifact carries an exact frame count. A probe may estimate it.
        let mut facts = self.facts.clone();
        facts.frame_count = None;
        Ok(crate::artifact::SourceIdentity {
            sha256,
            facts,
            adapter,
        })
    }

    /// The next frame's planes, or `None` after the last one. For the media
    /// route the end is accepted only when the decoder exited cleanly after
    /// exactly the scanned number of frames and the file is unchanged.
    ///
    /// # Errors
    /// [`FailureCode::InvalidSource`] for a malformed, truncated or
    /// miscounted stream, [`FailureCode::SourceChanged`], or
    /// [`FailureCode::Encoder`] when called before [`Self::start`].
    pub fn read_frame(&mut self) -> Result<Option<[Vec<u16>; 3]>, Stop> {
        let frame = self
            .next_frame()
            .map_err(|stop| change_first(self.unchanged(), stop))?;
        if frame.is_some() {
            self.position += 1;
        }
        Ok(frame)
    }

    fn next_frame(&mut self) -> Result<Option<[Vec<u16>; 3]>, Stop> {
        let decoding = match &mut self.frames {
            Frames::Y4m(reader) => return reader.read_frame().map_err(read_error),
            Frames::Media {
                decoding: Some(decoding),
                ..
            } => decoding,
            Frames::Media { decoding: None, .. } => {
                return Err(Stop::failed(
                    FailureCode::Encoder,
                    "the source was read before it was started",
                ));
            }
        };
        let frame = match decoding.reader.read_frame() {
            Ok(frame) => frame,
            Err(error) => {
                let problem = read_error(error);
                return Err(match decoding.decoder.take() {
                    Some(decoder) => decoder.fail(problem),
                    None => problem,
                });
            }
        };
        if frame.is_some() {
            decoding.read += 1;
            if let Some(expected) = decoding.expected.filter(|&e| decoding.read > e) {
                let problem = invalid(format!(
                    "ffmpeg produced more frames than the {expected} the scan found"
                ));
                return Err(match decoding.decoder.take() {
                    Some(decoder) => decoder.fail(problem),
                    None => problem,
                });
            }
            return Ok(frame);
        }
        if let Some(decoder) = decoding.decoder.take() {
            decoder.finish()?;
        }
        if let Some(expected) = decoding.expected.filter(|&e| e != decoding.read) {
            return Err(invalid(format!(
                "ffmpeg produced {} frames, but the scan found {expected}",
                decoding.read
            )));
        }
        still_the_same(&self.path, &self.id, self.facts.fingerprint).map(|()| None)
    }
}

impl Decoding {
    /// Starts `ffmpeg` at frame `first` and checks the header it produces.
    fn start(
        tool: &media::Tool,
        path: &Path,
        probed: &Probed,
        start: &Start,
        expected: Option<u64>,
    ) -> Result<Self, Stop> {
        let (decoder, stdout) = media::decode::start(tool, path, probed, start)?;
        let mut buffered = BufReader::new(Input::Pipe(stdout));
        let checked = read_header(&mut buffered).and_then(|(line, header)| {
            check_contract(&header)?;
            // A decode that starts later (by count or with `-copyts` by
            // time) can make the muxer guess another rate from the frames
            // it passes, or none; it is checked for everything else.
            let rate = *start == Start::Count(0);
            matches(&header, &probed.header, rate)?;
            Y4mReader::new(Cursor::new(line).chain(buffered)).map_err(header_error)
        });
        match checked {
            Ok(reader) => Ok(Self {
                reader,
                decoder: Some(decoder),
                expected,
                read: 0,
            }),
            Err(problem) => Err(decoder.fail(problem)),
        }
    }
}

fn hash_io(error: impl std::fmt::Display) -> Stop {
    invalid(format!("Cannot identify the first-pass source. {error}"))
}

/// Read-only options whose open does not wait. A replacement between the
/// regular-file check and the open can be a FIFO: on Unix it then opens at
/// once, and the check of the opened handle refuses it.
pub(crate) fn read_options() -> std::fs::OpenOptions {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        options.custom_flags(i32::from_ne_bytes(
            rustix::fs::OFlags::NONBLOCK.bits().to_ne_bytes(),
        ));
    }
    options
}

/// Open an analysis source for content verification and later reads.
pub(crate) fn open_verified(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        // Permit other readers. Deny handles with write or delete access.
        const FILE_SHARE_READ: u32 = 1;
        read_options().share_mode(FILE_SHARE_READ).open(path)
    }
    #[cfg(not(windows))]
    {
        read_options().open(path)
    }
}

/// Why a file that the app accepted did not open.
#[derive(Debug)]
pub(crate) enum Accepted {
    /// The path no longer names the accepted regular file.
    Changed,
    /// The accepted file is still at the path, but it does not open.
    Unreadable(io::Error),
}

/// Classifies an error about the path of an accepted file. A path that
/// names nothing is a change. Any other error, such as a refused search of
/// a parent directory, leaves the file unreadable.
pub(crate) fn accepted_error(error: io::Error) -> Accepted {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Accepted::Changed,
        _ => Accepted::Unreadable(error),
    }
}

fn accepted_stop(accepted: Accepted) -> Stop {
    match accepted {
        Accepted::Changed => changed(),
        Accepted::Unreadable(error) => invalid(format!("Cannot inspect the file. {error}")),
    }
}

/// Opens the file the app accepted with `expected`, with `open`. A missing
/// file, another object type or another fingerprint is a change. An open
/// error is a change too, unless the path still names the expected file:
/// Windows refuses to open a directory. Another stat error is
/// [`accepted_error`].
///
/// A file that waits for deletion on Windows is unreadable, not changed.
/// Windows refuses its open and its stat with the access error that it also
/// gives for a file the user cannot read, so the two are the same here. The
/// read is refused in both cases. The accepted evidence stays until the path
/// names nothing: then the stat reports a missing file, which is a change.
pub(crate) fn open_accepted(
    path: &Path,
    expected: SourceFingerprint,
    open: impl FnOnce(&Path) -> io::Result<File>,
) -> Result<(File, std::fs::Metadata), Accepted> {
    // Before opening: opening a FIFO waits for a writer.
    named_path(path, expected)?;
    let file = open(path).map_err(|error| match named_path(path, expected) {
        Ok(()) => Accepted::Unreadable(error),
        Err(accepted) => accepted,
    })?;
    let metadata = file.metadata().map_err(Accepted::Unreadable)?;
    if !named(&metadata, expected) {
        return Err(Accepted::Changed);
    }
    Ok((file, metadata))
}

fn named(metadata: &std::fs::Metadata, expected: SourceFingerprint) -> bool {
    metadata.is_file() && SourceFingerprint::of(metadata) == expected
}

/// Whether `path` names a regular file with the fingerprint `expected`. A
/// stat error is classified by [`accepted_error`].
fn named_path(path: &Path, expected: SourceFingerprint) -> Result<(), Accepted> {
    let metadata = std::fs::metadata(path).map_err(accepted_error)?;
    if named(&metadata, expected) {
        Ok(())
    } else {
        Err(Accepted::Changed)
    }
}

/// Detects a Unix file change even if its modification time is restored.
/// Windows readers use an open handle that denies write and delete access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileChangeStamp {
    #[cfg(unix)]
    changed: (i64, i64),
}

impl FileChangeStamp {
    #[allow(unused_variables)] // Unix supplies the change time.
    pub(crate) fn of(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                changed: (metadata.ctime(), metadata.ctime_nsec()),
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }
}

/// Check both the original handle and the path before using verified evidence.
pub(crate) fn still_verified(
    path: &Path,
    id: &FileId,
    fingerprint: SourceFingerprint,
    file: &File,
    stamp: FileChangeStamp,
) -> Result<(), Stop> {
    verified_file(path, id, fingerprint, file, stamp).map_err(accepted_stop)
}

/// [`still_verified`] for a reader with its own codes.
pub(crate) fn verified_file(
    path: &Path,
    id: &FileId,
    fingerprint: SourceFingerprint,
    file: &File,
    stamp: FileChangeStamp,
) -> Result<(), Accepted> {
    let handle = file
        .metadata()
        .map_err(Accepted::Unreadable)
        .and_then(|metadata| {
            if FileChangeStamp::of(&metadata) == stamp
                && SourceFingerprint::of(&metadata) == fingerprint
            {
                Ok(())
            } else {
                Err(Accepted::Changed)
            }
        });
    // The handle first, the path last. One lookup of the path shows a
    // replacement by its identity and a write to the same file by its status
    // time, so the last check sees each kind of change before it.
    // A change seen by either check wins over the other check's error.
    match (handle, named_file(path, id, fingerprint, Some(stamp))) {
        (Err(Accepted::Changed), _) | (_, Err(Accepted::Changed)) => Err(Accepted::Changed),
        (Err(error), _) | (_, Err(error)) => Err(error),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// The tools open the file by name; it must still be the one probed.
pub(crate) fn still_the_same(
    path: &Path,
    id: &FileId,
    seen: SourceFingerprint,
) -> Result<(), Stop> {
    same_file(path, id, seen).map_err(accepted_stop)
}

/// Whether `path` still names the file `id` with `seen`. A stat error is
/// classified by [`accepted_error`].
pub(crate) fn same_file(path: &Path, id: &FileId, seen: SourceFingerprint) -> Result<(), Accepted> {
    named_file(path, id, seen, None)
}

/// [`same_file`], and with `stamp` also whether the file is as its handle
/// saw it. The fingerprint, the identity and the stamp come from one lookup
/// of the path, so a replacement between two lookups cannot mix two files.
fn named_file(
    path: &Path,
    id: &FileId,
    seen: SourceFingerprint,
    stamp: Option<FileChangeStamp>,
) -> Result<(), Accepted> {
    let (now_id, now) = FileId::with_metadata(path).map_err(accepted_error)?;
    if SourceFingerprint::of(&now) != seen
        || now_id != *id
        || stamp.is_some_and(|stamp| FileChangeStamp::of(&now) != stamp)
    {
        return Err(Accepted::Changed);
    }
    Ok(())
}

/// Reads and parses one stream header line, keeping its bytes.
fn read_header(reader: &mut BufReader<Input>) -> Result<(Vec<u8>, Y4mHeader), Stop> {
    let mut line = Vec::new();
    (&mut *reader)
        .take(HEADER_SCAN_BYTES)
        .read_until(b'\n', &mut line)
        .map_err(|e| invalid(format!("cannot read the source: {e}")))?;
    let header = *Y4mReader::new(line.as_slice())
        .map_err(header_error)?
        .header();
    Ok((line, header))
}

/// The decoder's header must say what the probe said.
fn matches(found: &Y4mHeader, want: &Y4mHeader, with_rate: bool) -> Result<(), Stop> {
    let rate = |(num, den): (u32, u32)| {
        let (mut a, mut b) = (num, den);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        (num / a.max(1), den / a.max(1))
    };
    let key = |h: &Y4mHeader| {
        let rate = if with_rate {
            rate(h.frame_rate)
        } else {
            (0, 0)
        };
        (h.width, h.height, h.bit_depth, h.format, rate)
    };
    if key(found) == key(want) {
        Ok(())
    } else {
        Err(invalid(format!(
            "ffmpeg produced {:?}, but the probe found {:?} (width, height, bits, layout, rate)",
            key(found),
            key(want)
        )))
    }
}

/// Maps a frame read error.
#[must_use]
pub fn read_error(error: Y4mError) -> Stop {
    match error {
        Y4mError::Io(e) => invalid(format!("cannot read the source: {e}")),
        other => invalid(other.to_string()),
    }
}

/// Applies the input contract to a stream header and returns the bytes of
/// one frame's samples.
///
/// # Errors
/// [`FailureCode::UnsupportedSource`], [`FailureCode::InvalidSource`] for an
/// invalid aspect ratio, or [`FailureCode::TooLarge`].
pub fn check_contract(header: &Y4mHeader) -> Result<u64, Stop> {
    if !matches!(header.bit_depth, 8 | 10) {
        return Err(unsupported(format!(
            "{}-bit samples are not supported; use 8-bit or 10-bit input",
            header.bit_depth
        )));
    }
    match header.aspect {
        (0, 0) => {}
        (0, _) | (_, 0) => {
            return Err(invalid(format!(
                "pixel aspect ratio {}:{} is invalid",
                header.aspect.0, header.aspect.1
            )));
        }
        (num, den) if num != den => {
            return Err(unsupported(format!(
                "non-square pixels ({num}:{den}) are not supported yet"
            )));
        }
        _ => {}
    }
    if header.color_range == Some(Y4mColorRange::Full) {
        return Err(unsupported("full-range samples are not supported yet"));
    }
    let bytes_per_sample = if header.bit_depth > 8 { 2 } else { 1 };
    let samples: u64 = header
        .plane_sizes()
        .iter()
        .map(|&(w, h)| w as u64 * h as u64)
        .sum();
    let in_flight = samples * 2 * FRAMES_IN_FLIGHT;
    if in_flight > MEMORY_BUDGET_BYTES {
        return Err(Stop::failed(
            FailureCode::TooLarge,
            format!(
                "a {}x{} job needs about {} MiB, over the {} MiB budget",
                header.width,
                header.height,
                in_flight >> 20,
                MEMORY_BUDGET_BYTES >> 20
            ),
        ));
    }
    Ok(samples * bytes_per_sample)
}

/// The frame count, when the file is exactly a whole number of plain frame
/// records. The first and last records are checked; since a record is never
/// shorter than a plain one, a plain last record at the expected offset means
/// every record before it is plain too.
fn frame_count(
    file: &mut BufReader<Input>,
    file_len: u64,
    header_len: u64,
    frame_bytes: u64,
) -> Result<Option<u64>, Stop> {
    let body = file_len.saturating_sub(header_len);
    if body == 0 {
        return Err(invalid("the source has no frames"));
    }
    let record = PLAIN_FRAME_HEADER.len() as u64 + frame_bytes;
    if !body.is_multiple_of(record) {
        return Ok(None);
    }
    let count = body / record;
    let read = |file: &mut BufReader<Input>, at: u64| -> io::Result<bool> {
        let mut bytes = [0; PLAIN_FRAME_HEADER.len()];
        file.seek(SeekFrom::Start(at))?;
        file.read_exact(&mut bytes)?;
        Ok(&bytes == PLAIN_FRAME_HEADER)
    };
    let plain = read(file, header_len)
        .and_then(|first| Ok(first && read(file, header_len + (count - 1) * record)?))
        .and_then(|plain| file.seek(SeekFrom::Start(header_len)).map(|_| plain))
        .map_err(|e| invalid(format!("cannot read the source: {e}")))?;
    Ok(plain.then_some(count))
}

impl Seek for Input {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(file) => file.seek(position),
            Self::Pipe(_) => Err(io::Error::from(io::ErrorKind::Unsupported)),
        }
    }
}

/// Every layout the pinned encoder takes; each is tested end to end.
pub(crate) fn chroma(format: PixelFormat) -> ChromaLayout {
    match format {
        PixelFormat::Monochrome => ChromaLayout::Monochrome,
        PixelFormat::Yuv420 => ChromaLayout::Yuv420,
        PixelFormat::Yuv422 => ChromaLayout::Yuv422,
        PixelFormat::Yuv444 => ChromaLayout::Yuv444,
    }
}

fn disclosures(header: &Y4mHeader) -> Vec<Disclosure> {
    // Y4M has no field for primaries, transfer or matrix, so this always
    // applies.
    let mut disclosures = vec![Disclosure::ColorUnspecified];
    if header.interlace == '?' {
        disclosures.push(Disclosure::ScanUnspecified);
    }
    disclosures
}

fn header_error(error: Y4mError) -> Stop {
    match error {
        Y4mError::InvalidTag { tag: 'I', value } if matches!(value.as_str(), "t" | "b" | "m") => {
            unsupported(format!(
                "interlaced sources (I{value}) are not supported; only progressive"
            ))
        }
        Y4mError::InvalidTag {
            tag: tag @ ('W' | 'H'),
            value,
        } if value
            .parse::<u64>()
            .is_ok_and(|v| v > u64::from(MAX_FRAME_DIMENSION)) =>
        {
            Stop::failed(
                FailureCode::TooLarge,
                format!("{tag}{value} exceeds the encoder limit of {MAX_FRAME_DIMENSION}"),
            )
        }
        Y4mError::UnsupportedColorspace(colorspace) => {
            unsupported(format!("Y4M colourspace {colorspace:?} is not supported"))
        }
        other => read_error(other),
    }
}

fn changed() -> Stop {
    Stop::failed(
        FailureCode::SourceChanged,
        "the source file changed since it was probed; probe it again",
    )
}

fn invalid(message: impl Into<String>) -> Stop {
    Stop::failed(FailureCode::InvalidSource, message)
}

fn unsupported(message: impl Into<String>) -> Stop {
    Stop::failed(FailureCode::UnsupportedSource, message)
}

#[cfg(test)]
mod accepted_file_tests {
    use super::*;

    fn code(result: Result<Source, Stop>) -> Option<FailureCode> {
        match result {
            Err(Stop::Failed(failure)) => Some(failure.code),
            _ => None,
        }
    }

    #[test]
    fn an_accepted_source_that_is_gone_or_replaced_changed() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.y4m");
        std::fs::write(&path, b"YUV4MPEG2 W2 H2 F24:1 Ip C420\nFRAME\n\0\0\0\0\0\0")?;
        let fingerprint = SourceFingerprint::of(&std::fs::metadata(&path)?);
        let compared =
            |path: &Path| open_compared(path, fingerprint, 0, |path| read_options().open(path));
        let job = Selection {
            fingerprint: Some(fingerprint),
            video_stream: Some(0),
        };
        assert!(compared(&path).is_ok());
        let longer = SourceFingerprint {
            len: fingerprint.len + 1,
            ..fingerprint
        };
        let open_file = |path: &Path| read_options().open(path);
        assert!(matches!(
            open_accepted(&path, longer, open_file),
            Err(Accepted::Changed)
        ));
        let refused = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(matches!(
            open_accepted(&path, fingerprint, refused),
            Err(Accepted::Unreadable(_))
        ));
        // The path changes between the check and the open.
        let replaced = |path: &Path| {
            std::fs::write(path, b"other")?;
            refused(path)
        };
        assert!(matches!(
            open_accepted(&path, fingerprint, replaced),
            Err(Accepted::Changed)
        ));
        // An encode job keeps its own code for a source that is gone.
        std::fs::remove_file(&path)?;
        assert_eq!(code(compared(&path)), Some(FailureCode::SourceChanged));
        assert_eq!(code(open(&path, job)), Some(FailureCode::InvalidSource));
        std::fs::create_dir(&path)?;
        assert_eq!(code(compared(&path)), Some(FailureCode::SourceChanged));
        assert_eq!(code(open(&path, job)), Some(FailureCode::InvalidSource));
        Ok(())
    }

    /// The accepted file is replaced after it opened, by a file with its
    /// size and modification time that no reader takes. The routing failure
    /// does not hide the change.
    #[cfg(unix)]
    #[test]
    fn a_routing_failure_does_not_hide_a_replaced_source() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.mkv");
        let other = dir.path().join("other.mkv");
        std::fs::write(&path, b"not a media file")?;
        std::fs::write(&other, b"another bad file")?;
        File::options()
            .write(true)
            .open(&other)?
            .set_modified(std::fs::metadata(&path)?.modified()?)?;
        let fingerprint = SourceFingerprint::of(&std::fs::metadata(&path)?);
        assert_eq!(
            fingerprint,
            SourceFingerprint::of(&std::fs::metadata(&other)?)
        );
        let open = |path: &Path| read_options().open(path);
        // The unchanged file keeps the routing refusal.
        assert_ne!(
            code(open_compared(&path, fingerprint, 0, open)),
            Some(FailureCode::SourceChanged)
        );
        let replaced = |path: &Path| {
            let file = open(path)?;
            std::fs::rename(&other, path)?;
            Ok(file)
        };
        assert_eq!(
            code(open_compared(&path, fingerprint, 0, replaced)),
            Some(FailureCode::SourceChanged)
        );
        Ok(())
    }

    /// The check of the path is the last check of a verified file. It shows
    /// a write that keeps the size and the modification time.
    #[cfg(unix)]
    #[test]
    fn the_path_check_shows_a_write_that_keeps_the_fingerprint() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.ivf");
        std::fs::write(&path, b"source")?;
        let (id, metadata) = FileId::with_metadata(&path)?;
        assert_eq!(id, FileId::of_path(&path)?);
        let (fingerprint, stamp) = (
            SourceFingerprint::of(&metadata),
            FileChangeStamp::of(&metadata),
        );
        assert!(named_file(&path, &id, fingerprint, Some(stamp)).is_ok());
        // The status time has a coarse clock on some file systems.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let writer = File::options().write(true).open(&path)?;
        io::Write::write_all(&mut &writer, b"change")?;
        writer.set_modified(metadata.modified()?)?;
        drop(writer);
        assert!(same_file(&path, &id, fingerprint).is_ok());
        assert!(matches!(
            named_file(&path, &id, fingerprint, Some(stamp)),
            Err(Accepted::Changed)
        ));
        Ok(())
    }

    /// A stat that the system refuses, for example in a directory that
    /// cannot be searched, does not show a change.
    #[cfg(unix)]
    #[test]
    fn a_refused_stat_is_unreadable_not_changed() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder)?;
        let path = folder.join("source.y4m");
        std::fs::write(&path, b"YUV4MPEG2 W2 H2 F24:1 Ip C420\nFRAME\n\0\0\0\0\0\0")?;
        let opened = open_compared(
            &path,
            SourceFingerprint::of(&std::fs::metadata(&path)?),
            0,
            |path| read_options().open(path),
        )
        .map_err(|_| io::Error::other("Open the source."))?;
        let fingerprint = opened.facts.fingerprint;
        let search =
            |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode));
        search(0o000)?;
        // A privileged user searches the folder anyway.
        let refused = std::fs::metadata(&path).is_err();
        let accepted = open_accepted(&path, fingerprint, |path| read_options().open(path));
        let same = opened.unchanged();
        search(0o700)?;
        if refused {
            assert!(
                matches!(accepted, Err(Accepted::Unreadable(_))),
                "{accepted:?}"
            );
            assert!(
                matches!(&same, Err(Stop::Failed(failure)) if failure.code == FailureCode::InvalidSource),
                "{same:?}"
            );
        }
        assert!(opened.unchanged().is_ok());
        Ok(())
    }

    /// The accepted file is written in place after it was verified, with
    /// its size and modification time kept. The routing of the held file
    /// fails or passes on the new bytes. The change stamp of the verified
    /// file shows the write in both cases.
    #[cfg(unix)]
    #[test]
    fn a_held_source_shows_a_write_that_keeps_the_fingerprint() -> io::Result<()> {
        let y4m: &[u8] = b"YUV4MPEG2 W2 H2 F24:1 Ip C420\nFRAME\n\0\0\0\0\0\0";
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.y4m");
        for rewrite in [vec![b'x'; y4m.len()], y4m.to_vec()] {
            std::fs::write(&path, y4m)?;
            let held = read_options().open(&path)?;
            let metadata = held.metadata()?;
            let (fingerprint, stamp) = (
                SourceFingerprint::of(&metadata),
                FileChangeStamp::of(&metadata),
            );
            // The status time has a coarse clock on some file systems.
            std::thread::sleep(std::time::Duration::from_millis(20));
            let writer = File::options().write(true).open(&path)?;
            io::Write::write_all(&mut &writer, &rewrite)?;
            writer.set_modified(metadata.modified()?)?;
            drop(writer);
            assert_eq!(
                code(open_held(&path, fingerprint, 0, &held, stamp)),
                Some(FailureCode::SourceChanged)
            );
        }
        Ok(())
    }

    /// A change that the open handle shows wins over a refused stat of the path.
    #[cfg(unix)]
    #[test]
    fn a_change_of_the_handle_wins_over_a_refused_stat() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder)?;
        let path = folder.join("source.ivf");
        std::fs::write(&path, b"source")?;
        let file = read_options().open(&path)?;
        let metadata = file.metadata()?;
        let (fingerprint, stamp) = (
            SourceFingerprint::of(&metadata),
            FileChangeStamp::of(&metadata),
        );
        let id = FileId::of_file(&file, &path)?;
        std::fs::write(&path, b"changed in place")?;
        let search =
            |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode));
        search(0o000)?;
        // A privileged user searches the folder anyway.
        let refused = std::fs::metadata(&path).is_err();
        let verified = verified_file(&path, &id, fingerprint, &file, stamp);
        search(0o700)?;
        if refused {
            assert!(matches!(verified, Err(Accepted::Changed)), "{verified:?}");
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod verified_file_tests {
    use super::*;

    #[test]
    fn a_verified_reader_excludes_writes_and_deletion() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.ivf");
        std::fs::write(&path, b"source")?;
        let writer = File::options().write(true).open(&path)?;
        assert!(open_verified(&path).is_err());
        drop(writer);

        let reader = open_verified(&path)?;
        let other_reader = open_verified(&path)?;
        assert!(File::options().write(true).open(&path).is_err());
        assert!(std::fs::remove_file(&path).is_err());

        drop(other_reader);
        drop(reader);
        std::fs::remove_file(path)
    }

    fn accepted(path: &Path) -> io::Result<(FileId, SourceFingerprint)> {
        let (id, metadata) = FileId::with_metadata(path)?;
        Ok((id, SourceFingerprint::of(&metadata)))
    }

    /// Another handle that denies all sharing does not hide the identity of
    /// the file: the identity check says unchanged. Only a read of its data
    /// is refused, and then the file is unreadable, not another file. A
    /// writer also refuses the verified open.
    #[test]
    fn a_locked_file_keeps_its_identity_and_refuses_a_read() -> io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.ivf");
        std::fs::write(&path, b"source")?;
        let (id, fingerprint) = accepted(&path)?;
        let lock = File::options().read(true).share_mode(0).open(&path)?;
        assert_eq!(accepted(&path)?, (id.clone(), fingerprint));
        let same = same_file(&path, &id, fingerprint);
        assert!(same.is_ok(), "{same:?}");
        let open = open_accepted(&path, fingerprint, open_verified).map(drop);
        assert!(matches!(open, Err(Accepted::Unreadable(_))), "{open:?}");
        drop(lock);

        let writer = File::options().write(true).open(&path)?;
        let open = open_accepted(&path, fingerprint, open_verified).map(drop);
        assert!(matches!(open, Err(Accepted::Unreadable(_))), "{open:?}");
        drop(writer);
        assert!(same_file(&path, &id, fingerprint).is_ok());
        assert!(open_accepted(&path, fingerprint, open_verified).is_ok());
        Ok(())
    }

    /// A directory at the path is a change. A file that waits for deletion
    /// is unreadable until its name is gone; then it is a change.
    #[test]
    fn a_directory_or_a_deleted_file_follows_the_rule() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.ivf");
        std::fs::write(&path, b"source")?;
        let (id, fingerprint) = accepted(&path)?;
        let holder = File::open(&path)?;
        std::fs::remove_file(&path)?;
        // Windows removes the name at once when the file system supports it.
        let gone = matches!(std::fs::metadata(&path),
            Err(error) if error.kind() == io::ErrorKind::NotFound);
        let expected = |accepted: &Result<(), Accepted>| match accepted {
            Err(Accepted::Changed) => gone,
            Err(Accepted::Unreadable(_)) => !gone,
            Ok(()) => false,
        };
        let same = same_file(&path, &id, fingerprint);
        assert!(expected(&same), "gone: {gone}, {same:?}");
        let open = open_accepted(&path, fingerprint, open_verified).map(drop);
        assert!(expected(&open), "gone: {gone}, {open:?}");
        drop(holder);

        std::fs::create_dir(&path)?;
        let same = same_file(&path, &id, fingerprint);
        assert!(matches!(same, Err(Accepted::Changed)), "{same:?}");
        let open = open_accepted(&path, fingerprint, open_verified).map(drop);
        assert!(matches!(open, Err(Accepted::Changed)), "{open:?}");
        Ok(())
    }

    /// The held handle of a verified read denies a write and a deletion, so
    /// the path keeps the held file and the held source opens.
    #[test]
    fn a_held_source_keeps_its_path() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.y4m");
        std::fs::write(&path, b"YUV4MPEG2 W2 H2 F24:1 Ip C420\nFRAME\n\0\0\0\0\0\0")?;
        let held = open_verified(&path)?;
        let metadata = held.metadata()?;
        let fingerprint = SourceFingerprint::of(&metadata);
        assert!(File::options().write(true).open(&path).is_err());
        assert!(std::fs::remove_file(&path).is_err());
        let stamp = FileChangeStamp::of(&metadata);
        let source = open_held(&path, fingerprint, 0, &held, stamp).map_err(io::Error::other)?;
        assert!(source.check_verified().is_ok());
        Ok(())
    }
}

#[cfg(test)]
mod plain_path_tests {
    use super::{WirePath, plain_windows_path, resolve_with};

    #[test]
    fn a_file_that_canonicalize_cannot_resolve_has_its_absolute_path_as_key() -> std::io::Result<()>
    {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("a.y4m"), b"")?;
        let fails = |_: &std::path::Path| Err(std::io::Error::other("no final path"));
        let key = |spelling: std::path::PathBuf| {
            let mut path = WirePath::from_path(&spelling);
            let key = resolve_with(&mut path, fails);
            assert_eq!(key.as_ref(), Some(&path), "the read uses the key");
            key
        };
        let expected = Some(WirePath::from_path(&dir.path().join("a.y4m")));
        assert_eq!(key(dir.path().join("a.y4m")), expected);
        assert_eq!(key(dir.path().join(".").join("a.y4m")), expected);
        let doubled = format!(
            "{}{}{}a.y4m",
            dir.path().display(),
            std::path::MAIN_SEPARATOR,
            std::path::MAIN_SEPARATOR
        );
        assert_eq!(key(doubled.into()), expected);
        // A path that names no file stays unresolved.
        let mut missing = WirePath::from_path(&dir.path().join("b.y4m"));
        assert_eq!(resolve_with(&mut missing, fails), None);
        assert_eq!(missing, WirePath::from_path(&dir.path().join("b.y4m")));
        Ok(())
    }

    #[test]
    fn a_verbatim_path_becomes_plain_when_it_names_the_same_file() {
        let plain = |verbatim| plain_windows_path(verbatim);
        assert_eq!(
            plain(r"\\?\C:\media\a.y4m").as_deref(),
            Some(r"C:\media\a.y4m")
        );
        assert_eq!(plain(r"\\?\d:\").as_deref(), Some(r"d:\"));
        assert_eq!(
            plain(r"\\?\UNC\server\share\a.ivf").as_deref(),
            Some(r"\\server\share\a.ivf")
        );
        assert_eq!(
            plain(r"\\?\C:\x\com10.y4m").as_deref(),
            Some(r"C:\x\com10.y4m")
        );
        assert_eq!(
            plain(r"\\?\C:\x\console.y4m").as_deref(),
            Some(r"C:\x\console.y4m")
        );
    }

    #[test]
    fn a_verbatim_path_stays_verbatim_when_the_plain_form_names_another_file() {
        for verbatim in [
            // Windows removes a trailing dot or space of a plain component.
            r"\\?\C:\media\a.",
            r"\\?\C:\media\a ",
            r"\\?\C:\dir.\a.y4m",
            // A reserved name is a device in a plain path.
            r"\\?\C:\media\NUL",
            r"\\?\C:\media\con.y4m",
            r"\\?\C:\media\Com1 .txt",
            r"\\?\C:\media\lpt9",
            "\\\\?\\C:\\media\\COM\u{b9}",
            r"\\?\C:\media\CONIN$",
            // A plain path splits at `/` and does not keep `.` or `..`.
            r"\\?\C:\a/b",
            r"\\?\C:\a\..\b",
            r"\\?\C:\a\.\b",
            r"\\?\C:\a\\b",
            r"\\?\UNC\server\\a",
            // Not a drive or a UNC share.
            r"\\?\Volume{0}\a",
            r"\\?\C:",
            r"C:\media\a.y4m",
            r"\\server\share\a",
        ] {
            assert_eq!(plain_windows_path(verbatim), None, "{verbatim}");
        }
        // MAX_PATH: 259 units are plain, more stay verbatim.
        let name = |units: usize| format!(r"\\?\C:\{}", "a".repeat(units - 3));
        assert!(plain_windows_path(&name(259)).is_some());
        assert_eq!(plain_windows_path(&name(260)), None);
    }

    #[cfg(windows)]
    #[test]
    fn canonical_paths_on_windows_are_plain_when_that_is_lossless() -> std::io::Result<()> {
        use std::path::{Path, PathBuf};

        let plain = |path: &str| super::plain(PathBuf::from(path));
        assert_eq!(plain(r"\\?\C:\media\a.y4m"), Path::new(r"C:\media\a.y4m"));
        assert_eq!(
            plain(r"\\?\UNC\server\share\a"),
            Path::new(r"\\server\share\a")
        );
        assert_eq!(plain(r"\\?\C:\media\a."), Path::new(r"\\?\C:\media\a."));
        assert_eq!(plain(r"C:\media\a.y4m"), Path::new(r"C:\media\a.y4m"));
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("source.y4m");
        std::fs::write(&file, b"x")?;
        let mut wire = studio_domain::job::WirePath::from_path(&file);
        let resolved = super::resolve(&mut wire).and_then(|path| path.to_path_buf().ok());
        let expected = std::fs::canonicalize(&file)?;
        assert_eq!(resolved, Some(super::plain(expected)));
        assert!(resolved.is_some_and(|path| !path.to_string_lossy().starts_with(r"\\?\")));
        Ok(())
    }
}
