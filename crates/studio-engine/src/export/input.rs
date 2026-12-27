// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Authenticated input and sequential decoding in display order.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::Duration;

use splot_core::annexb::AnnexBObuCursor;
use splot_core::ivf::IvfHeader;
use splot_core::stream_reader::{ReaderError, TemporalUnitReader};
use splot_core::types::ObuType;
use splot_decode::{DataProps, DecodeError, Decoder, Picture, SendStatus};
use studio_domain::analysis::{Framing, SourceDigest};
use studio_domain::blocks::BlockEvidence;
use studio_domain::compare::InputIdentity;
use studio_domain::export::{ExportRequestError, ExportSource, ExportStage};
use studio_domain::job::{FailureCode, Rational, SourceFingerprint, WirePath};
use studio_domain::stages::StageTile;

use super::check_cancelled;
use crate::inspect::document::{Checked, HashReader};
use crate::inspect::{Cancellation, blocks};
use crate::job::Stop;
use crate::output::{ExportControl, FileId};
use crate::source::{self, FileChangeStamp};
use crate::stream::{MAX_DOCUMENT_UNITS, MAX_UNIT_BYTES};

pub(super) struct Source<'a> {
    primary: HeldFile,
    declared: &'a ExportSource,
    replay_prefix: Option<SourceDigest>,
    comparison: Option<HeldFile>,
}

struct HeldFile {
    path: PathBuf,
    file: File,
    id: FileId,
    stamp: FileChangeStamp,
    fingerprint: SourceFingerprint,
}

impl HeldFile {
    fn open(
        path: &WirePath,
        fingerprint: SourceFingerprint,
        open: fn(&Path) -> io::Result<File>,
    ) -> Result<Self, Stop> {
        let path = path.to_path_buf().map_err(invalid)?;
        let (file, metadata) = source::open_accepted(&path, fingerprint, open).map_err(accepted)?;
        let id = FileId::of_file(&file, &path)
            .map_err(|error| accepted(source::accepted_error(error)))?;
        Ok(Self {
            path,
            file,
            id,
            stamp: FileChangeStamp::of(&metadata),
            fingerprint,
        })
    }

    fn check(&self) -> Result<(), source::Accepted> {
        source::verified_file(
            &self.path,
            &self.id,
            self.fingerprint,
            &self.file,
            self.stamp,
        )
    }
}

#[derive(Clone, Copy)]
pub(super) struct Unit {
    pub offset: u64,
    pub pts: Option<u64>,
}

pub(super) struct Output {
    pub ordinal: u64,
    pub picture: Picture,
    pub unit: Unit,
    pub ivf_base: Option<Rational>,
}

impl<'a> Source<'a> {
    pub fn open(
        declared: &'a ExportSource,
        open: fn(&Path) -> io::Result<File>,
    ) -> Result<Self, Stop> {
        let source = Self {
            primary: HeldFile::open(&declared.path, declared.fingerprint, open)?,
            declared,
            replay_prefix: None,
            comparison: None,
        };
        source.check()?;
        Ok(source)
    }

    pub fn id(&self) -> &FileId {
        &self.primary.id
    }

    // Keep the other file open across both verified scans and the Jobs journal wait.
    pub(super) fn hold_comparison(&mut self, input: &InputIdentity) -> Result<(), Stop> {
        self.comparison = Some(HeldFile::open(
            input.input.path(),
            input.fingerprint,
            source::open_verified,
        )?);
        self.check()
    }

    pub(super) fn extraction_bytes(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<u8>, Stop> {
        let result = crate::inspect::extraction::read(
            &mut self.primary.file,
            &self.declared.digest,
            cancelled,
        );
        self.check_at_end(cancelled())?;
        result.map_err(|error| match error.code {
            studio_domain::analysis::AnalysisFailure::SourceChanged => changed(),
            studio_domain::analysis::AnalysisFailure::LimitReached => {
                Stop::failed(FailureCode::TooLarge, error.message)
            }
            _ => invalid(error.message),
        })
    }

    pub fn check(&self) -> Result<(), Stop> {
        if let Some(other) = &self.comparison {
            other.check().map_err(|error| match error {
                source::Accepted::Changed => Stop::failed(
                    FailureCode::SourceChanged,
                    "The comparison file changed. Compare the files again.",
                ),
                source::Accepted::Unreadable(error) => {
                    invalid(format!("Cannot inspect the comparison file. {error}"))
                }
            })?;
        }
        self.primary.check().map_err(accepted)
    }

    /// The check after a read: a change wins over a stop, and a stop over a
    /// source that cannot be inspected.
    pub fn check_at_end(&self, cancelled: bool) -> Result<(), Stop> {
        let checked = self.check();
        if cancelled {
            return Err(crate::source::change_first(checked, Stop::Cancelled));
        }
        checked
    }

    /// Authenticate the bytes the decoder actually reads on every pass.
    /// Hash the remaining suffix on the first and last pass, and whenever
    /// read-ahead ends at a different position.
    pub fn replay(
        &mut self,
        tile: &StageTile,
        cancellation: Cancellation,
        control: &dyn ExportControl,
        last: bool,
    ) -> Result<BlockEvidence, Stop> {
        self.check()?;
        let limit = tile
            .capture
            .export_replay_limit()
            .map_err(|e| super::unsupported(e.to_string()))?;
        self.primary
            .file
            .rewind()
            .map_err(|e| crate::source::change_first(self.check(), read_failed(control, e)))?;
        let cancelled = || control.cancelled();
        let file = (&mut self.primary.file).take(self.declared.digest.bytes);
        let mut hashed = HashReader::new(Checked::new(file, &cancelled));
        // One extra byte distinguishes an oversized replay from an exact fit.
        let evidence =
            blocks::replay_tile((&mut hashed).take(limit + 1), 0, false, tile, cancellation);
        let prefix = hashed.snapshot();
        if prefix.bytes > limit {
            self.check_at_end(control.cancelled())?;
            return Err(Stop::failed(
                FailureCode::TooLarge,
                ExportRequestError::Replay.to_string(),
            ));
        }
        if last || self.replay_prefix.as_ref() != Some(&prefix) {
            if let Err(error) = io::copy(&mut hashed, &mut io::sink()) {
                return Err(crate::source::change_first(
                    self.check(),
                    read_failed(control, error),
                ));
            }
            if hashed.finish() != self.declared.digest {
                return Err(changed());
            }
            self.replay_prefix = Some(prefix);
        }
        self.check_at_end(control.cancelled())?;
        evidence.map_err(|e| super::unsupported(e.message))
    }

    /// Decode the necessary prefix and verify the actual bytes from this handle.
    ///
    /// The callback returns true once the selected range has ended. Bytes after
    /// that point still enter the source digest. They do not enter the decoder.
    pub fn decode(
        &mut self,
        decoder: Decoder,
        control: &dyn ExportControl,
        mut on_output: impl FnMut(Output) -> Result<bool, Stop>,
    ) -> Result<u64, Stop> {
        let cancelled = || control.cancelled();
        let file = (&mut self.primary.file).take(self.declared.digest.bytes);
        let mut hashed = HashReader::new(Checked::new(file, &cancelled));
        let read = (|| {
            let count = decode_reader(
                BufReader::new(&mut hashed),
                self.declared.framing,
                decoder,
                control,
                || Ok(Duration::ZERO),
                |output, _| on_output(output),
            )?;
            control.stage(ExportStage::Verifying);
            // The demuxer may have read beyond the last submitted unit. Read-ahead
            // bytes already passed through the hash reader.
            io::copy(&mut hashed, &mut io::sink()).map_err(|e| read_failed(control, e))?;
            Ok(count)
        })();
        let digest = hashed.finish();
        let count = match read {
            Ok(count) => count,
            // A change of the source wins over the failure of its read.
            Err(stop) => return Err(crate::source::change_first(self.check(), stop)),
        };
        if digest != self.declared.digest {
            return Err(changed());
        }
        self.check_at_end(control.cancelled())?;
        Ok(count)
    }
}

/// Run the same demuxer and decoder for streaming exports and in-memory measurements.
/// The callback receives cumulative wall time inside the public decoder calls.
pub(super) fn decode_reader(
    reader: impl Read,
    framing: Framing,
    decoder: Decoder,
    control: &dyn ExportControl,
    clock: impl Fn() -> Result<Duration, Stop>,
    mut on_output: impl FnMut(Output, Duration) -> Result<bool, Stop>,
) -> Result<u64, Stop> {
    let mut decoding = Decoding {
        reader: TemporalUnitReader::with_max_unit_bytes(reader, MAX_UNIT_BYTES),
        decoder,
        units: Vec::new(),
        count: 0,
        framing,
        clock,
        calls: Duration::ZERO,
    };
    decoding.read(control, &mut on_output)?;
    Ok(decoding.count)
}

struct Decoding<R: Read, C> {
    clock: C,
    calls: Duration,
    reader: TemporalUnitReader<R>,
    decoder: Decoder,
    units: Vec<Unit>,
    count: u64,
    framing: Framing,
}

impl<R: Read, C: Fn() -> Result<Duration, Stop>> Decoding<R, C> {
    fn read(
        &mut self,
        control: &dyn ExportControl,
        on_output: &mut impl FnMut(Output, Duration) -> Result<bool, Stop>,
    ) -> Result<(), Stop> {
        loop {
            check_cancelled(control)?;
            let Some(unit) = self
                .reader
                .next_temporal_unit()
                .map_err(|e| reader_failed(control, e))?
            else {
                self.ivf_base()?;
                if let Some(warning) = self.reader.ivf_warning() {
                    return Err(invalid(format!(
                        "The IVF file ends inside a record. ({})",
                        warning.rule_id()
                    )));
                }
                let start = (self.clock)()?;
                self.decoder.drain();
                self.calls += (self.clock)()?.saturating_sub(start);
                self.receive(control, on_output)?;
                return Ok(());
            };
            if self.units.len() >= MAX_DOCUMENT_UNITS {
                return Err(Stop::failed(
                    FailureCode::TooLarge,
                    format!("Export can read at most {MAX_DOCUMENT_UNITS} temporal units."),
                ));
            }
            if self.units.is_empty() {
                check_framing(self.framing, unit.pts, unit.bytes)?;
            }
            let token = self.units.len() as u64;
            self.units.push(Unit {
                offset: unit.offset.get(),
                pts: unit.pts,
            });
            let props = DataProps::default().with_user_data(token);
            check_cancelled(control)?;
            // get_picture below takes every available output before another
            // unit is read. The driver cannot fill the input queue meanwhile.
            let start = (self.clock)()?;
            let status = self
                .decoder
                .send_data(unit.bytes, props)
                .map_err(|e| decode_failed(&e))?;
            self.calls += (self.clock)()?.saturating_sub(start);
            if status != SendStatus::Accepted {
                return Err(invalid("The decoder refused a pending temporal unit."));
            }
            if self.receive(control, on_output)? {
                return Ok(());
            }
        }
    }

    fn ivf_base(&self) -> Result<Option<Rational>, Stop> {
        let header = self.reader.ivf_header();
        if header.is_some() != (self.framing == Framing::Ivf) {
            return Err(changed());
        }
        header.map(ivf_base).transpose()
    }

    fn receive(
        &mut self,
        control: &dyn ExportControl,
        on_output: &mut impl FnMut(Output, Duration) -> Result<bool, Stop>,
    ) -> Result<bool, Stop> {
        let ivf_base = self.ivf_base()?;
        loop {
            check_cancelled(control)?;
            let start = (self.clock)()?;
            let picture = self.decoder.get_picture().map_err(|e| decode_failed(&e))?;
            self.calls += (self.clock)()?.saturating_sub(start);
            let Some(picture) = picture else {
                return Ok(false);
            };
            let token = picture.provenance().display.user_data;
            let unit = usize::try_from(token)
                .ok()
                .and_then(|index| self.units.get(index))
                .copied()
                .ok_or_else(|| invalid("The decoder returned an unknown temporal unit."))?;
            let ordinal = self.count;
            self.count += 1;
            if on_output(
                Output {
                    ordinal,
                    picture,
                    unit,
                    ivf_base,
                },
                self.calls,
            )? {
                return Ok(true);
            }
        }
    }
}

fn check_framing(expected: Framing, pts: Option<u64>, unit: &[u8]) -> Result<(), Stop> {
    if (expected == Framing::Ivf) != pts.is_some() {
        return Err(changed());
    }
    if expected == Framing::AnnexB
        && !AnnexBObuCursor::new(unit, splot_core::span::ByteOffset::new(0))
            .next_obu()
            .is_ok_and(|obu| {
                obu.is_some_and(|obu| obu.header.obu_type == ObuType::TemporalDelimiter)
            })
    {
        return Err(invalid(
            "The Annex B stream must start with a temporal delimiter.",
        ));
    }
    Ok(())
}

fn ivf_base(header: IvfHeader) -> Result<Rational, Stop> {
    if header.fourcc != *b"AV02" {
        return Err(Stop::failed(
            FailureCode::UnsupportedSource,
            "Export requires AV02 IVF.",
        ));
    }
    Ok(Rational {
        num: header.timebase_numerator,
        den: header.timebase_denominator,
    })
}

/// A file that is gone, replaced or another object is a change. Another
/// error leaves the source unreadable.
fn accepted(error: crate::source::Accepted) -> Stop {
    match error {
        crate::source::Accepted::Changed => changed(),
        crate::source::Accepted::Unreadable(error) => {
            invalid(format!("Cannot inspect the source. {error}"))
        }
    }
}

fn changed() -> Stop {
    Stop::failed(
        FailureCode::SourceChanged,
        "The source changed. Open it again in Analyze.",
    )
}

fn invalid(error: impl std::fmt::Display) -> Stop {
    Stop::failed(FailureCode::InvalidSource, error.to_string())
}

fn read_failed(control: &dyn ExportControl, error: impl std::fmt::Display) -> Stop {
    if control.cancelled() {
        Stop::Cancelled
    } else {
        invalid(format!("Cannot read the source. {error}"))
    }
}

fn reader_failed(control: &dyn ExportControl, error: ReaderError) -> Stop {
    match error {
        ReaderError::UnitTooLarge { .. } => Stop::failed(FailureCode::TooLarge, error.to_string()),
        _ => read_failed(control, error),
    }
}

pub(super) fn decode_failed(error: &DecodeError) -> Stop {
    let code = match error {
        DecodeError::InvalidOperatingPointSelection { .. } => FailureCode::InvalidSettings,
        DecodeError::Limit { .. } => FailureCode::TooLarge,
        DecodeError::UnsupportedStructure { .. } | DecodeError::UnsupportedFeature { .. } => {
            FailureCode::UnsupportedSource
        }
        _ => FailureCode::InvalidSource,
    };
    Stop::failed(code, format!("Cannot decode the AV2 source. {error}"))
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use studio_domain::analysis::SourceDigest;

    use super::*;

    fn code(result: Result<(), Stop>) -> Option<FailureCode> {
        match result {
            Err(Stop::Failed(failure)) => Some(failure.code),
            _ => None,
        }
    }

    /// A stat that the system refuses is not a change. A removed source is.
    #[test]
    fn a_refused_stat_leaves_the_source_unreadable() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("folder");
        fs::create_dir(&folder)?;
        let path = folder.join("source.obu");
        fs::write(&path, b"source")?;
        let declared = ExportSource {
            path: WirePath::from_path(&path),
            fingerprint: SourceFingerprint::of(&fs::metadata(&path)?),
            digest: SourceDigest {
                sha256: String::new(),
                bytes: 6,
            },
            framing: Framing::AnnexB,
        };
        let source = Source::open(&declared, source::open_verified)
            .map_err(|_| io::Error::other("Open the source."))?;
        let search = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode));
        search(0o000)?;
        // A privileged user searches the folder anyway.
        let refused = fs::metadata(&path).is_err();
        let opened = code(Source::open(&declared, source::open_verified).map(|_| ()));
        let checked = code(source.check());
        let stopped = source.check_at_end(true);
        search(0o700)?;
        if refused {
            assert_eq!(opened, Some(FailureCode::InvalidSource));
            assert_eq!(checked, Some(FailureCode::InvalidSource));
            // A stop wins over a source that cannot be inspected.
            assert!(matches!(stopped, Err(Stop::Cancelled)), "{stopped:?}");
        }
        fs::remove_file(&path)?;
        assert_eq!(code(source.check()), Some(FailureCode::SourceChanged));
        // A change wins over a stop.
        assert_eq!(
            code(source.check_at_end(true)),
            Some(FailureCode::SourceChanged)
        );
        assert_eq!(
            code(Source::open(&declared, source::open_verified).map(|_| ())),
            Some(FailureCode::SourceChanged)
        );
        Ok(())
    }

    struct Reading;

    impl ExportControl for Reading {
        fn cancel_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
            std::sync::Arc::default()
        }
        fn cancelled(&self) -> bool {
            false
        }
        fn create_temp(
            &self,
            _: studio_domain::export::ExportArtifactKind,
            path: &std::path::Path,
            source: &FileId,
        ) -> Result<tempfile::NamedTempFile, Stop> {
            crate::output::prepare(path, source)
        }
        fn await_prepared(&self) -> Result<(), Stop> {
            Ok(())
        }
        fn stage(&self, _: ExportStage) {}
        fn progress(&self, _: studio_domain::export::ExportProgress) {}
        fn claim_publish(&self, _: u64) -> Result<(), Stop> {
            Ok(())
        }
        fn publish(
            &self,
            _: studio_domain::export::ExportArtifactKind,
            file: tempfile::NamedTempFile,
            path: &std::path::Path,
        ) -> Result<(), Stop> {
            crate::output::publish(file, path).map(|_| ())
        }
    }

    /// The source changes after it opened, and its new bytes do not decode.
    /// The change wins over the refusal of the bytes.
    #[test]
    fn a_decode_failure_does_not_hide_a_changed_source() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.obu");
        fs::write(&path, b"source")?;
        let declared = ExportSource {
            path: WirePath::from_path(&path),
            fingerprint: SourceFingerprint::of(&fs::metadata(&path)?),
            digest: SourceDigest {
                sha256: String::new(),
                bytes: 6,
            },
            framing: Framing::AnnexB,
        };
        let mut source = Source::open(&declared, source::open_verified)
            .map_err(|_| io::Error::other("Open the source."))?;
        fs::write(&path, b"another file")?;
        let decoder = crate::stream::document_decoder(
            1,
            studio_domain::preview::GrainPolicy::default(),
            studio_domain::layers::LayerDecodeSelection::default(),
        )
        .map_err(io::Error::other)?;
        let result = source.decode(decoder, &Reading, |_| Ok(false));
        assert_eq!(code(result.map(drop)), Some(FailureCode::SourceChanged));
        Ok(())
    }
}
