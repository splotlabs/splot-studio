// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use studio_domain::job::WirePath;
use studio_domain::protocol::ErrorCode;
use studio_domain::trace::{FileDigest, TraceCounts, TraceKinds};

use super::*;

fn summary(status: TraceStatus) -> TraceSummary {
    TraceSummary {
        record_digest: None,
        sidecar: WirePath::Utf8("/media/clip.ivf.splot-trace".into()),
        schema: studio_domain::trace::LEGACY_TRACE_SCHEMA,
        request: TraceRequest {
            first_frame: 2,
            frame_count: 3,
            ..TraceRequest::default()
        },
        status,
        counts: TraceCounts {
            frames: 4,
            recoded: 1,
            superblocks: 3,
            partition_trials: 1200,
            mode_trials: 1,
            committed_nodes: 90,
        },
        dropped_events: 0,
        bytes: 166_456,
        output: FileDigest {
            sha256: "ab".repeat(32),
            bytes: 2048,
        },
        codec_revision: "baca5c1b".into(),
    }
}

fn written(status: TraceStatus) -> TraceOutcome {
    TraceOutcome::Written {
        summary: Box::new(summary(status)),
    }
}

fn fact<'a>(view: &'a ResultView, label: &str) -> &'a str {
    view.facts
        .iter()
        .find(|(name, _)| *name == label)
        .map_or("", |(_, value)| value.as_str())
}

#[test]
fn an_edit_changes_one_value_or_says_what_to_type() {
    let request = TraceRequest::default();
    for (id, _, _) in FIELDS {
        let text = field_text(&request, id);
        assert_eq!(edit(request, id, &text), Ok(request), "{id}");
    }
    assert_eq!(field_text(&request, "region"), "");
    assert_eq!(field_text(&request, "max_mib"), "4");

    let edited = edit(request, "region", " 16,32 , 64, 8 ").unwrap_or(request);
    assert_eq!(
        edited.region,
        Some(BlockRect {
            x: 16,
            y: 32,
            width: 64,
            height: 8
        })
    );
    assert_eq!(field_text(&edited, "region"), "16, 32, 64, 8");
    assert_eq!(edit(edited, "region", "").map(|r| r.region), Ok(None));
    assert_eq!(
        edit(request, "max_mib", "64").map(|r| r.max_bytes),
        Ok(MAX_TRACE_BYTES)
    );
    assert_eq!(
        edit(request, "frame_count", "250").map(|r| r.frame_count),
        Ok(250)
    );

    for (id, text) in [
        ("first_frame", "-1"),
        ("first_frame", "one"),
        ("first_frame", "0"),
        ("first_frame", "18446744073709551616"),
        ("frame_count", "0"),
        ("region", "1, 2, 3"),
        ("region", "0, 0, 0, 8"),
        ("region", "1, 0, 4294967295, 8"),
        ("max_events", "0"),
        ("max_events", "131073"),
        ("max_mib", "0"),
        ("max_mib", "65"),
        ("kinds", "1"),
    ] {
        let refused = edit(request, id, text);
        assert!(
            refused.as_ref().is_err_and(|message| !message.is_empty()),
            "{id} {text}: {refused:?}"
        );
    }
    assert_eq!(
        set_kind(request, "mode_trials", false).kinds,
        TraceKinds {
            partition_trials: true,
            mode_trials: false,
            committed_blocks: true
        }
    );
    assert_eq!(set_kind(request, "frames", false), request);
}

#[test]
fn the_summary_says_scope_status_counts_size_and_identity() {
    let view = result_view(
        &written(TraceStatus::Complete),
        None,
        SourceMatch::SizeAndTime,
    );
    assert!(view.status.starts_with("Complete."));
    assert!(!view.status_problem && view.can_verify);
    assert_eq!(view.verdict, "");
    assert_eq!(fact(&view, "Scope"), "Input frames 3 to 5. Whole picture.");
    assert_eq!(
        fact(&view, "Limits"),
        "16,384 events, 4 MiB of event memory"
    );
    assert_eq!(
        fact(&view, "Events"),
        "1,298: 4 frame codings (1 replaced), 3 superblock searches, 1,200 partition trials, \
         1 mode trial, 90 committed nodes"
    );
    assert_eq!(fact(&view, "Not recorded"), "None");
    assert_eq!(
        fact(&view, "Trace file"),
        "clip.ivf.splot-trace · 166 kB (166,456 bytes)"
    );
    assert_eq!(
        fact(&view, "Output"),
        format!("SHA-256 {} · 2.05 kB (2,048 bytes)", "ab".repeat(32))
    );
    assert_eq!(fact(&view, "Identity"), "Splot baca5c1b · Trace schema 1");
}

#[test]
fn a_partial_or_missing_trace_is_never_shown_as_complete() {
    let mut partial = summary(TraceStatus::Partial(TraceStop::Budget));
    partial.dropped_events = 5120;
    partial.request.kinds.mode_trials = false;
    partial.request.region = Some(BlockRect {
        x: 64,
        y: 0,
        width: 32,
        height: 16,
    });
    partial.request.frame_count = 1;
    partial.counts.mode_trials = 0;
    let outcome = TraceOutcome::Written {
        summary: Box::new(partial),
    };
    let view = result_view(&outcome, None, SourceMatch::SizeAndTime);
    assert!(view.status_problem);
    assert_eq!(
        view.status,
        "Partial. A limit stopped the capture. The trace has the events before the stop."
    );
    assert!(fact(&view, "Not recorded").starts_with("5,120 events of the traced frames."));
    assert_eq!(
        fact(&view, "Scope"),
        "Input frame 3. 32 x 16 luma samples at x 64, y 0."
    );
    // A kind that the job did not ask for has no count.
    assert!(fact(&view, "Events").contains("mode trials not requested"));
    assert!(!fact(&view, "Events").contains("0 mode"));

    let empty = result_view(
        &written(TraceStatus::Dropped(TraceStop::NoFrame)),
        None,
        SourceMatch::SizeAndTime,
    );
    assert!(
        empty
            .status
            .starts_with("Empty. The encoder coded no frame")
    );
    assert!(empty.status_problem);

    let missing = TraceOutcome::NotWritten {
        reason: "the destination already exists".into(),
    };
    let view = result_view(&missing, None, SourceMatch::SizeAndTime);
    assert!(view.status.starts_with("No trace file."));
    assert!(view.status.ends_with("the destination already exists"));
    assert!(view.status_problem && !view.can_verify && view.facts.is_empty());
}

#[test]
fn the_check_answers_only_its_own_request_and_file() {
    let mut trace = Trace::default();
    assert_eq!(trace.verdict(7), None);
    let first = trace.begin(7);
    assert_eq!(trace.verdict(7), Some(&Verdict::Checking));
    assert_eq!(trace.verdict(8), None);
    let outcome = written(TraceStatus::Complete);
    assert!(!result_view(&outcome, trace.verdict(7), SourceMatch::SizeAndTime).can_verify);

    // A second check replaces the first. The late answer of the first is dropped.
    let second = trace.begin(7);
    let attached = Event::TraceAssociated {
        summary: Box::new(summary(TraceStatus::Partial(TraceStop::Budget))),
    };
    assert!(!trace.event(first, attached.clone()));
    assert!(!trace.event(second, Event::Cancelled));
    assert!(trace.event(second, attached.clone()));
    assert!(!trace.event(second, attached));
    // The facts are those that the engine read from the file.
    let view = result_view(&outcome, trace.verdict(7), SourceMatch::SizeAndTime);
    assert!(view.verdict.starts_with("Verified."));
    assert!(
        view.verdict
            .ends_with("The source matched by size and modification time only."),
        "{}",
        view.verdict
    );
    // A file system without modification times: the size is all that matched.
    let size_only = result_view(&outcome, trace.verdict(7), SourceMatch::SizeOnly);
    assert!(
        size_only
            .verdict
            .ends_with("The source matched by size only.")
            && !size_only.verdict.contains("modification"),
        "{}",
        size_only.verdict
    );
    assert!(view.status.starts_with("Partial.") && !view.verdict_problem && view.can_verify);
    assert!(!trace.interrupted("ended"));

    let refusals = [
        (TraceRefusal::WrongOutput, "other bytes"),
        (TraceRefusal::WrongSource, "the source changed"),
        (TraceRefusal::WrongConfiguration, "other encoder settings"),
        (
            TraceRefusal::WrongCodec {
                found: "0123".into(),
            },
            "Splot 0123",
        ),
        (TraceRefusal::UnknownSchema { found: 9 }, "schema 9"),
        (
            TraceRefusal::corrupt("The trace file does not match its digest."),
            "does not match its digest",
        ),
    ];
    for (refusal, text) in refusals {
        let request = trace.begin(3);
        assert!(trace.event(request, Event::TraceRefused { refusal }));
        let view = result_view(&outcome, trace.verdict(3), SourceMatch::SizeAndTime);
        assert!(
            view.verdict.starts_with("Not attached. "),
            "{}",
            view.verdict
        );
        assert!(view.verdict.contains(text), "{}", view.verdict);
        assert!(view.verdict_problem && view.can_verify);
        // The summary of the job stays in view. It is not called verified.
        assert!(view.status.starts_with("Complete."));
    }

    let request = trace.begin(3);
    let error = Event::Error {
        code: ErrorCode::Busy,
        message: "The inspection queue is full.".into(),
    };
    assert!(trace.event(request, error));
    assert!(matches!(trace.verdict(3), Some(Verdict::Stopped(_))));
    trace.begin(3);
    assert!(trace.interrupted("The engine ended."));
    let view = result_view(&outcome, trace.verdict(3), SourceMatch::SizeAndTime);
    assert_eq!(view.verdict, "The check did not finish. The engine ended.");

    trace.answered(Some("Enter a number.".into()));
    assert_eq!(
        (trace.error.as_str(), trace.revision),
        ("Enter a number.", 1)
    );
    trace.answered(None);
    assert_eq!((trace.error.as_str(), trace.revision), ("", 2));
}

#[test]
fn the_source_matches_by_size_only_when_the_job_has_no_modification_time() {
    use studio_domain::job::SourceFingerprint;
    let timed = SourceFingerprint {
        len: 82,
        modified: Some((1_800_000_000, 5)),
    };
    assert_eq!(SourceMatch::of(timed), SourceMatch::SizeAndTime);
    let untimed = SourceFingerprint {
        modified: None,
        ..timed
    };
    assert_eq!(SourceMatch::of(untimed), SourceMatch::SizeOnly);
}
