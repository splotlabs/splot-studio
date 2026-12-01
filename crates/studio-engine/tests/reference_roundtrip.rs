// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Splot reference round-trip verification of real encodes.
//!
//! Each fixture goes through Studio's real job path with `decoded_frame_hash`
//! metadata enabled, then verifies the published stream across `splot-core`,
//! `splot-decode` (single-threaded, multi-threaded, and streaming `Decoder`),
//! `splot-recon` canonical visible-plane serialization, and per-plane MD5
//! agreement between the encoder's reconstruction metadata and decoded planes.

mod common;

use std::fs;
use std::num::NonZeroUsize;

use common::{Clip, TestResult, decode_bytes, run_job, spec};
use splot_core::annexb::AnnexBObuCursor;
use splot_core::bitio::BitReader;
use splot_core::headers::metadata::{MetadataPayload, parse_metadata_short};
use splot_core::stream_reader::TemporalUnitReader;
use splot_core::types::ObuType;
use splot_decode::{
    DataProps, DecodeOptions, Decoder, DecoderSettings, PictureFrame, SendStatus, ThreadCount,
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

macro_rules! roundtrip_test {
    ($name:ident, $fixture:expr) => {
        #[test]
        fn $name() -> TestResult {
            verify_fixture(&$fixture)
        }
    };
}

// Both depths and both containers, odd sizes, three chroma layouts, fast and
// default presets, every rate-control mode, tiles and repeated key frames.
// Seventeen frames pass the encoder's lookahead, so hidden and shown-existing
// frames occur. Each fixture is its own test so Cargo runs them in parallel.
roundtrip_test!(
    ivf_8bit_420_odd_fast,
    fixture(Clip::new(67, 35, "420", 17), OutputKind::Ivf, 10, 40, &[])
);
roundtrip_test!(
    obu_8bit_420_odd_default,
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Av2AnnexB,
        6,
        20,
        &[]
    )
);
roundtrip_test!(
    ivf_10bit_420_odd_default,
    fixture(Clip::new(67, 35, "420p10", 17), OutputKind::Ivf, 6, 20, &[])
);
roundtrip_test!(
    obu_10bit_420_odd_fast,
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[]
    )
);
roundtrip_test!(
    ivf_8bit_420_cbr,
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Ivf,
        10,
        40,
        &[("rate_control", CBR)]
    )
);
roundtrip_test!(
    obu_10bit_420_vbr,
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[("rate_control", r#"{"mode":"vbr","bitrate_kbps":32}"#)]
    )
);
roundtrip_test!(
    obu_8bit_420_constant_qp,
    fixture(
        Clip::new(67, 35, "420", 17),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[("rate_control", r#"{"mode":"constant_qp","qp":120}"#)]
    )
);
roundtrip_test!(
    ivf_10bit_420_capped_crf,
    fixture(
        Clip::new(67, 35, "420p10", 17),
        OutputKind::Ivf,
        10,
        40,
        &[("rate_control", CAPPED)]
    )
);
roundtrip_test!(
    ivf_10bit_444_odd,
    fixture(Clip::new(33, 17, "444p10", 9), OutputKind::Ivf, 10, 40, &[])
);
roundtrip_test!(
    obu_8bit_mono_odd,
    fixture(
        Clip::new(33, 17, "mono", 9),
        OutputKind::Av2AnnexB,
        10,
        40,
        &[]
    )
);
roundtrip_test!(
    obu_10bit_420_tiles_and_keyint,
    fixture(
        Clip::new(130, 74, "420p10", 13),
        OutputKind::Av2AnnexB,
        10,
        30,
        &[
            ("tiles", r#"{"mode":"uniform","cols_log2":1,"rows_log2":0}"#),
            ("keyint", "6"),
        ]
    )
);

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

    fn sample_bytes(&self) -> usize {
        if self.clip.depth() > 8 { 2 } else { 1 }
    }

    /// Bytes of one raw picture: the visible planes, two bytes per sample
    /// above eight bits.
    fn frame_bytes(&self) -> usize {
        let samples: usize = self.clip.planes().iter().map(|(w, h)| w * h).sum();
        samples * self.sample_bytes()
    }

    fn is_monochrome(&self) -> bool {
        self.clip.colorspace == "mono"
    }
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
    let options = DecodeOptions::default();
    let single = decode_bytes(
        stream.clone(),
        &options,
        ThreadCount::Fixed(NonZeroUsize::MIN),
    )?;
    let multi = decode_bytes(stream.clone(), &options, ThreadCount::Auto)?;
    let streamed = decode_streaming_recon(stream.clone())?;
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
    verify_decoded_frame_hashes(fixture, &stream, &single, &label)?;
    Ok(())
}

/// Parses every temporal unit with `splot-core` and confirms the encoder's
/// `per_plane` `MetadataDecodedFrameHash` digests match the MD5 of every
/// decoded visible plane in `decoded`.
fn verify_decoded_frame_hashes(
    fixture: &Fixture,
    stream: &[u8],
    decoded: &[u8],
    label: &str,
) -> TestResult {
    let mut reader = TemporalUnitReader::new(stream);
    let mut frame_index = 0usize;
    let frame_bytes = fixture.frame_bytes();
    let sample_bytes = fixture.sample_bytes();
    let expected_planes = if fixture.is_monochrome() { 1 } else { 3 };
    let plane_sizes: Vec<usize> = fixture
        .clip
        .planes()
        .into_iter()
        .take(expected_planes)
        .map(|(w, h)| w * h * sample_bytes)
        .collect();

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
                let frame = &decoded[frame_index * frame_bytes..(frame_index + 1) * frame_bytes];
                let mut offset = 0usize;
                let actual: Vec<[u8; 16]> = plane_sizes
                    .iter()
                    .map(|&len| {
                        let digest = md5(&frame[offset..offset + len]);
                        offset += len;
                        digest
                    })
                    .collect();
                assert_eq!(
                    actual, hash.plane_hashes,
                    "{label}: frame {frame_index} decoded planes diverged from encoder decoded_frame_hash"
                );
                frame_index += 1;
            }
        }
    }
    assert_eq!(
        frame_index, fixture.clip.frames,
        "{label}: expected one decoded_frame_hash OBU per displayed frame"
    );
    Ok(())
}

fn decode_streaming_recon(stream: Vec<u8>) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let handle = studio_engine::job::spawn(move || -> Result<Vec<u8>, String> {
        let mut reader = TemporalUnitReader::new(stream.as_slice());
        let mut decoder = Decoder::new(DecoderSettings::default()).map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        while let Some(unit) = reader.next_temporal_unit().map_err(|e| e.to_string())? {
            loop {
                match decoder
                    .send_data(unit.bytes, DataProps::default())
                    .map_err(|e| e.to_string())?
                {
                    SendStatus::Accepted => break,
                    SendStatus::Full => drain_pictures(&mut decoder, &mut raw)?,
                }
            }
            drain_pictures(&mut decoder, &mut raw)?;
        }
        decoder.drain();
        drain_pictures(&mut decoder, &mut raw)?;
        Ok(raw)
    })?;
    match handle.join() {
        Ok(result) => Ok(result?),
        Err(_) => Err("the streaming decode thread panicked".into()),
    }
}

fn drain_pictures(decoder: &mut Decoder, out: &mut Vec<u8>) -> Result<(), String> {
    while let Some(picture) = decoder.get_picture().map_err(|e| e.to_string())? {
        match picture
            .decoded_frame()
            .ok_or_else(|| "decoded picture had no backing frame".to_owned())?
        {
            PictureFrame::Eight(frame) => {
                DecodedFrameHashInput::new(frame)
                    .write_to(out)
                    .map_err(|e| e.to_string())?;
            }
            PictureFrame::Ten(frame) => {
                DecodedFrameHashInput::new(frame)
                    .write_to(out)
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

/// RFC 1321 MD5 digest for verifying AV2 `metadata_decoded_frame_hash` OBUs
/// (`hash_type == 0`) without adding a Cargo dependency to `studio-engine`.
#[allow(clippy::unreadable_literal)]
fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut padded = data.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_le_bytes());

    let mut state = [0x67452301_u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in padded.as_chunks::<64>().0 {
        let mut words = [0_u32; 16];
        for (word, bytes) in words.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *word = u32::from_le_bytes(*bytes);
        }
        let [mut a, mut b, mut c, mut d] = state;
        for round in 0..64 {
            let (mixed, index) = match round {
                0..=15 => ((b & c) | (!b & d), round),
                16..=31 => ((d & b) | (!d & c), (5 * round + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * round + 5) % 16),
                _ => (c ^ (b | !d), (7 * round) % 16),
            };
            let next = a
                .wrapping_add(mixed)
                .wrapping_add(K[round])
                .wrapping_add(words[index])
                .rotate_left(S[round])
                .wrapping_add(b);
            (a, b, c, d) = (d, next, b, c);
        }
        for (dst, add) in state.iter_mut().zip([a, b, c, d]) {
            *dst = dst.wrapping_add(add);
        }
    }
    let mut out = [0_u8; 16];
    for (dst, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *dst = word.to_le_bytes();
    }
    out
}

#[test]
fn md5_matches_rfc1321_vector() {
    assert_eq!(
        md5(b"abc"),
        [
            0x90, 0x01, 0x50, 0x98, 0x3c, 0xd2, 0x4f, 0xb0, 0xd6, 0x96, 0x3f, 0x7d, 0x28, 0xe1,
            0x7f, 0x72,
        ]
    );
}
