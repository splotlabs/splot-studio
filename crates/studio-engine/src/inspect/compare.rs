// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Facts about one side of a comparison.
//!
//! A source is probed again and must still match the fingerprint its encode
//! job recorded. A stream is decoded once from its first byte to its last:
//! the decoder is the authority on which pictures a stream presents and in
//! what order. Each picture gives its sample format and names the temporal
//! unit that requested its display. The container timestamp of that unit is
//! the time of the picture. Coded frames that present no picture add
//! nothing. The pass keeps counters only.

use std::collections::BTreeSet;
use std::io::{self, BufReader, Read};
use std::time::Instant;

use splot_decode::{DataProps, DecodeLimits, Decoder, Picture, SendStatus};
use splot_parser::{Unit, UnitReader};
use studio_domain::analysis::{AnalysisFailure, SourceDigest};
use studio_domain::compare::{
    Clock, ClockBuilder, ClockFault, DescribeInput, MAX_OPERATING_POINTS, SampleDomain, SideFacts,
};
use studio_domain::job::{
    FailureCode, Rational, SourceFacts, SourceFingerprint, SourceReader, WirePath,
};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::{GrainPolicy, SourceRef};
use studio_domain::protocol::Event;

use super::PROGRESS_INTERVAL;
use super::document::{Checked, HashReader, Refusal};
use super::identity::shares_record;
use super::layers::declared_points;
use crate::job::Stop;
use crate::options::config::chroma_position;
use crate::preview::picture_info;
use crate::reference::{self, Reader};
use crate::source::{self, Source};
use crate::stream::{MAX_UNIT_BYTES, selected_settings};

/// Answers one describe request. `progress` receives the bytes read and
/// the file size, at most once per [`PROGRESS_INTERVAL`].
pub(super) fn describe(
    input: &DescribeInput,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Event {
    let asked = input.path();
    let (input, file) = resolved(input);
    let read = read_facts(&input, DecodeLimits::DEFAULT, cancelled, progress);
    // Also a failure: it can be about a file that the path no longer names.
    if !read
        .as_ref()
        .is_err_and(|refusal| refusal.code == AnalysisFailure::Cancelled)
        && let Err(now) = source::still_names(asked, file.as_ref())
    {
        return Event::CompareFailed {
            code: AnalysisFailure::SourceChanged,
            message: source::RETARGETED.into(),
            file: now,
        };
    }
    match read {
        Ok(facts) => Event::CompareDescribed {
            codec_revision: env!("SPLOT_CODEC_REVISION").into(),
            facts: Box::new(SideFacts { file, ..facts }),
        },
        Err(refusal) => Event::CompareFailed {
            code: refusal.code,
            message: refusal.message,
            file,
        },
    }
}

/// A copy of `input` that reads the file its path names now, and the
/// canonical path of that file. See [`source::resolve`].
pub(super) fn resolved(input: &DescribeInput) -> (DescribeInput, Option<WirePath>) {
    let mut input = input.clone();
    let file = source::resolve(input.path_mut());
    (input, file)
}

pub(super) fn read_facts(
    input: &DescribeInput,
    stream_limits: DecodeLimits,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<SideFacts, Refusal> {
    match input {
        DescribeInput::Source { source } => describe_source(source, cancelled, progress),
        DescribeInput::Stream { path, selection } => {
            describe_stream(path, *selection, stream_limits, cancelled, progress)
        }
        DescribeInput::Reference { reference } => {
            Reader::open(reference, None, cancelled, progress)
                .map(|reader| reader.facts())
                .map_err(|error| reference_refusal(&error))
        }
    }
}

pub(super) fn reference_refusal(error: &reference::Error) -> Refusal {
    let code = match error {
        reference::Error::Path
        | reference::Error::Ordinal(_)
        | reference::Error::MeasurementLayout => AnalysisFailure::InvalidRequest,
        reference::Error::Changed => AnalysisFailure::SourceChanged,
        reference::Error::Cancelled => AnalysisFailure::Cancelled,
        reference::Error::Read(_) | reference::Error::FileType => AnalysisFailure::Io,
        reference::Error::Layout(_) | reference::Error::Y4m(_) | reference::Error::Sample(_) => {
            AnalysisFailure::Unsupported
        }
    };
    Refusal::new(code, error.to_string())
}

fn describe_source(
    source: &SourceRef,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<SideFacts, Refusal> {
    if cancelled() {
        return Err(cancelled_read());
    }
    let path = source
        .path
        .to_path_buf()
        .map_err(|error| Refusal::new(AnalysisFailure::InvalidRequest, error.to_string()))?;
    let opened = source::open_compared(
        &path,
        source.fingerprint,
        source.video_stream,
        source::open_verified,
    )
    .map_err(source_refusal)?;
    if cancelled() {
        return Err(cancelled_read());
    }
    let mut facts = source_facts(&opened.facts);
    // The media adapter opens by path. Its decoded frames cannot carry the
    // digest of a different native file handle.
    if opened.facts.reader == SourceReader::Y4m {
        facts.digest = Some(source_digest(&opened, cancelled, progress)?);
    }
    Ok(facts)
}

fn source_refusal(stop: Stop) -> Refusal {
    match stop {
        Stop::Cancelled => cancelled_read(),
        Stop::Failed(failure) => Refusal::new(
            match failure.code {
                FailureCode::SourceChanged => AnalysisFailure::SourceChanged,
                FailureCode::InvalidSource => AnalysisFailure::Io,
                _ => AnalysisFailure::Unsupported,
            },
            failure.message,
        ),
    }
}

fn source_digest(
    source: &Source,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<SourceDigest, Refusal> {
    let len = source.facts.fingerprint.len;
    let digest = source
        .read_verified(|file| {
            let mut hashed = HashReader::new(Reported {
                inner: Checked::new(file.take(len), cancelled),
                read: 0,
                total: len,
                sent: Instant::now(),
                progress,
            });
            io::copy(&mut hashed, &mut io::sink())?;
            Ok(hashed.finish())
        })
        .map_err(source_refusal);
    // A changed source wins over a stop.
    if cancelled()
        && !digest
            .as_ref()
            .is_err_and(|e| e.code == AnalysisFailure::SourceChanged)
    {
        return Err(cancelled_read());
    }
    let digest = digest?;
    if digest.bytes != len {
        return Err(Refusal::new(
            AnalysisFailure::SourceChanged,
            "The source changed while Studio read it.",
        ));
    }
    Ok(digest)
}

/// A source presents frame `n` at `n` periods of its declared constant rate.
fn source_facts(facts: &SourceFacts) -> SideFacts {
    SideFacts {
        y4m_header_proof: None,
        fingerprint: facts.fingerprint,
        digest: None,
        outputs: facts.frame_count,
        domain: Some(source_domain(facts)),
        clock: Clock::constant(facts.frame_rate),
        operating_points: Vec::new(),
        file: None,
    }
}

pub(super) fn source_domain(facts: &SourceFacts) -> SampleDomain {
    SampleDomain {
        width: facts.width,
        height: facts.height,
        bit_depth: facts.bit_depth,
        chroma: facts.chroma,
        primaries: facts.color.primaries,
        transfer: facts.color.transfer,
        matrix: facts.color.matrix,
        full_range: facts.color.full_range,
        // The code the encoder signals for this siting, for both fields.
        chroma_position: facts.color.chroma_siting.map(|siting| {
            let code = chroma_position(siting) as u32;
            (code, code)
        }),
        film_grain: false,
    }
}

fn describe_stream(
    path: &WirePath,
    selection: LayerDecodeSelection,
    limits: DecodeLimits,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<SideFacts, Refusal> {
    let io = |what: &str, error: std::io::Error| {
        Refusal::new(AnalysisFailure::Io, format!("{what}. {error}"))
    };
    let path = path
        .to_path_buf()
        .map_err(|error| Refusal::new(AnalysisFailure::InvalidRequest, error.to_string()))?;
    let mut file = source::open_verified(&path).map_err(|e| io("Cannot open the file", e))?;
    let metadata = file
        .metadata()
        .map_err(|e| io("Cannot inspect the file", e))?;
    if !metadata.is_file() {
        return Err(Refusal::new(
            AnalysisFailure::Io,
            "Select a regular AV2 file.",
        ));
    }
    let fingerprint = SourceFingerprint::of(&metadata);
    let mut hashed = HashReader::new(Reported {
        inner: Checked::new((&mut file).take(fingerprint.len), cancelled),
        read: 0,
        total: fingerprint.len,
        sent: Instant::now(),
        progress,
    });
    let decoded = Pass::default().run(BufReader::new(&mut hashed), selection, limits, cancelled);
    let digest = hashed.finish();
    let changed = || {
        Refusal::new(
            AnalysisFailure::SourceChanged,
            "The file changed while Studio read it.",
        )
    };
    // A change wins over a stop and over the result of the read.
    let after = file.metadata().map(|after| SourceFingerprint::of(&after));
    if after.as_ref().is_ok_and(|after| *after != fingerprint) {
        return Err(changed());
    }
    if cancelled() {
        return Err(cancelled_read());
    }
    let mut pass = decoded?;
    after.map_err(|e| io("Cannot inspect the file", e))?;
    // The demuxer stops at the end of the file, so every byte is hashed.
    if digest.bytes != fingerprint.len {
        return Err(changed());
    }
    if pass.outputs == 0 {
        return Err(Refusal::new(
            AnalysisFailure::Unsupported,
            "The stream presents no picture.",
        ));
    }
    if pass.embedded_layers.len() > 1 {
        let layers = pass.embedded_layers.into_iter();
        pass.operating_points
            .extend(layers.map(|id| LayerDecodeSelection::EmbeddedLayer { id }));
        pass.operating_points.truncate(MAX_OPERATING_POINTS);
    }
    Ok(SideFacts {
        y4m_header_proof: None,
        fingerprint,
        digest: Some(digest),
        outputs: Some(pass.outputs),
        domain: pass.domain.filter(|_| !pass.varies),
        clock: pass.clock.map_or(Clock::Absent, ClockBuilder::finish),
        operating_points: pass.operating_points,
        file: None,
    })
}

/// Sends the bytes read so far, at most once per [`PROGRESS_INTERVAL`].
struct Reported<'a, R> {
    inner: R,
    read: u64,
    total: u64,
    /// When the last progress was sent, or the read started.
    sent: Instant,
    progress: &'a mut dyn FnMut(u64, u64),
}

impl<R: Read> Read for Reported<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.read += count as u64;
        #[cfg(test)]
        let report_first = crate::reference::REPORT_FIRST_PROGRESS.replace(false);
        #[cfg(not(test))]
        let report_first = false;
        if report_first || self.sent.elapsed() >= PROGRESS_INTERVAL {
            (self.progress)(self.read, self.total);
            self.sent = Instant::now();
        }
        Ok(count)
    }
}

fn cancelled_read() -> Refusal {
    Refusal::new(AnalysisFailure::Cancelled, "The read was stopped.")
}

/// What one decode of a stream found.
#[derive(Default)]
struct Pass {
    outputs: u64,
    domain: Option<SampleDomain>,
    varies: bool,
    /// Present for a container that carries timestamps.
    clock: Option<ClockBuilder>,
    /// The declared operating points, whatever the selection decodes.
    operating_points: Vec<LayerDecodeSelection>,
    /// The embedded layers of the OBUs.
    embedded_layers: BTreeSet<u8>,
}

impl Pass {
    fn run(
        mut self,
        reader: impl Read,
        selection: LayerDecodeSelection,
        limits: DecodeLimits,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Self, Refusal> {
        let unsupported = |message: String| Refusal::new(AnalysisFailure::Unsupported, message);
        let decode_failed = |error: &splot_decode::DecodeError| {
            let code = if matches!(error, splot_decode::DecodeError::Limit { .. }) {
                AnalysisFailure::LimitReached
            } else {
                AnalysisFailure::Unsupported
            };
            Refusal::new(code, format!("Cannot decode the stream. {error}"))
        };
        // The reader waits for this pass, so it uses all processors. Timing and
        // format do not depend on film grain synthesis.
        let settings = selected_settings(0, limits, GrainPolicy::Skip, selection)
            .map_err(|e| decode_failed(&e))?;
        let mut decoder = Decoder::new(settings)
            .map_err(|error| unsupported(format!("Cannot start the decoder. {error}")))?;
        let mut reader = UnitReader::with_max_unit_bytes(reader, MAX_UNIT_BYTES);
        while !cancelled() {
            let Some(unit) = reader
                .next_unit()
                .map_err(|error| unsupported(format!("Cannot read the stream. {error}")))?
            else {
                if let Some(warning) = reader.ivf_warning() {
                    return Err(unsupported(format!(
                        "The IVF file ends inside a record. ({})",
                        warning.rule_id()
                    )));
                }
                decoder.drain();
                self.receive(&mut decoder, cancelled)
                    .map_err(|e| decode_failed(&e))?;
                break;
            };
            self.declare(&unit, cancelled);
            // The unit token is its timestamp: a picture names the unit
            // that requested its display by this token.
            let props =
                DataProps::default().with_user_data(unit.record.map_or(0, |record| record.pts));
            if decoder
                .send_data(unit.bytes, props)
                .map_err(|e| decode_failed(&e))?
                != SendStatus::Accepted
            {
                return Err(unsupported(
                    "The decoder refused a temporal unit.".to_owned(),
                ));
            }
            if let Some(record) = unit.record {
                let tick = Rational {
                    num: record.header.timebase_numerator,
                    den: record.header.timebase_denominator,
                };
                let clock = self.clock.get_or_insert_with(|| ClockBuilder::new(tick));
                if shares_record(&unit) {
                    clock.fail(ClockFault::SharedPacket);
                }
            }
            self.receive(&mut decoder, cancelled)
                .map_err(|e| decode_failed(&e))?;
        }
        Ok(self)
    }

    /// Keeps the operating points that the OBUs of `unit` declare. The
    /// decoder reports a unit that does not parse.
    fn declare(&mut self, unit: &Unit<'_>, cancelled: &dyn Fn() -> bool) {
        for obu in unit.obus().flatten() {
            if cancelled() {
                break;
            }
            self.embedded_layers
                .insert(obu.header.embedded_layer_id.get());
            for point in declared_points(&obu) {
                if self.operating_points.len() < MAX_OPERATING_POINTS
                    && !self.operating_points.contains(&point)
                {
                    self.operating_points.push(point);
                }
            }
        }
    }

    fn receive(
        &mut self,
        decoder: &mut Decoder,
        cancelled: &dyn Fn() -> bool,
    ) -> splot_decode::Result<()> {
        while !cancelled() {
            let Some(picture) = decoder.wait_picture()? else {
                break;
            };
            self.output(&picture);
        }
        Ok(())
    }

    fn output(&mut self, picture: &Picture) {
        self.outputs += 1;
        if let Some(clock) = &mut self.clock {
            clock.push(picture.provenance().display.user_data);
        }
        let Some(found) = picture_domain(picture) else {
            self.varies = true;
            return;
        };
        let domain = self.domain.get_or_insert(found);
        domain.film_grain |= found.film_grain;
        self.varies |= SampleDomain {
            film_grain: domain.film_grain,
            ..found
        } != *domain;
    }
}

/// The numerical sample domain of one decoded output.
pub(crate) fn picture_domain(picture: &Picture) -> Option<SampleDomain> {
    let info = picture_info(picture)?;
    let color = info.color;
    Some(SampleDomain {
        width: info.y.width,
        height: info.y.height,
        bit_depth: info.bit_depth,
        chroma: info.chroma,
        primaries: color.map(|c| c.primaries).filter(|&value| value != 2),
        transfer: color.map(|c| c.transfer).filter(|&value| value != 2),
        matrix: color.map(|c| c.matrix).filter(|&value| value != 2),
        full_range: color.map(|c| c.full_range),
        chroma_position: info.chroma_position.map(|p| (p.top, p.bottom)),
        film_grain: info.film_grain,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use studio_domain::compare::{AlignmentRefusal, ClockRun, Side, Track, align_by_timestamps};
    use studio_domain::job::ChromaLayout;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn fixture(bytes: &[u8]) -> std::io::Result<(tempfile::TempDir, PathBuf)> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("stream");
        std::fs::write(&path, bytes)?;
        Ok((directory, path))
    }

    /// A stop during the digest read of a source does not hide a source
    /// that was replaced at the same time.
    #[cfg(unix)]
    #[test]
    fn a_stop_during_the_source_digest_does_not_hide_a_replaced_source() -> TestResult {
        let bytes = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x10\x10\x10\x10";
        let (directory, path) = fixture(bytes)?;
        let replacement = directory.path().join("replacement");
        std::fs::write(&replacement, bytes)?;
        let source = SourceRef {
            path: WirePath::from_path(&path),
            fingerprint: SourceFingerprint::of(&std::fs::metadata(&path)?),
            video_stream: 0,
        };
        // The entry and open checks pass. The first check of the digest read
        // replaces the source and stops.
        let checks = std::cell::Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                assert!(std::fs::rename(&replacement, &path).is_ok());
            }
            checks.get() >= 3
        };
        let refused = describe_source(&source, &cancelled, &mut |_, _| {});
        assert!(checks.get() >= 3);
        assert_eq!(
            refused.err().map(|error| error.code),
            Some(AnalysisFailure::SourceChanged)
        );
        Ok(())
    }

    const Y4M: &[u8] = b"YUV4MPEG2 W2 H2 F24:1 Ip Cmono\nFRAME\n\x10\x10\x10\x10";

    /// The answer of a describe of the source at `path`, which must still
    /// be the file at `file`.
    fn describe_at(path: &std::path::Path, file: &std::path::Path) -> std::io::Result<Event> {
        let source = SourceRef {
            path: WirePath::from_path(path),
            fingerprint: SourceFingerprint::of(&std::fs::metadata(file)?),
            video_stream: 0,
        };
        Ok(describe(
            &DescribeInput::Source { source },
            &|| false,
            &mut |_, _| {},
        ))
    }

    /// The canonical path that the facts of `event` name.
    fn file_of(event: &Event) -> Option<WirePath> {
        match event {
            Event::CompareDescribed { facts, .. } => facts.file.clone(),
            Event::CompareFailed { file, .. } => file.clone(),
            _ => None,
        }
    }

    /// #387: every spelling of one file names the canonical path of the
    /// file: a link, a `..` part and, where the file system ignores letter
    /// case, another case.
    #[test]
    fn every_spelling_of_one_file_names_one_file() -> TestResult {
        let (directory, path) = fixture(Y4M)?;
        // The key of the file: on Windows the plain form of the canonical path.
        let canonical = std::fs::canonicalize(&path);
        let file = WirePath::from_path(&studio_domain::file_key::file_key(
            &path,
            canonical,
            || true,
        )?);
        let folder = directory.path().join("folder");
        std::fs::create_dir(&folder)?;
        let mut spellings = vec![path.clone(), folder.join("..").join("stream")];
        #[cfg(unix)]
        {
            let link = directory.path().join("link");
            std::os::unix::fs::symlink(&path, &link)?;
            spellings.push(link);
        }
        // Only a probe of this file system says whether case is ignored.
        let upper = directory.path().join("STREAM");
        if std::fs::metadata(&upper).is_ok() {
            spellings.push(upper);
        }
        for spelling in &spellings {
            let described = describe_at(spelling, &path)?;
            assert!(
                matches!(described, Event::CompareDescribed { .. }),
                "{spelling:?}: {described:?}"
            );
            assert_eq!(file_of(&described), Some(file.clone()), "{spelling:?}");
        }
        Ok(())
    }

    /// #387: a link that moves to another file between two reads names two
    /// files. A refusal names the file that the read opened, and a path
    /// that names no file names none.
    #[cfg(unix)]
    #[test]
    fn a_moved_link_names_the_file_that_each_read_opened() -> TestResult {
        let (directory, first) = fixture(Y4M)?;
        let second = directory.path().join("second");
        std::fs::write(&second, Y4M)?;
        // The two files have the same bytes. A coarse file clock can give
        // them the same time, and then the same fingerprint.
        std::fs::File::options()
            .write(true)
            .open(&second)?
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))?;
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&first, &link)?;
        let before = file_of(&describe_at(&link, &first)?);
        std::fs::remove_file(&link)?;
        std::os::unix::fs::symlink(&second, &link)?;
        let after = file_of(&describe_at(&link, &second)?);
        assert_eq!(
            before,
            Some(WirePath::from_path(&std::fs::canonicalize(&first)?))
        );
        assert_eq!(
            after,
            Some(WirePath::from_path(&std::fs::canonicalize(&second)?))
        );
        assert_ne!(before, after);

        // The read expected the first file: the second file is refused, and
        // the refusal names it.
        let refused = describe_at(&link, &first)?;
        assert!(
            matches!(
                refused,
                Event::CompareFailed {
                    code: AnalysisFailure::SourceChanged,
                    ..
                }
            ),
            "{refused:?}"
        );
        assert_eq!(file_of(&refused), after);

        std::fs::remove_file(&second)?;
        let missing = describe_at(&link, &first)?;
        assert!(
            matches!(missing, Event::CompareFailed { .. }),
            "{missing:?}"
        );
        assert_eq!(file_of(&missing), None);
        Ok(())
    }

    /// #387: a link that moves to another file during a read ends the read
    /// as a change. The answer names the file that the path names at the
    /// end, or no file.
    #[cfg(unix)]
    #[test]
    fn a_link_moved_during_a_read_ends_it_as_a_change() -> TestResult {
        let (directory, first) = fixture(Y4M)?;
        let second = directory.path().join("second");
        std::fs::write(&second, Y4M)?;
        let link = directory.path().join("link");
        let input = DescribeInput::Source {
            source: SourceRef {
                path: WirePath::from_path(&link),
                fingerprint: SourceFingerprint::of(&std::fs::metadata(&first)?),
                video_stream: 0,
            },
        };
        for target in [Some(&second), None] {
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&first, &link)?;
            // The third check is in the read of the file, after the open.
            let checks = std::cell::Cell::new(0);
            let cancelled = || {
                checks.set(checks.get() + 1);
                if checks.get() == 3 {
                    assert!(std::fs::remove_file(&link).is_ok());
                    if let Some(target) = target {
                        assert!(std::os::unix::fs::symlink(target, &link).is_ok());
                    }
                }
                false
            };
            let answer = describe(&input, &cancelled, &mut |_, _| {});
            assert!(checks.get() >= 3);
            assert!(
                matches!(
                    answer,
                    Event::CompareFailed {
                        code: AnalysisFailure::SourceChanged,
                        ..
                    }
                ),
                "{answer:?}"
            );
            let now = target
                .map(|target| std::fs::canonicalize(target).map(|file| WirePath::from_path(&file)))
                .transpose()?;
            assert_eq!(file_of(&answer), now);
        }
        Ok(())
    }

    /// #387: a read that fails while its link moves to another file names
    /// the file that the path names at the end.
    #[cfg(unix)]
    #[test]
    fn a_failed_read_of_a_moved_link_names_the_file_at_the_path_now() -> TestResult {
        let (directory, first) = fixture(Y4M)?;
        let second = directory.path().join("second");
        std::fs::write(&second, Y4M)?;
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&first, &link)?;
        let input = DescribeInput::Source {
            source: SourceRef {
                path: WirePath::from_path(&link),
                fingerprint: SourceFingerprint::of(&std::fs::metadata(&first)?),
                video_stream: 0,
            },
        };
        // The third check is in the read: the first file changes, so the
        // read fails, and the link moves to the second file.
        let checks = std::cell::Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                assert!(std::fs::write(&first, b"another file").is_ok());
                assert!(std::fs::remove_file(&link).is_ok());
                assert!(std::os::unix::fs::symlink(&second, &link).is_ok());
            }
            false
        };
        let answer = describe(&input, &cancelled, &mut |_, _| {});
        assert!(
            matches!(
                answer,
                Event::CompareFailed {
                    code: AnalysisFailure::SourceChanged,
                    ..
                }
            ),
            "{answer:?}"
        );
        assert_eq!(
            file_of(&answer),
            Some(WirePath::from_path(&std::fs::canonicalize(&second)?))
        );
        Ok(())
    }

    fn stream(bytes: &[u8]) -> Result<SideFacts, Box<dyn std::error::Error>> {
        let (_directory, path) = fixture(bytes)?;
        describe_stream(
            &WirePath::from_path(&path),
            LayerDecodeSelection::Default,
            DecodeLimits::DEFAULT,
            &|| false,
            &mut |_, _| {},
        )
        .map_err(|refusal| refusal.message.into())
    }

    /// Splot conformance stream: six coded frames, four pictures. The last two
    /// pictures are presented in the reverse of their coded order, and two
    /// IVF records hold more than one temporal unit.
    #[test]
    fn reordered_coded_frames_count_as_presented_pictures() -> TestResult {
        use studio_domain::identity::{IdentityKind, IdentityRow};

        use crate::inspect::document::Document;
        use crate::inspect::identity::IdentityIndex;

        let bytes = include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
        let (_directory, path) = fixture(bytes)?;
        let wire = WirePath::from_path(&path);

        // The independent identity scan shows the coded order.
        let document = Document::open(&wire, &|| false).map_err(|e| e.message)?;
        let summary = document.summary();
        let index = IdentityIndex::new(
            GrainPolicy::Skip,
            summary.fingerprint,
            LayerDecodeSelection::Default,
        )
        .map_err(|e| e.message)?;
        index
            .scan(
                &mut std::fs::File::open(&path)?,
                summary.digest.as_deref(),
                &|| false,
            )
            .map_err(|e| e.message)?;
        let coded_of_outputs: Vec<u64> = index
            .page(IdentityKind::Output, 0, 8)
            .map_err(|e| e.message)?
            .rows
            .iter()
            .filter_map(|row| match row {
                IdentityRow::Output { coded_offset, .. } => Some(*coded_offset),
                _ => None,
            })
            .collect();
        assert_eq!(index.summary().coded, 6);
        assert!(!coded_of_outputs.is_sorted(), "{coded_of_outputs:?}");

        let facts = describe_stream(
            &wire,
            LayerDecodeSelection::Default,
            DecodeLimits::DEFAULT,
            &|| false,
            &mut |_, _| {},
        )
        .map_err(|e| e.message)?;
        let outputs = 4;
        assert_eq!(outputs, coded_of_outputs.len() as u64);
        assert_eq!(facts.outputs, Some(outputs));
        assert_eq!(
            facts.digest.as_ref().map(|digest| digest.bytes),
            Some(facts.fingerprint.len)
        );
        assert_eq!(facts.digest, summary.digest.as_deref().cloned());
        // A timestamp that covers two temporal units orders nothing.
        assert_eq!(
            facts.clock,
            Clock::Unusable {
                fault: ClockFault::SharedPacket
            }
        );
        let track = Track {
            outputs,
            clock: &facts.clock,
        };
        assert_eq!(
            align_by_timestamps(track, track),
            Err(AlignmentRefusal::UnusableClock(
                Side::A,
                ClockFault::SharedPacket
            ))
        );
        Ok(())
    }

    /// The stream of `ivf` with one temporal unit in each record, at
    /// timestamps 0, 1, 2 and so on. No OBU byte changes.
    fn one_unit_per_record(ivf: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        use splot_core::annexb::AnnexBObuCursor;
        use splot_core::span::ByteOffset;
        use splot_core::types::ObuType;

        let header = usize::from(u16::from_le_bytes([ivf[6], ivf[7]]));
        let mut out = ivf[..header].to_vec();
        let mut records = &ivf[header..];
        let mut pts = 0_u64;
        while let Some((size, rest)) = records.split_first_chunk::<4>() {
            let size = usize::try_from(u32::from_le_bytes(*size))?;
            let payload = rest.get(8..8 + size).ok_or("a short record")?;
            records = &rest[8 + size..];
            // Each temporal delimiter starts a unit at the end of the OBU before it.
            let mut cursor = AnnexBObuCursor::new(payload, ByteOffset::new(0));
            let (mut starts, mut end) = (Vec::new(), 0);
            while let Some(obu) = cursor.next_obu()? {
                if obu.header.obu_type == ObuType::TemporalDelimiter {
                    starts.push(end);
                }
                end = usize::try_from(obu.offset.get())? + usize::try_from(obu.size)?;
            }
            starts.push(payload.len());
            for unit in starts.windows(2) {
                let bytes = &payload[unit[0]..unit[1]];
                out.extend(u32::try_from(bytes.len())?.to_le_bytes());
                out.extend(pts.to_le_bytes());
                out.extend(bytes);
                pts += 1;
            }
        }
        Ok(out)
    }

    /// The reordered stream again, with one timestamp for each temporal
    /// unit. Each picture takes the time of the unit that displayed it, so
    /// the picture that was coded before its neighbour and shown after it
    /// has the later time.
    #[test]
    fn reordered_pictures_take_the_time_of_the_unit_that_displays_them() -> TestResult {
        let ivf = one_unit_per_record(include_bytes!(
            "../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf"
        ))?;
        let facts = stream(&ivf)?;
        assert_eq!(facts.outputs, Some(4));
        let Clock::Exact { runs, .. } = &facts.clock else {
            return Err(format!("{:?}", facts.clock).into());
        };
        assert_eq!(
            runs.as_slice(),
            [ClockRun {
                first: 0,
                start: 0,
                step: 1
            }]
        );
        Ok(())
    }

    /// One timestamp for each picture: the stream aligns with a longer source
    /// at the same rate, and the source keeps an explicit tail.
    #[test]
    fn exact_container_times_align_with_a_constant_rate() -> TestResult {
        let facts = stream(include_bytes!(
            "../../tests/preview/fixtures/syn-tlayer2-dependent-10bit.ivf"
        ))?;
        assert_eq!(facts.outputs, Some(4));
        assert_eq!(
            facts.clock,
            Clock::Exact {
                tick: Rational { num: 1, den: 30 },
                runs: vec![ClockRun {
                    first: 0,
                    start: 0,
                    step: 1
                }]
            }
        );
        let source = Clock::constant(Rational {
            num: 30_000,
            den: 1_000,
        });
        let stream = Track {
            outputs: 4,
            clock: &facts.clock,
        };
        let longer = Track {
            outputs: 6,
            clock: &source,
        };
        let mapping = align_by_timestamps(longer, stream).map_err(|e| e.to_string())?;
        assert_eq!((mapping.matched(), mapping.unmatched(Side::A)), (4, 2));
        assert_eq!(mapping.partner(Side::B, 3), Some(3));
        Ok(())
    }

    #[test]
    fn a_stream_without_container_times_has_no_clock() -> TestResult {
        let facts = stream(include_bytes!(
            "../../tests/preview/fixtures/syn-mlayer2-derived-sef-8bit.obu"
        ))?;
        assert_eq!(facts.outputs, Some(4));
        assert_eq!(facts.clock, Clock::Absent);
        let other = Clock::Exact {
            tick: Rational { num: 1, den: 25 },
            runs: vec![ClockRun {
                first: 0,
                start: 0,
                step: 1,
            }],
        };
        assert_eq!(
            align_by_timestamps(
                Track {
                    outputs: 4,
                    clock: &other
                },
                Track {
                    outputs: 4,
                    clock: &facts.clock
                }
            ),
            Err(AlignmentRefusal::NoTimestamps(Side::B))
        );
        Ok(())
    }

    /// One IVF record holds two temporal units and a coded frame that is
    /// never shown: three coded frames, two outputs, one timestamp.
    #[test]
    fn a_timestamp_shared_by_two_units_is_not_a_clock() -> TestResult {
        let facts = stream(include_bytes!(
            "../../tests/inspect/fixtures/syn-bridge-celu-64x64.ivf"
        ))?;
        assert_eq!(facts.outputs, Some(2));
        assert_eq!(
            facts.clock,
            Clock::Unusable {
                fault: ClockFault::SharedPacket
            }
        );
        Ok(())
    }

    #[test]
    fn depth_grain_and_colour_are_read_from_the_pictures() -> TestResult {
        let grain = stream(include_bytes!(
            "../../tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"
        ))?;
        let domain = grain.domain.ok_or("one format")?;
        assert_eq!((grain.outputs, domain.bit_depth), (Some(3), 10));
        assert!(domain.film_grain);

        let pq = stream(include_bytes!(
            "../../tests/preview/fixtures/syn-pq-420-10bit-64x64.ivf"
        ))?;
        let domain = pq.domain.ok_or("one format")?;
        assert_eq!(
            (domain.primaries, domain.transfer, domain.matrix),
            (Some(9), Some(16), Some(9))
        );
        assert!(!domain.film_grain);

        let padded = stream(include_bytes!(
            "../../tests/preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf"
        ))?;
        let domain = padded.domain.ok_or("one format")?;
        // The visible size, not the padded coded size.
        assert_eq!(
            (domain.width, domain.height, domain.chroma),
            (134, 69, ChromaLayout::Yuv422)
        );

        // Two sequences with different visible sizes are not one sample domain.
        let cropped = stream(include_bytes!(
            "../../tests/preview/fixtures/syn-2seq-crop-intra-64x64.obu"
        ))?;
        assert_eq!((cropped.outputs, cropped.domain), (Some(2), None));
        Ok(())
    }

    /// The Splot conformance stream of extended layers 3 and 7 declares global
    /// and local operating points. The list is the same whatever the selection
    /// decodes. The default selection decodes both layers, whose formats
    /// differ. Global set 0, point 1 gives the six 64 x 64 pictures of
    /// extended layer 3 verified in the fixture README with `splot-decode`.
    #[test]
    fn declared_operating_points_are_listed_for_each_selection() -> TestResult {
        use studio_domain::layers::LayerScope;

        let (_directory, path) = fixture(include_bytes!(
            "../../tests/preview/fixtures/syn-msdo-ops-random-access.obu"
        ))?;
        let wire = WirePath::from_path(&path);
        let read = |selection| {
            describe_stream(
                &wire,
                selection,
                DecodeLimits::DEFAULT,
                &|| false,
                &mut |_, _| {},
            )
            .map_err(|e| e.message)
        };
        let point = |scope, set, point| LayerDecodeSelection::OperatingPoint { scope, set, point };
        let declared = [
            point(LayerScope::Global, 0, 0),
            point(LayerScope::Global, 0, 1),
            point(LayerScope::Global, 1, 0),
            point(LayerScope::Extended { id: 3 }, 2, 0),
        ];
        let both = read(LayerDecodeSelection::Default)?;
        assert_eq!(both.operating_points, declared);
        assert_eq!((both.outputs, both.domain), (Some(12), None));

        let layer = read(declared[1])?;
        assert_eq!(layer.operating_points, declared);
        assert_eq!(layer.outputs, Some(6));
        let domain = layer.domain.ok_or("one format")?;
        assert_eq!((domain.width, domain.height), (64, 64));
        assert_eq!(layer.digest, both.digest, "the same file");

        // A single-layer stream declares none.
        let single = stream(include_bytes!(
            "../../tests/preview/fixtures/syn-tlayer2-dependent-10bit.ivf"
        ))?;
        assert_eq!(single.operating_points, []);
        Ok(())
    }

    /// The default selection gives each embedded layer of a frame. The list
    /// lets the user choose one of them.
    #[test]
    fn embedded_layers_are_listed_and_give_one_picture_for_each_frame() -> TestResult {
        let (_directory, path) = fixture(include_bytes!(
            "../../tests/preview/fixtures/syn-mlayer2-crossref-10bit.obu"
        ))?;
        let layer = |id| LayerDecodeSelection::EmbeddedLayer { id };
        let read = |selection| {
            describe_stream(
                &WirePath::from_path(&path),
                selection,
                DecodeLimits::DEFAULT,
                &|| false,
                &mut |_, _| {},
            )
            .map_err(|e| e.message)
        };
        let all = read(LayerDecodeSelection::Default)?;
        assert_eq!(all.operating_points, [layer(0), layer(1)]);
        let highest = read(layer(1))?;
        assert_eq!(highest.operating_points, all.operating_points);
        let lowest = read(layer(0))?;
        let count = |facts: &SideFacts| facts.outputs.unwrap_or_default();
        assert!(count(&highest) > 0 && count(&lowest) > 0);
        assert_eq!(count(&highest) + count(&lowest), count(&all));
        Ok(())
    }

    /// A stop during the read of a stream does not hide a stream that grew
    /// at the same time. Windows refuses the write while the stream is open.
    #[cfg(unix)]
    #[test]
    fn a_stop_does_not_hide_a_stream_that_changed_during_the_read() -> TestResult {
        let bytes = include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
        let (_directory, path) = fixture(bytes)?;
        let grown = std::cell::Cell::new(false);
        let stopped = describe_stream(
            &WirePath::from_path(&path),
            LayerDecodeSelection::Default,
            DecodeLimits::DEFAULT,
            &|| {
                if !grown.replace(true) {
                    let mut file = std::fs::File::options().append(true).open(&path);
                    assert!(
                        file.as_mut()
                            .is_ok_and(|file| io::Write::write_all(file, b"more").is_ok())
                    );
                }
                true
            },
            &mut |_, _| {},
        );
        assert!(grown.get());
        assert_eq!(
            stopped.err().map(|refusal| refusal.code),
            Some(AnalysisFailure::SourceChanged)
        );
        Ok(())
    }

    /// Windows denies write access while the stream is open for the read,
    /// so the stream cannot grow and the stop stays a stop.
    #[cfg(windows)]
    #[test]
    fn a_write_is_denied_while_a_stream_is_read() -> TestResult {
        let bytes = include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
        let (_directory, path) = fixture(bytes)?;
        let denied = std::cell::Cell::new(false);
        let stopped = describe_stream(
            &WirePath::from_path(&path),
            LayerDecodeSelection::Default,
            DecodeLimits::DEFAULT,
            &|| {
                denied.set(std::fs::File::options().append(true).open(&path).is_err());
                true
            },
            &mut |_, _| {},
        );
        assert!(denied.get());
        assert_eq!(
            stopped.err().map(|refusal| refusal.code),
            Some(AnalysisFailure::Cancelled)
        );
        assert_eq!(std::fs::read(&path)?, bytes);
        Ok(())
    }

    #[test]
    fn preflight_refuses_outputs_above_the_decode_limit() -> TestResult {
        let (_directory, path) = fixture(include_bytes!(
            "../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf"
        ))?;
        let limit = splot_decode::DecodeLimitThreshold::max(3);
        let facts = read_facts(
            &DescribeInput::Stream {
                path: WirePath::from_path(&path),
                selection: LayerDecodeSelection::Default,
            },
            DecodeLimits::DEFAULT.with_max_output_frames(limit),
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(
            facts.err().map(|error| error.code),
            Some(AnalysisFailure::LimitReached)
        );
        Ok(())
    }

    #[test]
    fn truncation_cancellation_and_other_files_are_refused() -> TestResult {
        let bytes = include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
        let (_directory, path) = fixture(&bytes[..bytes.len() - 7])?;
        let wire = WirePath::from_path(&path);
        let truncated = describe_stream(
            &wire,
            LayerDecodeSelection::Default,
            DecodeLimits::DEFAULT,
            &|| false,
            &mut |_, _| {},
        );
        assert_eq!(
            truncated.err().map(|refusal| refusal.code),
            Some(AnalysisFailure::Unsupported)
        );
        let stopped = describe_stream(
            &wire,
            LayerDecodeSelection::Default,
            DecodeLimits::DEFAULT,
            &|| true,
            &mut |_, _| {},
        );
        assert_eq!(
            stopped.err().map(|refusal| refusal.code),
            Some(AnalysisFailure::Cancelled)
        );
        let (_directory, text) = fixture(b"not a stream")?;
        let refused = describe_stream(
            &WirePath::from_path(&text),
            LayerDecodeSelection::Default,
            DecodeLimits::DEFAULT,
            &|| false,
            &mut |_, _| {},
        );
        assert!(refused.is_err());
        let missing = describe(
            &DescribeInput::Stream {
                path: WirePath::from_path(&path.with_extension("missing")),
                selection: LayerDecodeSelection::Default,
            },
            &|| false,
            &mut |_, _| {},
        );
        assert!(matches!(
            missing,
            Event::CompareFailed {
                code: AnalysisFailure::Io,
                ..
            }
        ));
        Ok(())
    }
}
