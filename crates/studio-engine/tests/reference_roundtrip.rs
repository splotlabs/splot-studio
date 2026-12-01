// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Splot reference round-trip verification of real encodes.
//!
//! Each fixture goes through Studio's real job path with `decoded_frame_hash`
//! metadata enabled, then verifies the published stream across `splot-core`,
//! `splot-decode` (single-threaded, multi-threaded, and streaming `Decoder`),
//! and `splot-recon` canonical visible-plane serialization.

mod common;

use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;

use common::{Clip, TestResult, run_job, spec};
use splot_core::annexb::AnnexBObuCursor;
use splot_core::bitio::BitReader;
use splot_core::headers::metadata::{MetadataPayload, parse_metadata_short};
use splot_core::stream_reader::TemporalUnitReader;
use splot_core::types::ObuType;
use splot_decode::{
    DataProps, DecodeContext, DecodeOptions, DecodeRuntimeConfig, Decoder, DecoderSettings,
    PictureFrame, SendStatus, ThreadCount,
};
use splot_recon::DecodedFrameHashInput;
use studio_domain::job::{CheckKind, CheckOutcome};
use studio_domain::protocol::Event;
use studio_domain::settings::{Crf, OutputKind, SpeedPreset};

/// One encode: a generated clip, its container, its Simple settings and its
/// option overrides as `(key, JSON)` pairs.
struct Fixture {
    clip: Clip,
    output: OutputKind,
    preset: u8,
    crf: u8,
    options: &'static [(&'static str, &'static str)],
}

const CBR: &str = r#"{"mode":"cbr","bitrate_kbps":32,"buffer_ms":600,"initial_ms":300}"#;
const CAPPED: &str =
    r#"{"mode":"capped_crf","crf":30,"max_bitrate_kbps":64,"buffer_ms":600,"initial_ms":300}"#;

/// Both depths and both containers, odd sizes, three chroma layouts, fast
/// and default presets, every rate-control mode, tiles and repeated key
/// frames. Seventeen frames pass the encoder's lookahead, so hidden and
/// shown-existing frames occur.
const FIXTURES: &[Fixture] = &[
    fixture(Clip::new(67, 35, "420", 17), OutputKind::Ivf, 10, 40, &[]),
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Av2AnnexB,
        6,
        20,
        &[],
    ),
    fixture(Clip::new(67, 35, "420p10", 17), OutputKind::Ivf, 6, 20, &[]),
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[],
    ),
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Ivf,
        10,
        40,
        &[("rate_control", CBR)],
    ),
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[("rate_control", r#"{"mode":"vbr","bitrate_kbps":32}"#)],
    ),
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[("rate_control", r#"{"mode":"constant_qp","qp":120}"#)],
    ),
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Ivf,
        10,
        40,
        &[("rate_control", CAPPED)],
    ),
    fixture(Clip::new(33, 17, "444p10", 9), OutputKind::Ivf, 10, 40, &[]),
    fixture(
        Clip::new(33, 17, "mono", 9),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[],
    ),
    fixture(
        Clip::new(130, 74, "420p10", 13),
        OutputKind::Av2AnnexB,
        10,
        30,
        &[
            ("tiles", r#"{"mode":"uniform","cols_log2":1,"rows_log2":0}"#),
            ("keyint", "6"),
        ],
    ),
];

const fn fixture(
    clip: Clip,
    output: OutputKind,
    preset: u8,
    crf: u8,
    options: &'static [(&'static str, &'static str)],
) -> Fixture {
    Fixture {
        clip,
        output,
        preset,
        crf,
        options,
    }
}

impl Fixture {
    fn name(&self) -> String {
        let clip = &self.clip;
        format!(
            "{}x{} {} {}f {:?} p{} crf{} {:?}",
            clip.width,
            clip.height,
            clip.colorspace,
            clip.frames,
            self.output,
            self.preset,
            self.crf,
            self.options
        )
    }

    /// Bytes of one raw picture: the visible planes, two bytes per sample
    /// above eight bits.
    fn frame_bytes(&self) -> usize {
        let samples: usize = self.clip.planes().iter().map(|(w, h)| w * h).sum();
        samples * if self.clip.depth() > 8 { 2 } else { 1 }
    }

    fn is_monochrome(&self) -> bool {
        self.clip.colorspace == "mono"
    }
}

#[test]
fn encoded_streams_roundtrip_identically_across_splot_decode_and_recon() -> TestResult {
    for fixture in FIXTURES {
        verify_fixture(fixture)?;
    }
    Ok(())
}

fn verify_fixture(fixture: &Fixture) -> TestResult {
    let label = fixture.name();
    let dir = tempfile::tempdir()?;
    let src = dir.path().join("in.y4m");
    fixture.clip.write(&src)?;
    let dst = dir
        .path()
        .join(format!("out.{}", fixture.output.extension()));
    let mut job = spec(&src, &dst, fixture.output);
    job.settings.base.preset = SpeedPreset::new(fixture.preset)?;
    job.settings.base.crf = Crf::new(fixture.crf)?;
    job.settings.values.insert(
        "frame_metadata".into(),
        serde_json::from_str(r#"{"decoded_frame_hash":"per_plane"}"#)?,
    );
    for (key, json) in fixture.options {
        job.settings
            .values
            .insert((*key).into(), serde_json::from_str(json)?);
    }
    let (_, end) = run_job(job, |_, _| {});
    let Event::Completed { report } = end else {
        return Err(format!("{label}: encode failed: {end:?}").into());
    };
    let outcomes: Vec<_> = report.checks.iter().map(|c| (c.kind, &c.outcome)).collect();
    assert!(
        matches!(
            outcomes.as_slice(),
            [
                (CheckKind::Structure, CheckOutcome::Passed),
                (CheckKind::SplotDecode, CheckOutcome::Passed),
            ]
        ),
        "{label}: unexpected engine checks {outcomes:?}"
    );

    let stream = fs::read(&dst)?;
    verify_decoded_frame_hash_metadata(fixture, &stream, &label)?;

    let single = decode_batch(&stream, ThreadCount::Fixed(NonZeroUsize::MIN))?;
    let multi = decode_batch(&stream, ThreadCount::Auto)?;
    let streamed = decode_streaming_recon(&dst)?;
    let expected_bytes = fixture.clip.frames * fixture.frame_bytes();

    assert_eq!(
        single.len(),
        expected_bytes,
        "{label}: single-thread decoded byte count"
    );
    assert_eq!(
        single, multi,
        "{label}: single-thread and multi-thread splot-decode outputs diverged"
    );
    assert_eq!(
        single, streamed,
        "{label}: streaming Decoder + splot-recon output diverged from batch DecodeContext"
    );
    Ok(())
}

/// Parses every temporal unit with `splot-core` and confirms the encoder wrote
/// one `per_plane` `MetadataDecodedFrameHash` OBU per output frame matching
/// the stream's monochrome/3-plane layout.
fn verify_decoded_frame_hash_metadata(fixture: &Fixture, stream: &[u8], label: &str) -> TestResult {
    let mut reader = TemporalUnitReader::new(stream);
    let mut hash_obus = 0usize;
    let expected_planes = if fixture.is_monochrome() { 1 } else { 3 };
    while let Some(unit) = reader.next_temporal_unit()? {
        let mut cursor = AnnexBObuCursor::new(unit.bytes, unit.offset);
        while let Some(obu) = cursor.next_obu()? {
            if obu.header.obu_type != ObuType::MetadataShort {
                continue;
            }
            let mut bits = BitReader::new(obu.payload, obu.payload_offset());
            let short = parse_metadata_short(&mut bits, obu.payload.len())?;
            if let Some(unit) = short.unit
                && let MetadataPayload::DecodedFrameHash(hash) = unit.payload
            {
                assert_eq!(hash.hash_type, 0, "{label}: expected MD5 hash_type 0");
                assert!(hash.per_plane, "{label}: expected per_plane hash metadata");
                assert!(
                    hash.frame_hash.is_none(),
                    "{label}: per_plane hash must not carry frame_hash"
                );
                assert_eq!(
                    hash.is_monochrome,
                    fixture.is_monochrome(),
                    "{label}: monochrome flag mismatch"
                );
                assert_eq!(
                    hash.plane_hashes.len(),
                    expected_planes,
                    "{label}: plane hash count mismatch"
                );
                hash_obus += 1;
            }
        }
    }
    assert_eq!(
        hash_obus, fixture.clip.frames,
        "{label}: expected one decoded_frame_hash OBU per displayed frame"
    );
    Ok(())
}

fn decode_batch(
    stream: &[u8],
    threads: ThreadCount,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let context = DecodeContext::new(DecodeRuntimeConfig::new(threads))?;
    let mut raw = Vec::new();
    context.decode_raw_bytes(stream, DecodeOptions::default(), &mut raw)?;
    Ok(raw)
}

fn decode_streaming_recon(path: &Path) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let stream = fs::read(path)?;
    let mut reader = TemporalUnitReader::new(stream.as_slice());
    let mut decoder = Decoder::new(DecoderSettings::default())?;
    let mut raw = Vec::new();
    while let Some(unit) = reader.next_temporal_unit()? {
        loop {
            match decoder.send_data(unit.bytes, DataProps::default())? {
                SendStatus::Accepted => break,
                SendStatus::Full => drain_pictures(&mut decoder, &mut raw)?,
            }
        }
        drain_pictures(&mut decoder, &mut raw)?;
    }
    decoder.drain();
    drain_pictures(&mut decoder, &mut raw)?;
    Ok(raw)
}

fn drain_pictures(decoder: &mut Decoder, out: &mut Vec<u8>) -> TestResult {
    while let Some(picture) = decoder.get_picture()? {
        match picture
            .decoded_frame()
            .ok_or("decoded picture had no backing frame")?
        {
            PictureFrame::Eight(frame) => DecodedFrameHashInput::new(frame).write_to(out)?,
            PictureFrame::Ten(frame) => DecodedFrameHashInput::new(frame).write_to(out)?,
        }
    }
    Ok(())
}
