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
    calculate(&Curve::fit(a)?, &Curve::fit(b)?)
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
