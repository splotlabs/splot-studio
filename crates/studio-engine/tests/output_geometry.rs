// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Checks coded and visible sizes for resized and cropped outputs.

mod common;

use std::fs;
use std::io::Write;
use std::sync::atomic::AtomicBool;

use splot_encode::{BitDepth, Config, CroppingWindow, Encoder, Preset, SourceFrame, ThreadCount};
use studio_domain::job::{Check, CheckKind, CheckOutcome};
use studio_domain::settings::OutputKind;
use studio_engine::output::PacketSink;
use studio_engine::verify::{Expected, run};

use common::{Clip, TestResult};

#[test]
fn verifies_resized_and_cropped_ivf_and_obu() -> TestResult {
    studio_engine::job::spawn(|| -> Result<(), String> {
        for (depth, chroma, sample_bytes) in
            [(BitDepth::Eight, "420", 1), (BitDepth::Ten, "420p10", 2)]
        {
            check_output(depth, chroma, sample_bytes).map_err(|error| error.to_string())?;
        }
        Ok(())
    })?
    .join()
    .map_err(|_| "Output verification panicked.")??;
    Ok(())
}

/// Verification compares each picture, so it refuses a stream whose pictures
/// have another order of sizes or another number of layers.
#[test]
fn refuses_other_sizes_and_layers_than_the_job_asked_for() -> TestResult {
    studio_engine::job::spawn(|| -> Result<(), String> {
        for (depth, chroma) in [(BitDepth::Eight, "420"), (BitDepth::Ten, "420p10")] {
            check_refusals(depth, chroma).map_err(|error| error.to_string())?;
        }
        Ok(())
    })?
    .join()
    .map_err(|_| "Output verification panicked.")??;
    Ok(())
}

fn check_refusals(depth: BitDepth, chroma: &'static str) -> TestResult {
    let clip = Clip::new(67, 49, chroma, 4);
    let mut plain = Config::new(67, 49);
    plain.bit_depth = depth;
    plain.preset = Preset::new(10)?;
    plain.threads = ThreadCount::from(1_usize);
    let mut resized = plain.clone();
    resized.resize_schedule = vec![8, 16];
    let mut reversed = plain.clone();
    reversed.resize_schedule = vec![16, 8];
    let mut layered = plain.clone();
    layered.embedded_layers = 2;
    for (coded, other) in [
        (&resized, &reversed),
        (&layered, &plain),
        (&plain, &layered),
    ] {
        let mut encoder = Encoder::new(coded.clone())?;
        let mut sink = PacketSink::new(OutputKind::Ivf, Vec::new(), coded)?;
        for index in 0..=clip.frames {
            if index < clip.frames {
                let samples = clip
                    .samples(index)
                    .try_into()
                    .map_err(|_| "The fixture must contain three planes.")?;
                encoder.send_frame(SourceFrame::new(coded, index as u64, samples)?)?;
            } else {
                encoder.flush()?;
            }
            while let Some(packet) = encoder.receive_packet()? {
                sink.write(&packet)?;
            }
        }
        let mut file = tempfile::tempfile()?;
        file.write_all(&sink.finish()?)?;
        let outcomes = |config| -> Result<Vec<CheckOutcome>, Box<dyn std::error::Error>> {
            let expected = Expected {
                config,
                kind: OutputKind::Ivf,
                frames: clip.frames as u64,
            };
            let checks = run(&file, expected, &AtomicBool::new(false))?;
            Ok(checks.into_iter().map(|check| check.outcome).collect())
        };
        let passed = CheckOutcome::Passed;
        assert_eq!(outcomes(coded)?, [passed.clone(), passed.clone()]);
        let refused = outcomes(other)?;
        assert_eq!(refused[0], passed, "the framing is the same");
        assert!(
            matches!(refused[1], CheckOutcome::Failed { .. }),
            "{refused:?}"
        );
    }
    Ok(())
}

fn check_output(depth: BitDepth, chroma: &'static str, sample_bytes: usize) -> TestResult {
    let clip = Clip::new(67, 49, chroma, 3);
    let mut config = Config::new(67, 49);
    config.bit_depth = depth;
    config.preset = Preset::new(10)?;
    config.threads = ThreadCount::from(1_usize);
    config.resize_denominator = Some(16);
    config.crop = Some(CroppingWindow {
        left: 2,
        right: 1,
        top: 2,
        bottom: 0,
    });
    let mut encoder = Encoder::new(config.clone())?;
    let mut packets = Vec::new();
    for index in 0..clip.frames {
        let samples = clip
            .samples(index)
            .try_into()
            .map_err(|_| "The fixture must contain three planes.")?;
        encoder.send_frame(SourceFrame::new(&config, index as u64, samples)?)?;
        while let Some(packet) = encoder.receive_packet()? {
            packets.push(packet);
        }
    }
    encoder.flush()?;
    while let Some(packet) = encoder.receive_packet()? {
        packets.push(packet);
    }
    assert_eq!(packets.len(), clip.frames);

    let dir = tempfile::tempdir()?;
    let mut decoded = Vec::new();
    for kind in OutputKind::ALL {
        let mut sink = PacketSink::new(kind, Vec::new(), &config)?;
        for packet in &packets {
            sink.write(packet)?;
        }
        let bytes = sink.finish()?;
        if kind == OutputKind::Ivf {
            let header = splot_core::ivf::parse_ivf_header(&bytes)?;
            assert_eq!((header.width, header.height), (34, 25));
        }

        let path = dir.path().join(format!("out.{}", kind.extension()));
        fs::write(&path, bytes)?;
        let checks = run(
            &fs::File::open(&path)?,
            Expected {
                config: &config,
                kind,
                frames: clip.frames as u64,
            },
            &AtomicBool::new(false),
        )?;
        assert_eq!(
            checks,
            vec![
                Check {
                    kind: CheckKind::Structure,
                    outcome: CheckOutcome::Passed,
                },
                Check {
                    kind: CheckKind::SplotDecode,
                    outcome: CheckOutcome::Passed,
                },
            ],
            "{kind:?} {depth:?}"
        );
        let raw = common::decode(&path)?;
        // The crop leaves 31 × 23 luma samples and two 16 × 12 chroma planes.
        assert_eq!(
            raw.len(),
            clip.frames * (31 * 23 + 2 * 16 * 12) * sample_bytes
        );
        decoded.push(raw);
    }
    assert_eq!(decoded[0], decoded[1]);
    Ok(())
}
