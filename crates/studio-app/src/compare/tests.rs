// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::analysis::SourceDigest;
use studio_domain::compare::{Clock, EncodeProvenance, SampleDomain};
use studio_domain::job::{ChromaLayout, Rational, SourceFingerprint, WirePath};
use studio_domain::layers::LayerDecodeSelection;
use studio_domain::preview::SourceRef;
use studio_domain::protocol::ErrorCode;

use super::*;
use crate::state::INITIAL_SETTINGS;

const RATE: Rational = Rational { num: 25, den: 1 };

/// Answers a read of Compare as the engine does: the facts name the file
/// that the read opened. Here the path that the read asked for is that
/// canonical path.
pub(crate) trait Reply {
    fn reply(&mut self, request: u64, event: Event) -> Vec<Effect>;
}

impl Reply for Compare {
    fn reply(&mut self, request: u64, mut event: Event) -> Vec<Effect> {
        if let (Event::CompareDescribed { facts, .. }, Some(running)) = (&mut event, &self.running)
            && facts.file.is_none()
            && let Some(at) = running
                .rounds
                .current()
                .requests
                .iter()
                .position(|id| *id == request)
            && let Ok(input) = running.setup.describe([Side::A, Side::B][at])
        {
            facts.file = Some(input.path().clone());
        }
        self.event(request, event)
    }
}

fn fingerprint(len: u64) -> SourceFingerprint {
    SourceFingerprint {
        len,
        modified: Some((1_800_000_000, 0)),
    }
}

fn job(frames: u64, bytes: u64) -> EncodeProvenance {
    EncodeProvenance {
        source: SourceRef {
            path: WirePath::Utf8("/media/clip.y4m".into()),
            fingerprint: fingerprint(9_000),
            video_stream: 0,
        },
        codec: None,
        requested: INITIAL_SETTINGS.into(),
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

fn facts(len: u64, outputs: u64, sha: &str) -> Event {
    Event::CompareDescribed {
        codec_revision: "658ace72".into(),
        facts: Box::new(SideFacts {
            file: None,
            y4m_header_proof: None,
            fingerprint: fingerprint(len),
            digest: Some(SourceDigest {
                sha256: sha.repeat(32),
                bytes: len,
            }),
            outputs: Some(outputs),
            domain: Some(SampleDomain {
                width: 64,
                height: 48,
                bit_depth: 8,
                chroma: ChromaLayout::Yuv420,
                primaries: None,
                transfer: None,
                matrix: None,
                full_range: None,
                chroma_position: None,
                film_grain: false,
            }),
            clock: Clock::constant(RATE),
            operating_points: Vec::new(),
        }),
    }
}

/// The requests of the one `Read` in `effects`, A then B.
fn requests(effects: &[Effect]) -> [u64; 2] {
    match effects {
        [Effect::Read(requests)] => match requests.as_slice() {
            [(a, _), (b, _)] => [*a, *b],
            other => unreachable!("{other:?}"),
        },
        other => unreachable!("{other:?}"),
    }
}

fn ready(compare: &Compare) -> &ComparisonSession {
    match compare.status() {
        Status::Ready(session) => session,
        other => unreachable!("{other:?}"),
    }
}

fn failure(compare: &Compare) -> &str {
    match compare.status() {
        Status::Failed { message, .. } => message,
        other => unreachable!("{other:?}"),
    }
}

impl Compare {
    fn kind(&self) -> Option<OperationKind> {
        self.running().map(|running| running.kind)
    }

    const fn reading(&self) -> bool {
        self.running.is_some()
    }

    fn checking(&self) -> bool {
        self.kind() == Some(OperationKind::Check)
    }

    fn importing(&self) -> bool {
        self.kind() == Some(OperationKind::Import)
    }

    fn stop_by_user(&mut self) -> Vec<Effect> {
        self.stop(StopCause::User)
    }

    fn interrupted(&mut self, detail: &str) -> Vec<Effect> {
        self.stop(StopCause::Engine(detail))
    }
}

/// The names of the files.
fn names(files: &[&str]) -> Vec<String> {
    files.iter().map(|name| (*name).to_owned()).collect()
}

/// The end of a read: the names of the files that it verified, then of the
/// files that it found changed. The effects start with a stop.
pub(crate) fn read_end(effects: &[Effect]) -> (Vec<String>, Vec<String>) {
    let name = |path: &WirePath| {
        path.to_path_buf()
            .ok()
            .and_then(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_default()
    };
    let [Effect::Stop, rest @ ..] = effects else {
        unreachable!("{effects:?}");
    };
    let (mut verified, mut changed) = (Vec::new(), Vec::new());
    for effect in rest {
        match effect {
            Effect::Verified { inputs, .. } => {
                verified.extend(inputs.iter().map(|(input, _)| name(input.input.path())));
            }
            Effect::Changed { files, .. } => {
                changed.extend(files.iter().map(|found| name(&found.asked)));
            }
            other => unreachable!("{other:?}"),
        }
    }
    (verified, changed)
}

/// Answers the second read of side A with `a`, after `effects` asked for it.
fn confirm(compare: &mut Compare, effects: &[Effect], a: Event) -> Vec<Effect> {
    let [Effect::Read(sent)] = effects else {
        unreachable!("{effects:?}");
    };
    let [(request, input)] = sent.as_slice() else {
        unreachable!("{sent:?}");
    };
    let side_a = compare
        .running()
        .map(|running| running.setup.describe(Side::A));
    assert_eq!(
        side_a,
        Some(Ok(input.clone())),
        "the request describes side A"
    );
    compare.reply(*request, a)
}

#[test]
fn an_encode_pair_reads_the_job_source_and_ignores_stale_answers() {
    let mut compare = Compare::default();
    let first = requests(&compare.pair_encode(stream("other.ivf", Some(job(5, 700)))));
    // A request for another result replaces the first read.
    let effects = compare.pair_encode(stream("clip.ivf", Some(job(5, 700))));
    match effects.as_slice() {
        [Effect::Read(sent)] => {
            assert!(matches!(
                &sent[0].1,
                DescribeInput::Source { source } if source.path == WirePath::Utf8("/media/clip.y4m".into())
            ));
            assert!(matches!(&sent[1].1, DescribeInput::Stream { .. }));
        }
        other => unreachable!("{other:?}"),
    }
    let [a, b] = requests(&effects);
    assert!(compare.reading());
    // A request for the pair that is read keeps its read.
    assert_eq!(
        compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))),
        []
    );
    assert!(compare.reading());
    for stale in first {
        assert_eq!(compare.reply(stale, facts(1, 1, "00")), []);
    }
    assert_eq!(compare.reply(a, facts(9_000, 5, "aa")), []);
    assert!(compare.reading());
    assert_eq!(
        read_end(&compare.reply(b, facts(700, 5, "bb"))),
        (names(&["clip.y4m", "clip.ivf"]), names(&[]))
    );
    assert!(!compare.reading());
    let session = ready(&compare);
    assert_eq!(session.setup.basis, AlignmentBasis::Provenance);
    assert_eq!(
        session
            .alignment()
            .map(studio_domain::compare::Mapping::matched),
        Ok(5)
    );
    assert_eq!(compare.notice(), None);
    let saved = compare.saved();
    assert!(saved.as_ref().is_some_and(|s| s.identity.is_some()));
    // An answer after the pair is ready changes nothing.
    assert_eq!(compare.reply(b, facts(1, 1, "00")), []);
}

/// Compare with Source on the shown pair reads both files again. The pair
/// stays shown. Equal facts change nothing. Other facts fail the pair and
/// name the side.
#[test]
fn compare_with_source_again_checks_both_files() {
    let pair = |compare: &mut Compare, a: Event, b: Event| {
        let [ra, rb] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
        compare.reply(ra, a);
        compare.reply(rb, b)
    };
    let mut compare = Compare::default();
    pair(&mut compare, facts(9_000, 5, "aa"), facts(700, 5, "bb"));
    compare.set_basis(AlignmentBasis::AssumedOffset { offset: 1 });
    let session = ready(&compare).clone();
    let saved = compare.saved();

    // The same files: the session, its policy and its identity stay.
    let effects = compare.pair_encode(stream("clip.ivf", Some(job(5, 700))));
    let [a, b] = requests(&effects);
    assert!(compare.reading() && compare.checking());
    assert_eq!(ready(&compare), &session, "the pair stays shown");
    // Another request while the check runs starts no other read.
    assert_eq!(
        compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))),
        []
    );
    assert_eq!(compare.reply(a, facts(9_000, 5, "aa")), []);
    assert_eq!(
        read_end(&compare.reply(b, facts(700, 5, "bb"))),
        (names(&["clip.y4m", "clip.ivf"]), names(&[]))
    );
    assert!(!compare.reading());
    assert_eq!(ready(&compare), &session);
    assert_eq!(compare.saved(), saved);
    assert_eq!(
        compare.notice(),
        Some("Studio read both files again. They did not change.")
    );
    assert!(!compare.notice_is_problem(), "a check that found no change");

    // Side B has the same size and time but another digest.
    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    compare.reply(a, facts(9_000, 5, "aa"));
    assert_eq!(
        read_end(&compare.reply(b, facts(700, 5, "cc"))),
        (names(&[]), names(&["clip.ivf"]))
    );
    assert!(
        failure(&compare).starts_with("The file of side B changed after Studio read it."),
        "{}",
        failure(&compare)
    );
    // Compare with Source on a failed pair reads it again as a new pair.
    pair(&mut compare, facts(9_000, 5, "aa"), facts(700, 5, "cc"));
    assert_eq!(
        ready(&compare).b.digest.as_ref().map(|d| d.sha256.len()),
        Some(64)
    );

    // A source with another fingerprint fails as a changed source.
    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    compare.reply(b, facts(700, 5, "cc"));
    compare.reply(a, facts(9_001, 5, "aa"));
    assert!(
        failure(&compare).starts_with("The file of side A changed after Studio read it."),
        "{}",
        failure(&compare)
    );

    // An engine that stops during the check leaves the pair as it was read.
    pair(&mut compare, facts(9_000, 5, "aa"), facts(700, 5, "bb"));
    let session = ready(&compare).clone();
    let _ = compare.pair_encode(stream("clip.ivf", Some(job(5, 700))));
    assert_eq!(compare.interrupted("It ended."), [Effect::Stop]);
    assert!(!compare.reading());
    assert_eq!(ready(&compare), &session);
    assert_eq!(
        compare.outcome(),
        Some("Studio did not check clip.y4m and clip.ivf again. The engine stopped. It ended.")
    );

    // The record of changed files has a report from during the check. The
    // check verified the files, but it does not say that they did not change.
    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    assert_eq!(compare.outcome(), None, "the next read clears the outcome");
    compare.reply(a, facts(9_000, 5, "aa"));
    assert_eq!(
        read_end(&compare.reply(b, facts(700, 5, "bb"))),
        (names(&["clip.y4m", "clip.ivf"]), names(&[]))
    );
    compare.changed_during_check();
    assert_eq!(ready(&compare), &session);
    assert_eq!(compare.notice(), None);
    assert_eq!(
        compare.outcome(),
        Some(
            "A file of clip.y4m and clip.ivf changed while Studio checked them. Use Compare with \
             Source again to check them."
        )
    );
    // Only the notice of a check gives way.
    compare.changed_during_check();
    assert!(compare.outcome().is_some());
}

/// A stop of a check stops the check only. The session stays as it was
/// read and says that Studio did not check the files. A stop of a first
/// read fails the new pair and keeps its inputs.
#[test]
fn a_stopped_check_keeps_the_session() {
    let mut compare = Compare::default();
    let [stale, _] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    assert_eq!(compare.stop_by_user(), [Effect::Stop]);
    assert_eq!(
        failure(&compare),
        "You stopped the read of clip.y4m and clip.ivf."
    );
    assert_eq!(compare.reply(stale, facts(9_000, 5, "aa")), []);
    let [ra, rb] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    assert!(compare.reading() && !compare.checking());
    compare.reply(ra, facts(9_000, 5, "aa"));
    compare.reply(rb, facts(700, 5, "bb"));
    let session = ready(&compare).clone();
    let saved = compare.saved();

    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    assert!(compare.checking());
    assert_eq!(compare.stop_by_user(), [Effect::Stop]);
    assert!(!compare.reading() && !compare.checking());
    assert_eq!(ready(&compare), &session);
    assert_eq!(compare.saved(), saved);
    assert_eq!(
        compare.outcome(),
        Some("Studio did not check clip.y4m and clip.ivf again. You stopped the check.")
    );
    assert!(crate::present::compare::view(&compare).notice_problem);
    // A late answer of the stopped check changes nothing.
    assert_eq!(compare.reply(a, facts(9_000, 5, "aa")), []);
    assert_eq!(compare.reply(b, facts(700, 5, "cc")), []);
    assert_eq!(ready(&compare), &session);
    assert_eq!(compare.stop_by_user(), []);
}

/// A check that fails keeps no notice of its progress next to the failure.
#[test]
fn a_failed_check_clears_its_notice() {
    let refusals = [
        (
            Event::CompareFailed {
                file: None,
                code: AnalysisFailure::Io,
                message: "Cannot open the file.".into(),
            },
            "Studio did not check clip.y4m and clip.ivf again. The engine cannot read side B.",
        ),
        (
            Event::Error {
                code: ErrorCode::Busy,
                message: "The inspection queue is full.".into(),
            },
            "Studio did not check clip.y4m and clip.ivf again. The engine refused the request.",
        ),
    ];
    for (refusal, message) in refusals {
        let mut compare = Compare::default();
        let [ra, rb] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
        compare.reply(ra, facts(9_000, 5, "aa"));
        compare.reply(rb, facts(700, 5, "bb"));
        let [_, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
        assert_eq!(
            crate::present::compare::view(&compare).message,
            "Studio reads clip.y4m and clip.ivf again to check that they did not change."
        );
        assert_eq!(compare.reply(b, refusal), [Effect::Stop]);
        assert!(
            failure(&compare).starts_with(message),
            "{}",
            failure(&compare)
        );
        assert_eq!(compare.notice(), None);
        assert!(!compare.notice_is_problem());
    }
}

#[test]
fn a_changed_source_or_result_stops_an_encode_pair() {
    let mut compare = Compare::default();
    let [a, _] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    let changed = Event::CompareFailed {
        file: None,
        code: AnalysisFailure::SourceChanged,
        message: "the file changed".into(),
    };
    assert_eq!(
        read_end(&compare.reply(a, changed)),
        (names(&[]), names(&["clip.y4m"]))
    );
    assert_eq!(
        failure(&compare),
        "Studio did not read clip.y4m and clip.ivf. The source changed after the encode. \
         Studio cannot verify it."
    );

    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    compare.reply(a, facts(9_000, 5, "aa"));
    // The file at the destination is not what the job published.
    compare.reply(b, facts(650, 5, "bb"));
    assert_eq!(
        failure(&compare),
        "Studio did not read clip.y4m and clip.ivf. The file of side B is not the file its \
         encode job published."
    );

    let [_, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    let unreadable = Event::CompareFailed {
        file: None,
        code: AnalysisFailure::Io,
        message: "Cannot open the file.".into(),
    };
    compare.reply(b, unreadable);
    assert_eq!(
        failure(&compare),
        "Studio did not read clip.y4m and clip.ivf. The engine cannot read side B. Cannot open \
         the file."
    );
    let [a, _] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    let refused = Event::Error {
        code: ErrorCode::Busy,
        message: "The inspection queue is full.".into(),
    };
    compare.reply(a, refused);
    assert!(
        failure(&compare).starts_with(
            "Studio did not read clip.y4m and clip.ivf. The engine refused the request."
        )
    );
    // A failed pair is still what the journal records.
    assert!(compare.saved().is_some());
}

#[test]
fn picked_files_wait_for_both_sides_and_keep_only_verified_jobs() {
    let mut compare = Compare::default();
    assert_eq!(
        compare.pick(Side::B, stream("two.ivf", Some(job(5, 600)))),
        [Effect::Stop]
    );
    assert!(matches!(compare.status(), Status::Empty((None, Some(_)))));
    assert_eq!(compare.saved(), None);
    let [a, b] = requests(&compare.pick(Side::A, stream("one.ivf", Some(job(5, 500)))));
    // Two encodes of one source: the job's frame order aligns them.
    assert_eq!(
        compare.status().setup().map(|setup| setup.basis),
        Some(AlignmentBasis::Provenance)
    );
    compare.reply(a, facts(500, 5, "aa"));
    // Side B was replaced after its job: it keeps no settings.
    compare.reply(b, facts(600, 4, "bb"));
    let session = ready(&compare);
    assert!(session.setup.encode(Side::A).is_some());
    assert_eq!(session.setup.encode(Side::B), None);
    assert_eq!(session.setup.basis, AlignmentBasis::Timestamps);
    assert_eq!(
        compare.notice(),
        Some(
            "The file of side B is not the file that its encode job published. Studio does not use the settings of that job."
        )
    );

    // A new side B keeps side A and the accepted pair until both are read.
    let effects = compare.pick(Side::B, stream("three.obu", None));
    let [a, b] = requests(&effects);
    assert_eq!(compare.kind(), Some(OperationKind::ReplaceB));
    assert!(
        compare.notice().is_some(),
        "the notice of the accepted pair"
    );
    compare.reply(a, facts(500, 5, "aa"));
    let second = compare.reply(b, facts(900, 7, "cc"));
    assert_eq!(
        read_end(&confirm(&mut compare, &second, facts(500, 5, "aa"))),
        (names(&["one.ivf", "three.obu"]), names(&[]))
    );
    assert_eq!(compare.notice(), None);
    let session = ready(&compare);
    assert_eq!(
        session.setup.b.path,
        WirePath::Utf8("/media/three.obu".into())
    );
    assert_eq!(
        session
            .alignment()
            .map(|m| (m.matched(), m.unmatched(Side::B))),
        Ok((5, 2))
    );

    assert_eq!(compare.close(), [Effect::Stop]);
    assert!(matches!(compare.status(), Status::Empty((None, None))));
    assert_eq!(compare.saved(), None);
}

#[test]
fn a_restored_pair_keeps_its_policy_and_reports_a_changed_identity() -> serde_json::Result<()> {
    let mut compare = Compare::default();
    let [a, b] = requests(
        &compare
            .pick(Side::A, stream("one.ivf", None))
            .into_iter()
            .chain(compare.pick(Side::B, stream("two.ivf", None)))
            .filter(|effect| matches!(effect, Effect::Read(_)))
            .collect::<Vec<_>>(),
    );
    compare.reply(a, facts(500, 5, "aa"));
    compare.reply(b, facts(600, 5, "bb"));
    // Session edits: they change the saved policy and the evidence identity.
    let before = ready(&compare).identity();
    compare.set_basis(AlignmentBasis::AssumedOffset { offset: -1 });
    compare.set_grain(GrainPolicy::Skip);
    assert!(compare.take_dirty());
    assert_ne!(ready(&compare).identity(), before);
    let saved = compare.saved();
    let stored = serde_json::to_string(&saved)?;
    let restored: Option<SavedComparison> = serde_json::from_str(&stored)?;
    assert_eq!(restored, saved);
    assert!(restored.as_ref().is_some_and(SavedComparison::is_native));

    for (sha, changed) in [("bb", false), ("cc", true)] {
        let mut again = Compare::restored(restored.clone());
        assert!(!again.reading());
        assert_eq!(again.saved(), saved, "nothing is lost before the read");
        let [a, b] = requests(&again.read_saved());
        assert_eq!(again.read_saved(), [], "one read");
        again.reply(a, facts(500, 5, "aa"));
        again.reply(b, facts(600, 5, sha));
        let session = ready(&again);
        assert_eq!(
            session.setup.basis,
            AlignmentBasis::AssumedOffset { offset: -1 }
        );
        assert_eq!(session.setup.grain, GrainPolicy::Skip);
        assert_eq!(again.notice().is_some(), changed, "{sha}");
        assert_eq!(again.saved() == saved, !changed);
    }
    Ok(())
}

#[test]
fn a_lost_engine_fails_the_read_once() {
    let mut compare = Compare::default();
    assert_eq!(compare.interrupted("exit status: 1"), []);
    let _ = compare.pair_encode(stream("clip.ivf", Some(job(5, 700))));
    assert_eq!(compare.interrupted("exit status: 1"), [Effect::Stop]);
    assert_eq!(
        failure(&compare),
        "The engine stopped before it read clip.y4m and clip.ivf. exit status: 1"
    );
    assert_eq!(compare.interrupted("again"), []);
    // A source without a job cannot be asked for.
    let mut orphan = Compare::default();
    assert_eq!(orphan.pair_encode(stream("clip.ivf", None)), [Effect::Stop]);
    assert_eq!(
        failure(&orphan),
        "Studio did not read clip.ivf. Side B has no recorded encode job. Studio cannot identify \
         its source."
    );
    assert_eq!(crate::present::compare::job(&orphan).0, "clip.ivf");
}

/// The engine reads the sides one after the other. The progress is that of
/// the stream under way. A side that is read, a stale request and a pair
/// that is ready show none. A check shows the progress of its read.
#[test]
fn the_progress_is_that_of_the_stream_under_way() {
    let progress = |read, total| Event::CompareProgress { read, total };
    let under_way = |side, read, total| Some(ReadProgress { side, read, total });
    let mut compare = Compare::default();
    let stale = requests(&compare.pair_encode(stream("other.ivf", Some(job(5, 700)))));
    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    assert_eq!(compare.progress(), None);
    assert_eq!(compare.reply(stale[1], progress(1, 2)), []);
    assert_eq!(compare.progress(), None);
    // The source is probed and sends no progress.
    assert_eq!(compare.reply(a, facts(9_000, 5, "aa")), []);
    assert!(compare.take_dirty());
    assert_eq!(compare.reply(b, progress(100, 700)), []);
    assert!(compare.take_dirty(), "the workspace shows each progress");
    assert_eq!(compare.progress(), under_way(Side::B, 100, 700));
    assert_eq!(compare.reply(b, progress(400, 700)), []);
    assert_eq!(compare.progress(), under_way(Side::B, 400, 700));
    // Jobs and the workspace say it in words. The Jobs bar has the share.
    let text = "Side B: 400 bytes of 700 bytes read.";
    assert_eq!(crate::present::compare::view(&compare).progress, text);
    let line = crate::jobs::comparison(&compare).map(|job| crate::present::jobs::line(&job));
    assert_eq!(
        line.as_ref()
            .map(|line| (line.detail.as_str(), line.fraction)),
        Some((
            "Studio reads clip.y4m and clip.ivf. It decodes each stream once. Side B: 400 bytes of 700 bytes read.",
            Some(400.0 / 700.0)
        ))
    );
    assert_eq!(
        read_end(&compare.reply(b, facts(700, 5, "bb"))),
        (names(&["clip.y4m", "clip.ivf"]), names(&[]))
    );
    assert_eq!(crate::present::compare::view(&compare).progress, "");
    assert_eq!(compare.progress(), None);

    // The check reads both files again while the pair stays shown.
    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    assert!(compare.checking());
    compare.reply(a, facts(9_000, 5, "aa"));
    compare.reply(b, progress(350, 700));
    assert_eq!(compare.progress(), under_way(Side::B, 350, 700));
    let line = crate::jobs::comparison(&compare).map(|job| crate::present::jobs::line(&job));
    assert_eq!(
        line.map(|line| line.detail),
        Some(
            "Studio reads clip.y4m and clip.ivf again to check that they did not change. Side B: 350 bytes of 700 bytes read."
                .to_owned()
        )
    );
    compare.reply(b, facts(700, 5, "bb"));
    assert_eq!(compare.progress(), None);
}

#[test]
fn a_reference_import_supersedes_a_recheck_and_keeps_the_verified_pair_on_failure() {
    let mut compare = Compare::default();
    let result = stream("clip.ivf", Some(job(5, 700)));
    let [a, b] = requests(&compare.pair_encode(result.clone()));
    compare.reply(a, facts(9_000, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"));
    compare.set_basis(AlignmentBasis::AssumedOffset { offset: 1 });
    compare.set_grain(GrainPolicy::Skip);
    let verified = ready(&compare).clone();
    let saved = compare.saved();

    let [stale_a, stale_b] = requests(&compare.pair_encode(result));
    assert!(compare.checking());
    assert_eq!(compare.reply(stale_a, facts(9_000, 5, "aa")), []);

    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [a, _] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    assert!(compare.importing() && !compare.checking());
    // The superseded recheck would have rejected this changed result.
    assert_eq!(compare.reply(stale_b, facts(700, 5, "cc")), []);
    assert_eq!(ready(&compare), &verified);
    assert_eq!(compare.saved(), saved);
    assert_eq!(
        compare.reply(
            a,
            Event::CompareProgress {
                read: 100,
                total: 400,
            },
        ),
        []
    );
    let line = crate::jobs::comparison(&compare).map(|job| crate::present::jobs::line(&job));
    assert_eq!(
        line.as_ref()
            .map(|line| (line.detail.as_str(), line.fraction)),
        Some((
            "Studio reads the reference reference.y4m and side B clip.ivf to import the reference. Side A: 100 bytes of 400 bytes read.",
            Some(0.25)
        ))
    );

    assert_eq!(
        compare.reply(
            a,
            Event::CompareFailed {
                file: None,
                code: AnalysisFailure::Unsupported,
                message: "The reference is truncated.".into(),
            },
        ),
        [Effect::Stop]
    );
    assert!(!compare.reading());
    assert_eq!(ready(&compare), &verified);
    assert_eq!(compare.saved(), saved);
    assert_eq!(
        compare.outcome(),
        Some("Studio stopped the check of clip.y4m and clip.ivf to start another read.")
    );
    assert_eq!(
        compare.reference_draft().map(|(_, error)| error),
        Some(
            "Studio did not import the reference reference.y4m. The engine cannot read side A. \
             The reference is truncated."
        )
    );
}

#[test]
fn an_interrupted_or_cancelled_import_restores_the_verified_pair_at_each_read() {
    let mut compare = Compare::default();
    let result = stream("clip.ivf", Some(job(5, 700)));
    let [a, b] = requests(&compare.pair_encode(result.clone()));
    compare.reply(a, facts(9_000, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"));
    compare.set_basis(AlignmentBasis::AssumedOffset { offset: 1 });
    let accepted = compare.saved();

    for confirm in [false, true] {
        for cancel in [false, true] {
            let _ = requests(&compare.pair_encode(result.clone()));
            assert!(compare.checking());
            compare.set_reference_draft(Some(WirePath::Utf8("/media/new.y4m".into())));
            let request = compare.import_reference(false, GrainPolicy::Skip, "");
            let [a, b] = requests(&request);
            assert_eq!(compare.reply(a, facts(500, 5, "cc")), []);
            let last_request = if confirm {
                let confirmation = compare.reply(b, facts(700, 5, "bb"));
                let [Effect::Read(next)] = confirmation.as_slice() else {
                    unreachable!("{confirmation:?}");
                };
                let [(request, DescribeInput::Reference { .. })] = next.as_slice() else {
                    unreachable!("{next:?}");
                };
                // The old batch cannot change the pending confirmation.
                assert_eq!(compare.reply(a, facts(500, 5, "dd")), []);
                assert_eq!(compare.reply(b, facts(700, 5, "dd")), []);
                *request
            } else {
                b
            };
            assert!(compare.reading() && compare.importing());
            assert_eq!(compare.saved(), accepted);
            let (effects, error) = if cancel {
                (
                    compare.stop_by_user(),
                    "You stopped the import of the reference new.y4m.",
                )
            } else {
                (
                    compare.interrupted("exit status: 1"),
                    "The engine stopped during the import of the reference new.y4m. exit status: 1",
                )
            };
            assert_eq!(effects, [Effect::Stop]);
            assert_eq!(
                compare.reference_draft().map(|(_, error)| error),
                Some(error)
            );
            assert!(!compare.reading() && !compare.importing());
            assert_eq!(
                compare.outcome(),
                Some("Studio stopped the check of clip.y4m and clip.ivf to start another read.")
            );
            assert_eq!(compare.reply(last_request, facts(500, 5, "cc")), []);
            assert_eq!(compare.saved(), accepted);
        }
    }
}

#[test]
fn choosing_b_keeps_an_unsubmitted_draft_and_reads_the_selected_av2_pair() {
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("left.ivf", None));
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [a, b] = requests(&compare.pick(Side::B, stream("right.ivf", None)));
    assert!(compare.reference_draft().is_some());
    assert_eq!(compare.kind(), Some(OperationKind::NewPair));
    compare.reply(a, facts(500, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"));
    assert!(matches!(ready(&compare).setup.a, Reference::Stream(_)));
    assert!(compare.reference_draft().is_some());
    // Cancel with no read running closes only the setup.
    assert_eq!(compare.cancel_reference(), []);
    assert!(compare.reference_draft().is_none());
    assert!(matches!(ready(&compare).setup.a, Reference::Stream(_)));
}

#[test]
fn a_refused_layout_leaves_no_earlier_layout_for_the_b_pick() {
    let layout = include_str!("../../../../tests/fixtures/c01-reference-layout/layout-8bit.json");
    for refused in ["{", &" ".repeat(8193)] {
        let mut compare = Compare::default();
        compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.yuv".into())));
        assert_eq!(
            compare.import_reference(true, GrainPolicy::Skip, layout),
            []
        );
        assert!(compare.waiting_for_b());
        assert_eq!(
            compare.import_reference(true, GrainPolicy::Skip, refused),
            []
        );
        assert!(!compare.waiting_for_b());
        assert!(
            compare
                .reference_draft()
                .is_some_and(|(_, error)| !error.is_empty())
        );
        assert_eq!(compare.pick(Side::B, stream("clip.obu", None)), []);
        assert!(!compare.importing());
        // The B pick waits for a layout that Studio accepts.
        let [_, _] = requests(&compare.import_reference(true, GrainPolicy::Skip, layout));
        assert!(compare.importing());
    }
}

#[test]
fn cancelling_the_first_reference_import_keeps_b_for_retry() {
    let mut compare = Compare::default();
    let result = stream("clip.ivf", None);
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    compare.import_reference(false, GrainPolicy::Skip, "");
    assert!(!compare.importing());
    assert!(compare.reference_draft().is_some());
    let [a, b] = requests(&compare.pick(Side::B, result.clone()));
    assert!(matches!(compare.status(), Status::Reading(_)));
    assert_eq!(compare.saved(), None);
    assert!(compare.importing());
    assert_eq!(compare.reply(a, facts(500, 5, "aa")), []);

    assert_eq!(compare.cancel_reference(), [Effect::Stop]);
    assert!(!compare.importing());
    assert!(matches!(
        compare.status(),
        Status::Empty((None, Some(input))) if *input == result
    ));
    assert_eq!(compare.saved(), None);
    assert_eq!(compare.reply(b, facts(700, 5, "bb")), []);
    // The stop keeps the setup and says that the import stopped.
    assert_eq!(
        compare.reference_draft(),
        Some((
            &WirePath::Utf8("/media/reference.y4m".into()),
            "You stopped the import of the reference reference.y4m."
        ))
    );

    for changed in [true, false] {
        let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
        assert!(compare.importing());
        assert_eq!(compare.reply(a, facts(500, 5, "aa")), []);
        let confirm = compare.reply(b, facts(700, 5, "bb"));
        let [Effect::Read(next)] = confirm.as_slice() else {
            unreachable!("{confirm:?}");
        };
        let [(request, DescribeInput::Reference { .. })] = next.as_slice() else {
            unreachable!("{next:?}");
        };
        assert!(compare.importing());
        assert_eq!(compare.saved(), None);
        let hash = if changed { "cc" } else { "aa" };
        let ended = if changed {
            (names(&[]), names(&["reference.y4m"]))
        } else {
            (names(&["reference.y4m", "clip.ivf"]), names(&[]))
        };
        assert_eq!(
            read_end(&compare.reply(*request, facts(500, 5, hash))),
            ended
        );
        if changed {
            assert_eq!(
                compare.reference_draft().map(|(_, error)| error),
                Some("The reference reference.y4m changed during the import. Select it again.")
            );
            assert_eq!(compare.saved(), None);
        } else {
            assert_eq!(compare.notice(), None);
            let saved = compare.saved();
            assert!(saved.as_ref().is_some_and(|saved| saved.identity.is_some()));

            // Keep the accepted reference while Studio reads it again, including
            // when the reference no longer opens.
            let mut restored = Compare::restored(saved.clone());
            assert_eq!(restored.saved(), saved);
            let [a, _] = requests(&restored.read_saved());
            assert_eq!(restored.saved(), saved);
            assert_eq!(
                restored.reply(
                    a,
                    Event::CompareFailed {
                        file: None,
                        code: AnalysisFailure::Unsupported,
                        message: "The reference is truncated.".into(),
                    },
                ),
                [Effect::Stop]
            );
            let failed = failure(&restored).to_owned();
            for cancel in [false, true] {
                restored.set_reference_draft(Some(WirePath::Utf8("/media/new.y4m".into())));
                let [_, b] = requests(&restored.import_reference(false, GrainPolicy::Apply, ""));
                assert_eq!(failure(&restored), failed);
                assert_eq!(restored.saved(), saved);
                assert!(crate::jobs::comparison(&restored).is_some_and(|job| job.can_cancel()));
                if cancel {
                    restored.cancel_reference();
                } else {
                    restored.reply(b, facts(700, 5, "dd"));
                    assert!(!restored.reading());
                }
                assert_eq!(failure(&restored), failed);
                assert_eq!(restored.saved(), saved);
            }
            let [a, _] = requests(&restored.pick(Side::B, stream("replacement.obu", None)));
            assert_eq!(
                read_end(&restored.reply(a, facts(500, 5, "cc"))),
                (names(&[]), names(&["reference.y4m"]))
            );
            assert_eq!(failure(&restored), failed);
            assert_eq!(restored.saved(), saved);
        }
    }
}

/// The facts of a stream that declares `points`.
fn layered(len: u64, outputs: u64, sha: &str, points: &[LayerDecodeSelection]) -> Event {
    let Event::CompareDescribed {
        codec_revision,
        mut facts,
    } = facts(len, outputs, sha)
    else {
        unreachable!()
    };
    facts.operating_points = points.to_vec();
    Event::CompareDescribed {
        codec_revision,
        facts,
    }
}

/// Another operating point reads only its side again. The other side keeps
/// its facts. The identity of the new session names the selection, so the
/// results of the old one do not apply. A point that the stream does not
/// declare, the selection in use and the source change nothing.
#[test]
fn another_operating_point_reads_its_side_again() {
    use studio_domain::layers::LayerScope;

    let point = |set, point| LayerDecodeSelection::OperatingPoint {
        scope: LayerScope::Global,
        set,
        point,
    };
    let declared = [point(0, 0), point(0, 1)];
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("one.obu", None));
    let [a, b] = requests(&compare.pick(Side::B, stream("two.obu", None)));
    // Nothing is read yet: there is no list to choose from.
    assert_eq!(compare.select(Side::B, declared[1]), []);
    compare.reply(a, layered(500, 12, "aa", &declared));
    compare.reply(b, layered(600, 12, "bb", &declared));
    let before = ready(&compare).clone();

    let view = crate::present::compare::view(&compare);
    assert_eq!(
        view.b.points,
        [
            "Stream default",
            "Global scope · Set 0, point 0",
            "Global scope · Set 0, point 1"
        ]
    );
    assert_eq!((view.b.point, view.b.can_choose_point), (0, true));
    assert_eq!(view.b.point_reason, "");
    assert_eq!(
        crate::present::compare::point_at(&compare, Side::B, 2),
        Some(declared[1])
    );

    assert_eq!(compare.select(Side::B, LayerDecodeSelection::Default), []);
    assert_eq!(compare.select(Side::B, point(5, 0)), [], "not declared");
    let effects = compare.select(Side::B, declared[1]);
    let sent = match effects.as_slice() {
        [Effect::Read(sent)] => sent.clone(),
        other => unreachable!("{other:?}"),
    };
    assert!(matches!(
        sent.as_slice(),
        [(_, DescribeInput::Stream { selection, .. })] if *selection == declared[1]
    ));
    assert_eq!(compare.kind(), Some(OperationKind::OperatingPoint(Side::B)));
    assert_eq!(
        crate::present::compare::view(&compare).message,
        "Studio reads side B two.obu again at the selected operating point."
    );
    // The accepted pair stays shown until the read succeeds.
    assert_eq!(ready(&compare), &before);
    assert!(
        !crate::present::compare::view(&compare)
            .b
            .lines
            .contains(&"Operating point: Global scope · Set 0, point 1".to_owned())
    );
    // The answer for side B completes the session.
    assert_eq!(
        read_end(&compare.reply(sent[0].0, layered(600, 6, "bb", &declared))),
        (names(&["two.obu"]), names(&[]))
    );
    let after = ready(&compare);
    assert_eq!(after.setup.b.selection, declared[1]);
    assert_eq!(after.a, before.a);
    assert_eq!(after.outputs(Side::B), 6);
    assert_ne!(after.identity(), before.identity());
    assert_eq!(compare.notice(), None, "not a changed file");
    let view = crate::present::compare::view(&compare);
    assert_eq!(view.b.point, 2);
    assert!(
        view.summary
            .contains("  Operating point: Global scope · Set 0, point 1\n"),
        "{}",
        view.summary
    );
    assert_eq!(
        compare.saved().map(|saved| saved.setup.b.selection),
        Some(declared[1])
    );

    // One declared point: the control is shown but disabled, with a reason.
    // No declared point: no control.
    compare.close();
    compare.pick(Side::A, stream("one.obu", None));
    let [a, b] = requests(&compare.pick(Side::B, stream("two.obu", None)));
    compare.reply(a, layered(500, 12, "aa", &declared[..1]));
    compare.reply(b, layered(600, 12, "bb", &[]));
    let view = crate::present::compare::view(&compare);
    assert_eq!(view.a.points.len(), 2);
    assert!(!view.a.can_choose_point);
    assert_eq!(
        view.a.point_reason,
        "The stream declares one operating point. The default decodes it too."
    );
    assert!(view.b.points.is_empty() && view.b.point_reason.is_empty());
    assert_eq!(compare.select(Side::A, declared[1]), []);

    // The source of an encode has no operating point.
    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    compare.reply(a, facts(9_000, 5, "aa"));
    compare.reply(b, layered(700, 5, "bb", &declared));
    assert_eq!(compare.select(Side::A, declared[1]), []);
    assert_eq!(
        crate::present::compare::view(&compare).a.points,
        [] as [String; 0]
    );
}

#[test]
fn a_reference_pair_stays_saved_until_an_operating_point_read_succeeds() {
    let points = fixture_points();
    let mut compare = Compare::default();
    compare.pick(Side::B, stream("clip.obu", None));
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.yuv".into())));
    let [a, b] = requests(&compare.import_reference(
        true,
        GrainPolicy::Skip,
        include_str!("../../../../tests/fixtures/c01-reference-layout/layout-8bit.json"),
    ));
    assert_eq!(compare.saved(), None);
    compare.reply(a, facts(18_432, 4, "aa"));
    let confirm = compare.reply(b, layered(600, 4, "bb", &points));
    let [Effect::Read(sent)] = confirm.as_slice() else {
        unreachable!("{confirm:?}");
    };
    assert_eq!(compare.saved(), None);
    compare.reply(sent[0].0, facts(18_432, 4, "aa"));
    compare.set_basis(AlignmentBasis::AssumedOffset { offset: 1 });
    compare.set_grain(GrainPolicy::Skip);
    let accepted = ready(&compare).clone();
    let saved = compare.saved();
    assert!(saved.as_ref().is_some_and(|saved| saved.identity.is_some()));

    for stop in [Compare::stop_by_user, |compare: &mut Compare| {
        compare.interrupted("The worker exited.")
    }] {
        let effects = compare.select(Side::B, points[1]);
        let [Effect::Read(sent)] = effects.as_slice() else {
            unreachable!("{effects:?}");
        };
        assert_eq!(compare.kind(), Some(OperationKind::OperatingPoint(Side::B)));
        assert_eq!(
            crate::present::compare::view(&compare).message,
            "Studio reads side B clip.obu at the selected operating point and reads side A \
             reference.yuv again."
        );
        assert_eq!(ready(&compare), &accepted);
        assert_eq!(compare.saved(), saved);
        let mut recovered = Compare::restored(compare.saved());
        let [a, b] = requests(&recovered.read_saved());
        recovered.reply(a, facts(18_432, 4, "aa"));
        recovered.reply(b, layered(600, 4, "bb", &points));
        assert_eq!(ready(&recovered), &accepted);

        assert_eq!(stop(&mut compare), [Effect::Stop]);
        assert!(compare.outcome().is_some());
        assert_eq!(compare.reply(sent[0].0, layered(600, 3, "bb", &points)), []);
        assert_eq!(ready(&compare), &accepted);
        assert_eq!(compare.saved(), saved);
    }

    // A file that changed refuses the read and is reported to the record
    // of changed files. A read of the same files verifies them.
    // Each refusal names the read and its file.
    let digest = "Studio did not read side B clip.obu at the selected operating point. Side B does \
                  not match its accepted digest.";
    let changed = "Side A reference.yuv changed. Import the reference again.";
    for (a_hash, b_hash, refusal) in [
        ("cc", "bb", changed),
        ("aa", "dd", digest),
        ("aa", "bb", ""),
    ] {
        let effects = compare.select(Side::B, points[1]);
        let [Effect::Read(sent)] = effects.as_slice() else {
            unreachable!("{effects:?}");
        };
        let [(request, DescribeInput::Stream { selection, .. })] = sent.as_slice() else {
            unreachable!("{sent:?}");
        };
        assert_eq!(*selection, points[1]);
        let confirm = compare.reply(*request, layered(600, 3, b_hash, &points));
        if b_hash == "bb" {
            let [Effect::Read(sent)] = confirm.as_slice() else {
                unreachable!("{confirm:?}");
            };
            let [(request, DescribeInput::Reference { .. })] = sent.as_slice() else {
                unreachable!("{sent:?}");
            };
            assert_eq!(compare.saved(), saved);
            let ended = if refusal.is_empty() {
                (names(&["reference.yuv", "clip.obu"]), names(&[]))
            } else {
                (names(&[]), names(&["reference.yuv"]))
            };
            assert_eq!(
                read_end(&compare.reply(*request, facts(18_432, 4, a_hash))),
                ended
            );
        } else {
            assert_eq!(read_end(&confirm), (names(&[]), names(&["clip.obu"])));
        }
        assert!(!compare.reading());
        if !refusal.is_empty() {
            let outcome = compare.outcome().unwrap_or_default();
            assert!(outcome.starts_with(refusal), "{outcome}");
            assert_eq!(ready(&compare), &accepted);
            assert_eq!(compare.saved(), saved);
        }
    }
    let updated = ready(&compare);
    assert_eq!(updated.setup.b.selection, points[1]);
    assert_eq!(updated.setup.a, accepted.setup.a);
    assert_eq!(updated.setup.basis, accepted.setup.basis);
    assert_eq!(updated.setup.grain, accepted.setup.grain);
    assert_eq!(compare.notice(), None);
    assert_ne!(compare.saved(), saved);
}

#[test]
fn a_failed_change_during_a_restore_keeps_the_saved_comparison() {
    let mut compare = Compare::default();
    compare.pick(Side::B, stream("clip.obu", None));
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "aa"));
    let confirm = compare.reply(b, facts(600, 5, "bb"));
    let [Effect::Read(sent)] = confirm.as_slice() else {
        unreachable!("{confirm:?}");
    };
    compare.reply(sent[0].0, facts(500, 5, "aa"));
    let saved = compare.saved();
    assert!(saved.as_ref().is_some_and(|saved| saved.identity.is_some()));

    for (replace_b, stop) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut restored = Compare::restored(saved.clone());
        let [restore_a, _] = requests(&restored.read_saved());
        let change = if replace_b {
            restored.pick(Side::B, stream("new.obu", None))
        } else {
            restored.set_reference_draft(Some(WirePath::Utf8("/media/new.y4m".into())));
            restored.import_reference(false, GrainPolicy::Skip, "")
        };
        let [a, _] = requests(&change);
        assert_eq!(restored.saved(), saved);
        let effects = if stop {
            restored.stop_by_user()
        } else {
            restored.reply(
                a,
                Event::CompareFailed {
                    file: None,
                    code: AnalysisFailure::Unsupported,
                    message: "The file is truncated.".into(),
                },
            )
        };
        assert_eq!(effects, [Effect::Stop]);
        assert!(!restored.reading());
        assert!(matches!(restored.status(), Status::Reading(_)));
        assert_eq!(restored.saved(), saved);
        // The end message of the change: a side B read has an outcome, an
        // import has the error of its setup.
        let ended = |compare: &Compare| {
            let error = compare.reference_draft().map(|(_, error)| error.to_owned());
            (compare.outcome().map(str::to_owned), error)
        };
        let message = ended(&restored);
        assert!(if replace_b {
            message.0.is_some()
        } else {
            message.1.as_deref().is_some_and(|e| !e.is_empty())
        });
        // The worker of the interrupted restore has stopped.
        assert_eq!(restored.reply(restore_a, facts(500, 5, "aa")), []);
        // Studio reads the restored pair again. The end message of the
        // change stays until the user acts.
        let [a, b] = requests(&restored.read_saved());
        assert_eq!(ended(&restored), message);
        restored.reply(a, facts(500, 5, "aa"));
        assert_eq!(
            read_end(&restored.reply(b, facts(600, 5, "bb"))),
            (names(&["reference.y4m", "clip.obu"]), names(&[]))
        );
        // The retry made the pair ready. A failed restore would also keep it.
        assert_eq!(
            ready(&restored).identity(),
            saved.as_ref().and_then(|saved| saved.identity.clone())
        );
        assert_eq!(restored.saved(), saved);
        assert_eq!(ended(&restored), message);
    }
}

/// A pair of an imported Y4M reference and `old.obu` that Studio accepted.
pub(crate) fn imported_reference_pair() -> Compare {
    let mut compare = Compare::default();
    compare.pick(Side::B, stream("old.obu", None));
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "aa"));
    let confirmation = compare.reply(b, facts(600, 5, "bb"));
    let [Effect::Read(sent)] = confirmation.as_slice() else {
        unreachable!("{confirmation:?}");
    };
    compare.reply(sent[0].0, facts(500, 5, "aa"));
    compare
}

/// Starts Compare with Source for `clip.ivf` at tick `ticket`: a new pair,
/// or a check when the pair is accepted. Gives the two requests.
pub(crate) fn start_encode_read(compare: &mut Compare, ticket: u64) -> [u64; 2] {
    let sent = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    compare.read_started(ticket);
    sent
}

/// Answers the requests of `start_encode_read` with the same files.
pub(crate) fn finish_encode_read(compare: &mut Compare, [a, b]: [u64; 2]) -> Vec<Effect> {
    compare.reply(a, facts(9_000, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"))
}

/// Imports the reference of `imported_reference_pair` again and reads the
/// same files. `ticket` is the tick of the record of changed files that the
/// session gives at the first read. Gives the effects of the end of the import.
pub(crate) fn import_again(compare: &mut Compare, ticket: u64) -> Vec<Effect> {
    import_reference_as(compare, "reference.y4m", "aa", "bb", ticket)
}

/// Starts the import of `import_again` and answers its first round. Gives
/// the effects that ask for the second read of side A.
pub(crate) fn begin_import_again(compare: &mut Compare, ticket: u64) -> Vec<Effect> {
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [request_a, request_b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.read_started(ticket);
    compare.reply(request_a, facts(500, 5, "aa"));
    compare.reply(request_b, facts(600, 5, "bb"))
}

/// Starts the import of `import_again`. The engine reads side A and then
/// finds that side B changed. Gives the effects of the failure.
pub(crate) fn fail_import_again(compare: &mut Compare, ticket: u64) -> Vec<Effect> {
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [request_a, request_b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.read_started(ticket);
    compare.reply(request_a, facts(500, 5, "aa"));
    compare.reply(
        request_b,
        Event::CompareFailed {
            file: None,
            code: AnalysisFailure::SourceChanged,
            message: "The file changed.".into(),
        },
    )
}

/// Answers the second read of side A that `begin_import_again` asked for.
pub(crate) fn finish_import_again(compare: &mut Compare, effects: &[Effect]) -> Vec<Effect> {
    confirm(compare, effects, facts(500, 5, "aa"))
}

/// Imports `/media/{name}` with the digest `sha` as side A of a pair whose
/// side B is `old.obu`. Side B reads with the digest `b`. `ticket` is as
/// for `import_again`.
pub(crate) fn import_reference_as(
    compare: &mut Compare,
    name: &str,
    sha: &str,
    b: &str,
    ticket: u64,
) -> Vec<Effect> {
    compare.set_reference_draft(Some(WirePath::Utf8(format!("/media/{name}"))));
    let [request_a, request_b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.read_started(ticket);
    compare.reply(request_a, facts(500, 5, sha));
    let second = compare.reply(request_b, facts(600, 5, b));
    if b != "bb" {
        return second;
    }
    confirm(compare, &second, facts(500, 5, sha))
}

/// `import_again`, but the path of side B names the file `file` now: a
/// copy of the same bytes.
pub(crate) fn import_again_retargeted(
    compare: &mut Compare,
    file: &str,
    ticket: u64,
) -> Vec<Effect> {
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [request_a, request_b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.read_started(ticket);
    compare.reply(request_a, facts(500, 5, "aa"));
    let mut b = facts(600, 5, "bb");
    if let Event::CompareDescribed { facts, .. } = &mut b {
        facts.file = Some(WirePath::Utf8(file.into()));
    }
    let second = compare.reply(request_b, b);
    confirm(compare, &second, facts(500, 5, "aa"))
}

/// Replaces side B of `imported_reference_pair` with `name` and the digest
/// `sha`. Side A reads with the digest `a`. `ticket` is as for `import_again`.
pub(crate) fn replace_b_as(
    compare: &mut Compare,
    name: &str,
    sha: &str,
    a: &str,
    ticket: u64,
) -> Vec<Effect> {
    let [request_a, request_b] = requests(&compare.pick(Side::B, stream(name, None)));
    compare.read_started(ticket);
    let first = compare.reply(request_a, facts(500, 5, a));
    if a != "aa" {
        return first;
    }
    let second = compare.reply(request_b, facts(600, 5, sha));
    confirm(compare, &second, facts(500, 5, "aa"))
}

/// A replacement that finds the accepted files as they were read verifies
/// them, as a check does, also after a policy edit.
#[test]
fn a_replacement_with_the_same_files_verifies_them() {
    for edited in [false, true] {
        let mut compare = imported_reference_pair();
        if edited {
            compare.set_grain(GrainPolicy::Apply);
            compare.set_basis(AlignmentBasis::AssumedOffset { offset: 1 });
        }
        let saved = compare.saved();
        let both = (names(&["reference.y4m", "old.obu"]), names(&[]));
        assert_eq!(read_end(&import_again(&mut compare, 0)), both);
        assert_eq!(compare.saved(), saved);
        assert_eq!(compare.reference_draft(), None);
        let [a, b] = requests(&compare.pick(Side::B, stream("old.obu", None)));
        compare.reply(a, facts(500, 5, "aa"));
        let second = compare.reply(b, facts(600, 5, "bb"));
        assert_eq!(
            read_end(&confirm(&mut compare, &second, facts(500, 5, "aa"))),
            both
        );
        // A new side B starts with the default policy. The files stay.
        let files = |saved: Option<SavedComparison>| {
            saved
                .and_then(|saved| saved.identity)
                .map(|identity| (identity.codec_revision, identity.a, identity.b))
        };
        assert_eq!(files(compare.saved()), files(saved));
    }
}

/// A policy edit while a saved pair waits for its read changes no file.
/// The journal records the policy in the identity too, and the read of the
/// same files says nothing about a change.
#[test]
fn a_policy_edit_before_a_restore_is_not_a_changed_file() {
    let mut restored = Compare::restored(imported_reference_pair().saved());
    restored.set_grain(GrainPolicy::Apply);
    restored.set_basis(AlignmentBasis::AssumedOffset { offset: 1 });
    let recorded = restored.saved();
    assert!(
        recorded.as_ref().is_some_and(|saved| saved
            .identity
            .as_ref()
            .is_some_and(|identity| identity.grain == saved.setup.grain
                && identity.basis == saved.setup.basis))
    );
    let [a, b] = requests(&restored.read_saved());
    restored.reply(a, facts(500, 5, "aa"));
    assert_eq!(
        read_end(&restored.reply(b, facts(600, 5, "bb"))),
        (names(&["reference.y4m", "old.obu"]), names(&[]))
    );
    assert_eq!(restored.notice(), None);
    assert_eq!(restored.saved(), recorded);
    let pair = ready(&restored);
    assert_eq!(
        (pair.setup.grain, pair.setup.basis),
        (
            GrainPolicy::Apply,
            AlignmentBasis::AssumedOffset { offset: 1 }
        )
    );
}

#[test]
fn replacing_b_keeps_the_external_pair_until_verification_finishes() {
    let mut compare = imported_reference_pair();
    let saved = compare.saved();
    assert!(saved.is_some());
    compare.set_reference_draft(Some(WirePath::Utf8("/media/new.y4m".into())));
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "cc"));
    assert_eq!(
        read_end(&compare.reply(b, facts(600, 5, "dd"))),
        (names(&[]), names(&["old.obu"]))
    );
    assert!(
        compare
            .reference_draft()
            .is_some_and(|(_, error)| error.contains("Side B")
                && error.contains("close the comparison and choose both files again"))
    );
    assert_eq!(compare.saved(), saved);
    // B matches its accepted digest. The import verifies the files that it read.
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "cc"));
    let second = compare.reply(b, facts(600, 5, "bb"));
    assert_eq!(
        read_end(&confirm(&mut compare, &second, facts(500, 5, "cc"))),
        (names(&["new.y4m", "old.obu"]), names(&[]))
    );
    let imported = compare.saved().and_then(|imported| imported.identity);
    assert!(imported.as_ref().is_some_and(|imported| {
        imported
            .a
            .digest
            .as_ref()
            .is_some_and(|digest| digest.sha256 == "cc".repeat(32))
    }));
    assert_eq!(
        compare.reference_draft(),
        None,
        "a successful import closes the setup"
    );

    // The same for a new side B. Side A is read again in the second round.
    {
        let mut compare = imported_reference_pair();
        let original = compare.saved().and_then(|original| original.identity);
        let [a, b] = requests(&compare.pick(Side::B, stream("new.obu", None)));
        compare.reply(a, facts(500, 5, "aa"));
        let second = compare.reply(b, facts(600, 5, "dd"));
        assert_eq!(
            read_end(&confirm(&mut compare, &second, facts(500, 5, "aa"))),
            (names(&["reference.y4m", "new.obu"]), names(&[]))
        );
        assert_eq!(compare.outcome(), None);
        let replaced = compare.saved().and_then(|replaced| replaced.identity);
        assert!(replaced.as_ref().is_some_and(|replaced| {
            replaced.b.input
                == DescribeInput::Stream {
                    path: WirePath::Utf8("/media/new.obu".into()),
                    selection: LayerDecodeSelection::Default,
                }
                && replaced
                    .b
                    .digest
                    .as_ref()
                    .map(|digest| digest.sha256.as_str())
                    == Some("dd".repeat(32).as_str())
                && Some(&replaced.a) == original.as_ref().map(|original| &original.a)
        }));
    }
}

/// Each end of a side-B replacement names the read of the new side B. The
/// accepted pair stays.
#[test]
fn an_ended_side_b_replacement_names_the_new_side_b() {
    let mut compare = imported_reference_pair();
    let saved = compare.saved();
    assert!(saved.is_some());
    for ending in ["refused", "interrupted", "stopped"] {
        let [a, b] = requests(&compare.pick(Side::B, stream("new.obu", None)));
        assert_eq!(compare.saved(), saved);
        let line = crate::jobs::comparison(&compare).map(|job| crate::present::jobs::line(&job));
        assert!(line.as_ref().is_some_and(|line| line.detail
            == "Studio reads the new file new.obu for side B and reads side A reference.y4m again."
            && line.name == "reference.y4m and new.obu"
            && line.state == "Running"));
        assert!(crate::jobs::comparison(&compare).is_some_and(|job| job.can_cancel()));
        compare.reply(a, facts(500, 5, "aa"));
        let notice = match ending {
            "interrupted" => {
                compare.interrupted("The worker exited.");
                "The engine stopped before it read new.obu for side B. The worker exited."
            }
            "stopped" => {
                compare.stop_by_user();
                "You stopped the read of new.obu for side B."
            }
            _ => {
                compare.reply(
                    b,
                    Event::CompareFailed {
                        file: None,
                        code: AnalysisFailure::Unsupported,
                        message: "Invalid stream.".into(),
                    },
                );
                "Studio did not read new.obu for side B. The engine cannot read side B. Invalid stream."
            }
        };
        assert!(!compare.reading());
        assert_eq!(compare.outcome(), Some(notice));
        assert_eq!(compare.saved(), saved);
        // Jobs shows the kept pair and why the read of the new side B ended.
        let line = crate::jobs::comparison(&compare).map(|job| crate::present::jobs::line(&job));
        assert!(
            line.as_ref().is_some_and(|line| line.state == "Completed"
                && line.name == "reference.y4m and old.obu"
                && line.detail.starts_with("Read ")
                && line.detail.ends_with(&format!(" {notice}"))),
            "{line:?}"
        );
        assert_eq!(compare.reply(b, facts(600, 5, "cc")), []);
    }
    // Side A keeps its digest, but its second read does not match its first.
    let [a, b] = requests(&compare.pick(Side::B, stream("other.obu", None)));
    compare.reply(a, facts(500, 5, "aa"));
    let confirm = compare.reply(b, facts(600, 5, "ee"));
    let [Effect::Read(sent)] = confirm.as_slice() else {
        unreachable!("{confirm:?}")
    };
    assert_eq!(
        read_end(&compare.reply(sent[0].0, facts(500, 6, "aa"))),
        (names(&[]), names(&["reference.y4m"]))
    );
    assert_eq!(compare.saved(), saved);
    assert_eq!(
        compare.outcome(),
        Some("Side A reference.y4m changed. Import the reference again.")
    );
}

/// A changed file that a read of another input finds is not compared with
/// the file of the accepted pair on that side. A read of the same input is.
#[test]
fn a_changed_new_side_b_expects_no_file_of_the_accepted_pair() {
    let found = |effects: &[Effect]| -> Vec<Found> {
        effects
            .iter()
            .flat_map(|effect| match effect {
                Effect::Changed { files, .. } => files.clone(),
                _ => Vec::new(),
            })
            .collect()
    };
    let changed = |file: &str| Event::CompareFailed {
        file: Some(WirePath::Utf8(file.into())),
        code: AnalysisFailure::SourceChanged,
        message: "the file changed".into(),
    };
    let mut compare = imported_reference_pair();
    let [_, b] = requests(&compare.pick(Side::B, stream("new.obu", None)));
    assert_eq!(
        found(&compare.reply(b, changed("/real/new.obu"))),
        [Found {
            asked: WirePath::Utf8("/media/new.obu".into()),
            file: Some(WirePath::Utf8("/real/new.obu".into())),
            expected: None,
        }]
    );

    // A read of side A again expects the file of side A of the pair.
    let reference = WirePath::Utf8("/media/reference.y4m".into());
    let [a, _] = requests(&compare.pick(Side::B, stream("other.obu", None)));
    assert_eq!(
        found(&compare.reply(a, changed("/real/reference.y4m"))),
        [Found {
            asked: reference.clone(),
            file: Some(WirePath::Utf8("/real/reference.y4m".into())),
            expected: Some(reference),
        }]
    );
}

/// The import of a new reference finds a changed side B. A new pick of side B
/// keeps the reference draft, and the draft needs its own Import.
#[test]
fn correcting_side_b_keeps_the_reference_draft_without_importing_it() {
    let mut compare = Compare::default();
    compare.pick(Side::B, stream("old.obu", None));
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "aa"));
    let confirmation = compare.reply(b, facts(600, 5, "bb"));
    let [Effect::Read(sent)] = confirmation.as_slice() else {
        unreachable!("{confirmation:?}");
    };
    compare.reply(sent[0].0, facts(500, 5, "aa"));
    let accepted_a = compare
        .saved()
        .and_then(|saved| saved.identity)
        .map(|identity| identity.a);
    assert!(accepted_a.is_some());

    let draft = WirePath::Utf8("/media/new.yuv".into());
    compare.set_reference_draft(Some(draft.clone()));
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "cc"));
    assert_eq!(
        read_end(&compare.reply(b, facts(600, 5, "dd"))),
        (names(&[]), names(&["old.obu"]))
    );
    assert!(
        compare
            .reference_draft()
            .is_some_and(|(_, error)| error.contains("Side B"))
    );

    let _ = requests(&compare.pick(Side::B, stream("fixed.obu", None)));
    assert_eq!(compare.kind(), Some(OperationKind::ReplaceB));
    assert_eq!(compare.reference_draft(), Some((&draft, "")));
    // Stop Import in the open setup stops the B read and keeps the draft.
    assert_eq!(compare.cancel_reference(), [Effect::Stop]);
    assert!(!compare.reading());
    assert_eq!(compare.reference_draft(), Some((&draft, "")));
    assert_eq!(
        compare.outcome(),
        Some("You stopped the read of fixed.obu for side B.")
    );
    let [a, b] = requests(&compare.pick(Side::B, stream("fixed.obu", None)));
    compare.reply(a, facts(500, 5, "aa"));
    let confirmation = compare.reply(b, facts(600, 5, "ee"));
    let [Effect::Read(sent)] = confirmation.as_slice() else {
        unreachable!("{confirmation:?}");
    };
    assert_eq!(
        read_end(&compare.reply(sent[0].0, facts(500, 5, "aa"))),
        (names(&["reference.y4m", "fixed.obu"]), names(&[]))
    );
    // Side B is replaced. Side A is still the accepted reference, not the draft.
    let identity = compare.saved().and_then(|saved| saved.identity);
    assert_eq!(
        identity.as_ref().map(|identity| &identity.a),
        accepted_a.as_ref()
    );
    assert_eq!(
        identity.and_then(|identity| identity.b.digest.map(|digest| digest.sha256)),
        Some("ee".repeat(32))
    );
    assert_eq!(compare.reference_draft(), Some((&draft, "")));
    requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    assert!(compare.importing() && !(compare.kind() == Some(OperationKind::ReplaceB)));
}

/// Side B of a pair of AV2 streams changed, so a reference import refuses it.
/// A new pick of side B keeps the reference draft, and the draft needs its own Import.
#[test]
fn correcting_side_b_of_a_stream_pair_keeps_the_reference_draft() {
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("left.ivf", None));
    let [a, b] = requests(&compare.pick(Side::B, stream("right.ivf", None)));
    compare.reply(a, facts(500, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"));
    let draft = WirePath::Utf8("/media/reference.y4m".into());
    compare.set_reference_draft(Some(draft.clone()));
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(600, 5, "cc"));
    assert_eq!(
        read_end(&compare.reply(b, facts(700, 5, "dd"))),
        (names(&[]), names(&["right.ivf"]))
    );
    assert!(
        compare
            .reference_draft()
            .is_some_and(|(_, error)| error.contains("Side B"))
    );

    let [a, b] = requests(&compare.pick(Side::B, stream("fixed.ivf", None)));
    assert_eq!(compare.kind(), Some(OperationKind::ReplaceB));
    assert_eq!(compare.reference_draft(), Some((&draft, "")));
    compare.reply(a, facts(500, 5, "aa"));
    let second = compare.reply(b, facts(700, 5, "ee"));
    assert_eq!(
        read_end(&confirm(&mut compare, &second, facts(500, 5, "aa"))),
        (names(&["left.ivf", "fixed.ivf"]), names(&[]))
    );
    assert!(matches!(ready(&compare).setup.a, Reference::Stream(_)));
    assert_eq!(compare.reference_draft(), Some((&draft, "")));
    let [_, _] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    assert!(compare.importing());
}

/// The declared operating points and output counts of the AV2 conformance fixture
/// `syn-msdo-ops-random-access.obu` (`studio-engine/tests/preview/fixtures`):
/// 12 pictures at the stream default, 6 at global set 0, point 1. No Studio
/// encode declares more than one operating point, so a test job claims the
/// fixture as its published file.
fn fixture_points() -> [LayerDecodeSelection; 4] {
    use studio_domain::layers::LayerScope;

    let point = |scope, set, point| LayerDecodeSelection::OperatingPoint { scope, set, point };
    [
        point(LayerScope::Global, 0, 0),
        point(LayerScope::Global, 0, 1),
        point(LayerScope::Global, 1, 0),
        point(LayerScope::Extended { id: 3 }, 2, 0),
    ]
}

/// A job that recorded the fixture as its published file: the digest of
/// `layered(700, _, "bb", _)` and the 12 pictures of the stream default.
fn fixture_job() -> EncodeProvenance {
    EncodeProvenance {
        file: Some(studio_domain::job::PublishedFile {
            fingerprint: fingerprint(700),
            file_id: None,
            digest: SourceDigest {
                sha256: "bb".repeat(32),
                bytes: 700,
            },
        }),
        ..job(12, 700)
    }
}

#[test]
fn an_unreadable_published_output_invalidates_the_trace_pair() {
    let mut compare = Compare::default();
    let setup = ComparisonSetup::new(
        Reference::Stream(stream("a.obu", Some(fixture_job()))),
        stream("b.obu", Some(fixture_job())),
    );
    let effects = compare.open_published(setup);
    let [_, b] = requests(&effects[1..]);
    let response = compare.reply(
        b,
        Event::CompareFailed {
            code: AnalysisFailure::Io,
            message: "Cannot open the file.".into(),
            file: None,
        },
    );
    assert!(response.iter().any(|e| matches!(e, Effect::Changed { .. })));
    assert!(matches!(compare.status(), Status::Failed { .. }));
}

#[test]
fn trace_comparison_requires_both_published_digests() {
    for changed in [Some(0), Some(1), None] {
        let mut compare = Compare::default();
        let setup = ComparisonSetup::new(
            Reference::Stream(stream("a.obu", Some(fixture_job()))),
            stream("b.obu", Some(fixture_job())),
        );
        let effects = compare.open_published(setup);
        let ids = requests(&effects[1..]);
        for (i, request) in ids.into_iter().enumerate() {
            let replaced = Some(i) == changed;
            let response =
                compare.reply(request, facts(700, 12, if replaced { "aa" } else { "bb" }));
            if replaced {
                assert!(response.iter().any(|e| matches!(e, Effect::Changed { .. })));
            }
        }
        if changed.is_some() {
            assert!(matches!(compare.status(), Status::Failed { message, .. }
                if message.contains("verified trace output")));
        } else {
            assert!(ready(&compare).setup.b.encode.is_some());
        }
    }
}

/// Another operating point of a result is the same published file. A
/// picked pair keeps the job of its result, and the job needs the picture
/// count of the job only at the stream default.
#[test]
fn another_operating_point_keeps_the_encode_job_of_a_result() {
    let points = fixture_points();
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("layers-a.obu", None));
    let [a, b] = requests(&compare.pick(Side::B, stream("clip.obu", Some(fixture_job()))));
    compare.reply(a, layered(600, 12, "aa", &points));
    compare.reply(b, layered(700, 12, "bb", &points));
    assert!(ready(&compare).setup.b.encode.is_some());

    let sent = match compare.select(Side::B, points[1]).as_slice() {
        [Effect::Read(sent)] => sent[0].0,
        other => unreachable!("{other:?}"),
    };
    compare.reply(sent, layered(700, 6, "bb", &points));
    let session = ready(&compare);
    assert_eq!(session.setup.b.selection, points[1]);
    assert_eq!(session.setup.b.encode.as_deref(), Some(&fixture_job()));
    assert_eq!(compare.notice(), None, "the job is not dropped");
    let view = crate::present::compare::view(&compare);
    for line in [
        "The content (SHA-256) matches the encode job.",
        "The selected operating point gives 6 pictures. The job encoded 12 pictures.",
    ] {
        assert!(view.b.lines.iter().any(|l| l == line), "{:?}", view.b.lines);
    }

    // The stream default must still give the pictures of the job.
    let sent = match compare
        .select(Side::B, LayerDecodeSelection::Default)
        .as_slice()
    {
        [Effect::Read(sent)] => sent[0].0,
        other => unreachable!("{other:?}"),
    };
    compare.reply(sent, layered(700, 6, "bb", &points));
    assert_eq!(ready(&compare).setup.b.encode, None);
    assert!(
        compare
            .notice()
            .is_some_and(|n| n.starts_with("The file of side B is not the file"))
    );
}

/// A job of an older engine recorded only the size of its file, so only the
/// size and the picture count of the stream default identify the file. At
/// the default, a picked pair keeps the job and says that only the size was
/// checked. At another operating point, the side is an independent stream
/// and Compare says why; a pair with the source, also a restored one,
/// cannot be made.
#[test]
fn an_older_job_is_kept_only_at_the_stream_default() {
    let points = fixture_points();
    let older = || stream("clip.obu", Some(job(12, 700)));
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("layers-a.obu", None));
    let [a, b] = requests(&compare.pick(Side::B, older()));
    compare.reply(a, layered(600, 12, "aa", &points));
    compare.reply(b, layered(700, 12, "bb", &points));
    assert_eq!(
        ready(&compare).setup.b.encode.as_deref(),
        Some(&job(12, 700))
    );
    assert_eq!(compare.notice(), None);
    let caution = "The size and the picture count match the encode job. The job recorded only \
                   the size of its file.";
    let view = crate::present::compare::view(&compare);
    assert!(
        view.b.lines.iter().any(|l| l == caution),
        "{:?}",
        view.b.lines
    );

    // The same size and the picture count of the job do not identify the
    // file at another operating point either.
    let sent = match compare.select(Side::B, points[1]).as_slice() {
        [Effect::Read(sent)] => sent[0].0,
        other => unreachable!("{other:?}"),
    };
    compare.reply(sent, layered(700, 12, "bb", &points));
    let session = ready(&compare);
    assert_eq!(session.setup.b.selection, points[1]);
    assert_eq!(session.setup.b.encode, None);
    assert_eq!(
        compare.notice(),
        Some(
            "Studio cannot check the file of an older encode job at another operating point. \
             Studio does not use the settings of the job of side B."
        )
    );
    let view = crate::present::compare::view(&compare);
    assert!(
        view.b
            .lines
            .iter()
            .any(|l| l == "Settings: not recorded. Studio does not infer settings from a stream."),
        "{:?}",
        view.b.lines
    );

    let refusal = "Side B comes from an older encode job. Studio cannot check the file of an \
                   older encode job at another operating point.";
    let [a, b] = requests(&compare.pair_encode(older()));
    compare.reply(a, facts(9_000, 12, "aa"));
    compare.reply(b, layered(700, 12, "bb", &points));
    let encoded = ready(&compare).clone();
    let sent = match compare.select(Side::B, points[1]).as_slice() {
        [Effect::Read(sent)] => sent[0].0,
        other => unreachable!("{other:?}"),
    };
    compare.reply(sent, layered(700, 12, "bb", &points));
    // The accepted pair stays at the stream default.
    assert_eq!(
        compare.outcome(),
        Some(
            format!(
                "Studio did not read side B clip.obu at the selected operating point. {refusal}"
            )
            .as_str()
        )
    );
    assert_eq!(ready(&compare), &encoded);

    let mut restored = Compare::restored(Some(SavedComparison {
        setup: ComparisonSetup::new(
            Reference::EncodeSource,
            StreamInput {
                selection: points[1],
                ..older()
            },
        ),
        identity: None,
        position: None,
        view: pictures::SavedView::default(),
    }));
    let [a, b] = requests(&restored.read_saved());
    restored.reply(a, facts(9_000, 12, "aa"));
    restored.reply(b, layered(700, 12, "bb", &points));
    assert_eq!(
        failure(&restored),
        format!("Studio cannot read the saved comparison of clip.y4m and clip.obu. {refusal}")
    );
}

/// Compare with Source on the shown result at another operating point
/// checks the pair at that point: the selection and the session stay. While
/// the check runs, the operating point lists are disabled with a reason, and
/// a choice changes nothing. The frame order of the job does not map the
/// pictures of another count.
#[test]
fn compare_with_source_keeps_the_operating_point_and_a_check_locks_it() {
    let points = fixture_points();
    let result = || stream("clip.obu", Some(fixture_job()));
    let mut compare = Compare::default();
    let [a, b] = requests(&compare.pair_encode(result()));
    compare.reply(a, facts(9_000, 12, "aa"));
    compare.reply(b, layered(700, 12, "bb", &points));
    let sent = match compare.select(Side::B, points[1]).as_slice() {
        [Effect::Read(sent)] => sent[0].0,
        other => unreachable!("{other:?}"),
    };
    compare.reply(sent, layered(700, 6, "bb", &points));
    let session = ready(&compare).clone();
    assert_eq!(session.setup.b.selection, points[1]);
    let view = crate::present::compare::view(&compare);
    assert!(view.alignment_problem);
    assert!(
        view.alignment.starts_with(
            "At the selected operating point, side B gives another number of pictures than \
             its encode job encoded."
        ),
        "{}",
        view.alignment
    );

    let effects = compare.pair_encode(result());
    let [a, b] = requests(&effects);
    assert!(matches!(
        &effects[..],
        [Effect::Read(sent)] if matches!(
            sent[1].1,
            DescribeInput::Stream { selection, .. } if selection == points[1]
        )
    ));
    assert!(compare.checking());
    let view = crate::present::compare::view(&compare);
    assert!(!view.b.can_choose_point);
    assert_eq!(
        view.b.point_reason,
        "Studio checks the files again. Choose an operating point when the check is done."
    );
    assert_eq!(view.b.point, 2, "the list shows the point in use");
    assert_eq!(compare.select(Side::B, points[0]), []);
    assert_eq!(compare.reply(a, facts(9_000, 12, "aa")), []);
    assert!(matches!(
        compare.reply(b, layered(700, 6, "bb", &points)).as_slice(),
        [Effect::Stop, Effect::Verified { inputs, .. }] if inputs.len() == 2
    ));
    assert_eq!(ready(&compare), &session);
    let view = crate::present::compare::view(&compare);
    assert!(view.b.can_choose_point && view.b.point_reason.is_empty());
}

/// A saved selection that the stream does not declare shows the list, with
/// a reason, and the stream default can always be chosen again: with no
/// declared point and with one.
#[test]
fn a_saved_point_that_the_stream_does_not_declare_can_go_back_to_the_default() {
    let points = fixture_points();
    let saved = |name| StreamInput {
        selection: points[1],
        ..stream(name, None)
    };
    let reason = "The stream does not declare the selected operating point. Choose Stream \
                  default to decode the stream.";
    for declared in [&[][..], &points[..1]] {
        let mut compare = Compare::default();
        compare.pick(Side::A, stream("one.obu", None));
        let [a, b] = requests(&compare.pick(Side::B, saved("two.obu")));
        compare.reply(a, layered(500, 12, "aa", &points[..1]));
        compare.reply(b, layered(600, 12, "bb", declared));
        let view = crate::present::compare::view(&compare);
        let mut shown = vec!["Stream default".to_owned()];
        shown.extend(
            declared
                .iter()
                .map(|point| crate::analysis::layers::selection_name(*point)),
        );
        shown.push("Global scope · Set 0, point 1".to_owned());
        assert_eq!(view.b.points, shown);
        assert_eq!(view.b.point, shown.len() - 1, "the saved point");
        assert!(view.b.can_choose_point);
        assert_eq!(view.b.point_reason, reason);
        // Side A uses the default: its one point gives no choice.
        assert!(!view.a.can_choose_point);
        assert_eq!(
            view.a.point_reason,
            "The stream declares one operating point. The default decodes it too."
        );

        assert_eq!(
            crate::present::compare::point_at(&compare, Side::B, 0),
            Some(LayerDecodeSelection::Default)
        );
        let sent = match compare
            .select(Side::B, LayerDecodeSelection::Default)
            .as_slice()
        {
            [Effect::Read(sent)] => sent[0].0,
            other => unreachable!("{other:?}"),
        };
        compare.reply(sent, layered(600, 12, "bb", declared));
        assert_eq!(
            ready(&compare).setup.b.selection,
            LayerDecodeSelection::Default
        );
        let view = crate::present::compare::view(&compare);
        // No declared point: no list. One: the list without a choice.
        let left = if declared.is_empty() { 0 } else { 2 };
        assert_eq!(view.b.points.len(), left);
        assert!(!view.b.can_choose_point);
    }
}

/// `answer` as an engine with another codec revision sends it.
fn revised(answer: Event) -> Event {
    let Event::CompareDescribed { facts, .. } = answer else {
        unreachable!("{answer:?}");
    };
    Event::CompareDescribed {
        codec_revision: "1234abcd".into(),
        facts,
    }
}

/// A pair of two AV2 streams that declare the fixture operating points.
pub(crate) fn layered_pair() -> Compare {
    let points = fixture_points();
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("one.obu", None));
    let [a, b] = requests(&compare.pick(Side::B, stream("two.obu", None)));
    compare.reply(a, layered(500, 12, "aa", &points));
    compare.reply(b, layered(600, 12, "bb", &points));
    compare
}

/// Selects operating point `index` of side B of `layered_pair` and answers
/// its read. `ticket` is as for `import_again`. Gives the effects of the end
/// of the read.
pub(crate) fn select_b_point(compare: &mut Compare, index: usize, ticket: u64) -> Vec<Effect> {
    let points = fixture_points();
    let effects = compare.select(Side::B, points[index]);
    let [Effect::Read(sent)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    compare.read_started(ticket);
    compare.reply(sent[0].0, layered(600, 12, "bb", &points))
}

/// Picks side A of `layered_pair` again: Studio reads both files again as a
/// new pair. `ticket` is as for `import_again`. Gives the effects of the end
/// of the read.
pub(crate) fn read_layered_pair_again(compare: &mut Compare, ticket: u64) -> Vec<Effect> {
    let points = fixture_points();
    let [a, b] = requests(&compare.pick(Side::A, stream("one.obu", None)));
    compare.read_started(ticket);
    compare.reply(a, layered(500, 12, "aa", &points));
    compare.reply(b, layered(600, 12, "bb", &points))
}

/// A model in which a read of `kind` runs, with an open reference setup.
pub(crate) fn running(kind: OperationKind) -> Compare {
    let draft = WirePath::Utf8("/media/draft.y4m".into());
    let mut compare = match kind {
        OperationKind::Restore => {
            let mut compare = Compare::restored(layered_pair().saved());
            compare.read_saved();
            compare
        }
        OperationKind::NewPair => {
            let mut compare = Compare::default();
            compare.pick(Side::A, stream("one.obu", None));
            compare.pick(Side::B, stream("two.obu", None));
            compare
        }
        OperationKind::Check => {
            let result = stream("clip.ivf", Some(job(5, 700)));
            let mut compare = Compare::default();
            let [a, b] = requests(&compare.pair_encode(result.clone()));
            compare.reply(a, facts(9_000, 5, "aa"));
            compare.reply(b, facts(700, 5, "bb"));
            compare.pair_encode(result);
            compare
        }
        OperationKind::Import => {
            let mut compare = imported_reference_pair();
            compare.set_reference_draft(Some(draft.clone()));
            compare.import_reference(false, GrainPolicy::Skip, "");
            compare
        }
        OperationKind::ReplaceB => {
            let mut compare = layered_pair();
            compare.pick(Side::B, stream("new.obu", None));
            compare
        }
        OperationKind::ReplacePair => {
            let mut compare = layered_pair();
            compare.pick(Side::A, stream("new.obu", None));
            compare
        }
        OperationKind::OperatingPoint(side) => {
            let mut compare = layered_pair();
            compare.select(side, fixture_points()[1]);
            compare
        }
    };
    if kind != OperationKind::Import {
        compare.set_reference_draft(Some(draft));
    }
    assert_eq!(compare.kind(), Some(kind));
    compare
}

/// B1: the read of another operating point has its own stop control, and
/// its text names the file that it reads.
#[test]
fn an_operating_point_read_has_its_own_stop() {
    for side in [Side::A, Side::B] {
        let compare = running(OperationKind::OperatingPoint(side));
        let name = if side == Side::A {
            "one.obu"
        } else {
            "two.obu"
        };
        assert_eq!(
            compare.running().map(|running| running.stop_label()),
            Some("Stop Reading Operating Point")
        );
        assert_eq!(
            crate::present::compare::view(&compare).message,
            format!("Studio reads side {side} {name} again at the selected operating point.")
        );
    }
}

/// B3: the read of a new side B names the new file in Compare and in Jobs,
/// over an accepted pair and over a pair that failed.
#[test]
fn a_side_b_read_names_the_new_file_in_compare_and_in_jobs() {
    use crate::present::compare::State;

    let text = "Studio reads the new file new.obu for side B and reads side A reference.y4m again.";
    let detail = |compare: &Compare| {
        crate::jobs::comparison(compare).map(|job| crate::present::jobs::line(&job).detail)
    };
    let mut compare = imported_reference_pair();
    compare.pick(Side::B, stream("new.obu", None));
    let view = crate::present::compare::view(&compare);
    assert_eq!(view.state, State::Ready);
    assert_eq!(view.message, text);
    assert_eq!(detail(&compare).as_deref(), Some(text));
    assert_eq!(
        compare.running().map(|running| running.stop_label()),
        Some("Stop Reading Side B")
    );

    // A restored pair whose side B does not open.
    let mut restored = Compare::restored(imported_reference_pair().saved());
    let [_, b] = requests(&restored.read_saved());
    restored.reply(
        b,
        Event::CompareFailed {
            file: None,
            code: AnalysisFailure::Io,
            message: "Cannot open the file.".into(),
        },
    );
    let failed = failure(&restored).to_owned();
    restored.pick(Side::B, stream("new.obu", None));
    let view = crate::present::compare::view(&restored);
    assert_eq!(view.state, State::Reading);
    assert_eq!(view.message, text);
    assert!(!view.message.contains(&failed));
    assert_eq!(detail(&restored).as_deref(), Some(text));
}

/// B4: a codec revision that changes between the rounds of a read names
/// that read.
#[test]
fn a_codec_change_between_rounds_names_the_read() {
    let mut compare = imported_reference_pair();
    let saved = compare.saved();
    let [a, b] = requests(&compare.pick(Side::B, stream("new.obu", None)));
    compare.reply(a, facts(500, 5, "aa"));
    let second = compare.reply(b, facts(600, 5, "dd"));
    assert_eq!(
        confirm(&mut compare, &second, revised(facts(500, 5, "aa"))),
        [Effect::Stop]
    );
    assert_eq!(
        compare.outcome(),
        Some(
            "The codec revision changed during the read of new.obu for side B. Choose side B again."
        )
    );
    assert_eq!(compare.saved(), saved);

    compare.set_reference_draft(Some(WirePath::Utf8("/media/new.y4m".into())));
    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "cc"));
    let second = compare.reply(b, facts(600, 5, "bb"));
    confirm(&mut compare, &second, revised(facts(500, 5, "cc")));
    assert_eq!(
        compare.reference_draft().map(|(_, error)| error),
        Some(
            "The codec revision changed during the import of the reference new.y4m. Start the \
             import again."
        )
    );
    assert_eq!(compare.saved(), saved);

    let mut compare = layered_pair();
    let saved = compare.saved();
    let effects = compare.select(Side::B, fixture_points()[1]);
    let [Effect::Read(sent)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    let b = sent[0].0;
    assert_eq!(
        compare.reply(b, revised(layered(600, 6, "bb", &fixture_points()))),
        [Effect::Stop]
    );
    assert_eq!(
        compare.outcome(),
        Some(
            "The codec revision changed during the read of side B two.obu at the selected \
             operating point. Choose the operating point of side B again."
        )
    );
    assert_eq!(compare.saved(), saved);
}

/// Compare with Source during an operating point read stops it. The check
/// that starts next keeps the reason why the read ended.
#[test]
fn compare_with_source_during_an_operating_point_read_says_why_it_ended() {
    let points = fixture_points();
    let result = stream("clip.obu", Some(job(12, 700)));
    let mut compare = Compare::default();
    let [a, b] = requests(&compare.pair_encode(result.clone()));
    compare.reply(a, facts(9_000, 12, "aa"));
    compare.reply(b, layered(700, 12, "bb", &points));
    let accepted = ready(&compare).clone();
    assert_eq!(compare.select(Side::B, points[1]).len(), 1);
    assert_eq!(compare.kind(), Some(OperationKind::OperatingPoint(Side::B)));

    let effects = compare.pair_encode(result);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Stop, Effect::Read(_)]
    ));
    assert!(compare.checking());
    assert_eq!(ready(&compare), &accepted);
    assert_eq!(
        compare.outcome(),
        Some(
            "Studio stopped the read of side B clip.obu at the selected operating point to start \
             another read."
        )
    );
}

/// B5: Compare with Source during an import stops the import as any stop
/// does, then checks the accepted pair with its policy.
#[test]
fn compare_with_source_during_an_import_stops_it_and_checks_the_accepted_pair() {
    let result = stream("clip.ivf", Some(job(5, 700)));
    let mut compare = Compare::default();
    let [a, b] = requests(&compare.pair_encode(result.clone()));
    compare.reply(a, facts(9_000, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"));
    compare.set_basis(AlignmentBasis::AssumedOffset { offset: -1 });
    let accepted = ready(&compare).clone();
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [stale, _] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));

    let effects = compare.pair_encode(result);
    let [Effect::Stop, Effect::Read(sent)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    assert!(compare.checking());
    assert_eq!(ready(&compare), &accepted);
    // The user pressed no Stop.
    assert_eq!(
        compare.reference_draft().map(|(_, error)| error),
        Some("Studio stopped the import of the reference reference.y4m to start another read.")
    );
    assert_eq!(compare.reply(stale, facts(500, 5, "cc")), []);
    compare.reply(sent[0].0, facts(9_000, 5, "aa"));
    assert!(matches!(
        compare.reply(sent[1].0, facts(700, 5, "bb")).as_slice(),
        [Effect::Stop, Effect::Verified { inputs, .. }] if inputs.len() == 2
    ));
    assert_eq!(ready(&compare), &accepted);
    assert_eq!(
        ready(&compare).setup.basis,
        AlignmentBasis::AssumedOffset { offset: -1 }
    );
}

/// B6: a stop of the read of a new side B for a pair of AV2 streams keeps
/// the pair and the reference setup, for each cause.
#[test]
fn a_stopped_side_b_read_of_a_stream_pair_keeps_the_pair_and_the_setup() {
    for stop in [Compare::stop_by_user, |compare: &mut Compare| {
        compare.interrupted("The worker exited.")
    }] {
        let mut compare = Compare::default();
        compare.pick(Side::A, stream("left.ivf", None));
        let [a, b] = requests(&compare.pick(Side::B, stream("right.ivf", None)));
        compare.reply(a, facts(500, 5, "aa"));
        compare.reply(b, facts(700, 5, "bb"));
        let accepted = ready(&compare).clone();
        let saved = compare.saved();
        let draft = WirePath::Utf8("/media/reference.yuv".into());
        compare.set_reference_draft(Some(draft.clone()));

        let [a, _] = requests(&compare.pick(Side::B, stream("new.ivf", None)));
        assert_eq!(compare.kind(), Some(OperationKind::ReplaceB));
        assert_eq!(ready(&compare), &accepted);
        assert_eq!(stop(&mut compare), [Effect::Stop]);
        assert_eq!(ready(&compare), &accepted);
        assert_eq!(compare.saved(), saved);
        assert_eq!(compare.reference_draft(), Some((&draft, "")));
        assert!(
            compare
                .outcome()
                .is_some_and(|outcome| outcome.contains("new.ivf"))
        );
        assert_eq!(compare.reply(a, facts(500, 5, "aa")), []);
    }
}

/// B7: a stopped change keeps the notice of the accepted pair next to the
/// message of the stop.
#[test]
fn a_stopped_change_keeps_the_notice_of_the_accepted_pair() {
    let points = fixture_points();
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("one.obu", None));
    let [a, b] = requests(&compare.pick(Side::B, stream("two.obu", Some(job(5, 600)))));
    compare.reply(a, layered(500, 5, "aa", &points));
    compare.reply(b, layered(600, 4, "bb", &points));
    let notice = compare.notice().map(str::to_owned);
    assert!(
        notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("The file of side B is not the file"))
    );
    for replace_b in [true, false] {
        let effects = if replace_b {
            compare.pick(Side::B, stream("new.obu", None))
        } else {
            compare.select(Side::A, points[1])
        };
        assert!(matches!(effects.as_slice(), [Effect::Read(_)]));
        assert_eq!(compare.notice(), notice.as_deref(), "while the read runs");
        assert_eq!(compare.stop_by_user(), [Effect::Stop]);
        assert_eq!(compare.notice(), notice.as_deref());
        let outcome = compare.outcome().unwrap_or_default().to_owned();
        assert!(outcome.starts_with("You stopped the read of "), "{outcome}");
        let view = crate::present::compare::view(&compare);
        assert_eq!(
            view.notice,
            format!("{outcome} {}", notice.as_deref().unwrap_or_default())
        );
        assert!(view.notice_problem);
    }
}

/// An import waits while another operating point of a pair of AV2 streams
/// is read: a failed import would have no pair to return to.
#[test]
fn an_import_waits_for_an_operating_point_read_of_a_stream_pair() {
    let mut compare = layered_pair();
    let accepted = ready(&compare).clone();
    let saved = compare.saved();
    let draft = WirePath::Utf8("/media/reference.y4m".into());
    compare.set_reference_draft(Some(draft.clone()));
    assert!(matches!(
        compare.select(Side::B, fixture_points()[1]).as_slice(),
        [Effect::Read(_)]
    ));
    assert_eq!(compare.import_reference(false, GrainPolicy::Skip, ""), []);
    assert_eq!(compare.kind(), Some(OperationKind::OperatingPoint(Side::B)));
    assert_eq!(compare.interrupted("The worker exited."), [Effect::Stop]);
    assert_eq!(ready(&compare), &accepted);
    assert_eq!(compare.saved(), saved);
    assert_eq!(compare.reference_draft(), Some((&draft, "")));
}

/// An import waits while a new pair is read: a failed import would lose the
/// side A that the user picked.
#[test]
fn an_import_waits_for_the_read_of_a_new_pair() {
    let mut compare = Compare::default();
    compare.pick(Side::A, stream("left.ivf", None));
    let draft = WirePath::Utf8("/media/reference.y4m".into());
    compare.set_reference_draft(Some(draft.clone()));
    let [a, b] = requests(&compare.pick(Side::B, stream("right.ivf", None)));
    assert_eq!(compare.import_reference(false, GrainPolicy::Skip, ""), []);
    assert_eq!(compare.kind(), Some(OperationKind::NewPair));
    assert_eq!(compare.reference_draft(), Some((&draft, "")));
    compare.reply(a, facts(500, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"));
    let accepted = ready(&compare).clone();
    // After the read, the import starts. A failed import keeps the new pair.
    let [_, _] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    assert_eq!(compare.kind(), Some(OperationKind::Import));
    assert_eq!(compare.interrupted("The worker exited."), [Effect::Stop]);
    assert_eq!(ready(&compare), &accepted);
}

/// Compare with Source of another result replaces an import that replaced
/// a check. The new pair shows why the import ended, and nothing about the
/// check of the earlier pair. The same result keeps the setup, which says
/// why the import ended.
#[test]
fn compare_with_source_over_an_import_names_the_import() {
    for other in [true, false] {
        let mut compare = Compare::default();
        let result = stream("clip.ivf", Some(job(5, 700)));
        let [a, b] = requests(&compare.pair_encode(result.clone()));
        compare.reply(a, facts(9_000, 5, "aa"));
        compare.reply(b, facts(700, 5, "bb"));
        let _ = requests(&compare.pair_encode(result.clone()));
        compare.set_reference_draft(Some(WirePath::Utf8("/media/new.y4m".into())));
        let _ = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
        assert_eq!(
            compare.outcome(),
            Some("Studio stopped the check of clip.y4m and clip.ivf to start another read.")
        );
        let stopped = "Studio stopped the import of the reference new.y4m to start another read.";
        if other {
            let _ = compare.pair_encode(stream("next.ivf", Some(job(5, 800))));
            assert_eq!(compare.kind(), Some(OperationKind::NewPair));
            assert_eq!(compare.reference_draft(), None);
            assert_eq!(compare.outcome(), Some(stopped));
        } else {
            let _ = compare.pair_encode(result);
            assert!(compare.checking());
            assert_eq!(
                compare.reference_draft().map(|(_, error)| error),
                Some(stopped)
            );
            assert_eq!(compare.outcome(), None);
        }
    }
}

/// Item 1 of #383: a pick of side A keeps the accepted pair and what the
/// journal records until Studio read the new side A.
#[test]
fn a_side_a_pick_keeps_the_accepted_pair_until_the_new_pair_is_read() {
    let mut compare = layered_pair();
    let before = ready(&compare).clone();
    let saved = compare.saved();
    assert!(saved.as_ref().is_some_and(|saved| saved.identity.is_some()));

    // A stop, an engine end and a refusal each return to the accepted pair.
    for end in 0..3 {
        let [a, _] = requests(&compare.pick(Side::A, stream("new.obu", None)));
        assert_eq!(compare.kind(), Some(OperationKind::ReplacePair));
        assert_eq!(ready(&compare), &before);
        assert_eq!(compare.saved(), saved);
        // A second pick waits for the read.
        assert_eq!(compare.pick(Side::B, stream("other.obu", None)), []);
        let effects = match end {
            0 => compare.stop_by_user(),
            1 => compare.interrupted("It ended."),
            _ => compare.reply(
                a,
                Event::CompareFailed {
                    file: None,
                    code: AnalysisFailure::Unsupported,
                    message: "Not an AV2 stream.".into(),
                },
            ),
        };
        assert_eq!(effects, [Effect::Stop]);
        assert!(!compare.reading());
        assert_eq!(ready(&compare), &before);
        assert_eq!(compare.saved(), saved);
        assert!(
            compare
                .outcome()
                .is_some_and(|text| text.contains("new.obu and two.obu")),
            "{:?}",
            compare.outcome()
        );
    }

    let [a, b] = requests(&compare.pick(Side::A, stream("new.obu", None)));
    assert_eq!(compare.outcome(), None);
    compare.reply(a, facts(800, 12, "cc"));
    assert_eq!(ready(&compare), &before, "side B is not read yet");
    assert_eq!(
        read_end(&compare.reply(b, facts(600, 12, "bb"))),
        (names(&["new.obu", "two.obu"]), names(&[]))
    );
    let session = ready(&compare);
    assert_eq!(session.setup.a, Reference::Stream(stream("new.obu", None)));
    assert_ne!(compare.saved(), saved);
}

/// Review of #383: a new side A reads the side B in use again. Bytes of
/// side B that are not its accepted digest refuse the read, as an import
/// does: the user did not pick them. The accepted pair stays.
#[test]
fn a_side_a_pick_refuses_a_changed_side_b_that_the_user_did_not_pick() {
    let mut compare = layered_pair();
    let before = ready(&compare).clone();
    let saved = compare.saved();
    let [a, b] = requests(&compare.pick(Side::A, stream("new.obu", None)));
    compare.reply(a, facts(800, 12, "cc"));
    let effects = compare.reply(b, facts(600, 12, "zz"));
    assert_eq!(read_end(&effects), (names(&[]), names(&["two.obu"])));
    assert_eq!(ready(&compare), &before);
    assert_eq!(compare.saved(), saved);
    let outcome = compare.outcome().unwrap_or_default();
    assert!(
        outcome.contains("Side B does not match its accepted digest"),
        "{outcome}"
    );
}

/// The pair of `clip.ivf` with the source of its encode job.
fn encode_pair() -> Compare {
    let mut compare = Compare::default();
    let [a, b] = requests(&compare.pair_encode(stream("clip.ivf", Some(job(5, 700)))));
    compare.reply(a, facts(9_000, 5, "aa"));
    compare.reply(b, facts(700, 5, "bb"));
    compare
}

/// Review of #383: the read of a restored pair does not use a side B that
/// the user picked while the pair waited. That pick still waits for a side A.
#[test]
fn a_restore_keeps_a_waiting_side_b_pick() {
    let mut compare = Compare::restored(encode_pair().saved());
    assert_eq!(compare.pick(Side::B, stream("new-b.obu", None)), []);
    assert_eq!(compare.pending_b(), Some(&stream("new-b.obu", None)));
    let [a, b] = requests(&compare.read_saved());
    assert_eq!(compare.kind(), Some(OperationKind::Restore));
    compare.reply(a, facts(9_000, 5, "aa"));
    let effects = compare.reply(b, facts(700, 5, "bb"));
    assert_eq!(
        read_end(&effects),
        (names(&["clip.y4m", "clip.ivf"]), names(&[]))
    );
    assert!(matches!(compare.status(), Status::Ready(_)));
    assert_eq!(compare.pending_b(), Some(&stream("new-b.obu", None)));
}

/// Item 2 of #383: a pick of side B on a Compare with Source pair has no
/// side A. The accepted pair stays until a pick of side A reads a new pair.
#[test]
fn a_side_b_pick_on_an_encode_pair_keeps_it_until_a_new_pair_is_read() {
    let mut compare = encode_pair();
    let before = ready(&compare).clone();
    let saved = compare.saved();

    assert_eq!(compare.pick(Side::B, stream("new-b.obu", None)), []);
    assert_eq!(ready(&compare), &before);
    assert_eq!(compare.saved(), saved);
    assert_eq!(compare.pending_b(), Some(&stream("new-b.obu", None)));
    let notice = crate::present::compare::view(&compare).notice;
    assert!(
        notice.contains("You chose new-b.obu for side B."),
        "{notice}"
    );

    // The pick of side A reads the new pair. A failure keeps the accepted
    // pair and the picked side B.
    let effects = compare.pick(Side::A, stream("new-a.obu", None));
    let [Effect::Read(sent)] = effects.as_slice() else {
        unreachable!("{effects:?}");
    };
    assert_eq!(
        sent.iter()
            .map(|(_, input)| input.path())
            .collect::<Vec<_>>(),
        [
            &WirePath::Utf8("/media/new-a.obu".into()),
            &WirePath::Utf8("/media/new-b.obu".into())
        ]
    );
    assert_eq!(compare.kind(), Some(OperationKind::ReplacePair));
    assert_eq!(compare.stop_by_user(), [Effect::Stop]);
    assert_eq!(ready(&compare), &before);
    assert_eq!(compare.saved(), saved);
    assert_eq!(compare.pending_b(), Some(&stream("new-b.obu", None)));

    let [a, b] = requests(&compare.pick(Side::A, stream("new-a.obu", None)));
    compare.reply(a, facts(800, 5, "cc"));
    assert_eq!(
        read_end(&compare.reply(b, facts(900, 5, "dd"))),
        (names(&["new-a.obu", "new-b.obu"]), names(&[]))
    );
    assert_eq!(
        ready(&compare).setup,
        ComparisonSetup::new(
            Reference::Stream(stream("new-a.obu", None)),
            stream("new-b.obu", None)
        )
    );
    assert_eq!(compare.pending_b(), None);
}

/// Item 2 of #383, from the reference setup: the import reads the picked
/// side B. Its digest is not the digest of the accepted side B, and that
/// is no refusal, because the user picked the file.
#[test]
fn an_import_after_a_side_b_pick_on_an_encode_pair_reads_the_picked_file() {
    let mut compare = encode_pair();
    let before = ready(&compare).clone();
    let saved = compare.saved();
    let draft = WirePath::Utf8("/media/reference.y4m".into());
    compare.set_reference_draft(Some(draft.clone()));
    assert_eq!(compare.pick(Side::B, stream("new-b.obu", None)), []);
    assert_eq!(ready(&compare), &before);
    assert_eq!(compare.saved(), saved);
    assert!(compare.reference_draft().is_some(), "the setup stays");

    // A stopped import keeps the pair, the setup and the picked side B.
    requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    assert!(compare.importing());
    assert_eq!(compare.stop_by_user(), [Effect::Stop]);
    assert_eq!(ready(&compare), &before);
    assert_eq!(compare.saved(), saved);
    assert_eq!(compare.pending_b(), Some(&stream("new-b.obu", None)));
    assert!(compare.reference_draft().is_some());

    let [a, b] = requests(&compare.import_reference(false, GrainPolicy::Skip, ""));
    compare.reply(a, facts(500, 5, "cc"));
    let confirmation = compare.reply(b, facts(900, 5, "dd"));
    assert_eq!(
        read_end(&confirm(&mut compare, &confirmation, facts(500, 5, "cc"))),
        (names(&["reference.y4m", "new-b.obu"]), names(&[]))
    );
    let session = ready(&compare);
    assert!(matches!(&session.setup.a, Reference::External(reference) if reference.path == draft));
    assert_eq!(session.setup.b, stream("new-b.obu", None));
    assert_eq!(compare.pending_b(), None);
    assert_eq!(compare.reference_draft(), None);
}

/// Item 3 of #383: an assumed offset stays only for the reference that it
/// was set for: the same path, layout and digest. An import at the same
/// path and the restore of a saved comparison follow one rule.
#[test]
fn an_assumed_offset_stays_only_for_the_same_reference_digest_and_layout() {
    const OFFSET: AlignmentBasis = AlignmentBasis::AssumedOffset { offset: 1 };
    const DROPPED: &str = "The reference is not the reference of the assumed offset.";
    let layout = include_str!("../../../../tests/fixtures/c01-reference-layout/layout-8bit.json");
    let dropped = |compare: &Compare| {
        let basis = ready(compare).setup.basis;
        let said = compare.notice().is_some_and(|text| text.contains(DROPPED));
        assert_eq!(said, basis != OFFSET, "{:?}", compare.notice());
        assert!(matches!(basis, OFFSET | AlignmentBasis::Timestamps));
        // The journal records the alignment that Studio shows.
        assert_eq!(
            compare
                .saved()
                .and_then(|saved| saved.identity)
                .map(|identity| identity.basis),
            Some(basis)
        );
        said
    };
    let offset_pair = || {
        let mut compare = imported_reference_pair();
        compare.set_basis(OFFSET);
        compare
    };

    // The same file again: the offset stays.
    let mut compare = offset_pair();
    import_reference_as(&mut compare, "reference.y4m", "aa", "bb", 0);
    assert!(!dropped(&compare));
    // Other bytes at the same path.
    import_reference_as(&mut compare, "reference.y4m", "cc", "bb", 0);
    assert!(dropped(&compare));

    // The same bytes read with another layout.
    let mut compare = offset_pair();
    compare.set_reference_draft(Some(WirePath::Utf8("/media/reference.y4m".into())));
    let [a, b] = requests(&compare.import_reference(true, GrainPolicy::Skip, layout));
    compare.reply(a, facts(500, 5, "aa"));
    let second = compare.reply(b, facts(600, 5, "bb"));
    confirm(&mut compare, &second, facts(500, 5, "aa"));
    assert!(dropped(&compare));

    // A restore of the saved comparison: the same reference, then other bytes.
    for (sha, changed) in [("aa", false), ("cc", true)] {
        let mut restored = Compare::restored(offset_pair().saved());
        let [a, b] = requests(&restored.read_saved());
        restored.reply(a, facts(500, 5, sha));
        restored.reply(b, facts(600, 5, "bb"));
        assert_eq!(dropped(&restored), changed);
        assert_eq!(
            restored
                .notice()
                .is_some_and(|text| text.starts_with("A file or the codec changed")),
            changed
        );
    }
}
