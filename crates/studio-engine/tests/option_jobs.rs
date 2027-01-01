// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Execute typed settings through jobs and the CLI with the pinned encoder.

mod common;

use std::fs;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::Path;
use std::process::Command;

use common::{Clip, TestResult, leftovers, make, run_announced, run_job, spec};
use splot_encode::ivf::IvfWriter;
use splot_encode::{
    BitDepth, Config, ContentClass, Encoder, Preset, RateControlMode, SourceFrame, ThreadCount,
    TileLayout, Tune,
};
use studio_domain::job::{FailureCode, JobPurpose, JobSpec, WirePath};
use studio_domain::options::OptionValue;
use studio_domain::protocol::Event;
use studio_domain::settings::OutputKind;
use studio_domain::trace::{MAX_TRACE_BYTES, MAX_TRACE_EVENTS, TraceOutcome, TraceRequest};
use studio_engine::{job, source, trace::Sidecar};

const BIN: &str = env!("CARGO_BIN_EXE_splot-studio-engine");

fn source_config(path: &Path) -> Result<Config, Box<dyn std::error::Error>> {
    let source = source::open(path, source::Selection::default()).map_err(|err| err.to_string())?;
    let mut config = Config::new(source.header.width, source.header.height);
    config.chroma = source.header.format;
    config.bit_depth = if source.header.bit_depth == 10 {
        BitDepth::Ten
    } else {
        BitDepth::Eight
    };
    config.frame_rate = source.header.frame_rate;
    config.content = source.content;
    Ok(config)
}

fn reference_ivf(clip: &Clip, config: Config) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let frames = (0..clip.frames).map(|frame| clip.samples(frame)).collect();
    Ok(reference(frames, config)?.0)
}

/// The stream of the codec API, and the display index of each key frame.
fn reference(
    frames: Vec<Vec<Vec<u16>>>,
    config: Config,
) -> Result<(Vec<u8>, Vec<u64>), Box<dyn std::error::Error>> {
    let handle = job::spawn(move || {
        let mut encoder = Encoder::new(config.clone())?;
        for (index, planes) in frames.into_iter().enumerate() {
            let planes = planes
                .try_into()
                .map_err(|_| "expected three fixture planes")?;
            encoder.send_frame(SourceFrame::new(&config, index as u64, planes)?)?;
        }
        encoder.flush()?;
        let mut writer = IvfWriter::new(Vec::new(), &config)?;
        let mut keys = Vec::new();
        while let Some(packet) = encoder.receive_packet()? {
            if packet.random_access {
                keys.push(packet.display_index);
            }
            writer.write_packet(&packet)?;
        }
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>((writer.finish()?, keys))
    })?;
    handle
        .join()
        .map_err(|_| "the reference encoder thread panicked")?
        .map_err(|err| err.to_string().into())
}

fn assert_bytes(path: &Path, expected: &[u8]) -> TestResult {
    assert!(
        fs::read(path)? == expected,
        "{} differs from the same settings applied with the codec API",
        path.display()
    );
    Ok(())
}

#[test]
fn legacy_simple_job_matches_its_original_crf_encode_at_both_depths() -> TestResult {
    for colorspace in ["420", "420p10"] {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("input.y4m");
        let output = dir.path().join("legacy.ivf");
        let clip = Clip::new(32, 16, colorspace, 3);
        clip.write(&input)?;

        let request = spec(&input, &output, OutputKind::Ivf);
        let mut legacy = serde_json::to_value(&request)?;
        let fields = legacy.as_object_mut().ok_or("expected a job record")?;
        fields.remove("identity");
        fields.remove("pass_artifact");
        fields.insert(
            "settings".into(),
            serde_json::to_value(request.settings.base)?,
        );
        let job: JobSpec = serde_json::from_value(legacy)?;
        assert_eq!(job.settings, request.settings);

        let (_, end, _) = run_announced(job, |_, _| {});
        assert!(matches!(end, Event::Completed { .. }), "{end:?}");
        let mut config = source_config(&input)?;
        config.preset = Preset::new(10)?;
        config.rate_control = RateControlMode::Crf { crf: 40 };
        assert_bytes(&output, &reference_ivf(&clip, config)?)?;
    }
    Ok(())
}

#[test]
fn typed_rate_modes_execute_with_the_requested_codec_settings() -> TestResult {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input.y4m");
    let clip = Clip::new(32, 16, "420p10", 4);
    clip.write(&input)?;

    for (name, rate, request) in [
        (
            "crf",
            RateControlMode::Crf { crf: 28 },
            r#"{"mode":"crf","crf":28}"#,
        ),
        (
            "constant_qp",
            RateControlMode::ConstantQp { qp: 96 },
            r#"{"mode":"constant_qp","qp":96}"#,
        ),
        (
            "capped_crf",
            RateControlMode::CappedCrf {
                crf: 24,
                max_bitrate_kbps: 40,
                buffer_ms: 600,
                initial_ms: 300,
            },
            r#"{"mode":"capped_crf","crf":24,"max_bitrate_kbps":40,"buffer_ms":600,"initial_ms":300}"#,
        ),
        (
            "vbr",
            RateControlMode::Vbr { bitrate_kbps: 32 },
            r#"{"mode":"vbr","bitrate_kbps":32}"#,
        ),
        (
            "cbr",
            RateControlMode::Cbr {
                bitrate_kbps: 32,
                buffer_ms: 600,
                initial_ms: 300,
            },
            r#"{"mode":"cbr","bitrate_kbps":32,"buffer_ms":600,"initial_ms":300}"#,
        ),
    ] {
        let output = dir.path().join(format!("{name}.ivf"));
        let mut job = spec(&input, &output, OutputKind::Ivf);
        job.identity = Some(job::options_identity());
        job.settings
            .values
            .insert("rate_control".into(), serde_json::from_str(request)?);

        let (_, end, _) = run_announced(job, |_, _| {});
        assert!(matches!(end, Event::Completed { .. }), "{name}: {end:?}");
        let mut config = source_config(&input)?;
        config.preset = Preset::new(10)?;
        config.rate_control = rate;
        assert_bytes(&output, &reference_ivf(&clip, config)?)?;
    }
    Ok(())
}

#[test]
fn scene_and_content_options_code_the_expected_key_frames() -> TestResult {
    const CUT: usize = 20;
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input.y4m");
    let clip = Clip::new(64, 64, "420", 28);
    // A dark ramp, then a bright checkerboard.
    let frames: Vec<Vec<Vec<u16>>> = (0..clip.frames)
        .map(|frame| {
            let sample = |i: usize, w: usize| {
                let (x, y) = (i % w, i / w);
                u16::try_from(if frame < CUT {
                    16 + (x + y) / 4
                } else {
                    120 + 100 * ((x / 8 + y / 8) % 2)
                })
                .unwrap_or(0)
            };
            clip.planes()
                .iter()
                .map(|&(w, h)| (0..w * h).map(|i| sample(i, w)).collect())
                .collect()
        })
        .collect();
    let mut bytes = clip.header().into_bytes();
    for frame in &frames {
        bytes.extend_from_slice(b"FRAME\n");
        for sample in frame.iter().flatten() {
            bytes.push(u8::try_from(*sample)?);
        }
    }
    fs::write(&input, bytes)?;

    let choice = |name: &str| OptionValue::Choice(name.into());
    for (key, value, cuts) in [
        ("scene_cut", OptionValue::Bool(true), true),
        ("scene_cut", OptionValue::Bool(false), false),
        ("min_keyint", OptionValue::Integer(24), false),
        ("content_class", choice("screen"), true),
        ("content_class", choice("natural"), true),
    ] {
        let mut config = source_config(&input)?;
        config.preset = Preset::new(10)?;
        config.rate_control = RateControlMode::Crf { crf: 40 };
        match (key, &value) {
            ("min_keyint", _) => config.min_keyint = NonZeroU32::new(24),
            ("scene_cut", _) => config.scene_cut = cuts,
            (_, value) if *value == choice("screen") => {
                config.content_class = ContentClass::Screen;
            }
            _ => config.content_class = ContentClass::Natural,
        }
        let output = dir.path().join("output.ivf");
        let mut job = spec(&input, &output, OutputKind::Ivf);
        job.identity = Some(job::options_identity());
        job.settings.values.insert(key.into(), value.clone());

        let (_, end, _) = run_announced(job, |_, _| {});
        assert!(matches!(end, Event::Completed { .. }), "{key}: {end:?}");
        let (stream, keys) = reference(frames.clone(), config)?;
        let expected: &[u64] = if cuts { &[0, CUT as u64] } else { &[0] };
        assert_eq!(keys, expected, "{key} {value:?}");
        assert_bytes(&output, &stream)?;
        fs::remove_file(&output)?;
    }
    Ok(())
}

/// The job verifies and publishes the output of each option at both depths
/// and in both formats.
#[test]
fn grain_layer_and_reference_options_complete_verified_jobs() -> TestResult {
    let cbr = r#"{"mode":"cbr","bitrate_kbps":40,"buffer_ms":600,"initial_ms":300}"#;
    let cases: [(&str, &[(&str, &str)]); 13] = [
        ("denoise", &[("denoise_noise_level", "10")]),
        (
            "grain_block",
            &[("film_grain", "true"), ("film_grain_block_size", r#""32""#)],
        ),
        (
            "grain_overlap",
            &[("film_grain", "true"), ("film_grain_overlap", "true")],
        ),
        (
            "grain_update",
            &[("film_grain", "true"), ("film_grain_update", "true")],
        ),
        (
            "decoder_model",
            &[
                ("rate_control", cbr),
                ("level", "0"),
                ("content", r#"{"timing_info":true}"#),
                ("decoder_model", "true"),
            ],
        ),
        ("extended_layer", &[("extended_layer", "1")]),
        ("atlas", &[("atlas", "true")]),
        ("bru", &[("preset.mini_gop_size", "1"), ("bru", "true")]),
        ("layer_records", &[("preset.layer_records", "2")]),
        ("resize_schedule", &[("resize_schedule", "[8,12,16]")]),
        (
            "bridge_frames",
            &[("resize_schedule", "[8,16]"), ("bridge_frames", "true")],
        ),
        ("embedded_layers", &[("embedded_layers", "2")]),
        (
            "implicit_output",
            &[
                ("preset.mini_gop_size", "4"),
                ("preset.implicit_output", "true"),
            ],
        ),
    ];
    let dir = tempfile::tempdir()?;
    for format in ["420", "420p10"] {
        let input = dir.path().join(format!("{format}.y4m"));
        Clip::new(64, 32, format, 6).write(&input)?;
        for ((name, values), kind) in cases
            .into_iter()
            .flat_map(|case| OutputKind::ALL.map(|kind| (case, kind)))
        {
            let output = dir
                .path()
                .join(format!("{name}-{format}.{}", kind.extension()));
            let mut job = spec(&input, &output, kind);
            job.identity = Some(job::options_identity());
            for (key, value) in values {
                job.settings
                    .values
                    .insert((*key).into(), serde_json::from_str(value)?);
            }
            let (_, end, _) = run_announced(job, |_, _| {});
            assert!(
                matches!(end, Event::Completed { .. }),
                "{name} {format} {kind:?}: {end:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn cli_options_reach_the_encoder_and_change_the_output() -> TestResult {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input.y4m");
    let simple = dir.path().join("simple.ivf");
    let advanced = dir.path().join("advanced.ivf");
    let clip = Clip::new(256, 32, "420", 3);
    clip.write(&input)?;

    let run = |output: &Path, options: &[&str]| -> TestResult {
        let result = Command::new(BIN)
            .arg("encode")
            .arg(&input)
            .arg(output)
            .args(options)
            .output()?;
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    };

    run(&simple, &[])?;
    let mut config = source_config(&input)?;
    config.preset = Preset::new(6)?;
    config.rate_control = RateControlMode::Crf { crf: 20 };
    assert_bytes(&simple, &reference_ivf(&clip, config.clone())?)?;

    run(
        &advanced,
        &[
            "--option",
            "tile_groups",
            "2",
            "--option",
            "tiles",
            r#"{"mode":"uniform","cols_log2":1,"rows_log2":0}"#,
            "--option",
            "threads",
            r#"{"mode":"fixed","count":2}"#,
            "--option",
            "keyint",
            "2",
            "--option",
            "film_grain",
            "true",
            "--option",
            "tune",
            r#""psnr""#,
            "--option",
            "preset.min_block_log2",
            "[3,4,4,4]",
            "--option",
            "preset.rdoq",
            "false",
        ],
    )?;
    config.tiles = TileLayout::Uniform {
        cols_log2: 1,
        rows_log2: 0,
    };
    config.tile_groups = NonZeroU32::new(2).ok_or("invalid tile group count")?;
    config.threads = ThreadCount::Fixed(NonZeroUsize::new(2).ok_or("invalid thread count")?);
    config.keyint = NonZeroU32::new(2).ok_or("invalid keyframe interval")?;
    config.film_grain = true;
    config.tune = Tune::Psnr;
    config.preset_overrides = vec![
        ("min_block_log2".into(), "3,4,4,4".into()),
        ("rdoq".into(), "false".into()),
    ];
    assert_bytes(&advanced, &reference_ivf(&clip, config)?)?;
    assert_ne!(fs::read(simple)?, fs::read(advanced)?);
    Ok(())
}

#[test]
fn invalid_options_and_stale_identity_fail_before_output_creation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input.y4m");
    let output = dir.path().join("out.ivf");
    Clip::new(32, 16, "420", 1).write(&input)?;
    let plain = spec(&input, &output, OutputKind::Ivf);
    let mut invalid = plain.clone();
    invalid.identity = Some(job::options_identity());
    invalid.settings.values.insert(
        "preset.bitrate_mini_gop_size".into(),
        OptionValue::Integer(10),
    );
    // An older codec had this field. `content_class` replaced it.
    let mut removed = plain.clone();
    removed.identity = Some(job::options_identity());
    removed
        .settings
        .values
        .insert("preset.screen_detect".into(), OptionValue::Integer(0));

    let mut stale_schema = plain.clone();
    let mut identity = job::options_identity();
    identity.schema += 1;
    stale_schema.identity = Some(identity);

    let mut stale_codec = plain.clone();
    let mut identity = job::options_identity();
    identity.codec_revision = "0".repeat(40);
    stale_codec.identity = Some(identity);

    let mut pass = plain;
    pass.identity = Some(job::options_identity());
    pass.pass_artifact = Some(WirePath::from_path(&dir.path().join("first-pass.bin")));

    for (job, field) in [
        (invalid, "preset.bitrate_mini_gop_size"),
        (removed, "preset.screen_detect"),
        (stale_schema, "identity"),
        (stale_codec, "identity"),
        (pass, "pass_artifact"),
    ] {
        let (_, end, working) = run_announced(job, |_, _| {});
        let Event::Failed { failure, .. } = end else {
            return Err(format!("expected a settings failure: {end:?}").into());
        };
        assert_eq!(failure.code, FailureCode::InvalidSettings);
        assert!(failure.message.starts_with(field), "{failure:?}");
        assert!(working.is_none());
        assert_eq!(
            leftovers(dir.path(), &[&input]),
            [] as [std::path::PathBuf; 0]
        );
    }
    Ok(())
}

#[test]
fn scanned_source_refreshes_frame_count_hint_in_policy_and_trace() -> TestResult {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("clip.mp4");
    make(
        &Clip::new(64, 32, "420", 4),
        dir.path(),
        &["-c:v", "libx264", "-pix_fmt", "yuv420p"],
        &input,
    )?;
    let opened = source::open(&input, source::Selection::default()).map_err(|e| e.to_string())?;
    assert_eq!(opened.facts.frame_count, None);

    let hint_in = |events: &[Event]| -> Option<OptionValue> {
        events.iter().find_map(|event| match event {
            Event::JobPolicy { values, .. } => values
                .iter()
                .find(|opt| opt.key == "frame_count_hint")
                .map(|opt| opt.value.clone()),
            _ => None,
        })
    };

    let output = dir.path().join("out.ivf");
    let mut traced = spec(&input, &output, OutputKind::Ivf);
    traced.identity = Some(job::options_identity());
    traced
        .settings
        .values
        .insert("preset.rdoq".into(), OptionValue::Bool(false));
    traced.trace = Some(Box::new(TraceRequest {
        max_events: MAX_TRACE_EVENTS,
        max_bytes: MAX_TRACE_BYTES,
        ..TraceRequest::default()
    }));
    let (events, end) = run_job(traced, |_, _| {});
    let Event::Completed { report } = end else {
        return Err(format!("expected completed encode: {end:?}").into());
    };
    assert_eq!(hint_in(&events), Some(OptionValue::Integer(4)));
    let Some(TraceOutcome::Written { summary }) = report.trace else {
        return Err("expected written trace".into());
    };
    let sidecar = Sidecar::open(&summary.sidecar.to_path_buf()?, &|| false)
        .map_err(|err| format!("{err:?}"))?;
    let trace_hint = sidecar
        .manifest()
        .effective
        .iter()
        .find(|opt| opt.key == "frame_count_hint")
        .map(|opt| (&opt.value, &opt.origin));
    assert_eq!(
        trace_hint,
        Some((
            &OptionValue::Integer(4),
            &OptionValue::Choice("source".into()),
        ))
    );

    let pass_path = dir.path().join("first.pass");
    let mut first = spec(&input, &pass_path, OutputKind::Ivf);
    first.purpose = JobPurpose::FirstPass;
    first.identity = Some(job::options_identity());
    first.settings.values.insert(
        "rate_control".into(),
        serde_json::from_str(r#"{"mode":"vbr","bitrate_kbps":32}"#)?,
    );
    let (first_events, first_end) = run_job(first.clone(), |_, _| {});
    let Event::Completed {
        report: first_report,
    } = first_end
    else {
        return Err(format!("expected completed first pass: {first_end:?}").into());
    };
    assert_eq!(hint_in(&first_events), Some(OptionValue::Integer(4)));

    let final_out = dir.path().join("final.ivf");
    let mut second = first;
    second.purpose = JobPurpose::Encode;
    second.destination = WirePath::from_path(&final_out);
    second.pass_artifact = Some(WirePath::from_path(&pass_path));
    second.pass_digest = first_report.pass_digest;
    let (second_events, second_end, _) = run_announced(second, |_, _| {});
    assert!(
        matches!(second_end, Event::Completed { .. }),
        "{second_end:?}"
    );
    assert_eq!(hint_in(&second_events), Some(OptionValue::Integer(4)));
    Ok(())
}
