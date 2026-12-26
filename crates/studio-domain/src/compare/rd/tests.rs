// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! c13-rd-analytic. See `docs/BD_RATE.md` for the independent integrals.

use super::*;
use crate::analysis::SourceDigest;
use crate::compare::metrics::{
    Coverage, METRICS_SCHEMA, MetricEnd, MetricRange, MetricRequest, PairRun, PictureFormat,
    SampleError, StructuralMetric,
};
use crate::compare::{
    AlignmentBasis, COMPARE_SCHEMA, DescribeInput, EncodeProvenance, EvidenceIdentity,
    InputIdentity,
};
use crate::job::{ChromaLayout, PublishedFile, Rational, SourceFingerprint, WirePath};
use crate::layers::LayerDecodeSelection;
use crate::options::OPTIONS_SCHEMA_VERSION;
use crate::preview::{GrainPolicy, SourceRef};
use crate::protocol::OptionsIdentity;
use crate::settings::{Crf, EncoderSettings, OutputKind, SpeedPreset};

type Samples = [(f64, f64); POINTS];

const BASE: Samples = [(30., 100.), (32., 200.), (34., 400.), (36., 800.)];

fn compare_samples(a: Samples, b: Samples) -> Result<(Interval, f64), Refusal> {
    let (interval, _, percent) = calculate(&Curve::fit(a)?, &Curve::fit(b)?)?;
    Ok((interval, percent))
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() <= 1e-10, "{actual} vs {expected}");
}

#[test]
fn identical_and_scaled_rates_keep_the_direction() -> Result<(), Refusal> {
    for factor in [0.125, 0.5, 0.8, 1.0, 1.25, 2.0, 8.0] {
        let mut test = BASE.map(|(x, y)| (x, y * factor));
        test.reverse();
        let (interval, percent) = compare_samples(BASE, test)?;
        assert_eq!(
            interval,
            Interval {
                low: 30.,
                high: 36.
            }
        );
        close(percent, 100.0 * (factor - 1.0));
        close(compare_samples(test, BASE)?.1, 100.0 * (1.0 / factor - 1.0));
    }
    Ok(())
}

#[test]
fn crossing_curves_and_clipped_cubics_match_exact_integrals() -> Result<(), Refusal> {
    let a = [(30., 128.), (32., 256.), (34., 512.), (36., 1024.)];
    let b = [(30., 64.), (32., 256.), (34., 512.), (36., 2048.)];
    close(compare_samples(a, b)?.1, 0.);
    let a = [(30., 128.), (31., 256.), (34., 1024.), (36., 16384.)];
    let b = [(31., 128.), (33., 1024.), (34., 2048.), (37., 8192.)];
    let (interval, percent) = compare_samples(a, b)?;
    assert_eq!(
        interval,
        Interval {
            low: 31.,
            high: 36.
        }
    );
    close(percent, 14.158_331_061_648_756);
    // The anchor's last one-sided derivative needs clipping to zero.
    let a = [(30., 128.), (31., 256.), (33., 8192.), (38., 16384.)];
    let b = [(31., 64.), (33., 128.), (36., 1024.), (37., 32768.)];
    let (interval, percent) = compare_samples(a, b)?;
    assert_eq!(
        interval,
        Interval {
            low: 31.,
            high: 37.
        }
    );
    close(percent, -95.086_631_543_912_72);
    Ok(())
}

#[test]
fn touching_or_small_ranges_do_not_give_a_percentage() -> Result<(), Refusal> {
    let shift = |offset| BASE.map(|(db, rate)| (db + offset, rate));
    for offset in [-10., -6., 6., 10.] {
        assert_eq!(
            compare_samples(BASE, shift(offset)),
            Err(Refusal::NoOverlap)
        );
    }
    assert_eq!(
        compare_samples(BASE, shift(3.01)),
        Err(Refusal::NarrowOverlap)
    );
    let (span, _) = compare_samples(BASE, shift(3.))?;
    assert_eq!(
        span,
        Interval {
            low: 33.,
            high: 36.
        }
    );
    Ok(())
}

#[test]
fn invalid_coordinates_are_never_removed_or_repaired() {
    for (sample, reason) in [
        ((30., 200.), Refusal::Duplicate),
        ((32., 100.), Refusal::Duplicate),
        ((32., 50.), Refusal::Nonmonotone),
        ((f64::INFINITY, 200.), Refusal::Quality),
        ((f64::NAN, 200.), Refusal::Quality),
        ((-1., 200.), Refusal::Quality),
        ((32., -1.), Refusal::Rate),
        ((32., 0.), Refusal::Rate),
        ((32., f64::NAN), Refusal::Rate),
        ((32., f64::INFINITY), Refusal::Rate),
    ] {
        let mut test = BASE;
        test[1] = sample;
        assert_eq!(compare_samples(BASE, test), Err(reason));
    }
}

#[derive(Clone)]
struct Trial {
    encode: EncodeProvenance,
    request: MetricRequest,
    error: SampleError,
}

impl Trial {
    fn new(index: u8, unit: u64, depth: u8) -> Result<Self, crate::settings::SettingsError> {
        let bytes = unit << index;
        let fingerprint = |len| SourceFingerprint {
            len,
            modified: Some((1000, 0)),
        };
        let source = SourceRef {
            path: WirePath::Utf8("input.y4m".into()),
            fingerprint: fingerprint(50000),
            video_stream: 0,
        };
        let file = PublishedFile {
            fingerprint: fingerprint(bytes),
            file_id: None,
            digest: SourceDigest {
                bytes,
                sha256: format!("{bytes:064x}"),
            },
        };
        let encode = EncodeProvenance {
            source: source.clone(),
            codec: Some(OptionsIdentity {
                schema: OPTIONS_SCHEMA_VERSION,
                codec_revision: "c".repeat(40),
            }),
            requested: EncoderSettings {
                output: OutputKind::Ivf,
                preset: SpeedPreset::new(10)?,
                crf: Crf::new(40 - index * 5)?,
            }
            .into(),
            effective: vec![],
            frames: 4,
            bytes,
            file: Some(file.clone()),
        };
        let request = MetricRequest {
            schema: METRICS_SCHEMA,
            identity: EvidenceIdentity {
                schema: COMPARE_SCHEMA,
                codec_revision: "a".repeat(40),
                a: InputIdentity {
                    fingerprint: source.fingerprint,
                    digest: Some(SourceDigest {
                        sha256: "b".repeat(64),
                        bytes: 50000,
                    }),
                    input: DescribeInput::Source { source },
                },
                b: InputIdentity {
                    fingerprint: file.fingerprint,
                    digest: Some(file.digest),
                    input: DescribeInput::Stream {
                        path: WirePath::Utf8(format!("output-{bytes}.ivf")),
                        selection: LayerDecodeSelection::Default,
                    },
                },
                grain: GrainPolicy::Apply,
                basis: AlignmentBasis::Provenance,
            },
            format: PictureFormat {
                width: 64,
                height: 64,
                bit_depth: depth,
                chroma: ChromaLayout::Yuv420,
            },
            structural: None,
            vmaf: None,
            native_domains: None,
            range: MetricRange::All,
            runs: vec![PairRun {
                a: 0,
                b: 0,
                count: 4,
            }],
            coverage: Coverage {
                pairs: 4,
                rows: 4,
                only_a: 0,
                only_b: 0,
                outside: 0,
            },
        };
        let samples = 4 * 64 * 64 * 3 / 2;
        let error = SampleError {
            samples,
            sse: samples * (64 >> index),
        };
        Ok(Self {
            encode,
            request,
            error,
        })
    }

    fn point(&self) -> Point<'_> {
        Point {
            encode: &self.encode,
            frame_rate: Some(Rational {
                num: 30_000,
                den: 1001,
            }),
            request: &self.request,
            measured: 4,
            end: &MetricEnd::Complete,
            error: self.error,
        }
    }
}

fn trials(unit: u64, depth: u8) -> Result<[Trial; POINTS], crate::settings::SettingsError> {
    Ok([
        Trial::new(0, unit, depth)?,
        Trial::new(1, unit, depth)?,
        Trial::new(2, unit, depth)?,
        Trial::new(3, unit, depth)?,
    ])
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn the_result_keeps_its_inputs_method_and_exact_overlap() -> TestResult {
    for depth in [8, 10] {
        let a = trials(100, depth)?;
        let b = trials(80, depth)?;
        let anchor = a.each_ref().map(Trial::point);
        let mut test = b.each_ref().map(Trial::point);
        test.swap(0, 3);
        let result = compare(&anchor, &test)?;
        close(anchor[0].bits_per_second()?, 6_000_000.0 / 1001.0);
        assert_eq!(result.anchor, anchor);
        assert_eq!(result.test, test);
        assert_eq!(result.method, METHOD);
        close(result.percent, -20.);
        close(result.interval.low, anchor[0].quality()?);
        close(result.interval.high, anchor[3].quality()?);
        assert_eq!(compare(&result.anchor, &result.test)?, result);
        assert_eq!(compare(&anchor, &test[..3]), Err(Refusal::Count));
        let stopped = Point {
            end: &MetricEnd::Cancelled,
            ..test[0]
        };
        assert_eq!(stopped.quality(), Err(Refusal::Coverage));
        test[0].frame_rate = None;
        assert_eq!(compare(&anchor, &test), Err(Refusal::Timing));
        test[0].frame_rate = Some(Rational { num: 25, den: 1 });
        assert_eq!(compare(&anchor, &test), Err(Refusal::Duration));
        test[0].frame_rate = Some(Rational {
            num: 60_000,
            den: 2002,
        });
        close(compare(&anchor, &test)?.percent, -20.0);
    }
    Ok(())
}

/// A trial with two embedded layers is measured at its highest layer.
#[test]
fn trials_with_embedded_layers_give_a_percentage() -> TestResult {
    let anchor = trials(100, 8)?;
    let mut layered = trials(80, 8)?;
    for trial in &mut layered {
        trial
            .encode
            .effective
            .push(crate::options::EffectiveOption {
                key: "embedded_layers".into(),
                requested: None,
                value: crate::options::OptionValue::Integer(2),
                screen: None,
                origin: crate::options::OptionValue::Choice("explicit".into()),
                screen_origin: None,
            });
    }
    let anchor = anchor.each_ref().map(Trial::point);
    assert_eq!(
        compare(&anchor, &layered.each_ref().map(Trial::point)),
        Err(Refusal::Output),
        "a measurement of all layers is not the output of the job"
    );
    for trial in &mut layered {
        let DescribeInput::Stream { selection, .. } = &mut trial.request.identity.b.input else {
            return Err("not a stream".into());
        };
        *selection = trial.encode.selection();
    }
    close(
        compare(&anchor, &layered.each_ref().map(Trial::point))?.percent,
        -20.0,
    );
    Ok(())
}

#[test]
fn incompatible_trials_do_not_produce_a_percentage() -> TestResult {
    let a = trials(100, 8)?;
    let anchor = a.each_ref().map(Trial::point);
    let refuse = |edit: fn(&mut Trial), reason| {
        let mut other = a.clone();
        edit(&mut other[2]);
        assert_eq!(
            compare(&anchor, &other.each_ref().map(Trial::point)),
            Err(reason)
        );
    };
    refuse(|t| t.request.identity.a.digest = None, Refusal::Source);
    refuse(
        |t| {
            t.request.identity.a.digest = Some(SourceDigest {
                sha256: "e".repeat(64),
                bytes: 50000,
            });
        },
        Refusal::Source,
    );
    refuse(|t| t.request.identity.b.digest = None, Refusal::Output);
    refuse(|t| t.encode.file = None, Refusal::Output);
    refuse(|t| t.encode.bytes += 1, Refusal::Output);
    refuse(|t| t.encode.frames -= 1, Refusal::Coverage);
    refuse(|t| t.request.runs[0].a = 1, Refusal::Coverage);
    refuse(|t| t.request.coverage.outside = 1, Refusal::Coverage);
    refuse(
        |t| t.request.identity.grain = GrainPolicy::Skip,
        Refusal::Metric,
    );
    refuse(
        |t| t.request.identity.codec_revision = "d".repeat(40),
        Refusal::Metric,
    );
    refuse(
        |t| t.request.structural = Some(StructuralMetric::SsimWang2004Gaussian11V1),
        Refusal::Metric,
    );
    for model in crate::compare::metrics::VmafModel::ALL {
        let mut other = a.clone();
        other[0].request.vmaf = Some(crate::compare::metrics::VmafRequest::new(model));
        assert_eq!(
            compare(&anchor, &other.each_ref().map(Trial::point)),
            Err(Refusal::Metric)
        );
    }
    refuse(|t| t.error.samples -= 1, Refusal::Metric);
    refuse(|t| t.error.sse = 0, Refusal::Quality);
    refuse(|t| t.encode.codec = None, Refusal::Configuration);
    refuse(
        |t| {
            t.encode
                .requested
                .values
                .insert("rate_control".into(), crate::options::OptionValue::None);
        },
        Refusal::Configuration,
    );
    refuse(
        |t| t.encode.requested.base.output = OutputKind::Av2AnnexB,
        Refusal::Format,
    );
    let mut other = a.clone();
    other[2].encode.requested.base.preset = SpeedPreset::new(9)?;
    assert_eq!(
        compare(&anchor, &other.each_ref().map(Trial::point)),
        Err(Refusal::Configuration)
    );
    other[2].encode.requested.base.preset = SpeedPreset::new(10)?;
    other[2].encode.requested.base.crf = other[1].encode.requested.base.crf;
    assert_eq!(
        compare(&anchor, &other.each_ref().map(Trial::point)),
        Err(Refusal::Duplicate)
    );
    let ten = trials(80, 10)?;
    assert_eq!(
        compare(&anchor, &ten.each_ref().map(Trial::point)),
        Err(Refusal::Metric)
    );
    Ok(())
}

// c13-rd-report. All digests in this vector are synthetic.
fn report_pair(
    source: impl std::fmt::Display,
    unit: u64,
    scale: u128,
) -> Result<report::Pair, Box<dyn std::error::Error>> {
    let source = source.to_string();
    let series = |mut points: [Trial; POINTS],
                  factor,
                  preset|
     -> Result<report::Series, Box<dyn std::error::Error>> {
        for t in &mut points {
            t.request
                .identity
                .a
                .digest
                .as_mut()
                .ok_or("no digest")?
                .sha256 = source.repeat(64 / source.len());
            t.encode.requested.base.preset = SpeedPreset::new(preset)?;
            t.error.sse *= factor;
        }
        let first = points[0].point();
        Ok(report::Series {
            track: 0,
            frame_rate: first.frame_rate,
            format: first.request.format,
            encoder: first.encode.codec.clone().ok_or("no codec")?,
            structural: None,
            vmaf: None,
            trials: points
                .iter()
                .map(|t| report::Trial::measured(t.point(), false))
                .collect::<Result<_, _>>()?,
        })
    };
    Ok(report::Pair::new(
        series(trials(100, 8)?, 1_u128, 10)?,
        series(trials(unit, 8)?, scale, 9)?,
        false,
    )?)
}

fn task(result: report::Report) -> crate::task::TaskReport<report::Report> {
    crate::task::TaskReport {
        schema: crate::task::TASK_REPORT_SCHEMA,
        command: report::COMMAND.into(),
        engine_version: "0.2.0".into(),
        studio_build_commit: None,
        codec_revision: "a".repeat(40),
        status: result.status(),
        publication_failure: None,
        result,
    }
}

#[test]
fn report_retains_the_analytic_sources_and_the_exclusion() -> TestResult {
    use report::Report;
    let pairs = vec![
        report_pair('a', 100, 1)?,
        report_pair('b', 80, 1)?,
        report_pair('c', 80, 16)?,
    ];
    close(pairs[0].score()?.percent, 0.);
    close(pairs[1].score()?.percent, -20.);
    assert_eq!(pairs[2].score(), Err(Refusal::NoOverlap));
    let file = task(Report::new(pairs)?);
    assert_eq!(file.status, crate::task::TaskStatus::Partial);
    let bytes = serde_json::to_vec(&file)?;
    let checked = Report::read(&bytes)?;
    assert_eq!(checked, file);
    let value = serde_json::to_value(&checked)?;
    let group = &value["result"]["groups"][0];
    assert_eq!(group["sources"], serde_json::json!([1, 2]));
    close(
        group["percent"].as_f64().ok_or("no corpus result")?,
        -10.557_280_900_008_41,
    );
    for field in ["sources", "percent"] {
        let mut bad = value.clone();
        bad["result"]["groups"][0][field] = if field == "sources" {
            serde_json::json!([1, 3])
        } else {
            serde_json::json!(-10.0)
        };
        assert!(Report::read(&serde_json::to_vec(&bad)?).is_err());
    }
    assert_eq!(serde_json::to_vec(&checked)?, bytes);
    assert!(!std::str::from_utf8(&bytes)?.contains("input.y4m"));
    let csv = String::from_utf8(checked.result.csv()?)?;
    assert_eq!(csv.lines().count(), 25);
    for (i, row) in csv.lines().skip(1).enumerate() {
        let percent = row.split(',').nth(9).ok_or("no score column")?;
        match i / 8 {
            0 => close(percent.parse()?, 0.),
            1 => close(percent.parse()?, -20.),
            _ => {
                assert_eq!(percent, "");
                assert!(row.contains(&Refusal::NoOverlap.to_string()));
            }
        }
    }
    assert!(checked.result.summary().contains("2 of 3"));
    assert_eq!(checked.result.details().count(), 24);
    Ok(())
}

#[test]
fn a_corpus_has_no_fixed_number_of_sources() -> TestResult {
    use report::Report;
    let pairs = (0..100_u8)
        .map(|source| report_pair(format_args!("{source:02x}"), 80, 1))
        .collect::<Result<_, _>>()?;
    let file = task(Report::new(pairs)?);
    let checked = Report::read(&serde_json::to_vec(&file)?)?;
    let value = serde_json::to_value(&checked.result)?;
    let group = &value["groups"][0];
    assert_eq!(group["sources"].as_array().map(Vec::len), Some(100));
    close(group["percent"].as_f64().ok_or("no corpus result")?, -20.);
    assert_eq!(checked.result.csv()?.split(|b| *b == b'\n').count(), 802);
    assert_eq!(Report::new(Vec::new()), Err(report::Error::Limit));
    Ok(())
}

#[test]
fn reject_unsupported_methods_and_inconsistent_points_intervals_or_scores() -> TestResult {
    use report::Report;
    use serde_json::json;
    let file = task(Report::new(vec![report_pair('a', 80, 1)?])?);
    let original = serde_json::to_value(&file)?;
    let point = "/result/pairs/0/test/trials/0";
    for (path, value) in [
        ("/schema", json!(2)),
        ("/status", json!("partial")),
        ("/result/schema", json!(2)),
        ("/result/method", json!("other")),
        ("/result/pairs/0/result/Ok/low_db", json!(1)),
        ("/result/pairs/0/result/Ok/percent", json!(1)),
        ("/result/pairs/0/source_changed", json!(true)),
        (&format!("{point}/bits_per_second"), json!(1)),
        (&format!("{point}/psnr_db"), json!(null)),
        (&format!("{point}/input/measured/sse"), json!("0")),
        (
            &format!("{point}/input/measured/request/identity/a/digest/sha256"),
            json!("c".repeat(64)),
        ),
    ] {
        let mut bad = original.clone();
        *bad.pointer_mut(path)
            .ok_or_else(|| format!("missing {path}"))? = value;
        assert!(Report::read(&serde_json::to_vec(&bad)?).is_err(), "{path}");
    }
    for invalid in ["NaN", "1e9999", "-Infinity"] {
        let mut bad = original.clone();
        *bad.pointer_mut(&format!("{point}/psnr_db"))
            .ok_or("missing PSNR")? = json!("invalid");
        let bad = bad.to_string().replace("\"invalid\"", invalid);
        assert!(Report::read(bad.as_bytes()).is_err());
    }
    Ok(())
}

#[test]
fn keep_checked_evidence_and_validate_delivery_separately() -> TestResult {
    use crate::task::{PublicationFailure, TaskStatus};
    use report::Report;
    let mut file = task(Report::new(vec![report_pair('a', 80, 1)?])?);
    file.status = TaskStatus::Cancelled;
    assert_eq!(Report::read(&serde_json::to_vec(&file)?)?, file);
    file.status = TaskStatus::InfrastructureFailure;
    assert!(Report::read(&serde_json::to_vec(&file)?).is_err());
    file.publication_failure = Some(PublicationFailure::DirectorySyncFailed);
    assert_eq!(Report::read(&serde_json::to_vec(&file)?)?, file);
    file.status = TaskStatus::Complete;
    assert!(Report::read(&serde_json::to_vec(&file)?).is_err());
    Ok(())
}

#[test]
fn separate_directions_and_reject_duplicate_sources_within_a_group() -> TestResult {
    use report::{Pair, Report};
    let pair = report_pair('a', 80, 1)?;
    assert_eq!(
        Report::new(vec![pair.clone(), pair.clone()]),
        Err(report::Error::RepeatedSource)
    );
    let value = serde_json::to_value(report_pair('b', 80, 1)?)?;
    let reversed = Pair::new(
        serde_json::from_value(value["test"].clone())?,
        serde_json::from_value(value["anchor"].clone())?,
        false,
    )?;
    close(reversed.score()?.percent, 25.);
    let file = task(Report::new(vec![pair, reversed])?);
    let groups = serde_json::to_value(&file.result)?;
    assert_eq!(
        groups["groups"],
        serde_json::json!([
            {"sources":[1],"percent":null}, {"sources":[2],"percent":null}
        ])
    );
    assert_eq!(Report::read(&serde_json::to_vec(&file)?)?, file);
    Ok(())
}
