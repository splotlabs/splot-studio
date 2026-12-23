// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Playback from independently opened AV2 documents.

#[path = "compare.rs"]
mod compare;
#[path = "samples.rs"]
mod samples;

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use sha2::{Digest, Sha256};
use studio_domain::{
    job::WirePath,
    preview::{
        PictureBox, PictureFailure, PictureFrame, PictureHeader, PictureOptions, PictureOrigin,
        PictureSurface, PictureTarget, PictureView,
    },
    protocol::{Command, Envelope, Event, read_event, write_message},
};
use studio_engine::inspect::document::Document;

use super::{BIG, Fallible, NATIVE, Preview, TestResult, play, rendered};

const I420: [(usize, usize); 3] = [(64, 64), (32, 32), (32, 32)];
const FRAME_SAMPLES: usize = 64 * 64 + 2 * 32 * 32;
const FRAME_BOX: PictureBox = PictureBox {
    width: 64,
    height: 64,
};

struct Fixture {
    name: &'static str,
    input: &'static [u8],
    raw: OnceLock<Result<Vec<u8>, String>>,
    depth: u8,
    outputs: u64,
}

macro_rules! fixture {
    ($name:literal, $depth:literal, $outputs:literal) => {
        Fixture {
            name: $name,
            input: include_bytes!(concat!("fixtures/", $name)),
            raw: OnceLock::new(),
            depth: $depth,
            outputs: $outputs,
        }
    };
}

static IVF_8: Fixture = fixture!("syn-frame-sef-families-64x64.ivf", 8, 4);
static IVF_10: Fixture = fixture!("syn-tlayer2-dependent-10bit.ivf", 10, 4);
static ANNEX_B_8: Fixture = fixture!("syn-mlayer2-derived-sef-8bit.obu", 8, 4);
static ANNEX_B_10: Fixture = fixture!("syn-mlayer2-crossref-10bit.obu", 10, 6);

impl Fixture {
    fn write(&self, dir: &Path, document: u64) -> Fallible<PictureTarget> {
        let path = dir.join(self.name);
        fs::write(&path, self.input)?;
        target(&path, document)
    }

    fn reference_raw(&self) -> Fallible<&[u8]> {
        self.raw
            .get_or_init(|| {
                super::common::decode_reference(self.input).map_err(|error| error.to_string())
            })
            .as_deref()
            .map_err(|error| error.clone().into())
    }

    pub(super) fn planes(&self, ordinal: u64) -> Fallible<[Vec<u16>; 3]> {
        let bytes_per_sample = if self.depth == 8 { 1 } else { 2 };
        let bytes_per_frame = FRAME_SAMPLES * bytes_per_sample;
        let reference = self.reference_raw()?;
        assert_eq!(
            reference.len(),
            bytes_per_frame * usize::try_from(self.outputs)?
        );
        let start = usize::try_from(ordinal)? * bytes_per_frame;
        let mut bytes = reference[start..start + bytes_per_frame].chunks_exact(bytes_per_sample);
        Ok(I420.map(|(w, h)| {
            bytes
                .by_ref()
                .take(w * h)
                .map(|sample| match sample {
                    [lo, hi] => u16::from_le_bytes([*lo, *hi]),
                    _ => u16::from(sample[0]),
                })
                .collect()
        }))
    }

    fn rgb(&self, ordinal: u64) -> Fallible<Vec<u8>> {
        rendered(&self.planes(ordinal)?, I420, self.depth, NATIVE, BIG)
    }
}

fn target(path: &Path, document: u64) -> Fallible<PictureTarget> {
    let path = WirePath::from_path(path);
    let inspected =
        Document::open(&path, &|| false).map_err(|e| format!("{:?}: {}", e.code, e.message))?;
    let summary = inspected.summary();
    Ok(PictureTarget::Document {
        document,
        path,
        fingerprint: summary.fingerprint,
        selection: studio_domain::layers::LayerDecodeSelection::Default,
        digest: summary
            .digest
            .clone()
            .ok_or("the inspection has no digest")?,
    })
}

fn picture(generation: u64, target: &PictureTarget, index: u64) -> Command {
    Command::Picture {
        generation,
        target: target.clone(),
        frame: PictureFrame::Index { index },
        view: NATIVE,
        options: PictureOptions::default(),
        size: BIG,
    }
}

fn check_picture(
    header: &PictureHeader,
    rgb: &[u8],
    fixture: &Fixture,
    ordinal: u64,
) -> TestResult {
    assert_eq!(header.origin, PictureOrigin::Document);
    assert_eq!(header.frame, ordinal);
    assert_eq!(header.output.ok_or("no output identity")?.ordinal, ordinal);
    assert_eq!((header.width, header.height), (64, 64));
    assert_eq!(
        rgb,
        fixture.rgb(ordinal)?,
        "{} output {ordinal}",
        fixture.name
    );
    if let Some(count) = header.frame_count {
        assert_eq!(count, fixture.outputs, "{}", fixture.name);
    }
    Ok(())
}

#[test]
fn linear_and_random_document_outputs_match_splot_decode() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut preview = Preview::spawn()?;
    let mut generation = 0;
    for (document, fixture) in (1..).zip([&IVF_8, &IVF_10, &ANNEX_B_8, &ANNEX_B_10]) {
        let target = fixture.write(dir.path(), document)?;
        let mut linear = Vec::new();
        for ordinal in 0..fixture.outputs {
            generation += 1;
            let (header, rgb) = preview.frame(generation, &target, ordinal)?;
            check_picture(&header, &rgb, fixture, ordinal)?;
            linear.push((header.output, header.time));
        }
        generation += 1;
        assert_eq!(
            preview.failure(generation, &target, fixture.outputs)?,
            PictureFailure::OutOfRange
        );
        for ordinal in [fixture.outputs - 1, 0, 2, 1, fixture.outputs - 1] {
            generation += 1;
            // A different box bypasses the rendered cache at the same pixel size.
            let (header, rgb) = preview
                .ask(
                    generation,
                    &target,
                    PictureFrame::Index { index: ordinal },
                    NATIVE,
                    FRAME_BOX,
                )?
                .map_err(|code| format!("{} output {ordinal}: {code:?}", fixture.name))?;
            check_picture(&header, &rgb, fixture, ordinal)?;
            assert_eq!(header.frame_count, Some(fixture.outputs));
            assert_eq!(
                (header.output, header.time),
                linear[usize::try_from(ordinal)?]
            );
        }
    }
    preview.finish()
}

#[test]
fn a_document_reopens_for_each_operating_point() -> TestResult {
    use studio_domain::layers::{LayerDecodeSelection, LayerScope};

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("operating-points.obu");
    fs::write(
        &path,
        include_bytes!("fixtures/syn-msdo-ops-random-access.obu"),
    )?;
    let mut target = target(&path, 1)?;
    let mut preview = Preview::spawn()?;
    let (header, _) = preview.frame(1, &target, 1)?;
    assert_eq!(
        header
            .output
            .ok_or("no default output identity")?
            .extended_layer,
        7
    );

    let PictureTarget::Document { selection, .. } = &mut target else {
        unreachable!("a document target")
    };
    *selection = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    // Reuse the same path, digest, document and ordinal. This now selects X3.
    let (header, _) = preview.frame(2, &target, 1)?;
    let output = header.output.ok_or("no selected output identity")?;
    assert_eq!(output.extended_layer, 3);
    assert_eq!(output.temporal_layer, 1);
    for (generation, ordinal) in (3..).zip([5, 0, 5]) {
        let (header, _) = preview.frame(generation, &target, ordinal)?;
        assert_eq!(
            header
                .output
                .ok_or("no replayed output identity")?
                .extended_layer,
            3
        );
    }
    assert_eq!(preview.failure(9, &target, 6)?, PictureFailure::OutOfRange);

    let PictureTarget::Document { selection, .. } = &mut target else {
        unreachable!("a document target")
    };
    *selection = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 15,
        point: 0,
    };
    assert_eq!(preview.failure(10, &target, 0)?, PictureFailure::Unreadable);
    preview.finish()
}

#[test]
fn planar_playback_matches_decoder_bytes_and_falls_back_when_scaled() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut preview = Preview::spawn()?;
    let eight = IVF_8.write(dir.path(), 1)?;
    let ten = IVF_10.write(dir.path(), 2)?;
    for (generation, fixture, target, scaled) in [
        (1, &IVF_8, &eight, false),
        (2, &IVF_10, &ten, false),
        (3, &IVF_8, &eight, true),
    ] {
        let mut command = play(generation, target, 0);
        if let Command::Play { planar, size, .. } = &mut command {
            *planar = true;
            if scaled {
                *size = PictureBox::clamped(32, 32);
            }
        }
        preview.send(generation, command)?;
        let mut last = None;
        loop {
            let (envelope, pixels) = preview.picture_answer(generation)?;
            match envelope.body {
                Event::Picture { picture } => {
                    let bytes = pixels.ok_or("missing playback pixels")?;
                    assert_eq!(picture.planar, !scaled);
                    if scaled {
                        assert_eq!(bytes.len(), 32 * 32 * 3);
                    } else {
                        let len = FRAME_SAMPLES * if fixture.depth == 8 { 1 } else { 2 };
                        let offset = usize::try_from(picture.frame)? * len;
                        assert_eq!(bytes, &fixture.reference_raw()?[offset..offset + len]);
                    }
                    last = Some(picture.frame);
                }
                Event::PlaybackEnded { frame, .. } => {
                    assert_eq!(frame, Some(fixture.outputs - 1));
                    assert_eq!(last, frame);
                    break;
                }
                other => return Err(format!("unexpected {other:?}").into()),
            }
        }
    }
    preview.finish()
}

/// Playback sends the thumbnail that a request for the same filmstrip cell
/// gives, for each display surface and box.
#[test]
fn playback_sends_the_thumbnails_of_its_pictures() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut preview = Preview::spawn()?;
    let target = ANNEX_B_10.write(dir.path(), 1)?;
    let mut generation = 0;
    for (surface, size) in [
        (PictureSurface::Rgb, PictureBox::FILMSTRIP),
        (PictureSurface::Y, PictureBox::clamped(32, 32)),
    ] {
        let wanted = PictureOptions {
            surface,
            ..PictureOptions::default()
        };
        // The engine can skip each thumbnail, so play until one arrives.
        let (played, pixels) = 'played: loop {
            generation += 1;
            let mut command = play(generation, &target, 0);
            if let Command::Play {
                options, thumbnail, ..
            } = &mut command
            {
                *options = wanted;
                *thumbnail = Some(size);
            }
            preview.send(generation, command)?;
            let mut thumbnail = None;
            loop {
                let (envelope, pixels) = preview.picture_answer(generation)?;
                match envelope.body {
                    Event::PlaybackThumbnail { picture } => {
                        assert_eq!(picture.generation, generation);
                        thumbnail = Some((picture, pixels.ok_or("no thumbnail pixels")?));
                    }
                    Event::PlaybackEnded { .. } => break,
                    _ => {}
                }
            }
            if let Some(thumbnail) = thumbnail {
                break 'played thumbnail;
            }
        };
        generation += 1;
        let asked = Command::Picture {
            generation,
            target: target.clone(),
            frame: PictureFrame::Filmstrip {
                index: played.frame,
            },
            view: PictureView::Fit,
            options: wanted,
            size,
        };
        preview.send(generation, asked)?;
        let (envelope, expected) = preview.picture_answer(generation)?;
        let Event::Picture { picture } = envelope.body else {
            return Err(format!("unexpected {:?}", envelope.body).into());
        };
        assert_eq!(
            (played.width, played.height),
            (picture.width, picture.height)
        );
        assert_eq!(
            (played.options, played.output),
            (picture.options, picture.output)
        );
        assert_eq!(Some(pixels), expected);
    }
    preview.finish()
}

/// A saved thumbnail is the one that the filmstrip got. A missing one costs no
/// decode.
#[test]
fn a_saved_thumbnail_never_decodes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut preview = Preview::spawn()?;
    let target = IVF_8.write(dir.path(), 1)?;
    let mut answers = Vec::new();
    for (generation, frame) in (1..).zip([
        PictureFrame::SavedThumbnail { index: 2 },
        PictureFrame::Filmstrip { index: 2 },
        PictureFrame::SavedThumbnail { index: 2 },
        PictureFrame::SavedThumbnail { index: 1 },
    ]) {
        let asked = Command::Picture {
            generation,
            target: target.clone(),
            frame,
            view: PictureView::Fit,
            options: PictureOptions::default(),
            size: PictureBox::FILMSTRIP,
        };
        preview.send(generation, asked)?;
        let (envelope, pixels) = preview.picture_answer(generation)?;
        answers.push(match envelope.body {
            Event::Picture { picture } => Some((picture.frame, pixels)),
            Event::PictureUnavailable { code, .. } => {
                assert_eq!(code, PictureFailure::OutOfRange);
                None
            }
            other => return Err(format!("unexpected {other:?}").into()),
        });
    }
    let [before, made, saved, other] = answers.as_slice() else {
        return Err("four answers".into());
    };
    assert!(before.is_none() && other.is_none(), "nothing is saved yet");
    assert!(made.as_ref().is_some_and(|(frame, _)| *frame == 2));
    assert_eq!(saved, made);
    preview.finish()
}

#[test]
fn document_playback_shows_reference_outputs_through_eof() -> TestResult {
    let dir = tempfile::tempdir()?;
    let mut preview = Preview::spawn()?;
    for (generation, fixture) in (1..).zip([&IVF_8, &IVF_10, &ANNEX_B_8, &ANNEX_B_10]) {
        let target = fixture.write(dir.path(), generation)?;
        preview.send(generation, play(generation, &target, 0))?;
        let mut ordinals = Vec::new();
        let mut digest = Sha256::new();
        loop {
            let (envelope, pixels) = preview.picture_answer(generation)?;
            assert_eq!(envelope.request_id, generation, "{}", fixture.name);
            match envelope.body {
                Event::Picture { picture } => {
                    assert_eq!(picture.generation, generation);
                    let ordinal = picture.frame;
                    assert!(ordinal < fixture.outputs, "{}", fixture.name);
                    assert!(ordinals.last().is_none_or(|&last| last < ordinal));
                    let rgb = pixels.ok_or("a picture without pixels")?;
                    check_picture(&picture, &rgb, fixture, ordinal)?;
                    ordinals.push(ordinal);
                    digest.update(&rgb);
                }
                Event::PlaybackEnded {
                    generation: ended,
                    frame,
                } => {
                    assert_eq!(ended, generation);
                    assert_eq!(frame, Some(fixture.outputs - 1), "{}", fixture.name);
                    break;
                }
                other => return Err(format!("{}: unexpected {other:?}", fixture.name).into()),
            }
        }
        assert_eq!(ordinals.first(), Some(&0), "{}", fixture.name);
        assert_eq!(
            ordinals.last(),
            Some(&(fixture.outputs - 1)),
            "{}",
            fixture.name
        );
        let mut hex = String::new();
        for byte in digest.finalize() {
            write!(hex, "{byte:02x}")?;
        }
        eprintln!("{} {ordinals:?} {hex}", fixture.name);
    }
    preview.finish()
}

#[test]
fn derived_show_existing_keeps_the_coded_and_showing_bytes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let target = ANNEX_B_8.write(dir.path(), 1)?;
    let mut preview = Preview::spawn()?;
    for (ordinal, coded, showing) in [(2, 44, 1324), (3, 787, 1328)] {
        let (header, rgb) = preview.frame(ordinal, &target, ordinal)?;
        check_picture(&header, &rgb, &ANNEX_B_8, ordinal)?;
        let output = header.output.ok_or("no output identity")?;
        assert_eq!((output.unit_offset, output.unit_len), (783, 548));
        assert_eq!(output.coded_offset, Some(coded));
        assert_eq!(output.showing_offset, Some(showing));
        assert_eq!(output.sequence_offset, Some(18));
        assert_eq!(
            (
                output.extended_layer,
                output.embedded_layer,
                output.temporal_layer
            ),
            (0, 0, 0)
        );
        assert_eq!(header.time, None);
        assert_eq!(output.interval, None);
    }
    preview.finish()
}

/// The first two records of an IVF file as one record.
fn first_records_joined(input: &[u8]) -> Fallible<Vec<u8>> {
    const HEADER: usize = 32;
    const RECORD: usize = 12;
    let len = |at: usize| -> Fallible<usize> {
        Ok(usize::try_from(u32::from_le_bytes(
            input[at..at + 4].try_into()?,
        ))?)
    };
    let first = len(HEADER)?;
    let second_at = HEADER + RECORD + first;
    let second = len(second_at)?;
    let mut bytes = input[..HEADER].to_vec();
    bytes.extend(u32::try_from(first + second)?.to_le_bytes());
    bytes.extend(&input[HEADER + 4..second_at]);
    bytes.extend(&input[second_at + RECORD..]);
    Ok(bytes)
}

/// One timestamp cannot be the time of each unit in its record. Shown as
/// such, the times of the pictures repeat or go back.
#[test]
fn a_record_with_more_temporal_units_gives_no_picture_time() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("joined.ivf");
    fs::write(&path, first_records_joined(IVF_10.input)?)?;
    let joined = target(&path, 1)?;
    for random in [false, true] {
        let mut preview = Preview::spawn()?;
        let order: [u64; 4] = if random { [3, 1, 2, 0] } else { [0, 1, 2, 3] };
        for (generation, ordinal) in (1..).zip(order) {
            let (header, rgb) = preview.frame(generation, &joined, ordinal)?;
            check_picture(&header, &rgb, &IVF_10, ordinal)?;
            assert_eq!(header.time.is_some(), ordinal >= 2, "output {ordinal}");
        }
        preview.finish()?;
    }
    Ok(())
}

#[test]
fn document_timing_uses_ivf_ticks_and_keeps_invalid_timing_unknown() -> TestResult {
    let dir = tempfile::tempdir()?;
    let timed = IVF_10.write(dir.path(), 1)?;
    let mut preview = Preview::spawn()?;
    let (header, rgb) = preview.frame(1, &timed, 3)?;
    check_picture(&header, &rgb, &IVF_10, 3)?;
    let time = header.time.ok_or("the IVF packet declares a timestamp")?;
    assert_eq!(time.num * 30, time.den * 3);

    let path = dir.path().join("invalid-time-base.ivf");
    let mut bytes = IVF_10.input.to_vec();
    bytes[16..20].fill(0);
    fs::write(&path, bytes)?;
    let (header, rgb) = preview.frame(2, &target(&path, 2)?, 3)?;
    check_picture(&header, &rgb, &IVF_10, 3)?;
    assert_eq!(header.time, None);
    assert_eq!(header.output.ok_or("no output identity")?.interval, None);
    preview.finish()
}

#[cfg(unix)]
#[test]
fn cached_document_picture_rejects_a_write_with_restored_mtime() -> TestResult {
    use studio_domain::job::SourceFingerprint;
    use studio_engine::output::FileId;

    let dir = tempfile::tempdir()?;
    let target = IVF_10.write(dir.path(), 1)?;
    let path = dir.path().join(IVF_10.name);
    let old = fs::metadata(&path)?;
    let id = FileId::of_path(&path)?;
    let mut preview = Preview::spawn()?;
    let (header, rgb) = preview.frame(1, &target, 0)?;
    check_picture(&header, &rgb, &IVF_10, 0)?;

    // Change a byte in place and restore mtime without replacing the file.
    let mut writer = fs::OpenOptions::new().write(true).open(&path)?;
    writer.write_all(b"X")?;
    writer.set_times(fs::FileTimes::new().set_modified(old.modified()?))?;
    let new = writer.metadata()?;
    assert_eq!(id, FileId::of_path(&path)?);
    assert_eq!(SourceFingerprint::of(&old), SourceFingerprint::of(&new));

    assert_eq!(
        preview.failure(2, &target, 0)?,
        PictureFailure::SourceChanged
    );
    preview.finish()
}

#[test]
fn a_document_replaced_by_a_directory_changed() -> TestResult {
    let dir = tempfile::tempdir()?;
    let target = IVF_10.write(dir.path(), 1)?;
    let path = dir.path().join(IVF_10.name);
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    let mut preview = Preview::spawn()?;
    assert_eq!(
        preview.failure(1, &target, 0)?,
        PictureFailure::SourceChanged
    );
    preview.finish()
}

#[test]
fn document_close_and_replacement_supersede_playback() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("document.ivf");
    let mut bytes = IVF_10.input.to_vec();
    // A long interval keeps playback waiting when the next command arrives.
    bytes[20..24].copy_from_slice(&1200_u32.to_le_bytes());
    fs::write(&path, bytes)?;
    let old = target(&path, 1)?;
    let mut preview = Preview::spawn()?;
    preview.send(1, play(1, &old, 0))?;
    let (first, _) = preview.picture_answer(1)?;
    let Event::Picture { picture: first } = first.body else {
        return Err(format!("unexpected first answer {:?}", first.body).into());
    };
    assert_eq!((first.generation, first.frame), (1, 0));
    preview.send(2, Command::StopPlayback)?;
    assert_eq!(
        preview.picture_answer(1)?.0.body,
        Event::PlaybackEnded {
            generation: 1,
            frame: Some(0)
        }
    );

    preview.send(3, Command::CloseDocumentPlayback { document: 1 })?;
    // The work thread releases closed documents before serving another request.
    let other = ANNEX_B_10.write(dir.path(), 2)?;
    preview.frame(4, &other, 0)?;
    fs::write(&path, ANNEX_B_8.input)?;
    let new = target(&path, 3)?;
    let (header, rgb) = preview.frame(5, &new, 3)?;
    check_picture(&header, &rgb, &ANNEX_B_8, 3)?;
    assert_eq!(preview.failure(6, &old, 0)?, PictureFailure::SourceChanged);
    preview.finish()
}

struct BlockPixels {
    pipe: io::PipeWriter,
    gate: Option<(Sender<()>, Receiver<()>)>,
}

impl Write for BlockPixels {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() == 64 * 64 * 3
            && let Some((entered, resume)) = self.gate.take()
        {
            entered
                .send(())
                .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e))?;
            resume
                .recv_timeout(Duration::from_secs(10))
                .map_err(|e| io::Error::new(io::ErrorKind::TimedOut, e))?;
        }
        self.pipe.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}

struct ObserveInput {
    pipe: io::PipeReader,
    remaining: usize,
    arrived: Option<Sender<()>>,
}

impl Read for ObserveInput {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.pipe.read(bytes)?;
        self.remaining = self.remaining.saturating_sub(count);
        if self.remaining == 0
            && let Some(arrived) = self.arrived.take()
        {
            let _ = arrived.send(());
        }
        Ok(count)
    }
}

#[test]
fn scrubbing_reaches_the_newest_document_output_with_a_blocked_writer() -> TestResult {
    let dir = tempfile::tempdir()?;
    let target = ANNEX_B_10.write(dir.path(), 1)?;
    let mut first = Vec::new();
    write_message(&mut first, &Envelope::new(1, picture(1, &target, 0)))?;
    let mut seeks = Vec::new();
    for generation in 2..=40 {
        let command = picture(generation, &target, generation % ANNEX_B_10.outputs);
        write_message(&mut seeks, &Envelope::new(generation, command))?;
    }
    let input_len = first.len() + seeks.len();
    thread::scope(|scope| -> TestResult {
        let (input, mut requests) = io::pipe()?;
        let (mut events, output) = io::pipe()?;
        let (entered, blocked) = mpsc::channel();
        let (resume, released) = mpsc::channel();
        let (arrived, received) = mpsc::channel();
        let worker = scope.spawn(move || {
            studio_engine::preview::run(
                &mut ObserveInput {
                    pipe: input,
                    remaining: input_len,
                    arrived: Some(arrived),
                },
                BlockPixels {
                    pipe: output,
                    gate: Some((entered, released)),
                },
            )
        });
        requests.write_all(&first)?;
        blocked.recv_timeout(Duration::from_secs(10))?;
        requests.write_all(&seeks)?;
        received.recv_timeout(Duration::from_secs(10))?;
        resume.send(())?;
        let mut previous = 0;
        loop {
            let (event, rgb) = read_event(&mut events)?.ok_or("preview closed its output")?;
            match event.body {
                Event::PictureProgress { .. } => {}
                Event::Picture { picture } => {
                    assert!(event.request_id > previous, "{picture:?}");
                    assert_eq!(picture.generation, event.request_id);
                    previous = event.request_id;
                    let ordinal = if previous == 1 {
                        0
                    } else {
                        previous % ANNEX_B_10.outputs
                    };
                    check_picture(&picture, &rgb.ok_or("no pixels")?, &ANNEX_B_10, ordinal)?;
                    if previous == 40 {
                        break;
                    }
                }
                other => return Err(format!("unexpected answer {other:?}").into()),
            }
        }
        drop(requests);
        worker.join().map_err(|_| "preview thread panicked")??;
        Ok(())
    })
}

#[test]
fn filmstrip_survives_restart_and_repairs_corrupt_pixels() -> TestResult {
    let dir = tempfile::tempdir()?;
    let target = IVF_10.write(dir.path(), 1)?;
    let thumbnail = |generation| -> Fallible<_> {
        let mut preview = Preview::spawn_in(true, Some(dir.path()))?;
        let (header, pixels) = preview
            .ask(
                generation,
                &target,
                PictureFrame::Filmstrip { index: 2 },
                studio_domain::preview::PictureView::Fit,
                PictureBox::FILMSTRIP,
            )?
            .map_err(|error| format!("{error:?}"))?;
        assert_eq!(header.generation, generation);
        Ok(pixels)
    };
    let expected = thumbnail(1)?;
    let entry = fs::read_dir(dir.path().join("analysis-thumbnails"))?
        .filter_map(Result::ok)
        .find(|e| e.file_name().to_string_lossy().starts_with("index-"))
        .ok_or("missing thumbnail")?
        .path();
    let original = fs::read(&entry)?;
    assert_eq!(thumbnail(2)?, expected);
    assert_eq!(fs::read(&entry)?, original);
    let mut broken = original.clone();
    let byte = broken.len() - 33;
    broken[byte] ^= 1;
    fs::write(&entry, broken)?;
    assert_eq!(thumbnail(3)?, expected);
    assert_ne!(fs::read(&entry)?[byte], original[byte] ^ 1);
    Ok(())
}

#[test]
fn playback_fills_filmstrip_without_a_thumbnail_request() -> TestResult {
    let dir = tempfile::tempdir()?;
    let target = IVF_8.write(dir.path(), 1)?;
    let mut preview = Preview::spawn_in(true, Some(dir.path()))?;
    preview.send(1, play(1, &target, 0))?;
    loop {
        match preview.picture_answer(1)?.0.body {
            Event::Picture { .. } => {}
            Event::PlaybackEnded { frame: Some(3), .. } => break,
            other => return Err(format!("unexpected {other:?}").into()),
        }
    }
    preview.finish()?;
    let cells = fs::read_dir(dir.path().join("analysis-thumbnails"))?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("index-"))
        .count();
    assert!(cells > 0);
    Ok(())
}
