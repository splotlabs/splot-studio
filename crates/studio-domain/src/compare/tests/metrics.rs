// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;
use crate::analysis::AnalysisFailure;
use crate::compare::metrics::{
    Coverage, MAX_METRIC_PAIRS, MAX_METRIC_ROWS_PER_MESSAGE, METRICS_SCHEMA, MetricEnd,
    MetricRange, MetricRefusal, MetricRequest, MetricRow, PairRun, PictureFormat, Psnr,
    SampleError, Scope, Scores, StructuralMetric, StructuralScore, StructuralScoreError,
    StructuralScores, plane_names, policy, scope,
};
use crate::protocol::tests::read_command;
use crate::protocol::{Command, Envelope, Event, MAX_MESSAGE_BYTES, ProtocolError, write_command};

fn near(value: Psnr, expected: f64) -> bool {
    value
        .decibels()
        .is_some_and(|value| (value - expected).abs() < 1e-9)
}

fn format(bit_depth: u8, chroma: ChromaLayout) -> PictureFormat {
    PictureFormat {
        width: 2,
        height: 2,
        bit_depth,
        chroma,
    }
}

/// A session of two streams with these output counts and an index offset.
fn offset_session(a: u64, b: u64, offset: i64) -> ComparisonSession {
    let mut setup = ComparisonSetup::new(
        Reference::Stream(stream("a.ivf", None)),
        stream("b.ivf", None),
    );
    setup.basis = AlignmentBasis::AssumedOffset { offset };
    resolved(
        setup,
        facts(500, a, Clock::Absent),
        facts(700, b, Clock::Absent),
    )
}

/// PSNR by hand: MSE 1 gives `20 log10(peak)`.
#[test]
fn psnr_matches_hand_computed_values_at_both_depths() {
    let error = |sse, samples| SampleError { sse, samples };
    // 8-bit: peak 255. Differences of 1 and 1 over 2 samples: MSE 1.
    assert!(near(error(2, 2).psnr(255), 48.130_803_608_679_1));
    // Differences of 1, 1 and 2 over 4 samples: SSE 6, MSE 1.5.
    assert_eq!(error(6, 4).mse(), Some(1.5));
    assert!(near(error(6, 4).psnr(255), 46.369_891_018_122_29));
    // 10-bit: peak 1023, MSE 1.
    assert!(near(error(4, 4).psnr(1023), 60.197_512_674_243_2));
    assert_eq!(format(8, ChromaLayout::Yuv420).peak(), 255);
    assert_eq!(format(10, ChromaLayout::Yuv420).peak(), 1023);

    // Identical samples: the error is zero and PSNR is infinite, not a number.
    assert_eq!(error(0, 4).mse(), Some(0.0));
    assert_eq!(error(0, 4).psnr(255), Psnr::Infinite);
    assert_eq!(Psnr::Infinite.decibels(), None);
    // No sample: no value.
    assert_eq!(error(0, 0).mse(), None);
    assert_eq!(error(0, 0).psnr(255), Psnr::Unavailable);
    // The largest error of a full measurement stays finite.
    let worst = error(u128::from(u64::MAX) << 20, 1 << 40);
    assert!(worst.psnr(1023).decibels().is_some_and(f64::is_finite));
}

#[test]
fn planes_keep_their_own_sample_counts() {
    let odd = PictureFormat {
        width: 5,
        height: 3,
        bit_depth: 8,
        chroma: ChromaLayout::Yuv420,
    };
    assert_eq!(odd.plane_sizes(), [(5, 3), (3, 2), (3, 2)]);
    assert_eq!(odd.plane_samples(), [15, 6, 6]);
    let layout = |chroma| PictureFormat { chroma, ..odd }.plane_samples();
    assert_eq!(layout(ChromaLayout::Yuv422), [15, 9, 9]);
    assert_eq!(layout(ChromaLayout::Yuv444), [15, 15, 15]);
    assert_eq!(layout(ChromaLayout::Monochrome), [15, 0, 0]);
    assert_eq!(plane_names(&odd), ["y", "u", "v", "all"]);
    let mono = PictureFormat {
        chroma: ChromaLayout::Monochrome,
        ..odd
    };
    assert_eq!(plane_names(&mono), ["y", "all"]);

    // One row of a 2 x 2 4:2:0 picture: 4 luma samples and 1 sample of each chroma plane.
    let small = format(8, ChromaLayout::Yuv420);
    let row = MetricRow {
        a: 0,
        b: 0,
        sse: [4, 9, 0],
        structural: None,
        vmaf: None,
    };
    let scores = Scores::of(&[row], &small);
    assert_eq!(scores.planes[0].mse(), Some(1.0));
    assert_eq!(scores.planes[1].mse(), Some(9.0));
    assert_eq!(scores.planes[2].psnr(255), Psnr::Infinite);
    // All planes: SSE 13 over 6 samples. Each sample has the same weight.
    assert_eq!(
        scores.all,
        SampleError {
            sse: 13,
            samples: 6
        }
    );
    // Monochrome has no chroma samples, so a chroma value cannot enter a sum.
    let mono = Scores::of(&[row], &format(8, ChromaLayout::Monochrome));
    assert_eq!(mono.all, SampleError { sse: 4, samples: 4 });
    assert_eq!(mono.planes[1].psnr(255), Psnr::Unavailable);
}

/// The aggregate comes from the summed error. It is not the mean of the
/// PSNR values of the pictures.
#[test]
fn the_aggregate_sums_the_error_before_the_conversion() {
    let mono = format(8, ChromaLayout::Monochrome);
    let row = |sse| MetricRow {
        a: 0,
        b: 0,
        sse: [sse, 0, 0],
        structural: None,
        vmaf: None,
    };
    let rows = [row(1), row(100)];
    let scores = Scores::of(&rows, &mono);
    assert_eq!(scores.pairs, 2);
    assert_eq!(
        scores.all,
        SampleError {
            sse: 101,
            samples: 8
        }
    );
    assert!(near(scores.all.psnr(255), 37.118_489_740_772_11));
    let mean = rows
        .iter()
        .filter_map(|row| Scores::of(&[*row], &mono).all.psnr(255).decibels())
        .sum::<f64>()
        / 2.0;
    assert!((mean - 44.151_403_521_958_73).abs() < 1e-9, "{mean}");

    // An identical picture adds samples and no error. The aggregate stays finite.
    let with_identity = Scores::of(&[row(1), row(0)], &mono);
    assert_eq!(with_identity.all.mse(), Some(0.125));
    // Sums of the largest rows do not overflow.
    let worst = vec![row(u64::MAX); 4];
    assert_eq!(Scores::of(&worst, &mono).all.sse, u128::from(u64::MAX) * 4);
    assert_eq!(Scores::of(&[], &mono).all.psnr(255), Psnr::Unavailable);
}

#[test]
fn a_request_covers_the_matched_pairs_of_its_range() {
    // B starts 3 outputs before A: B 0..3 alone, 5 pairs, A 5..10 alone.
    let session = offset_session(10, 8, 3);
    let all = MetricRequest::of(&session, MetricRange::All).unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(all.schema, METRICS_SCHEMA);
    assert_eq!(Some(&all.identity), session.identity().as_ref());
    assert_eq!(all.format, PictureFormat::of(&domain()));
    assert_eq!(
        all.runs,
        [PairRun {
            a: 0,
            b: 3,
            count: 5
        }]
    );
    assert_eq!(
        all.coverage,
        Coverage {
            rows: 13,
            pairs: 5,
            only_a: 5,
            only_b: 3,
            outside: 0
        }
    );
    assert_eq!(all.pairs().last(), Some((4, 7)));
    assert_eq!(all.pairs_from(3).collect::<Vec<_>>(), [(3, 6), (4, 7)]);
    assert_eq!(all.pairs_from(5).next(), None);
    assert_eq!(all.validate(), Ok(()));
    // The outputs without a match keep the result from being a score of the streams.
    assert_eq!(
        scope(&all, 5, Some(&MetricEnd::Complete)),
        Scope::MatchedPairs
    );

    // Rows 2 to 4: the last output of B alone, then the first two pairs.
    let part = MetricRequest::of(&session, MetricRange::Rows { first: 2, last: 4 })
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        part.runs,
        [PairRun {
            a: 0,
            b: 3,
            count: 2
        }]
    );
    assert_eq!(
        part.coverage,
        Coverage {
            rows: 3,
            pairs: 2,
            only_a: 0,
            only_b: 1,
            outside: 10
        }
    );
    // A range inside the pairs starts at its own offset.
    let inner = MetricRequest::of(
        &session,
        MetricRange::Rows {
            first: 6,
            last: 100,
        },
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        inner.runs,
        [PairRun {
            a: 3,
            b: 6,
            count: 2
        }]
    );
    assert_eq!((inner.coverage.rows, inner.coverage.outside), (7, 6));

    // Equal lengths with no offset are the whole of both streams.
    let whole = MetricRequest::of(&offset_session(4, 4, 0), MetricRange::All)
        .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        scope(&whole, 4, Some(&MetricEnd::Complete)),
        Scope::WholeStreams
    );
}

#[test]
fn a_session_without_comparable_aligned_pairs_has_no_request() {
    let refusal = |session: &ComparisonSession, range| MetricRequest::of(session, range).err();
    // An empty range and a range of unmatched outputs only.
    let session = offset_session(10, 8, 3);
    assert_eq!(
        refusal(&session, MetricRange::Rows { first: 4, last: 3 }),
        Some(MetricRefusal::InvalidRange)
    );
    assert_eq!(
        refusal(&session, MetricRange::Rows { first: 0, last: 2 }),
        Some(MetricRefusal::NoPairs)
    );
    assert_eq!(
        refusal(
            &session,
            MetricRange::Rows {
                first: 13,
                last: 20
            }
        ),
        Some(MetricRefusal::NoPairs)
    );
    // No output of one side matches an output of the other.
    assert_eq!(
        refusal(&offset_session(10, 8, 8), MetricRange::All),
        Some(MetricRefusal::NoPairs)
    );

    // Another bit depth: no conversion is applied, so nothing is measured.
    let mut deep = offset_session(4, 4, 0);
    if let Some(domain) = &mut deep.b.domain {
        domain.bit_depth = 10;
    }
    assert_eq!(
        refusal(&deep, MetricRange::All),
        Some(MetricRefusal::Incompatible)
    );
    // A depth that Studio does not measure, on both sides.
    let mut twelve = offset_session(4, 4, 0);
    for facts in [&mut twelve.a, &mut twelve.b] {
        if let Some(domain) = &mut facts.domain {
            domain.bit_depth = 12;
        }
    }
    assert_eq!(
        refusal(&twelve, MetricRange::All),
        Some(MetricRefusal::Unsupported)
    );
    // A stream whose picture size changes has no single format.
    let mut varies = offset_session(4, 4, 0);
    varies.a.domain = None;
    assert_eq!(
        refusal(&varies, MetricRange::All),
        Some(MetricRefusal::Incompatible)
    );

    // No usable alignment: the streams carry no timestamps.
    let mut unaligned = offset_session(4, 4, 0);
    unaligned.edit_setup(|setup| setup.basis = AlignmentBasis::Timestamps);
    assert_eq!(
        refusal(&unaligned, MetricRange::All),
        Some(MetricRefusal::Unaligned(AlignmentRefusal::NoTimestamps(
            Side::A
        )))
    );

    // More pairs than one measurement covers.
    let long = offset_session(MAX_METRIC_PAIRS + 1, MAX_METRIC_PAIRS + 1, 0);
    assert_eq!(
        refusal(&long, MetricRange::All),
        Some(MetricRefusal::TooManyPairs)
    );
    let fits = MetricRange::Rows {
        first: 1,
        last: MAX_METRIC_PAIRS,
    };
    assert!(MetricRequest::of(&long, fits).is_ok());
}

#[test]
fn a_result_is_bound_to_the_identity_of_its_session() {
    let session = offset_session(4, 4, 0);
    let request =
        MetricRequest::of(&session, MetricRange::All).unwrap_or_else(|e| unreachable!("{e}"));
    let valid =
        |session: &ComparisonSession| session.identity().as_ref() == Some(&request.identity);
    assert!(valid(&session));

    // Another offset, another film grain policy, another file and another codec.
    let mut offset = session.clone();
    offset.edit_setup(|setup| setup.basis = AlignmentBasis::AssumedOffset { offset: 1 });
    let mut grain = session.clone();
    grain.setup.grain = GrainPolicy::Skip;
    let mut replaced = session.clone();
    replaced.b.fingerprint.len += 1;
    let mut codec = session.clone();
    codec.codec_revision.push('0');
    for changed in [offset, grain, replaced, codec] {
        assert!(!valid(&changed), "{:?}", changed.identity());
    }
}

#[test]
fn only_a_complete_measurement_is_a_score_of_its_range() {
    let request = MetricRequest::of(&offset_session(4, 4, 0), MetricRange::All)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let failed = MetricEnd::Failed {
        code: AnalysisFailure::Io,
        message: "Cannot read the file.".into(),
    };
    assert_eq!(
        scope(&request, 4, Some(&MetricEnd::Complete)),
        Scope::WholeStreams
    );
    // Still running, stopped, failed, or with fewer rows than pairs.
    assert_eq!(scope(&request, 4, None), Scope::Partial);
    assert_eq!(
        scope(&request, 2, Some(&MetricEnd::Cancelled)),
        Scope::Partial
    );
    assert_eq!(
        scope(&request, 4, Some(&MetricEnd::Cancelled)),
        Scope::Partial
    );
    assert_eq!(scope(&request, 3, Some(&failed)), Scope::Partial);
    assert_eq!(
        scope(&request, 3, Some(&MetricEnd::Complete)),
        Scope::Partial
    );
    // A range is never the whole of the streams.
    let part = MetricRequest::of(
        &offset_session(4, 4, 0),
        MetricRange::Rows { first: 0, last: 2 },
    )
    .unwrap_or_else(|e| unreachable!("{e}"));
    assert_eq!(
        scope(&part, 3, Some(&MetricEnd::Complete)),
        Scope::MatchedPairs
    );
}

#[test]
fn a_request_from_another_process_is_checked() {
    let request = MetricRequest::of(&offset_session(10, 8, 3), MetricRange::All)
        .unwrap_or_else(|e| unreachable!("{e}"));
    let broken = |change: &dyn Fn(&mut MetricRequest)| {
        let mut request = request.clone();
        change(&mut request);
        request.validate().is_err()
    };
    assert!(broken(&|r| r.schema += 1));
    assert!(broken(&|r| r.identity.schema += 1));
    assert!(broken(&|r| r.format.bit_depth = 12));
    assert!(broken(&|r| r.format.width = 0));
    assert!(broken(&|r| r.format.height = 65_537));
    assert!(broken(&|r| r.runs.clear()));
    assert!(broken(&|r| r.runs[0].count = 0));
    assert!(broken(&|r| r.runs[0].a = u64::MAX));
    assert!(broken(&|r| r.coverage.pairs += 1));
    // Runs that go back or overlap.
    assert!(broken(&|r| {
        r.runs[0].count = 2;
        r.runs.push(PairRun {
            a: 1,
            b: 9,
            count: 3,
        });
    }));
    assert!(broken(&|r| {
        r.runs[0].count = MAX_METRIC_PAIRS + 1;
        r.coverage.pairs = MAX_METRIC_PAIRS + 1;
    }));
    // Side B is always a stream.
    assert!(broken(&|r| {
        r.identity.b.input = DescribeInput::Source { source: source() };
    }));
    // An external reference always has its digest.
    let reference = DescribeInput::Reference {
        reference: ExternalReference {
            path: WirePath::Utf8("/media/reference.y4m".into()),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        },
    };
    let mut with_reference = request.clone();
    with_reference.identity.a.input = reference;
    assert!(with_reference.validate().is_ok());
    with_reference.identity.a.digest = None;
    assert!(with_reference.validate().is_err());
}

/// The largest page of rows and the largest request fit one protocol message.
#[test]
fn rows_and_requests_fit_one_message() -> Result<(), Box<dyn std::error::Error>> {
    let rows = vec![
        MetricRow {
            a: u64::MAX,
            b: u64::MAX,
            sse: [u64::MAX; 3],
            structural: None,
            vmaf: None,
        };
        MAX_METRIC_ROWS_PER_MESSAGE
    ];
    let page = Envelope::new(
        u64::MAX,
        Event::CompareMetricRows {
            first: u64::MAX,
            rows,
        },
    );
    assert!(serde_json::to_vec(&page)?.len() < MAX_MESSAGE_BYTES as usize);

    let metric = StructuralMetric::SsimWang2004Gaussian11V1;
    let structural = MetricRequest::of_with_structural(
        &offset_session(10, 8, 3),
        MetricRange::All,
        Some(metric),
    )?;
    let long_score = StructuralScore::try_from(-f64::MIN_POSITIVE)?;
    let page = Envelope::new(
        u64::MAX,
        Event::CompareMetricRows {
            first: u64::MAX,
            rows: vec![
                MetricRow {
                    a: u64::MAX,
                    b: u64::MAX,
                    sse: [u64::MAX; 3],
                    structural: Some(StructuralScores {
                        metric,
                        planes: [Some(long_score); 3],
                        all: long_score,
                    }),
                    vmaf: None,
                };
                structural.rows_per_message()
            ],
        },
    );
    assert!(serde_json::to_vec(&page)?.len() < MAX_MESSAGE_BYTES as usize);

    let request = MetricRequest::of(&offset_session(10, 8, 3), MetricRange::All)?;
    let text = serde_json::to_string(&request)?;
    assert!(!text.contains("structural") && !text.contains("native_domains"));
    assert_eq!(serde_json::from_str::<MetricRequest>(&text)?, request);
    let text = serde_json::to_string(&structural)?;
    assert_eq!(serde_json::from_str::<MetricRequest>(&text)?, structural);
    Ok(())
}

#[test]
fn a_request_with_a_run_for_each_pair_travels_whole() -> Result<(), Box<dyn std::error::Error>> {
    let mut request = MetricRequest::of(&offset_session(10, 8, 3), MetricRange::All)?;
    let pairs = 5_000;
    request.coverage.pairs = pairs;
    request.runs = (0..pairs)
        .map(|n| PairRun {
            a: 2 * n,
            b: 3 * n,
            count: 1,
        })
        .collect();
    assert_eq!(request.validate(), Ok(()));
    let measure = |request: &MetricRequest| Command::CompareMeasure {
        y4m_header_proof: None,
        request: Box::new(request.clone()),
    };
    let mut wire = Vec::new();
    write_command(&mut wire, 7, measure(&request))?;
    assert_eq!(read_command(&mut wire.as_slice())?.body, measure(&request));

    // More runs than pairs are refused before they are kept.
    request.coverage.pairs = pairs - 1;
    wire.clear();
    write_command(&mut wire, 7, measure(&request))?;
    assert!(matches!(
        read_command(&mut wire.as_slice()),
        Err(ProtocolError::InvalidBlockRecords)
    ));
    Ok(())
}

#[test]
fn structural_scores_require_the_same_policy_and_planes() -> Result<(), Box<dyn std::error::Error>>
{
    let metric = StructuralMetric::SsimWang2004Gaussian11V1;
    let session = offset_session(2, 2, 0);
    let request = MetricRequest::of_with_structural(&session, MetricRange::All, Some(metric))?;
    let row = |a, values: [f64; 3]| {
        let planes = values.map(|score| StructuralScore::try_from(score).ok());
        MetricRow {
            a,
            b: a,
            sse: [0; 3],
            structural: StructuralScores::from_planes(metric, planes, &request.format),
            vmaf: None,
        }
    };
    let rows = [row(0, [1.0, 0.0, -0.5]), row(1, [0.0, 1.0, 0.5])];
    assert!(rows.iter().all(|row| request.accepts_row(row)));
    let combined = StructuralScores::of(metric, &rows, &request.format).ok_or("scores")?;
    assert_eq!(
        combined
            .planes
            .map(|score| score.map(StructuralScore::value)),
        [Some(0.5), Some(0.5), Some(0.0)]
    );
    assert!((combined.all.value() - 5.0 / 12.0).abs() < 1e-12);
    let mut broken = rows[0];
    if let Some(scores) = &mut broken.structural {
        scores.all = StructuralScore::try_from(1.0)?;
    }
    assert!(!request.accepts_row(&broken));
    assert!(StructuralScores::of(metric, &[broken], &request.format).is_none());
    assert!(StructuralScores::of(metric, &[], &request.format).is_none());
    for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.01, 1.01] {
        assert_eq!(
            StructuralScore::try_from(invalid),
            Err(StructuralScoreError)
        );
    }
    assert!(serde_json::from_str::<StructuralScore>("1.01").is_err());
    assert!(serde_json::from_str::<StructuralMetric>("\"ssim_wang2004_gaussian11_v2\"").is_err());
    let mut wrong_schema = request.clone();
    wrong_schema.schema = METRICS_SCHEMA;
    assert!(wrong_schema.validate().is_err());
    Ok(())
}

#[test]
fn the_policy_states_the_peak_and_the_aggregation() {
    let policy = policy(&format(10, ChromaLayout::Yuv420));
    assert_eq!(policy.peak, 1023);
    assert!(
        policy
            .aggregation
            .contains("not a mean of per-picture PSNR")
    );
    assert!(policy.area.contains("No crop"));
}
