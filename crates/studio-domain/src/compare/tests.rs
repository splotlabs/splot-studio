// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use std::collections::BTreeMap;

mod metrics;

use super::*;
use crate::job::Rational;
use crate::options::OptionValue;
use crate::settings::{Crf, EncoderSettings, OutputKind, SpeedPreset};

fn fingerprint(len: u64) -> SourceFingerprint {
    SourceFingerprint {
        len,
        modified: Some((1_800_000_000, 0)),
    }
}

fn settings() -> EncoderSettings {
    EncoderSettings {
        output: OutputKind::Ivf,
        preset: SpeedPreset::new(6).unwrap_or_else(|_| unreachable!()),
        crf: Crf::new(20).unwrap_or_else(|_| unreachable!()),
    }
}

fn source() -> SourceRef {
    SourceRef {
        path: WirePath::Utf8("/media/clip.y4m".into()),
        fingerprint: fingerprint(9_000),
        video_stream: 0,
    }
}

fn encode(frames: u64, bytes: u64) -> EncodeProvenance {
    EncodeProvenance {
        source: source(),
        codec: Some(OptionsIdentity {
            schema: 1,
            codec_revision: "658ace72".into(),
        }),
        requested: settings().into(),
        effective: Vec::new(),
        frames,
        bytes,
        file: None,
    }
}

fn stream(name: &str, encode: Option<EncodeProvenance>) -> StreamInput {
    StreamInput {
        path: WirePath::Utf8(format!("/media/{name}")),
        selection: LayerDecodeSelection::Default,
        encode: encode.map(Box::new),
    }
}

fn domain() -> SampleDomain {
    SampleDomain {
        width: 64,
        height: 48,
        bit_depth: 8,
        chroma: ChromaLayout::Yuv420,
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
        chroma_position: Some((0, 0)),
        film_grain: false,
    }
}

fn facts(len: u64, outputs: u64, clock: Clock) -> SideFacts {
    SideFacts {
        y4m_header_proof: None,
        file: None,
        fingerprint: fingerprint(len),
        digest: Some(SourceDigest {
            sha256: "ab".repeat(32),
            bytes: len,
        }),
        outputs: Some(outputs),
        domain: Some(domain()),
        clock,
        operating_points: Vec::new(),
    }
}

const RATE: Rational = Rational { num: 25, den: 1 };

fn clock(tick: (u32, u32), ticks: impl IntoIterator<Item = u64>) -> Clock {
    let mut builder = ClockBuilder::new(Rational {
        num: tick.0,
        den: tick.1,
    });
    for pts in ticks {
        builder.push(pts);
    }
    builder.finish()
}

fn track(outputs: u64, clock: &Clock) -> Track<'_> {
    Track { outputs, clock }
}

/// A source and the result of its encode job, with `frames` frames.
fn encode_pair(frames: u64) -> (ComparisonSetup, SideFacts, SideFacts) {
    let setup = ComparisonSetup::new(
        Reference::EncodeSource,
        stream("clip.ivf", Some(encode(frames, 700))),
    );
    let mut a = facts(9_000, frames, Clock::constant(RATE));
    a.digest = None;
    let b = facts(700, frames, clock((1, 25), 0..frames));
    (setup, a, b)
}

fn resolved(setup: ComparisonSetup, a: SideFacts, b: SideFacts) -> ComparisonSession {
    ComparisonSession::resolve(setup, "658ace72".into(), a, b)
        .unwrap_or_else(|e| unreachable!("{e}"))
}

#[test]
fn an_encode_pairs_with_the_source_its_job_recorded() {
    let (setup, a, b) = encode_pair(10);
    assert_eq!(setup.basis, AlignmentBasis::Provenance);
    // The engine is asked for the job's own source: nothing is imported again.
    assert_eq!(
        setup.describe(Side::A),
        Ok(DescribeInput::Source { source: source() })
    );
    let session = resolved(setup, a, b);
    assert_eq!(
        session.alignment().map(Mapping::segments),
        Ok([Segment::Matched {
            a: 0,
            b: 0,
            count: 10
        }]
        .as_slice())
    );
    assert_eq!(session.timestamps_agree(), Some(true));
    assert_eq!(
        session.compatibility(),
        Compatibility::Exact {
            undeclared: Vec::new()
        }
    );
}

/// The facts of an external reference must be what a complete engine read
/// gives, and only the header of a Y4M reference on side A has a proof.
#[test]
fn an_external_reference_needs_the_facts_of_a_complete_read() -> serde_json::Result<()> {
    let external = |format| {
        ComparisonSetup::new(
            Reference::External(ExternalReference {
                path: WirePath::Utf8("/media/reference".into()),
                grain: GrainPolicy::Skip,
                format,
            }),
            stream("clip.ivf", None),
        )
    };
    let y4m = external(ReferenceFormat::Y4m);
    let raw = external(ReferenceFormat::Raw(serde_json::from_str(include_str!(
        "../../../../tests/fixtures/c01-reference-layout/layout-8bit.json"
    ))?));
    let mut a = facts(9_000, 10, Clock::constant(RATE));
    a.y4m_header_proof = Some([1; 32]);
    let b = facts(700, 10, clock((1, 25), 0..10));
    let resolve = |setup: &ComparisonSetup, a: &SideFacts, b: &SideFacts| {
        ComparisonSession::resolve(setup.clone(), "r".into(), a.clone(), b.clone()).map(|_| ())
    };
    assert_eq!(resolve(&y4m, &a, &b), Ok(()));
    let unproved = SideFacts {
        y4m_header_proof: None,
        clock: Clock::Absent,
        ..a.clone()
    };
    assert_eq!(resolve(&raw, &unproved, &b), Ok(()));

    let proved_b = SideFacts {
        y4m_header_proof: Some([1; 32]),
        ..b.clone()
    };
    let (encode, source, result) = encode_pair(10);
    let proved_source = SideFacts {
        y4m_header_proof: Some([1; 32]),
        ..source
    };
    let streams = ComparisonSetup::new(
        Reference::Stream(stream("a.ivf", None)),
        stream("b.ivf", None),
    );
    let proved_stream = SideFacts {
        y4m_header_proof: Some([1; 32]),
        ..b.clone()
    };
    let changed = |change: fn(&mut SideFacts)| {
        let mut changed = a.clone();
        change(&mut changed);
        changed
    };
    for (setup, a, b) in [
        (&y4m, &a, &proved_b),
        (&raw, &a, &b),
        (&encode, &proved_source, &result),
        (&streams, &proved_stream, &b),
        (&y4m, &changed(|a| a.digest = None), &b),
        (
            &y4m,
            &changed(|a| {
                if let Some(digest) = &mut a.digest {
                    digest.bytes -= 1;
                }
            }),
            &b,
        ),
        (&y4m, &changed(|a| a.outputs = Some(0)), &b),
        (&y4m, &changed(|a| a.outputs = None), &b),
        (&y4m, &changed(|a| a.domain = None), &b),
        (
            &y4m,
            &changed(|a| a.operating_points = vec![LayerDecodeSelection::Default]),
            &b,
        ),
        (&y4m, &changed(|a| a.clock = clock((1, 25), [0, 1, 3])), &b),
        (
            &y4m,
            &changed(|a| {
                a.clock = Clock::Unusable {
                    fault: ClockFault::Repeated,
                };
            }),
            &b,
        ),
    ] {
        assert_eq!(
            resolve(setup, a, b),
            Err(PairingRefusal::UnverifiedReference),
            "{a:?} {b:?}"
        );
    }
    Ok(())
}

#[test]
fn a_replaced_source_or_result_is_refused() {
    let (setup, mut a, b) = encode_pair(10);
    a.fingerprint.modified = Some((1_800_000_001, 0));
    assert_eq!(
        ComparisonSession::resolve(setup.clone(), "r".into(), a, b.clone()),
        Err(PairingRefusal::SourceChanged)
    );

    // A source that counts another number of frames is not what the job read.
    let (_, mut longer, _) = encode_pair(10);
    longer.outputs = Some(11);
    assert_eq!(
        ComparisonSession::resolve(setup.clone(), "r".into(), longer, b.clone()),
        Err(PairingRefusal::SourceChanged)
    );
    let (_, mut uncounted, _) = encode_pair(10);
    uncounted.outputs = None;
    let session = ComparisonSession::resolve(setup.clone(), "r".into(), uncounted, b.clone());
    assert_eq!(session.map(|s| s.outputs(Side::A)), Ok(10));

    let (_, a, _) = encode_pair(10);
    for changed in [
        facts(701, 10, Clock::Absent),
        facts(700, 9, Clock::Absent),
        SideFacts {
            outputs: None,
            ..b.clone()
        },
    ] {
        let refused = ComparisonSession::resolve(setup.clone(), "r".into(), a.clone(), changed);
        assert!(
            matches!(
                refused,
                Err(PairingRefusal::ResultChanged(Side::B) | PairingRefusal::Uncounted(Side::B))
            ),
            "{refused:?}"
        );
    }

    // A source cannot be paired with a stream that has no encode job.
    let orphan = ComparisonSetup::new(Reference::EncodeSource, stream("other.ivf", None));
    assert_eq!(orphan.describe(Side::A), Err(PairingRefusal::NoEncode));
    assert_eq!(
        ComparisonSession::resolve(orphan, "r".into(), a, b),
        Err(PairingRefusal::NoEncode)
    );
}

/// A job that recorded its file is checked by the content: another file of
/// the same size and picture count is not the file it published. A job of
/// an older engine is checked by the size only.
#[test]
fn a_recorded_result_is_its_content_not_its_size() {
    use crate::job::PublishedFile;

    let published = facts(700, 10, Clock::Absent);
    let recorded = EncodeProvenance {
        file: Some(PublishedFile {
            fingerprint: published.fingerprint,
            file_id: None,
            digest: published.digest.clone().unwrap_or_else(|| unreachable!()),
        }),
        ..encode(10, 700)
    };
    let same_size = SideFacts {
        digest: Some(SourceDigest {
            sha256: "cd".repeat(32),
            bytes: 700,
        }),
        ..published.clone()
    };
    let touched = SideFacts {
        fingerprint: SourceFingerprint {
            modified: Some((1, 0)),
            ..published.fingerprint
        },
        ..published.clone()
    };
    assert!(recorded.published(LayerDecodeSelection::Default, &published));
    assert!(
        recorded.published(LayerDecodeSelection::Default, &touched),
        "the same content"
    );
    assert!(!recorded.published(LayerDecodeSelection::Default, &same_size));
    assert!(!recorded.published(
        LayerDecodeSelection::Default,
        &SideFacts {
            digest: None,
            ..published.clone()
        }
    ));
    assert!(!recorded.published(LayerDecodeSelection::Default, &facts(700, 9, Clock::Absent)));
    // An older job cannot tell the same size apart.
    assert!(encode(10, 700).published(LayerDecodeSelection::Default, &same_size));

    let setup = ComparisonSetup::new(Reference::EncodeSource, stream("out.ivf", Some(recorded)));
    let (_, a, _) = encode_pair(10);
    assert_eq!(
        ComparisonSession::resolve(setup, "r".into(), a, same_size).map(drop),
        Err(PairingRefusal::ResultChanged(Side::B))
    );
}

/// A job of an older engine is checked by the size and the picture count,
/// which only the stream default must give. At another operating point the
/// size alone cannot identify its file, so Studio cannot check it, even
/// when the size and the count are the job's.
#[test]
fn an_older_job_is_checked_only_at_the_stream_default() {
    use crate::layers::LayerScope;

    let point = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    let older = encode(10, 700);
    let same = facts(700, 10, Clock::Absent);
    assert!(older.checkable(LayerDecodeSelection::Default));
    assert!(older.published(LayerDecodeSelection::Default, &same));
    assert!(!older.checkable(point));
    assert!(!older.published(point, &same));

    let (_, source, _) = encode_pair(10);
    let at_point = StreamInput {
        selection: point,
        ..stream("out.ivf", Some(older))
    };
    let setup = ComparisonSetup::new(Reference::EncodeSource, at_point.clone());
    assert_eq!(
        ComparisonSession::resolve(setup, "r".into(), source, same.clone()).map(drop),
        Err(PairingRefusal::OlderJob(Side::B))
    );
    assert_eq!(
        PairingRefusal::OlderJob(Side::B).to_string(),
        "Side B comes from an older encode job. Studio cannot check the file of an older \
         encode job at another operating point."
    );
    let picked = ComparisonSetup::new(Reference::Stream(at_point), stream("two.ivf", None));
    assert_eq!(
        ComparisonSession::resolve(picked, "r".into(), same, facts(600, 10, Clock::Absent))
            .map(drop),
        Err(PairingRefusal::OlderJob(Side::A))
    );
}

/// A job with two embedded layers codes two pictures for each frame. The
/// higher layer gives one, so it is the selection that Studio compares.
#[test]
fn a_job_with_embedded_layers_is_compared_at_its_highest_layer() {
    use crate::options::OptionValue;

    let highest = LayerDecodeSelection::EmbeddedLayer { id: 1 };
    let mut job = encode(10, 700);
    assert_eq!(job.selection(), LayerDecodeSelection::Default);
    job.effective.push(EffectiveOption {
        key: "embedded_layers".into(),
        requested: None,
        value: OptionValue::Integer(2),
        screen: None,
        origin: OptionValue::Choice("explicit".into()),
        screen_origin: None,
    });
    assert_eq!(job.selection(), highest);
    let count = |outputs| facts(700, outputs, Clock::Absent);
    assert!(job.published(LayerDecodeSelection::Default, &count(20)));
    assert!(!job.published(LayerDecodeSelection::Default, &count(10)));
}

/// The verification of a job decoded the stream default, so only that
/// selection must give the picture count of the job. Another operating point
/// of the same content is the same published file. The frame order of the
/// job then maps its pictures only when the count is the job's.
#[test]
fn another_operating_point_is_the_same_published_file() {
    use crate::job::PublishedFile;
    use crate::layers::LayerScope;

    let point = LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set: 0,
        point: 1,
    };
    let published = facts(700, 10, Clock::Absent);
    let recorded = EncodeProvenance {
        file: Some(PublishedFile {
            fingerprint: published.fingerprint,
            file_id: None,
            digest: published.digest.clone().unwrap_or_else(|| unreachable!()),
        }),
        ..encode(10, 700)
    };
    let fewer = facts(700, 6, Clock::Absent);
    assert!(!recorded.published(LayerDecodeSelection::Default, &fewer));
    assert!(recorded.published(point, &fewer));
    let other_content = SideFacts {
        digest: Some(SourceDigest {
            sha256: "cd".repeat(32),
            bytes: 700,
        }),
        ..fewer.clone()
    };
    assert!(!recorded.published(point, &other_content));

    let result = StreamInput {
        selection: point,
        ..stream("out.ivf", Some(recorded))
    };
    assert!(result.same_stream(&StreamInput {
        selection: LayerDecodeSelection::Default,
        ..result.clone()
    }));
    assert!(!result.same_stream(&stream("out.ivf", None)));
    let (_, a, _) = encode_pair(10);
    let setup = ComparisonSetup::new(Reference::EncodeSource, result);
    let session = resolved(setup.clone(), a.clone(), fewer);
    assert_eq!(
        session.alignment(),
        Err(AlignmentRefusal::OtherOutputs(Side::B))
    );
    assert_eq!(
        AlignmentRefusal::OtherOutputs(Side::B).to_string(),
        "At the selected operating point, side B gives another number of pictures than its \
         encode job encoded. The frame order of the job does not map them."
    );
    let session = resolved(setup, a, published);
    assert_eq!(session.alignment().map(Mapping::matched), Ok(10));
}

#[test]
fn unrelated_results_pair_without_invented_metadata() {
    let setup = ComparisonSetup::new(
        Reference::Stream(stream("one.ivf", None)),
        stream("two.obu", None),
    );
    assert_eq!(setup.basis, AlignmentBasis::Timestamps);
    assert_eq!(setup.common_source(), None);
    let mut session = resolved(
        setup,
        facts(500, 4, clock((1, 25), 0..4)),
        facts(600, 4, Clock::Absent),
    );
    assert_eq!(
        session.configuration(),
        ConfigComparison::Unknown { a: false, b: false }
    );
    // Missing timestamps are refused; nothing falls back to an index.
    assert_eq!(
        session.alignment(),
        Err(AlignmentRefusal::NoTimestamps(Side::B))
    );
    session.edit_setup(|setup| setup.basis = AlignmentBasis::Provenance);
    assert_eq!(session.alignment(), Err(AlignmentRefusal::NoProvenance));
    // The labelled assumption maps them and stays in the session.
    session.edit_setup(|setup| setup.basis = AlignmentBasis::AssumedOffset { offset: 0 });
    assert_eq!(session.alignment().map(Mapping::matched), Ok(4));
    assert_eq!(session.timestamps_agree(), None);
}

#[test]
fn two_encodes_of_one_source_share_its_provenance() {
    let other = EncodeProvenance {
        source: SourceRef {
            video_stream: 1,
            ..source()
        },
        ..encode(4, 600)
    };
    let same = ComparisonSetup::new(
        Reference::Stream(stream("one.ivf", Some(encode(4, 500)))),
        stream("two.ivf", Some(encode(4, 600))),
    );
    assert_eq!(same.basis, AlignmentBasis::Provenance);
    let differs = ComparisonSetup::new(
        Reference::Stream(stream("one.ivf", Some(encode(4, 500)))),
        stream("two.ivf", Some(other)),
    );
    assert_eq!(differs.basis, AlignmentBasis::Timestamps);
}

#[test]
fn the_builder_keeps_exact_runs_and_names_faults() {
    assert_eq!(clock((1, 25), []), Clock::Absent);
    assert_eq!(
        clock((1001, 30000), [7, 8, 9, 20, 21]),
        Clock::Exact {
            tick: Rational {
                num: 1001,
                den: 30000
            },
            runs: vec![
                ClockRun {
                    first: 0,
                    start: 7,
                    step: 1
                },
                ClockRun {
                    first: 3,
                    start: 20,
                    step: 1
                }
            ]
        }
    );
    let fault = |clock| match clock {
        Clock::Unusable { fault } => Some(fault),
        _ => None,
    };
    assert_eq!(fault(clock((1, 25), [0, 1, 1])), Some(ClockFault::Repeated));
    assert_eq!(
        fault(clock((1, 25), [0, 2, 1])),
        Some(ClockFault::Decreasing)
    );
    assert_eq!(fault(clock((0, 25), [0, 1])), Some(ClockFault::Invalid));
    // Milliseconds of a 30 fps file: the step changes twice in three outputs.
    let film = |outputs: u64| clock((1, 1_000), (0..outputs).map(|n| (n * 1_000 + 15) / 30));
    let Clock::Exact { runs, .. } = film(10_000) else {
        unreachable!("the clock keeps each run")
    };
    assert!(runs.len() > 3_000, "{}", runs.len());
    assert_eq!(fault(film(4 << 20)), Some(ClockFault::Irregular));
    let mut shared = ClockBuilder::new(RATE);
    shared.push(0);
    shared.fail(ClockFault::SharedPacket);
    shared.push(0);
    assert_eq!(fault(shared.finish()), Some(ClockFault::SharedPacket));
}

#[test]
fn a_clock_of_any_cadence_reaches_the_app() -> Result<(), crate::protocol::ProtocolError> {
    use crate::protocol::{Envelope, Event, read_event, write_inspect_event};

    let film = clock((1, 1_000), (0..9_000).map(|n| (n * 1_000 + 15) / 30));
    let described = Envelope::new(
        3,
        Event::CompareDescribed {
            codec_revision: "r".into(),
            facts: Box::new(facts(600, 9_000, film)),
        },
    );
    let mut wire = Vec::new();
    write_inspect_event(&mut wire, &described)?;
    assert_eq!(read_event(&mut wire.as_slice())?, Some((described, None)));
    Ok(())
}

#[test]
fn a_mapping_has_a_limit_that_names_the_reason() {
    // Two rates that share few timestamps part at almost each output.
    let (slower, faster) = (clock((1, 25), 0..2), clock((1, 30), 0..2));
    let refused = align_by_timestamps(track(1 << 20, &slower), track(1 << 20, &faster));
    assert_eq!(refused, Err(AlignmentRefusal::Fragmented));
    assert_eq!(
        AlignmentRefusal::Fragmented.to_string(),
        "The timestamps match in more than 1048576 separate pieces. Studio stops there to limit \
         memory."
    );
}

#[test]
fn timestamps_map_offsets_tails_and_gaps_across_time_bases() {
    // Side A: 10 frames at 25 fps. Side B starts 3 frames later in 90 kHz
    // ticks, drops two frames after its fourth and runs two frames longer.
    let a = clock((1, 25), 0..10);
    let b = clock(
        (1, 90_000),
        (3..7).chain(9..12).map(|frame: u64| frame * 3_600),
    );
    assert_eq!(
        align_by_timestamps(track(10, &a), track(7, &b)),
        Mapping::new(vec![
            Segment::OnlyA { first: 0, count: 3 },
            Segment::Matched {
                a: 3,
                b: 0,
                count: 4
            },
            Segment::OnlyA { first: 7, count: 2 },
            Segment::Matched {
                a: 9,
                b: 4,
                count: 1
            },
            Segment::OnlyB { first: 5, count: 2 },
        ])
        .ok_or(AlignmentRefusal::Fragmented)
    );
    let mapping = align_by_timestamps(track(10, &a), track(7, &b)).unwrap_or_default();
    assert_eq!(
        (
            mapping.matched(),
            mapping.unmatched(Side::A),
            mapping.unmatched(Side::B)
        ),
        (5, 5, 2)
    );
    assert_eq!(mapping.partner(Side::A, 5), Some(2));
    assert_eq!(mapping.partner(Side::B, 4), Some(9));
    assert_eq!(mapping.partner(Side::A, 7), None);
    assert_eq!(mapping.partner(Side::B, 6), None);
}

#[test]
fn timestamps_refuse_what_they_cannot_order() {
    let a = clock((1, 25), 0..10);
    let late = clock((1, 25), 100..110);
    assert_eq!(
        align_by_timestamps(track(10, &a), track(10, &late)),
        Err(AlignmentRefusal::Disjoint)
    );
    let backwards = clock((1, 25), [0, 1, 2, 1, 2]);
    assert_eq!(
        align_by_timestamps(track(10, &a), track(5, &backwards)),
        Err(AlignmentRefusal::UnusableClock(
            Side::B,
            ClockFault::Decreasing
        ))
    );
    // 25 and 30 frames per second meet every fifth and sixth frame.
    let faster = clock((1, 30), 0..6_000);
    let slower = clock((1, 25), 0..5_000);
    assert_eq!(
        align_by_timestamps(track(5_000, &slower), track(6_000, &faster)).map(|m| m.matched()),
        Ok(1_000)
    );
    let short = align_by_timestamps(track(6, &slower), track(7, &faster)).unwrap_or_default();
    assert_eq!(short.matched(), 2);
    assert_eq!(short.partner(Side::A, 5), Some(6));
}

#[test]
fn a_malformed_clock_is_refused_before_any_arithmetic() {
    let good = clock((1, 25), 0..4);
    let run = |first, start, step| ClockRun { first, start, step };
    let exact = |runs| Clock::Exact { tick: RATE, runs };
    for runs in [
        vec![],
        vec![run(1, 0, 1)],
        vec![run(0, 0, 0)],
        vec![run(0, 0, 1), run(2, 1, 1)],
        vec![run(0, 0, 1), run(9, 50, 1)],
        vec![run(0, u64::MAX, u64::MAX)],
    ] {
        let bad = exact(runs);
        assert_eq!(
            align_by_timestamps(track(4, &good), track(4, &bad)),
            Err(AlignmentRefusal::UnusableClock(
                Side::B,
                ClockFault::Invalid
            )),
            "{bad:?}"
        );
    }
    let zero = Clock::Exact {
        tick: Rational { num: 1, den: 0 },
        runs: vec![run(0, 0, 1)],
    };
    assert_eq!(
        align_by_timestamps(track(4, &zero), track(4, &good)),
        Err(AlignmentRefusal::UnusableClock(
            Side::A,
            ClockFault::Invalid
        ))
    );
    // The widest valid values still compare exactly.
    let wide = Clock::Exact {
        tick: Rational {
            num: u32::MAX,
            den: u32::MAX,
        },
        runs: vec![run(0, u64::MAX - 3, 1)],
    };
    assert_eq!(
        align_by_timestamps(track(4, &wide), track(4, &wide)).map(|m| m.matched()),
        Ok(4)
    );
}

#[test]
fn an_assumed_offset_keeps_unequal_lengths_explicit() {
    assert_eq!(
        align_by_offset(10, 8, 3).segments(),
        vec![
            Segment::OnlyB { first: 0, count: 3 },
            Segment::Matched {
                a: 0,
                b: 3,
                count: 5
            },
            Segment::OnlyA { first: 5, count: 5 },
        ]
    );
    assert_eq!(
        align_by_offset(10, 8, -4).segments(),
        vec![
            Segment::OnlyA { first: 0, count: 4 },
            Segment::Matched {
                a: 4,
                b: 0,
                count: 6
            },
            Segment::OnlyB { first: 6, count: 2 },
        ]
    );
    for offset in [i64::MIN, -10, 8, i64::MAX] {
        let apart = align_by_offset(10, 8, offset);
        assert_eq!(
            (
                apart.matched(),
                apart.unmatched(Side::A),
                apart.unmatched(Side::B)
            ),
            (0, 10, 8),
            "{offset}"
        );
    }
    assert_eq!(align_by_offset(0, 0, 0), Mapping::default());
}

#[test]
fn provenance_reports_timestamps_that_disagree() {
    let (setup, a, mut b) = encode_pair(10);
    b.clock = clock((1, 25), 5..15);
    let session = resolved(setup, a, b);
    assert_eq!(session.alignment().map(Mapping::matched), Ok(10));
    assert_eq!(session.timestamps_agree(), Some(false));
}

#[test]
fn incompatible_domains_refuse_numerical_comparison() {
    let (setup, a, b) = encode_pair(10);
    let with = |change: fn(&mut SampleDomain)| {
        let mut b = b.clone();
        if let Some(domain) = &mut b.domain {
            change(domain);
        }
        resolved(setup.clone(), a.clone(), b).compatibility()
    };
    let refused = |property| Compatibility::Refused {
        reasons: vec![DomainMismatch::Differs(property)],
    };
    assert_eq!(with(|d| d.width = 66), refused(DomainProperty::Width));
    assert_eq!(with(|d| d.height = 50), refused(DomainProperty::Height));
    assert_eq!(
        with(|d| d.bit_depth = 10),
        refused(DomainProperty::BitDepth)
    );
    assert_eq!(
        with(|d| d.chroma = ChromaLayout::Yuv444),
        refused(DomainProperty::Chroma)
    );
    assert_eq!(
        with(|d| d.matrix = Some(9)),
        refused(DomainProperty::Matrix)
    );
    assert_eq!(
        with(|d| d.transfer = Some(16)),
        refused(DomainProperty::Transfer)
    );
    assert_eq!(
        with(|d| d.full_range = Some(true)),
        refused(DomainProperty::Range)
    );
    assert_eq!(
        with(|d| d.chroma_position = Some((2, 2))),
        refused(DomainProperty::ChromaPosition)
    );
    assert_eq!(
        with(|d| {
            d.width = 32;
            d.primaries = Some(9);
        }),
        Compatibility::Refused {
            reasons: vec![
                DomainMismatch::Differs(DomainProperty::Width),
                DomainMismatch::Differs(DomainProperty::Primaries)
            ]
        }
    );
    // A value that one side does not declare is unknown, not a mismatch.
    assert_eq!(
        with(|d| {
            d.primaries = None;
            d.full_range = None;
        }),
        Compatibility::Exact {
            undeclared: vec![DomainProperty::Primaries, DomainProperty::Range]
        }
    );
    // Synthesized grain on one side only is a different sample domain.
    assert_eq!(
        with(|d| d.film_grain = true),
        refused(DomainProperty::Grain)
    );
    let mut skipped = setup.clone();
    skipped.grain = GrainPolicy::Skip;
    let mut grainy = b.clone();
    if let Some(domain) = &mut grainy.domain {
        domain.film_grain = true;
    }
    assert!(matches!(
        resolved(skipped, a.clone(), grainy).compatibility(),
        Compatibility::Exact { .. }
    ));
    let mut varies = b.clone();
    varies.domain = None;
    assert_eq!(
        resolved(setup.clone(), a.clone(), varies).compatibility(),
        Compatibility::Refused {
            reasons: vec![DomainMismatch::FormatVaries(Side::B)]
        }
    );
}

#[test]
fn evidence_identity_follows_inputs_codec_and_policy() -> serde_json::Result<()> {
    let (setup, a, b) = encode_pair(10);
    let session = resolved(setup.clone(), a.clone(), b.clone());
    let identity = session.identity();
    assert!(identity.is_some());

    let mut assumed = session.clone();
    assumed.edit_setup(|setup| {
        setup.basis = AlignmentBasis::AssumedOffset { offset: -2 };
        setup.grain = GrainPolicy::Skip;
    });
    assert_ne!(assumed.identity(), identity);

    // The stored values are the setup and the identity. A session made
    // again from them and the same facts has the same policy and identity.
    let stored = serde_json::to_string(&(&assumed.setup, assumed.identity()))?;
    let (kept, key): (ComparisonSetup, Option<EvidenceIdentity>) = serde_json::from_str(&stored)?;
    assert_eq!(kept.basis, AlignmentBasis::AssumedOffset { offset: -2 });
    assert_eq!(kept.grain, GrainPolicy::Skip);
    let restored = resolved(kept, a.clone(), b.clone());
    assert_eq!(restored, assumed);
    assert_eq!(restored.identity(), key);
    assert_eq!(restored.alignment(), assumed.alignment());

    // A new codec revision, or a replaced file of the same size, is another identity.
    let codec = ComparisonSession::resolve(setup.clone(), "0000".into(), a.clone(), b.clone());
    assert_ne!(codec.ok().and_then(|s| s.identity()), identity);
    let mut replaced = b.clone();
    replaced.digest = Some(SourceDigest {
        sha256: "cd".repeat(32),
        bytes: 700,
    });
    assert_ne!(
        resolved(setup.clone(), a.clone(), replaced).identity(),
        identity
    );
    let mut touched = b;
    touched.fingerprint.modified = None;
    assert_ne!(resolved(setup, a, touched).identity(), identity);
    Ok(())
}

fn choice(text: &str) -> OptionValue {
    OptionValue::Choice(text.into())
}

fn effective(key: &str, requested: Option<OptionValue>, value: OptionValue) -> EffectiveOption {
    EffectiveOption {
        key: key.into(),
        origin: choice(if requested.is_some() {
            "explicit"
        } else {
            "codec default"
        }),
        requested,
        value,
        screen: None,
        screen_origin: None,
    }
}

fn job(values: &[(&str, OptionValue)], policy: &[(&str, OptionValue)]) -> EncodeProvenance {
    let requested: BTreeMap<String, OptionValue> = values
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    EncodeProvenance {
        effective: policy
            .iter()
            .map(|(key, value)| effective(key, requested.get(*key).cloned(), value.clone()))
            .collect(),
        requested: OptionRequest {
            base: settings(),
            values: requested,
        },
        ..encode(4, 500)
    }
}

#[test]
fn an_explicit_default_is_not_an_inherited_value() {
    let policy = [
        ("keyint", OptionValue::Integer(120)),
        ("tune", choice("psnr")),
        ("threads", OptionValue::Integer(4)),
    ];
    // Side B states the default interval and changes the tune.
    let inherited = job(&[], &policy);
    let explicit = job(
        &[
            ("keyint", OptionValue::Integer(120)),
            ("tune", choice("ssim")),
        ],
        &[
            ("keyint", OptionValue::Integer(120)),
            ("tune", choice("ssim")),
            ("threads", OptionValue::Integer(4)),
        ],
    );
    let pair = compare_configuration(&inherited, &explicit);
    assert_eq!(pair.same, 1);
    assert_eq!(pair.effective_known, (true, true));
    let rows: Vec<_> = pair
        .rows
        .iter()
        .map(|row| {
            (
                row.key.as_str(),
                row.difference,
                row.a.requested.is_some(),
                row.b.requested.is_some(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("keyint", ConfigDifference::Declaration, false, true),
            ("tune", ConfigDifference::Effective, false, true),
        ]
    );
    // Equal values keep their effective cells, so the view can show both.
    assert_eq!(
        pair.rows[0].a.effective.as_ref().map(|e| &e.value),
        pair.rows[0].b.effective.as_ref().map(|e| &e.value)
    );
    assert_eq!(compare_configuration(&explicit, &explicit).rows, []);
}

#[test]
fn an_unrecorded_policy_is_unknown_and_codecs_are_listed() {
    // A historical job recorded its requests only.
    let historical = EncodeProvenance {
        codec: None,
        ..job(&[("tune", choice("ssim"))], &[])
    };
    let current = job(
        &[("keyint", OptionValue::Integer(60))],
        &[
            ("keyint", OptionValue::Integer(60)),
            ("tune", choice("psnr")),
        ],
    );
    let pair = compare_configuration(&historical, &current);
    assert_eq!(pair.effective_known, (false, true));
    assert_eq!(pair.codec.0, None);
    assert_eq!(
        pair.codec.1.as_ref().map(|c| c.codec_revision.as_str()),
        Some("658ace72")
    );
    assert_eq!(pair.same, 0);
    for row in &pair.rows {
        assert_eq!(row.difference, ConfigDifference::Requested, "{}", row.key);
        assert_eq!((&row.a.effective, &row.b.effective), (&None, &None));
    }
    let keys: Vec<_> = pair.rows.iter().map(|row| row.key.as_str()).collect();
    assert_eq!(keys, ["keyint", "tune"]);

    // A key that only one schema has is one-sided, not equal.
    let newer = job(
        &[],
        &[
            ("keyint", OptionValue::Integer(60)),
            ("new_tool", OptionValue::Bool(true)),
        ],
    );
    let older = job(&[], &[("keyint", OptionValue::Integer(60))]);
    let pair = compare_configuration(&older, &newer);
    assert_eq!(pair.same, 1);
    assert_eq!(
        pair.rows
            .iter()
            .map(|row| (row.key.as_str(), row.difference))
            .collect::<Vec<_>>(),
        [("new_tool", ConfigDifference::OneSided)]
    );
}

#[test]
fn a_session_compares_settings_only_when_both_jobs_are_known() {
    let both = ComparisonSetup::new(
        Reference::Stream(stream("one.ivf", Some(encode(4, 500)))),
        stream("two.ivf", Some(encode(4, 600))),
    );
    let session = resolved(
        both,
        facts(500, 4, Clock::Absent),
        facts(600, 4, Clock::Absent),
    );
    assert!(matches!(
        session.configuration(),
        ConfigComparison::Known(_)
    ));
    let (setup, a, b) = encode_pair(4);
    assert_eq!(
        resolved(setup, a, b).configuration(),
        ConfigComparison::Unknown { a: false, b: true }
    );
}

#[test]
fn a_first_pass_job_publishes_no_stream() {
    let report = JobReport {
        timing: None,
        trace: None,
        destination: WirePath::Utf8("/media/clip.ivf".into()),
        pass_digest: None,
        frames: 10,
        bytes: 700,
        published: None,
        checks: Vec::new(),
        disclosures: Vec::new(),
    };
    let mut spec = JobSpec {
        trace: None,
        purpose: JobPurpose::Encode,
        source: source().path,
        fingerprint: source().fingerprint,
        video_stream: 0,
        omissions_acknowledged: false,
        destination: report.destination.clone(),
        settings: settings().into(),
        identity: None,
        pass_artifact: None,
        pass_digest: None,
    };
    let provenance = EncodeProvenance::of(&spec, &report, &[]);
    assert_eq!(
        provenance.map(|p| (p.source, p.frames, p.bytes)),
        Some((source(), 10, 700))
    );
    spec.purpose = JobPurpose::FirstPass;
    assert_eq!(EncodeProvenance::of(&spec, &report, &[]), None);
}
