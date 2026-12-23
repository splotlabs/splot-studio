// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Check C18 native exports against AVM and C21 lossless exports against source planes.

use super::*;
use serde::Deserialize;
use splot_encode::PixelFormat;
use std::collections::BTreeMap;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/preview/fixtures");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Oracle {
    license: String,
    splot_revision: String,
    avm_revision: String,
    fixtures: BTreeMap<String, Hashes>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hashes {
    ivf_sha256: String,
    avm_raw_sha256: String,
}

fn load_oracle(path: &Path) -> Answer<Oracle> {
    let file = fs::File::open(path).map_err(|why| {
        format!(
            "supported-unverified: cannot open {}. {why}",
            path.display()
        )
    })?;
    let oracle: Oracle = serde_json::from_reader(file)?;
    assert_eq!(oracle.license, "PolyForm-Noncommercial-1.0.0");
    assert_eq!(
        oracle.splot_revision,
        "7812fb0215300689540cbefdada4aeb7bd1214c2"
    );
    assert_eq!(
        oracle.avm_revision,
        "457cd58681a747465661baccb1f32095bc5b7774"
    );
    Ok(oracle)
}

fn native_evidence(pair: Option<&Hashes>, id: &str, input: &str, output: &str) -> TestResult {
    let pair =
        pair.ok_or_else(|| format!("supported-unverified: missing AVM evidence for {id}"))?;
    if pair.ivf_sha256 != input {
        return Err(format!(
            "failed: {id} input SHA-256 {input} differs from {}",
            pair.ivf_sha256
        )
        .into());
    }
    if pair.avm_raw_sha256 != output {
        return Err(format!(
            "failed: {id} native SHA-256 {output} differs from {}",
            pair.avm_raw_sha256
        )
        .into());
    }
    Ok(())
}

#[test]
fn c18_coverage_gate_native_samples() -> TestResult {
    let mut oracle = load_oracle(&Path::new(FIXTURES).join("c18-oracle.json"))?;
    // Four pictures in three records have no fixed Y4M cadence.
    let id = "syn-frame-sef-families-64x64";
    let dir = tempfile::tempdir()?;
    let source = input(dir.path(), "show-existing.ivf", IVF_8)?;
    let samples = dir.path().join("frames.yuv");
    let layout = dir.path().join("frames.json");
    let export = request(&source, 8, ChromaLayout::Yuv420, raw(&samples, &layout))?;
    done(&run(export)?, 4, 2);
    let bytes = fs::read(samples)?;
    assert_eq!(bytes.len(), 4 * (64 * 64 + 2 * 32 * 32));
    let digest = sha(IVF_8);
    let hash = sha(&bytes);
    assert_eq!(fs::read(source)?, IVF_8);
    native_evidence(oracle.fixtures.remove(id).as_ref(), id, &digest, &hash)?;
    println!(
        "c18-coverage-gate raw 8-bit Yuv420 show-existing supported-tested {digest} {hash} {}",
        env!("SPLOT_CODEC_REVISION")
    );

    let cases = [
        (
            "syn-luma-palette2-row-mono-16x16-q0",
            "luma palette",
            8,
            ChromaLayout::Monochrome,
            (16, 16),
            1,
        ),
        (
            "syn-tlayer2-dependent-10bit",
            "two temporal layers",
            10,
            ChromaLayout::Yuv420,
            (64, 64),
            4,
        ),
        (
            "syn-3frame-padded-filters-422-134x69-10bit-q150",
            "padded filters",
            10,
            ChromaLayout::Yuv422,
            (134, 69),
            3,
        ),
        (
            "syn-mrl-padded-444-67x67-10bit-q120",
            "multiple reference lines",
            10,
            ChromaLayout::Yuv444,
            (67, 67),
            1,
        ),
    ];
    for (id, feature, depth, chroma, geometry, frames) in cases {
        let dir = tempfile::tempdir()?;
        let bytes = fs::read(Path::new(FIXTURES).join(format!("{id}.ivf")))?;
        let source = input(dir.path(), "input.ivf", &bytes)?;
        let digest = sha(&bytes);
        let dest = dir.path().join("out.y4m");
        let mut export = request(&source, depth, chroma, y4m(&dest))?;
        if frames == 1 {
            export.frame_rate = Some(Rational { num: 25, den: 1 });
        }
        done(&run(export)?, frames, 1);
        let (header, actual, hash) = reopen_y4m(&dest)?;
        assert_eq!((header.width, header.height), geometry);
        assert_eq!(header.bit_depth, depth);
        assert_eq!(actual, frames);
        assert_eq!(header.frame_rate, (if frames == 1 { 25 } else { 30 }, 1));
        let format = match chroma {
            ChromaLayout::Monochrome => PixelFormat::Monochrome,
            ChromaLayout::Yuv420 => PixelFormat::Yuv420,
            ChromaLayout::Yuv422 => PixelFormat::Yuv422,
            ChromaLayout::Yuv444 => PixelFormat::Yuv444,
        };
        assert_eq!(header.format, format);
        assert_eq!(fs::read(source)?, bytes);
        native_evidence(oracle.fixtures.remove(id).as_ref(), id, &digest, &hash)?;
        println!(
            "c18-coverage-gate Y4M {depth}-bit {chroma:?} {feature} supported-tested {digest} {hash} {}",
            env!("SPLOT_CODEC_REVISION")
        );
    }
    assert!(
        oracle.fixtures.is_empty(),
        "Unmatched AVM records: {:?}",
        oracle.fixtures.keys()
    );
    Ok(())
}

#[test]
fn c18_coverage_gate_wrong_or_missing_oracle() -> TestResult {
    let dir = tempfile::tempdir()?;
    let copy = dir.path().join("oracle.json");
    fs::copy(Path::new(FIXTURES).join("c18-oracle.json"), &copy)?;
    let mut oracle = load_oracle(&copy)?;
    let id = "syn-frame-sef-families-64x64";
    let mut pair = oracle.fixtures.remove(id).ok_or("Missing test record")?;
    let digest = sha(IVF_8);
    let output = pair.avm_raw_sha256.clone();
    native_evidence(Some(&pair), id, &digest, &output)?;
    let wrong = native_evidence(Some(&pair), id, &sha(IVF_10), &output);
    assert!(matches!(wrong, Err(e) if e.to_string().contains("input SHA-256")));
    pair.avm_raw_sha256
        .replace_range(..1, if output.starts_with('0') { "1" } else { "0" });
    let wrong = native_evidence(Some(&pair), id, &digest, &output);
    assert!(matches!(wrong, Err(e) if e.to_string().contains("native SHA-256")));
    let missing = native_evidence(oracle.fixtures.get(id), id, &digest, &output);
    assert!(matches!(missing, Err(e) if e.to_string().contains("supported-unverified")));
    fs::remove_file(&copy)?;
    let Err(absent) = load_oracle(&copy) else {
        return Err("Missing oracle accepted".into());
    };
    assert!(absent.to_string().contains("supported-unverified"));
    Ok(())
}

#[test]
fn c18_coverage_gate_y4m_refuses_pq_and_changing_geometry_without_publishing() -> TestResult {
    let dir = tempfile::tempdir()?;
    for (name, bytes, depth) in [("pq.ivf", PQ, 10), ("crop.obu", CROPPED, 8)] {
        let source = input(dir.path(), name, bytes)?;
        let dest = dir.path().join("out.y4m");
        let mut export = request(&source, depth, ChromaLayout::Yuv420, y4m(&dest))?;
        export.frame_rate = Some(Rational { num: 24, den: 1 });
        refused(&run(export)?, FailureCode::UnsupportedSource);
        assert!(!dest.exists());
        assert_eq!(fs::read(source)?, bytes);
        println!(
            "c18-coverage-gate Y4M {name} {depth}-bit 420 unsupported {} {}",
            sha(bytes),
            env!("SPLOT_CODEC_REVISION")
        );
    }
    Ok(())
}

#[test]
fn c18_coverage_gate_raw_pq_retains_native_samples_and_per_output_color() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = input(dir.path(), "pq.ivf", PQ)?;
    let samples = dir.path().join("pq.yuv");
    let layout = dir.path().join("pq.json");
    let export = request(&source, 10, ChromaLayout::Yuv420, raw(&samples, &layout))?;
    done(&run(export)?, 1, 2);
    let actual = sha(&fs::read(samples)?);
    assert_eq!(
        actual,
        "d28d3ac800fa3af64ccbfba31bf7e38d16d871a3791ec57a8f4ab732723323a2"
    );
    let layout: serde_json::Value = serde_json::from_reader(fs::File::open(layout)?)?;
    let color = &layout["outputs"][0]["color"];
    assert_eq!(color["primaries"], 9);
    assert_eq!(color["transfer"], 16);
    assert_eq!(color["matrix"], 9);
    assert_eq!(color["full_range"], false);
    // The local regression hash is not an independent decoder result.
    println!(
        "c18-coverage-gate raw pq.ivf 10-bit 420 supported-unverified {} {actual} {}",
        sha(PQ),
        env!("SPLOT_CODEC_REVISION")
    );
    Ok(())
}

#[test]
fn c21_capabilities_preserve_native_samples_from_probe_to_raw_export() -> TestResult {
    use crate::common::{Clip, run_job, spec};
    use ChromaLayout::{Monochrome, Yuv420, Yuv422, Yuv444};
    use studio_domain::compare::RawReferenceLayout;
    use studio_domain::samples::{Operation, Samples, raw_storage};
    use studio_domain::settings::OutputKind;

    for (tag, chroma) in [
        ("mono", Monochrome),
        ("mono10", Monochrome),
        ("420", Yuv420),
        ("420p10", Yuv420),
        ("422", Yuv422),
        ("422p10", Yuv422),
        ("444", Yuv444),
        ("444p10", Yuv444),
    ] {
        let dir = tempfile::tempdir()?;
        let clip = Clip::new(33, 17, tag, 1);
        let source = dir.path().join("input.y4m");
        let stream = dir.path().join("output.ivf");
        let samples = dir.path().join("raw.yuv");
        let description = dir.path().join("layout.json");
        clip.write(&source)?;
        let facts = studio_engine::source::probe(&source, None).map_err(|e| e.to_string())?;
        let depth = u8::try_from(clip.depth())?;
        assert_eq!((facts.bit_depth, facts.chroma), (depth, chroma));
        let format = Samples::planar(facts.bit_depth, facts.chroma);
        for operation in [
            Operation::Inspect,
            Operation::Decode,
            Operation::RawExport,
            Operation::Encode {
                full_range: facts.color.full_range,
                transfer: facts.color.transfer,
            },
        ] {
            format.check(operation)?;
        }

        let mut job = spec(&source, &stream, OutputKind::Ivf);
        job.settings.values.insert(
            "rate_control".into(),
            serde_json::from_str(r#"{"mode":"constant_qp","qp":0}"#)?,
        );
        let (_, end) = run_job(job, |_, _| {});
        assert!(matches!(end, Event::Completed { .. }), "{tag}: {end:?}");
        let export = request(&stream, depth, chroma, raw(&samples, &description))?;
        done(&run(export)?, 1, 2);
        let report: serde_json::Value = serde_json::from_reader(fs::File::open(description)?)?;
        let layout: RawReferenceLayout = serde_json::from_value(report["compare_layout"].clone())?;
        assert_eq!(
            layout.sample_format,
            ExportSampleFormat {
                bit_depth: depth,
                chroma
            }
        );
        assert_eq!(
            raw_storage(depth),
            Some((layout.storage_bits, layout.endianness))
        );
        let bytes = clip.bytes();
        let original = &bytes[clip.header().len() + b"FRAME\n".len()..];
        assert_eq!(fs::read(&samples)?, original, "{tag}");
        assert_eq!(fs::read(&source)?, bytes);
    }
    Ok(())
}

#[test]
fn c21_capabilities_refuse_a_12_bit_export_before_creating_files() -> TestResult {
    let dir = tempfile::tempdir()?;
    let source = input(dir.path(), "input.ivf", IVF_10)?;
    let samples = dir.path().join("output.yuv");
    let layout = dir.path().join("layout.json");
    let export = request(&source, 12, ChromaLayout::Yuv420, raw(&samples, &layout))?;
    let mut worker = Live::spawn()?;
    worker.send(
        REQUEST,
        Command::ExportPrepare {
            export: Box::new(export),
        },
    )?;
    // Even a temporary output would send a creation event before the refusal.
    let first = worker.next()?;
    assert_eq!(first.request_id, REQUEST);
    let Event::ExportFinished { outcome } = first.body else {
        return Err(format!("Unexpected export event: {:?}", first.body).into());
    };
    refused(&outcome, FailureCode::InvalidSettings);
    close(worker)?;
    assert_eq!(leftovers(dir.path(), &[&source]), [] as [PathBuf; 0]);
    assert_eq!(fs::read(source)?, IVF_10);
    Ok(())
}
