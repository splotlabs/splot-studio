// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The picture area's state machine, with the engine's answers written out.

mod scopes;

use std::path::Path;
use std::time::Instant;

use studio_domain::job::{
    ChromaLayout, JobReport, Omissions, Rational, SourceColor, SourceFacts, SourceFingerprint,
    SourceReader, Stage, WirePath,
};
use studio_domain::preview::{
    CanvasInputs, ColorBasis, ColorMatrix, DocumentPictureInfo, MediaTime, OutputEvent,
    PictureHeader, SAVED_THUMBNAILS, SampleColor, SamplePlane, SamplePoint, SampleRect,
};
use studio_domain::protocol::Event;

use super::*;
use crate::activity::Input as JobInput;
use crate::recovery::{Disk, Kind};
use crate::state::{AppState, Effect as StateEffect, Intent};
use crate::testing::{abs, apply_checked};

const STAGE: PictureBox = PictureBox {
    width: 832,
    height: 468,
};
const THUMB: PictureBox = PictureBox {
    width: 128,
    height: 72,
};

fn source(name: &str) -> SourceRef {
    SourceRef {
        path: WirePath::from_path(&abs(&format!("/videos/{name}"))),
        fingerprint: SourceFingerprint {
            len: 1000,
            modified: Some((1_700_000_000, 0)),
        },
        video_stream: 0,
    }
}

fn source_subject(item: ItemId, name: &str) -> Subject {
    Subject::Source {
        item,
        source: source(name),
        frames: Some(300),
        size: (1920, 1080),
    }
}

fn result_subject(item: ItemId, name: &str) -> Subject {
    Subject::Result {
        item,
        path: WirePath::from_path(&abs(&format!("/videos/{name}.ivf"))),
        source: source(name),
        frames: Some(300),
        size: (1920, 1080),
    }
}

fn live_subject(item: ItemId, job: u64, name: &str) -> Subject {
    Subject::Live {
        item,
        job,
        source: source(name),
        frames: Some(300),
        size: (1920, 1080),
    }
}

fn stage(subject: Subject) -> Scene {
    Scene {
        stage: Some(subject),
        thumbs: Vec::new(),
    }
}

/// A sized preview showing `subject`, with the effects of getting there.
fn shown(subject: Subject) -> (Preview, Vec<Effect>) {
    let mut preview = Preview::new();
    none(preview.sync(stage(subject)));
    let effects = preview.input(Input::Resized {
        stage: STAGE,
        thumb: THUMB,
    });
    (preview, effects)
}

fn header(generation: u64, origin: PictureOrigin, frame: u64, w: u16, h: u16) -> PictureHeader {
    PictureHeader {
        planar: false,
        generation,
        origin,
        frame,
        time: Some(MediaTime {
            num: frame * 1001,
            den: 30000,
        }),
        frame_count: Some(300),
        output: None,
        document_info: None,
        options: PictureOptions::default(),
        width: w,
        height: h,
        frame_width: 1920,
        frame_height: 1080,
        view: PictureView::Fit,
        basis: ColorBasis {
            matrix: ColorMatrix::Bt709,
            assumed: true,
        },
    }
}

fn picture(header: PictureHeader) -> Picture {
    let bytes = vec![0; header.payload_len().unwrap_or(0) as usize];
    Picture::new(header.generation, header, &bytes).unwrap_or_else(|| unreachable!())
}

/// The answer the engine gives to `effect`: the frame asked for (the poster
/// is frame 42), from the side asked for, as big as the box.
fn answer(effect: &Effect) -> Picture {
    let Command::Picture {
        generation,
        target,
        frame,
        view,
        options,
        size,
    } = &effect.command
    else {
        unreachable!("not a picture request: {effect:?}")
    };
    let origin = match target {
        PictureTarget::Source { .. } | PictureTarget::Reference { .. } => PictureOrigin::Source,
        PictureTarget::Result { .. } => PictureOrigin::Result,
        PictureTarget::Document { .. } => PictureOrigin::Document,
    };
    let index = match frame {
        PictureFrame::Poster => 42,
        PictureFrame::Canvas { .. } => unreachable!("Use a canvas answer."),
        PictureFrame::Index { index }
        | PictureFrame::Filmstrip { index }
        | PictureFrame::SavedThumbnail { index } => *index,
    };
    picture(PictureHeader {
        view: *view,
        options: *options,
        ..header(*generation, origin, index, size.width, size.height)
    })
}

#[track_caller]
#[allow(clippy::needless_pass_by_value)]
fn none(effects: Vec<Effect>) {
    assert_eq!(effects, []);
}

#[track_caller]
fn only(effects: &[Effect]) -> &Effect {
    assert_eq!(effects.len(), 1, "{effects:?}");
    &effects[0]
}

/// The code on screen in the plane of its coordinate.
fn code(preview: &Preview) -> Option<u16> {
    let (point, color) = preview.view().viewer.reading?;
    color.code(point.plane)
}

fn requested(effect: &Effect) -> (PictureOrigin, PictureFrame, PictureView, PictureBox) {
    let picture = answer(effect);
    let Command::Picture { frame, size, .. } = effect.command else {
        unreachable!()
    };
    (picture.header.origin, frame, picture.header.view, size)
}

#[test]
fn a_selected_file_asks_for_its_poster_at_the_picture_area_size() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    let ask = only(&effects);
    assert_eq!(
        requested(ask),
        (
            PictureOrigin::Source,
            PictureFrame::Poster,
            PictureView::Fit,
            STAGE
        )
    );
    assert_eq!(ask.request_id, 1);
    assert_eq!(preview.view().state, StageState::Loading);
    none(preview.picture(answer(ask)));
    let view = preview.view();
    assert_eq!(view.state, StageState::Picture);
    assert_eq!(view.badge, "Original · colours assumed (BT.709)");
    assert_eq!(view.frame_text, "43 / 300");
    assert_eq!(view.time_text, "0:01.40");
    assert!(view.navigable && view.can_play && !view.can_compare);
}

#[test]
fn an_answer_to_an_older_generation_is_dropped() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    let ask = only(&effects).clone();
    let mut stale = answer(&ask);
    stale.header.generation = 0;
    none(preview.picture(stale));
    assert_eq!(preview.view().state, StageState::Loading);
    // Another file is selected before the first answers: its answer is
    // not shown, and the new file is asked for.
    let next = preview.sync(stage(source_subject(2, "b.y4m")));
    none(next);
    let next = preview.picture(answer(&ask));
    assert_eq!(preview.view().state, StageState::Loading);
    let ask = only(&next);
    assert!(ask.request_id > 1);
    assert!(matches!(
        &ask.command,
        Command::Picture { target: PictureTarget::Source { source: s }, .. } if *s == source("b.y4m")
    ));
}

#[test]
fn scrubbing_keeps_one_request_in_flight_and_asks_for_the_latest_frame() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let first = preview.input(Input::Seek(100));
    let ask = only(&first).clone();
    assert_eq!(requested(&ask).1, PictureFrame::Index { index: 100 });
    for frame in [110, 120, 130, 140] {
        none(preview.input(Input::Seek(frame)));
    }
    none(preview.input(Input::Step(1)));
    // The answer for 100 is the newest one sent: it is shown on the way,
    // and the latest position (141) goes out next.
    let next = preview.picture(answer(&ask));
    assert_eq!(preview.view().picture.map(|p| p.header.frame), Some(100));
    assert_eq!(preview.view().position, 141);
    assert_eq!(requested(only(&next)).1, PictureFrame::Index { index: 141 });
}

#[test]
fn stepping_back_to_a_seen_frame_is_served_from_the_cache() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let ask = preview.input(Input::Step(1));
    assert_eq!(requested(only(&ask)).1, PictureFrame::Index { index: 43 });
    preview.picture(answer(only(&ask)));
    // The poster was frame 42; asked for by index now, it is not cached
    // under that key, so it is asked once; 43 then comes from the cache.
    let back = preview.input(Input::Step(-1));
    preview.picture(answer(only(&back)));
    none(preview.input(Input::Step(1)));
    assert_eq!(preview.view().picture.map(|p| p.header.frame), Some(43));
}

#[test]
fn holding_shows_the_original_at_the_same_frame_and_view_and_release_returns() {
    let (mut preview, effects) = shown(result_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let view = preview.view();
    assert_eq!(view.badge, "AV2 result · colours assumed (BT.709)");
    assert!(view.can_compare);
    assert_eq!(view.hint, text::HOLD);
    let press = preview.input(Input::Compare(true));
    let ask = only(&press).clone();
    assert_eq!(
        requested(&ask),
        (
            PictureOrigin::Source,
            PictureFrame::Index { index: 42 },
            PictureView::Fit,
            STAGE
        )
    );
    // Until the original arrives the result stays, labelled as such.
    assert!(preview.view().badge.starts_with("AV2 result"));
    assert_eq!(preview.view().hint, text::LOADING_ORIGINAL);
    preview.picture(answer(&ask));
    assert!(preview.view().badge.starts_with("Original"));
    none(preview.input(Input::Compare(false)));
    let view = preview.view();
    assert!(view.badge.starts_with("AV2 result"));
    assert_eq!(view.picture.map(|p| p.header.frame), Some(42));
}

#[test]
fn an_original_that_arrives_after_release_is_not_shown_as_the_result() {
    let (mut preview, effects) = shown(result_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let ask = only(&preview.input(Input::Compare(true))).clone();
    none(preview.input(Input::Compare(false)));
    preview.picture(answer(&ask));
    assert!(preview.view().badge.starts_with("AV2 result"));
}

#[test]
fn the_cache_is_bounded_in_bytes_and_drops_the_oldest() {
    let mut cache = Cache::default();
    let big = |generation, frame| {
        picture(header(
            generation,
            PictureOrigin::Source,
            frame,
            PictureBox::PREVIEW_LIMIT.width,
            PictureBox::PREVIEW_LIMIT.height,
        ))
    };
    let key = |index| Key {
        target: PictureTarget::Source {
            source: source("a.y4m"),
        },
        frame: PictureFrame::Index { index },
        view: PictureView::Fit,
        options: PictureOptions::default(),
        size: STAGE,
    };
    for frame in 0..40 {
        cache.put(key(frame), big(frame + 1, frame), &(0..0));
        let bytes = cache.pictures.bytes;
        assert!(bytes <= CACHE_BYTES, "{bytes} bytes");
    }
    let each = big(0, 0).bytes();
    assert_eq!(cache.pictures.entries.len(), CACHE_BYTES / each);
    assert!(!cache.contains(&key(0)), "the oldest went first");
    assert!(cache.contains(&key(39)));
    // Using an entry keeps it.
    let survivor = 40 - CACHE_BYTES / each;
    assert!(cache.get(&key(survivor as u64)).is_some());
    cache.put(key(99), big(100, 99), &(0..0));
    assert!(cache.contains(&key(survivor as u64)));
    let sum =
        |store: &cache::Store| -> usize { store.entries.iter().map(|(_, p)| p.bytes()).sum() };
    assert_eq!(cache.pictures.bytes, sum(&cache.pictures));

    // Pictures and thumbnails do not push each other out.
    let size = PictureBox::FILMSTRIP;
    let cell = |index| Key {
        frame: PictureFrame::Filmstrip { index },
        size,
        ..key(0)
    };
    let small = |frame| {
        let origin = PictureOrigin::Source;
        picture(header(1, origin, frame, size.width, size.height))
    };
    for index in 0..SAVED_THUMBNAILS {
        cache.put(cell(index), small(index), &(0..0));
    }
    assert!(cache.contains(&key(99)));
    for frame in 0..40 {
        cache.put(key(frame), big(frame + 1, frame), &(0..0));
    }
    assert!((0..SAVED_THUMBNAILS).all(|index| cache.contains(&cell(index))));
    // The cells in view stay, however old they are.
    let last = SAVED_THUMBNAILS;
    cache.put(cell(last), small(last), &(0..2));
    let cells = cache.cells(&cell(0));
    assert_eq!(cells.len() as u64, SAVED_THUMBNAILS);
    assert!(cells.contains(&0) && cells.contains(&1) && cells.contains(&last));
    assert!(!cells.contains(&2), "the oldest out of view went first");
    assert_eq!(cache.thumbnails.bytes, sum(&cache.thumbnails));
}

#[test]
fn removing_a_file_drops_its_pictures_and_its_late_answer() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    assert!(preview.cached_bytes() > 0);
    for _ in 0..20 {
        let ask = preview.input(Input::Step(1));
        // Removed while its request is in flight.
        none(preview.sync(Scene::default()));
        assert_eq!(preview.cached_bytes(), 0);
        assert_eq!(preview.view().state, StageState::None);
        none(preview.picture(answer(only(&ask))));
        assert_eq!(preview.cached_bytes(), 0);
        assert!(preview.view().picture.is_none());
        // Added again: asked for afresh, shown once answered.
        let again = preview.sync(stage(source_subject(1, "a.y4m")));
        preview.picture(answer(only(&again)));
        assert_eq!(preview.view().state, StageState::Picture);
    }
    assert!(
        preview.cached_bytes()
            <= 2 * answer(&Effect {
                request_id: 0,
                command: Command::Picture {
                    generation: 0,
                    target: PictureTarget::Source {
                        source: source("a.y4m")
                    },
                    frame: PictureFrame::Poster,
                    view: PictureView::Fit,
                    options: PictureOptions::default(),
                    size: STAGE,
                },
            })
            .bytes()
    );
}

#[test]
fn nothing_is_asked_while_the_window_is_hidden_and_playback_stops() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let play = preview.input(Input::PlayPause);
    let Command::Play {
        generation, from, ..
    } = only(&play).command
    else {
        unreachable!("{play:?}")
    };
    assert_eq!(from, 42);
    let hidden = preview.input(Input::Visible(false));
    assert_eq!(only(&hidden).command, Command::StopPlayback);
    assert!(!preview.view().playing);
    none(preview.input(Input::Step(5)));
    none(preview.playback_ended(generation, Some(50)));
    let shown = preview.input(Input::Visible(true));
    assert_eq!(requested(only(&shown)).1, PictureFrame::Index { index: 47 });
}

#[test]
fn a_dead_engine_is_restarted_a_bounded_number_of_times() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    let mut ask = only(&effects).clone();
    for _ in 0..MAX_DEATHS {
        let again = preview.process_ended("signal: 9 (SIGKILL)", false);
        let resent = only(&again);
        assert_eq!(requested(resent), requested(&ask), "the same picture again");
        assert!(resent.request_id > ask.request_id);
        ask = resent.clone();
    }
    none(preview.process_ended("signal: 9 (SIGKILL)", false));
    let view = preview.view();
    assert_eq!(view.state, StageState::Unavailable);
    assert!(view.message.contains("stopped working"), "{}", view.message);
    none(preview.input(Input::Step(1)));
    // An answer resets the count: deaths must be in a row.
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    let mut ask = only(&effects).clone();
    for _ in 0..3 * MAX_DEATHS {
        let again = preview.process_ended("exit status: 101", false);
        ask = only(&again).clone();
        preview.picture(answer(&ask));
        ask = only(&preview.input(Input::Step(1))).clone();
    }
    assert_eq!(preview.process_ended("exit status: 101", false).len(), 1);
    let _ = ask;
}

#[test]
fn a_preview_that_gave_up_starts_again_on_retry_or_another_file() {
    for (subject, document) in [
        (source_subject(1, "a.y4m"), false),
        (document_subject(1), true),
    ] {
        let gave_up = || {
            let (mut preview, _) = shown(subject.clone());
            for _ in 0..=MAX_DEATHS {
                preview.process_ended("signal: 9 (SIGKILL)", false);
            }
            let view = preview.view();
            assert_eq!(view.state, StageState::Unavailable, "{}", view.message);
            assert!(view.can_retry, "{}", view.message);
            preview
        };
        let mut preview = gave_up();
        let again = preview.input(Input::Retry);
        assert!(matches!(only(&again).command, Command::Picture { .. }));
        let view = preview.view();
        assert!(!view.can_retry);
        assert_ne!(view.state, StageState::Unavailable, "{}", view.message);
        // A source picture has the full number of restarts again. A document
        // picture never starts again on its own, so it offers Retry again.
        let after = preview.process_ended("exit status: 101", false);
        if document {
            none(after);
            assert!(preview.view().can_retry);
        } else {
            only(&after);
        }

        let mut preview = gave_up();
        let other = preview.sync(stage(source_subject(2, "b.y4m")));
        let pictures = other
            .iter()
            .filter(|effect| matches!(effect.command, Command::Picture { .. }));
        assert_eq!(pictures.count(), 1, "{other:?}");
        assert_ne!(preview.view().state, StageState::Unavailable);
    }
    // A file that cannot be shown is not a failure of the process.
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    let Command::Picture { generation, .. } = only(&effects).command else {
        unreachable!()
    };
    preview.unavailable(generation, PictureFailure::Unreadable, "bad file", None);
    assert!(!preview.view().can_retry);
    none(preview.input(Input::Retry));
}

#[test]
fn an_incompatible_or_missing_engine_gives_up_at_once() {
    let (mut preview, _) = shown(source_subject(1, "a.y4m"));
    none(preview.process_ended("protocol 4", true));
    assert!(preview.view().message.contains("does not match"));
    let (mut preview, _) = shown(source_subject(1, "a.y4m"));
    none(preview.spawn_failed("engine not found"));
    assert!(preview.view().message.contains("did not start"));
    none(preview.input(Input::Step(1)));
}

#[test]
fn playback_without_timing_says_why() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    let mut untimed = answer(only(&effects));
    untimed.header.time = None;
    preview.picture(untimed);
    let view = preview.view();
    assert!(view.navigable && !view.can_play);
    assert_eq!(view.play_note, text::NO_TIMING);
    none(preview.input(Input::PlayPause));
    // An engine that refuses playback for want of timing says the same.
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let play = preview.input(Input::PlayPause);
    let Command::Play { generation, .. } = only(&play).command else {
        unreachable!()
    };
    preview.unavailable(generation, PictureFailure::NoTiming, "no timing", None);
    let view = preview.view();
    assert!(!view.playing && !view.can_play);
    assert_eq!(view.play_note, text::NO_TIMING);
}

#[test]
fn a_live_picture_for_a_job_that_ended_is_dropped() {
    let (mut preview, _) = shown(live_subject(1, 7, "a.y4m"));
    let live = |frame| picture(header(0, PictureOrigin::Live, frame, 832, 468));
    preview.live(7, live(10));
    let view = preview.view();
    assert_eq!(
        view.badge,
        "Live · frame 11 of 300 · colours assumed (BT.709)"
    );
    assert!(!view.navigable && view.can_compare);
    // Another job's picture is not this file's.
    preview.live(8, live(20));
    assert_eq!(preview.view().picture.map(|p| p.header.frame), Some(10));
    // The job completed: its late picture never stands in for the result.
    let effects = preview.sync(stage(result_subject(1, "a.y4m")));
    preview.live(7, live(30));
    let view = preview.view();
    assert_eq!(view.state, StageState::Loading);
    preview.picture(answer(only(&effects)));
    assert!(preview.view().badge.starts_with("AV2 result"));
}

/// Live pictures stop while the window is minimized or the stage shows
/// something else, start again when it shows the job, and follow the stage
/// size. A picture made for an older request is never shown.
#[test]
fn live_pictures_follow_the_window_and_stale_ones_are_dropped() {
    let live_request = |effect: Option<Effect>| match effect {
        Some(Effect {
            request_id: 7,
            command: Command::LivePictures { generation, size },
        }) => (generation, size),
        other => unreachable!("not a live request for job 7: {other:?}"),
    };
    let (mut preview, _) = shown(live_subject(1, 7, "a.y4m"));
    assert_eq!(preview.start_live(7), Some(STAGE));
    assert_eq!(preview.live_change(), None);
    let live =
        |generation, frame, w, h| picture(header(generation, PictureOrigin::Live, frame, w, h));
    preview.live(7, live(0, 10, 832, 468));
    assert_eq!(preview.view().picture.map(|p| p.header.frame), Some(10));

    preview.input(Input::Visible(false));
    assert_eq!(live_request(preview.live_change()), (1, None));
    assert_eq!(preview.live_change(), None);
    // Already on its way when pictures stopped.
    preview.live(7, live(0, 11, 832, 468));
    assert_eq!(preview.view().picture.map(|p| p.header.frame), Some(10));

    preview.input(Input::Visible(true));
    assert_eq!(live_request(preview.live_change()), (2, Some(STAGE)));
    let smaller = PictureBox {
        width: 416,
        height: 234,
    };
    preview.input(Input::Resized {
        stage: smaller,
        thumb: THUMB,
    });
    assert_eq!(live_request(preview.live_change()), (3, Some(smaller)));
    // A picture of the stage size before the resize is stale.
    preview.live(7, live(2, 12, 832, 468));
    assert_eq!(preview.view().picture.map(|p| p.header.frame), Some(10));
    preview.live(7, live(3, 13, 416, 234));
    let shown = preview
        .view()
        .picture
        .map(|p| (p.header.frame, p.header.width));
    assert_eq!(shown, Some((13, 416)));

    // Another file on the stage, then the job's again.
    preview.sync(stage(source_subject(2, "b.y4m")));
    assert_eq!(live_request(preview.live_change()), (4, None));
    preview.sync(stage(live_subject(1, 7, "a.y4m")));
    assert_eq!(live_request(preview.live_change()), (5, Some(smaller)));
    // The job ended: pictures stop once, then nothing is asked.
    preview.sync(stage(result_subject(1, "a.y4m")));
    assert_eq!(live_request(preview.live_change()), (6, None));
    assert_eq!(preview.live_change(), None);
}

/// A job that starts while the stage does not show it asks for no
/// pictures until it is shown.
#[test]
fn a_job_started_out_of_view_asks_for_no_live_pictures() {
    let (mut preview, _) = shown(source_subject(2, "b.y4m"));
    assert_eq!(preview.start_live(7), None);
    assert_eq!(preview.live_change(), None);
    preview.sync(stage(live_subject(1, 7, "a.y4m")));
    let change = preview.live_change().map(|effect| effect.command);
    assert_eq!(
        change,
        Some(Command::LivePictures {
            generation: 1,
            size: Some(STAGE)
        })
    );
}

#[test]
fn comparing_a_live_frame_reads_the_source_frame_of_the_same_index() {
    let (mut preview, _) = shown(live_subject(1, 7, "a.y4m"));
    let live = |frame| picture(header(0, PictureOrigin::Live, frame, 832, 468));
    preview.live(7, live(10));
    let ask = only(&preview.input(Input::Compare(true))).clone();
    assert_eq!(
        requested(&ask),
        (
            PictureOrigin::Source,
            PictureFrame::Index { index: 10 },
            PictureView::Fit,
            STAGE
        )
    );
    preview.picture(answer(&ask));
    // Newer live pictures wait while the original is held.
    preview.live(7, live(14));
    assert!(preview.view().badge.starts_with("Original"));
    preview.input(Input::Compare(false));
    assert_eq!(preview.view().picture.map(|p| p.header.frame), Some(14));
}

#[test]
fn playback_is_replaced_at_once_and_its_late_pictures_are_dropped() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let play = preview.input(Input::PlayPause);
    let Command::Play { generation, .. } = only(&play).command else {
        unreachable!()
    };
    let frame = |f| picture(header(generation, PictureOrigin::Source, f, 832, 468));
    preview.picture(frame(43));
    let _ = preview.take_dirty();
    preview.picture(frame(44));
    let dirty = preview.take_dirty();
    assert!(dirty.picture && dirty.view && !dirty.thumbs);
    assert_eq!(preview.view().position, 44);
    // The scrubber moved while playing: playback goes on from there at
    // once, and the old run's late pictures and end are dropped.
    let seek = preview.input(Input::Seek(200));
    let Command::Play {
        generation: next,
        from: 200,
        ..
    } = only(&seek).command
    else {
        unreachable!("{seek:?}")
    };
    assert!(next > generation);
    preview.picture(frame(45));
    none(preview.playback_ended(generation, Some(45)));
    assert_eq!(preview.view().position, 200);
    assert!(preview.view().playing);
    // A step pauses and asks for the one frame.
    let step = preview.input(Input::Step(1));
    assert_eq!(requested(only(&step)).1, PictureFrame::Index { index: 201 });
    assert!(!preview.view().playing);
}

#[test]
fn compare_during_playback_plays_the_other_side_from_the_current_frame() {
    let (mut preview, effects) = shown(result_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let play = preview.input(Input::PlayPause);
    let Command::Play { generation, .. } = only(&play).command else {
        unreachable!()
    };
    preview.picture(picture(header(
        generation,
        PictureOrigin::Result,
        60,
        832,
        468,
    )));
    let switch = preview.input(Input::Compare(true));
    let Command::Play {
        target: PictureTarget::Source { .. },
        from: 60,
        ..
    } = only(&switch).command
    else {
        unreachable!("{switch:?}")
    };
}

#[test]
fn pausing_stops_playback_without_asking_for_the_shown_frame_again() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let play = preview.input(Input::PlayPause);
    let Command::Play { generation, .. } = only(&play).command else {
        unreachable!()
    };
    preview.picture(picture(header(
        generation,
        PictureOrigin::Source,
        50,
        832,
        468,
    )));
    let pause = preview.input(Input::PlayPause);
    assert_eq!(only(&pause).command, Command::StopPlayback);
    none(preview.playback_ended(generation, Some(50)));
    assert_eq!(preview.view().position, 50);
}

#[test]
fn thumbnails_go_one_at_a_time_after_the_stage_and_failures_are_not_retried() {
    let mut preview = Preview::new();
    preview.input(Input::Resized {
        stage: STAGE,
        thumb: THUMB,
    });
    let scene = Scene {
        stage: Some(source_subject(1, "a.y4m")),
        thumbs: vec![
            (1, source("a.y4m")),
            (2, source("b.y4m")),
            (3, source("c.y4m")),
        ],
    };
    let stage_ask = only(&preview.sync(scene.clone())).clone();
    assert_eq!(requested(&stage_ask).3, STAGE);
    let thumb = preview.picture(answer(&stage_ask));
    assert_eq!(
        requested(only(&thumb)),
        (
            PictureOrigin::Source,
            PictureFrame::Poster,
            PictureView::Fit,
            THUMB
        )
    );
    let next = preview.picture(answer(only(&thumb)));
    assert!(preview.thumbnail(1).is_some() && preview.thumbnail(2).is_none());
    let Command::Picture { generation, .. } = only(&next).command else {
        unreachable!()
    };
    let last = preview.unavailable(generation, PictureFailure::Unreadable, "gone", None);
    preview.picture(answer(only(&last)));
    assert!(preview.thumbnail(3).is_some());
    none(preview.sync(scene));
    assert!(preview.take_dirty().thumbs);
}

#[test]
fn a_frame_past_the_end_teaches_the_frame_count() {
    let subject = Subject::Source {
        item: 1,
        source: source("a.mp4"),
        frames: None,
        size: (1920, 1080),
    };
    let (mut preview, effects) = shown(subject);
    let mut poster = answer(only(&effects));
    poster.header.frame_count = None;
    preview.picture(poster);
    let ask = preview.input(Input::Seek(500));
    let Command::Picture { generation, .. } = only(&ask).command else {
        unreachable!()
    };
    let next = preview.unavailable(generation, PictureFailure::OutOfRange, "no frame 500", None);
    assert_eq!(requested(only(&next)).1, PictureFrame::Index { index: 499 });
    assert_eq!(preview.view().frames, 500);
}

#[test]
fn actual_pixels_start_centred_and_follow_the_engines_origin() {
    let (mut preview, effects) = shown(source_subject(1, "a.y4m"));
    preview.picture(answer(only(&effects)));
    let ask = only(&preview.input(Input::ToggleNative)).clone();
    let centre = PictureView::Native {
        x: (1920 - 832) / 2,
        y: (1080 - 468) / 2,
    };
    assert_eq!(requested(&ask).2, centre);
    let mut got = answer(&ask);
    got.header.view = PictureView::Native { x: 500, y: 300 };
    none(preview.picture(got));
    assert!(preview.view().native);
    let pan = preview.input(Input::Pan {
        dx: 10_000,
        dy: -10,
    });
    assert_eq!(
        requested(only(&pan)).2,
        PictureView::Native {
            x: 1920 - 832,
            y: 290
        }
    );
}

#[test]
fn an_unavailable_picture_says_why_inside_the_area() {
    let (mut preview, effects) = shown(result_subject(1, "a.y4m"));
    let Command::Picture { generation, .. } = only(&effects).command else {
        unreachable!()
    };
    none(preview.unavailable(generation, PictureFailure::Unreadable, "No such file", None));
    let view = preview.view();
    assert_eq!(view.state, StageState::Unavailable);
    assert!(view.message.contains("converted file cannot be read"));
    assert!(!view.navigable && !view.can_compare);
}

/// A disk on which nothing exists.
struct NoFiles;

impl Disk for NoFiles {
    fn kind(&self, _: &Path) -> Kind {
        Kind::Missing
    }
}

fn facts() -> SourceFacts {
    SourceFacts {
        file: None,
        reader: SourceReader::Y4m,
        fingerprint: source("a.y4m").fingerprint,
        video_stream: 0,
        video_tracks: Vec::new(),
        omissions: Omissions::default(),
        width: 640,
        height: 360,
        frame_rate: Rational { num: 25, den: 1 },
        pixel_aspect: None,
        color: SourceColor::default(),
        bit_depth: 8,
        chroma: ChromaLayout::Yuv420,
        frame_count: Some(30),
        disclosures: Vec::new(),
    }
}

#[test]
fn the_scene_follows_the_file_from_source_to_live_to_result() {
    let now = Instant::now();
    let mut state = AppState::default();
    let apply = |state: &mut AppState, intent| apply_checked(state, intent, now, &NoFiles).effects;
    apply(
        &mut state,
        Intent::EngineAnswered(Ok(studio_domain::protocol::Capabilities {
            encode_outputs: studio_domain::settings::OutputKind::ALL.to_vec(),
            media_tool: None,
            analysis_framings: Vec::new(),
            analysis_evidence: None,
            options: None,
            vmaf: None,
        })),
    );
    let effects = apply(&mut state, Intent::FilesOpened(vec![abs("/videos/a.y4m")]));
    assert!(matches!(scene(&state).stage, Some(Subject::Loading { .. })));
    let Some(StateEffect::Probe { request, .. }) = effects.first() else {
        unreachable!("{effects:?}")
    };
    apply(
        &mut state,
        Intent::ProbeAnswered {
            id: request.id,
            result: Ok(facts()),
        },
    );
    assert_eq!(
        scene(&state).stage,
        Some(Subject::Source {
            item: 1,
            source: source("a.y4m"),
            frames: Some(30),
            size: (640, 360),
        })
    );
    assert_eq!(scene(&state).thumbs, [], "one file has no rows");
    let effects = apply(&mut state, Intent::ConvertRequested);
    let Some(StateEffect::Start { id, job }) = effects.first() else {
        unreachable!("{effects:?}")
    };
    let (id, destination) = (*id, job.destination.clone());
    assert!(matches!(scene(&state).stage, Some(Subject::Live { job, .. }) if job == id));
    for stage in [Stage::Verifying, Stage::Publishing] {
        apply(
            &mut state,
            Intent::Job {
                id,
                input: JobInput::Event(Event::Stage { stage }),
            },
        );
    }
    apply(
        &mut state,
        Intent::Job {
            id,
            input: JobInput::Event(Event::Completed {
                report: JobReport {
                    timing: None,
                    trace: None,
                    pass_digest: None,
                    destination: destination.clone(),
                    frames: 30,
                    bytes: 1,
                    published: None,
                    checks: Vec::new(),
                    disclosures: Vec::new(),
                },
            }),
        },
    );
    assert!(matches!(
        scene(&state).stage,
        Some(Subject::Result { path, .. }) if path == destination
    ));
}

#[test]
fn partial_updates_keep_the_decode_request_and_completion_verifies_the_selected_output() {
    let full = document_subject(1);
    let prefix = |bytes| {
        let mut subject = full.clone();
        let Subject::Document { digest, .. } = &mut subject else {
            unreachable!("a document subject")
        };
        digest.bytes = bytes;
        subject
    };
    let (mut preview, initial) = shown(prefix(100));
    let next_prefix = prefix(500);
    none(preview.sync(stage(next_prefix.clone())));
    assert_eq!(
        preview.document_request_generation(),
        Some(only(&initial).request_id)
    );
    let seek = preview.input(Input::SeekOutput(2));
    let Command::Picture { target, frame, .. } = &only(&seek).command else {
        unreachable!("a picture request")
    };
    assert_eq!(Some(target.clone()), next_prefix.target());
    assert_eq!(*frame, PictureFrame::Index { index: 1 });

    let verified = preview.sync(stage(full.clone()));
    let Command::Picture { target, frame, .. } = &only(&verified).command else {
        unreachable!("a verified picture request")
    };
    assert_eq!(Some(target.clone()), full.target());
    assert_eq!(*frame, PictureFrame::Index { index: 1 });
}

#[test]
fn layer_feedback_matches_the_active_document_generation() {
    use studio_domain::layers::LayerScope;

    for policy in [
        LayerDecodeSelection::OperatingPoint {
            scope: LayerScope::Extended { id: 0 },
            set: 2,
            point: 0,
        },
        LayerDecodeSelection::EmbeddedLayer { id: 0 },
    ] {
        check_layer_feedback(policy);
    }
}

fn check_layer_feedback(policy: LayerDecodeSelection) {
    let initial = document_subject(7);
    let (mut preview, opening) = shown(initial.clone());
    let old_generation = only(&opening).request_id;
    let mut selected = initial;
    let Subject::Document { selection, .. } = &mut selected else {
        unreachable!("a document subject");
    };
    *selection = policy;
    let switch = preview.sync(stage(selected));
    let [close, open] = switch.as_slice() else {
        unreachable!("{switch:?}");
    };
    assert_eq!(
        close.command,
        Command::CloseDocumentPlayback { document: 7 }
    );
    none(preview.picture(output_picture(old_generation, 0, None)));
    assert!(preview.take_layer_decode_feedback().is_none());

    preview.picture(output_picture(open.request_id, 0, None));
    assert_eq!(
        preview.take_layer_decode_feedback(),
        Some((7, policy, LayerDecodeStatus::Active))
    );

    let grain = preview.input(Input::Grain(GrainPolicy::Skip));
    assert_eq!(
        preview.take_layer_decode_feedback(),
        Some((7, policy, LayerDecodeStatus::Pending))
    );
    none(preview.unavailable(
        open.request_id,
        PictureFailure::Unreadable,
        "old error",
        None,
    ));
    assert!(preview.take_layer_decode_feedback().is_none());
    none(preview.unavailable(
        only(&grain).request_id,
        PictureFailure::Unsupported,
        "Cannot decode this operating point.",
        None,
    ));
    assert_eq!(
        preview.take_layer_decode_feedback(),
        Some((
            7,
            policy,
            LayerDecodeStatus::Rejected("Cannot decode this operating point.".into()),
        ))
    );
}

fn document_subject(document: u64) -> Subject {
    let source = source("clip.obu");
    Subject::Document {
        document,
        fingerprint: source.fingerprint,
        path: source.path,
        selection: LayerDecodeSelection::Default,
        digest: Box::new(studio_domain::analysis::SourceDigest {
            sha256: "0".repeat(64),
            bytes: source.fingerprint.len,
        }),
    }
}

fn test_picture_info() -> DocumentPictureInfo {
    let chroma = SampleRect {
        x: 1,
        y: 2,
        width: 960,
        height: 540,
    };
    DocumentPictureInfo {
        bit_depth: 10,
        chroma: ChromaLayout::Yuv420,
        coded_width: 1924,
        coded_height: 1084,
        y: SampleRect {
            x: 2,
            y: 4,
            width: 1920,
            height: 1080,
        },
        u: Some(chroma),
        v: Some(chroma),
        color: None,
        chroma_position: None,
        film_grain: true,
    }
}

fn output_picture(generation: u64, frame: u64, interval: Option<MediaTime>) -> Picture {
    picture(PictureHeader {
        time: None,
        frame_count: None,
        document_info: Some(Box::new(test_picture_info())),
        output: Some(OutputEvent {
            ordinal: frame,
            unit_offset: 20,
            unit_len: 30,
            extended_layer: 0,
            embedded_layer: 0,
            temporal_layer: 1,
            coded_offset: Some(15),
            showing_offset: Some(22),
            sequence_offset: Some(5),
            interval,
        }),
        ..header(generation, PictureOrigin::Document, frame, 2, 2)
    })
}

#[test]
fn reference_preview_verifies_the_coded_source_without_replacing_the_main_picture() {
    use studio_domain::identity::DecodeLayers;
    use studio_domain::references::ReferenceFrame;

    let subject = document_subject(7);
    let Some(target) = subject.target() else {
        unreachable!("expected a document picture target")
    };
    let frame = ReferenceFrame {
        coded_offset: 15,
        sequence_offset: 5,
        layers: DecodeLayers {
            extended: 0,
            embedded: 0,
            temporal: 0,
        },
        width: 1924,
        height: 1084,
    };
    let (mut preview, opening) = shown(subject);
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let sample = preview.input(Input::ReadSample {
        x: Some(0),
        y: Some(0),
    });
    let Command::PictureSample {
        generation,
        ordinal,
        grain,
        point,
        ..
    } = only(&sample).command
    else {
        unreachable!("Expected a sample request.");
    };
    assert!(preview.document_decoding());
    let request = preview.request_reference_preview(target.clone(), frame, 1);
    let [cancel, request] = request.as_slice() else {
        unreachable!("Expected sample cancellation before the reference request.");
    };
    assert!(matches!(cancel.command, Command::StopPlayback));
    assert_eq!(cancel.request_id, generation);
    assert!(!preview.document_decoding());
    let late = SampleColor::single(point.plane, 10);
    preview.sample_answer(generation, ordinal, grain, point, late);
    assert_eq!(code(&preview), None);
    assert!(matches!(
        request.command,
        Command::Picture {
            frame: PictureFrame::Index { index: 1 },
            view: PictureView::Fit,
            size: PictureBox {
                width: 240,
                height: 136
            },
            ..
        }
    ));
    assert_eq!(preview.document_request_generation(), None);
    assert!(preview.block_picture().is_some());
    // The output uses a later temporal layer to display the coded reference.
    // The pixel that waited for it is read next.
    let read = preview.picture(output_picture(request.request_id, 1, None));
    assert!(matches!(only(&read).command,
        Command::PictureSample { point: sent, .. } if sent == point));
    assert_eq!(
        preview
            .reference_preview()
            .and_then(Result::ok)
            .map(|picture| picture.header.frame),
        Some(1)
    );
    assert_eq!(preview.view().frame_text, "Output 1");

    let request = preview.request_reference_preview(
        target,
        ReferenceFrame {
            coded_offset: 16,
            ..frame
        },
        1,
    );
    let [_, request] = request.as_slice() else {
        unreachable!("{request:?}");
    };
    preview.picture(output_picture(request.request_id, 1, None));
    assert!(matches!(preview.reference_preview(), Some(Err(_))));
    assert_eq!(preview.view().frame_text, "Output 1");
}

#[test]
fn reference_preview_cancellation_rejects_late_pictures() {
    use studio_domain::identity::DecodeLayers;
    use studio_domain::references::ReferenceFrame;

    let subject = document_subject(7);
    let Some(target) = subject.target() else {
        unreachable!("expected a document picture target")
    };
    let (mut preview, opening) = shown(subject);
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let request = preview.request_reference_preview(
        target,
        ReferenceFrame {
            coded_offset: 15,
            sequence_offset: 5,
            layers: DecodeLayers {
                extended: 0,
                embedded: 0,
                temporal: 1,
            },
            width: 1924,
            height: 1084,
        },
        1,
    );
    let generation = only(&request).request_id;
    let cancel = preview.clear_reference_preview();
    assert_eq!(
        only(&cancel),
        &Effect {
            request_id: generation,
            command: Command::StopPlayback
        }
    );
    none(preview.picture(output_picture(generation, 1, None)));
    assert!(preview.reference_preview().is_none());
    assert_eq!(preview.view().frame_text, "Output 1");
}

#[test]
fn next_at_a_partial_boundary_preserves_the_picture_with_no_frame_count() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let next = only(&preview.input(Input::Step(1))).request_id;
    none(preview.unavailable(
        next,
        PictureFailure::PartialCoverage,
        "Partial index.",
        None,
    ));
    let view = preview.view();
    assert_eq!(view.frame_text, "Output 1");
    assert!(view.picture.is_some());
    assert_eq!(view.frames, 0);
    assert_eq!(view.seek_error, "Partial index.");
}

#[test]
fn rapid_document_seeks_and_cancel_discard_old_work() {
    use studio_domain::preview::PictureStage;

    let (mut preview, opening) = shown(document_subject(7));
    let first = only(&opening).request_id;
    preview.picture(output_picture(first, 0, None));
    assert_eq!(preview.output_byte(1), Some((7, 15)));
    assert_eq!(preview.output_byte(2), Some((7, 22)));
    assert_eq!(preview.view().frame_text, "Output 1");
    assert!(preview.cached_bytes() > 0);

    let old = only(&preview.input(Input::SeekOutput(27))).request_id;
    preview.progress(old, PictureStage::Replay, 9, Some(26));
    let view = preview.view();
    assert!(view.decode_work.contains("9 / 26"));
    // The old picture stays, and says that another one is on its way.
    assert_eq!(view.picture.map(|p| p.header.frame), Some(0));
    assert_eq!(view.badge, "Decoding to output 27…");
    assert_eq!((view.frame_text.as_str(), view.position), ("Output 27", 26));
    assert_eq!(preview.output_byte(1), None);
    let latest = only(&preview.input(Input::SeekOutput(3))).request_id;
    preview.progress(old, PictureStage::Replay, 25, Some(26));
    none(preview.picture(output_picture(old, 26, None)));
    let view = preview.view();
    assert_eq!(view.decode_work, "", "no engine progress yet");
    assert_eq!(view.picture.map(|p| p.header.frame), Some(0));

    let cancel = preview.input(Input::CancelDecode);
    assert_eq!(only(&cancel).command, Command::StopPlayback);
    assert_eq!(only(&cancel).request_id, latest);
    none(preview.picture(output_picture(latest, 2, None)));
    assert_eq!(preview.view().message, "Decode cancelled.");
    assert_eq!(preview.view().decode_work, "");
    assert!(preview.view().picture.is_none());

    let retry = only(&preview.input(Input::SeekOutput(3))).request_id;
    preview.picture(output_picture(retry, 2, None));
    assert_eq!(preview.view().frame_text, "Output 3");
    assert_eq!(preview.output_byte(2), Some((7, 22)));
}

#[test]
fn document_switch_close_and_worker_death_clear_pictures_and_links() {
    let (mut preview, opening) = shown(document_subject(7));
    let old = only(&opening).request_id;
    preview.picture(output_picture(old, 0, None));
    let seek = only(&preview.input(Input::Step(1))).request_id;

    // The same path under a new document read must have its own generation.
    let switch = preview.sync(stage(document_subject(8)));
    let [close, open] = switch.as_slice() else {
        unreachable!("{switch:?}");
    };
    assert_eq!(
        close.command,
        Command::CloseDocumentPlayback { document: 7 }
    );
    none(preview.picture(output_picture(seek, 1, None)));
    assert!(preview.view().picture.is_none());
    preview.picture(output_picture(open.request_id, 0, None));
    assert_eq!(preview.output_byte(0), Some((8, 20)));
    let play = only(&preview.input(Input::PlayPause)).request_id;
    preview.picture(output_picture(play, 1, None));

    none(preview.process_ended("exit", false));
    assert_eq!(preview.view().state, StageState::Unavailable);
    assert!(!preview.view().playing);
    none(preview.picture(output_picture(play, 2, None)));
    assert!(preview.view().picture.is_none());
    assert_eq!(preview.output_byte(0), None);

    assert_eq!(
        only(&preview.sync(Scene::default())).command,
        Command::CloseDocumentPlayback { document: 8 }
    );
    assert_eq!(preview.view().state, StageState::None);
    none(preview.picture(output_picture(open.request_id, 0, None)));
    assert!(preview.view().picture.is_none());
}

#[test]
fn document_timing_and_output_count_use_only_decoder_evidence() {
    let (mut preview, opening) = shown(document_subject(7));
    let first = only(&opening).request_id;
    preview.picture(output_picture(first, 0, None));
    let view = preview.view();
    assert!(view.can_play);
    assert_eq!(view.time_text, "");
    assert!(view.play_note.contains("assumes 30 fps"));
    assert!(view.assumes_rate);
    let seek = only(&preview.input(Input::SeekOutput(99))).request_id;
    none(preview.unavailable(seek, PictureFailure::OutOfRange, "output absent", None));
    assert_eq!(preview.view().frames, 0);
    assert!(preview.view().picture.is_none());

    let request = only(&preview.input(Input::SeekOutput(2))).request_id;
    let interval = Some(MediaTime { num: 1, den: 24 });
    preview.picture(output_picture(request, 1, interval));
    let view = preview.view();
    assert_eq!(view.play_note, "");
    assert!(!view.assumes_rate);
    assert_eq!(view.time_text, "");
    let play = only(&preview.input(Input::PlayPause)).request_id;
    preview.picture(output_picture(play, 4, interval));
    none(preview.playback_ended(play, Some(4)));
    assert_eq!(preview.view().frame_text, "Output 5 / 5");
}

#[test]
fn the_time_text_keeps_one_meaning_and_one_length() {
    let (mut preview, opening) = shown(document_subject(7));
    let show = |preview: &mut Preview, request, frame, hundredths: Option<u64>| {
        let mut answer = output_picture(request, frame, None);
        answer.header.time = hundredths.map(|num| MediaTime { num, den: 100 });
        preview.picture(answer);
        preview.view()
    };
    show(&mut preview, only(&opening).request_id, 0, Some(0));
    let play = only(&preview.input(Input::PlayPause)).request_id;
    let times = [None, None, Some(6), None, Some(10)];
    let texts: Vec<_> = (1..)
        .zip(times)
        .map(|(frame, time)| {
            let view = show(&mut preview, play, frame, time);
            assert!(view.playing && !view.assumes_rate && view.play_note.is_empty());
            view.time_text
        })
        .collect();
    assert_eq!(
        texts,
        ["0:00.00", "0:00.00", "0:00.06", "0:00.06", "0:00.10"]
    );
    // The last time does not stay for a long part without times.
    let view = show(&mut preview, play, 60, None);
    assert_eq!(view.time_text, text::NO_TIME);

    // A picture that the user stops at has only its own time.
    let request = only(&preview.input(Input::SeekOutput(8))).request_id;
    let view = show(&mut preview, request, 7, None);
    assert!(!view.playing && !view.assumes_rate);
    assert_eq!(view.time_text, text::NO_TIME);
    assert_eq!(view.time_text.len(), texts[0].len());
    assert!(
        !view.accessible.contains(text::NO_TIME),
        "{}",
        view.accessible
    );

    // Another document starts without the times of this one.
    let opening = preview.sync(Scene {
        stage: Some(document_subject(8)),
        ..Scene::default()
    });
    let request = opening
        .iter()
        .find(|effect| matches!(effect.command, Command::Picture { .. }))
        .unwrap_or_else(|| unreachable!("{opening:?}"))
        .request_id;
    let view = show(&mut preview, request, 0, None);
    assert!(view.assumes_rate && view.time_text.is_empty());
}

#[test]
fn invalid_output_number_preserves_the_assumed_playback_rate() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let play = only(&preview.input(Input::PlayPause)).request_id;

    none(preview.input(Input::SeekOutput(0)));
    preview.picture(output_picture(play, 1, None));
    let view = preview.view();
    assert!(view.playing);
    assert_eq!(view.seek_error, "Enter a positive output number.");
    assert!(view.play_note.contains("assumes 30 fps"));

    let request = only(&preview.input(Input::SeekOutput(3))).request_id;
    preview.picture(output_picture(request, 2, None));
    let view = preview.view();
    assert_eq!(view.seek_error, "");
    assert!(view.play_note.contains("assumes 30 fps"));
}

#[test]
fn next_at_the_end_restores_the_last_output_and_confirms_the_count() {
    let (mut preview, opening) = shown(document_subject(7));
    let first = only(&opening).request_id;
    preview.picture(output_picture(first, 0, None));

    let next = only(&preview.input(Input::Step(1))).request_id;
    assert_eq!(preview.view().position, 1);

    none(preview.unavailable(next, PictureFailure::OutOfRange, "end of file", None));
    let view = preview.view();
    assert_eq!(view.frame_text, "Output 1 / 1");
    assert_eq!(view.picture.map(|picture| picture.header.frame), Some(0));
    assert_eq!(preview.output_byte(1), Some((7, 15)));
    none(preview.input(Input::Step(1)));
}

#[test]
fn exact_samples_follow_the_displayed_output_plane_and_grain() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let plane_request = preview.input(Input::Surface(PictureSurface::U));
    let view = preview.view();
    assert!(view.picture.is_some(), "the RGB picture stays until then");
    assert!(!view.viewer.can_sample, "it has other coordinates");
    let plane_generation = only(&plane_request).request_id;
    let chroma_picture = |generation, grain| {
        let mut picture = output_picture(generation, 0, None);
        picture.header.options = PictureOptions {
            surface: PictureSurface::U,
            grain,
        };
        picture.header.frame_width = 960;
        picture.header.frame_height = 540;
        picture
    };
    preview.picture(chroma_picture(plane_generation, GrainPolicy::Apply));
    let point = SamplePoint {
        plane: SamplePlane::U,
        x: 959,
        y: 539,
    };
    let ask = || Input::ReadSample {
        x: Some(point.x),
        y: Some(point.y),
    };
    let chroma = |u, v| SampleColor {
        codes: [None, Some(u), Some(v)],
        rgb: None,
    };
    let sample = preview.input(ask());
    assert!(matches!(only(&sample).command,
        Command::PictureSample { ordinal: 0, grain: GrainPolicy::Apply, point: sent, .. } if sent == point));
    let old_sample = only(&sample).request_id;
    assert!(preview.update_busy());
    preview.sample_answer(old_sample, 1, GrainPolicy::Apply, point, chroma(900, 1));
    assert!(preview.update_busy());
    assert_eq!(code(&preview), None);

    let grain_request = preview.input(Input::Grain(GrainPolicy::Skip));
    preview.sample_answer(old_sample, 0, GrainPolicy::Apply, point, chroma(900, 1));
    assert_eq!(code(&preview), None);
    none(preview.picture(chroma_picture(plane_generation, GrainPolicy::Apply)));
    // The same position is read again without grain.
    let sample = preview.picture(chroma_picture(
        only(&grain_request).request_id,
        GrainPolicy::Skip,
    ));
    assert!(matches!(only(&sample).command,
        Command::PictureSample { ordinal: 0, grain: GrainPolicy::Skip, point: sent, .. } if sent == point));
    let exact = only(&sample).request_id;
    preview.sample_answer(exact, 0, GrainPolicy::Skip, point, chroma(1023, 512));
    assert!(!preview.update_busy());
    let view = preview.view().viewer;
    assert_eq!(view.reading, Some((point, chroma(1023, 512))));
    assert_eq!(view.sample_title, "Sample in the U plane");
    assert_eq!(
        view.sample_copy,
        "Picture 1 · U plane X 959, Y 539 · U 1023 · V 512"
    );

    let seek = preview.input(Input::Step(1));
    assert!(matches!(
        only(&seek).command,
        Command::Picture {
            options: PictureOptions {
                surface: PictureSurface::U,
                grain: GrainPolicy::Skip
            },
            ..
        }
    ));
    preview.sample_answer(exact, 0, GrainPolicy::Skip, point, chroma(1, 2));
    assert_eq!(code(&preview), Some(1023), "a late answer changes nothing");
}

/// A step must not blank the stage and the inspector while the next picture
/// decodes. The old picture is only a drawing: nothing else may use it.
#[test]
fn a_step_keeps_the_picture_and_the_pixel_until_the_next_ones_arrive() {
    use studio_domain::preview::PictureStage;

    let (mut preview, opening) = shown(document_subject(7));
    let mut first = output_picture(only(&opening).request_id, 0, None);
    first.header.time = Some(MediaTime { num: 1, den: 4 });
    preview.picture(first);
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 2,
        y: 3,
    };
    let color = |code| SampleColor {
        codes: [Some(code), Some(513), Some(514)],
        rgb: Some([1, 2, 3]),
    };
    let read = preview.input(Input::ReadSample {
        x: Some(2),
        y: Some(3),
    });
    let grain = GrainPolicy::Apply;
    none(preview.sample_answer(only(&read).request_id, 0, grain, point, color(700)));
    let before = preview.view();

    let request = |effects: &[Effect]| {
        effects
            .iter()
            .find(|effect| matches!(effect.command, Command::Picture { .. }))
            .unwrap_or_else(|| unreachable!("{effects:?}"))
            .request_id
    };
    let same = |preview: &Preview| {
        let view = preview.view();
        assert_eq!(view.state, StageState::Picture);
        assert_eq!(view.picture.map(|p| p.header.frame), Some(0));
        assert_eq!(view.badge, before.badge);
        assert_eq!(view.frame_text, before.frame_text);
        assert_eq!(view.time_text, before.time_text);
        assert_eq!(view.assumes_rate, before.assumes_rate);
        assert!(view.viewer.can_sample && view.viewer.can_zoom_in);
        assert_eq!(view.viewer.sample_copy, before.viewer.sample_copy);
        assert_eq!(view.viewer.sample_cell, before.viewer.sample_cell);
        assert!(preview.document_header(7).is_some_and(|h| h.frame == 0));
        // Links, blocks and measurements never come from the old picture.
        assert!(preview.waiting());
        assert_eq!(preview.output_byte(0), None);
        assert!(preview.block_picture().is_none());
        assert!(preview.scope_query().is_none());
    };
    preview.input(Input::Step(1));
    same(&preview);
    assert_eq!(preview.view().position, 1, "the slider follows the user");
    // A second step before the first answer keeps the same picture.
    let step = request(&preview.input(Input::Step(1)));
    same(&preview);

    let read = preview.picture(output_picture(step, 2, None));
    let view = preview.view();
    assert_eq!(view.frame_text, "Output 3");
    assert_eq!(view.viewer.sample_copy, before.viewer.sample_copy);
    let Command::PictureSample {
        ordinal: 2,
        point: sent,
        ..
    } = only(&read).command
    else {
        unreachable!("{read:?}");
    };
    assert_eq!(sent, point);
    preview.sample_answer(only(&read).request_id, 2, grain, point, color(701));
    assert_eq!(
        preview.view().viewer.sample_copy,
        "Picture 3 · X 2, Y 3 · RGB 1, 2, 3 · Y 701 · U 513 · V 514"
    );

    // A late picture says so on the stage and in the filmstrip.
    preview.sync_filmstrip_timeline(7, Some(9), true, Vec::new());
    let marks = |preview: &Preview| {
        let strip = preview.filmstrip();
        let find = |mark: fn(&FilmstripCellView<'_>) -> bool| {
            strip.items.iter().find(|c| mark(c)).map(|c| c.ordinal)
        };
        (find(|c| c.committed), find(|c| c.pending))
    };
    let step = request(&preview.input(Input::Step(1)));
    assert_eq!(marks(&preview), (Some(2), None));
    let _ = preview.take_dirty();
    preview.progress(step, PictureStage::Replay, 1, Some(3));
    assert!(preview.take_dirty().thumbs);
    assert_eq!(marks(&preview), (Some(2), Some(3)));
    assert_eq!(preview.view().badge, "Decoding to output 4…");
    // A failure takes the old picture away.
    none(preview.unavailable(step, PictureFailure::Unreadable, "damaged", None));
    let view = preview.view();
    assert_eq!(view.state, StageState::Unavailable);
    assert!(view.picture.is_none() && !view.viewer.can_sample);
}

/// New block outlines over the old picture, or the picture without them, read
/// as a blink on every step.
#[test]
fn the_next_picture_waits_for_its_block_outlines() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.wait_for_blocks(true);
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let on_screen = |preview: &Preview| preview.view().picture.map(|p| p.header.frame);
    let outlined = |preview: &Preview| preview.outlined_picture().map(|p| p.output.ordinal);
    assert_eq!(on_screen(&preview), Some(0), "nothing else to look at");
    assert_eq!(outlined(&preview), Some(0));
    let step = |preview: &mut Preview| {
        let effects = preview.input(Input::Step(1));
        let Some(picture) = effects
            .iter()
            .find(|effect| matches!(effect.command, Command::Picture { .. }))
        else {
            unreachable!("{effects:?}")
        };
        picture.request_id
    };

    let request = step(&mut preview);
    assert_eq!(outlined(&preview), None);
    preview.picture(output_picture(request, 1, None));
    assert!(preview.changing_picture());
    assert_eq!(
        (on_screen(&preview), outlined(&preview)),
        (Some(0), Some(1))
    );
    preview.show_next();
    assert!(!preview.changing_picture());
    assert_eq!(
        (on_screen(&preview), outlined(&preview)),
        (Some(1), Some(1))
    );

    // The user went on, so the picture that waited is of no use.
    let request = step(&mut preview);
    preview.picture(output_picture(request, 2, None));
    let request = step(&mut preview);
    none(preview.show_next());
    assert_eq!((on_screen(&preview), outlined(&preview)), (Some(1), None));
    preview.picture(output_picture(request, 3, None));
    preview.show_next();
    assert_eq!(on_screen(&preview), Some(3));

    // Without outlines nothing waits.
    preview.wait_for_blocks(false);
    let request = step(&mut preview);
    preview.picture(output_picture(request, 4, None));
    assert_eq!(on_screen(&preview), Some(4));
}

/// A click must not blank the panel or move its rows for the time of a read.
#[test]
fn a_reading_stays_in_view_until_the_next_answer() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let at = |x, y| SamplePoint {
        plane: SamplePlane::Y,
        x,
        y,
    };
    let read = |point: SamplePoint| Input::ReadSample {
        x: Some(point.x),
        y: Some(point.y),
    };
    let color = |code, red| SampleColor {
        codes: [Some(code), Some(513), Some(514)],
        rgb: Some([red, 2, 3]),
    };
    let answer = |preview: &mut Preview, id, point, color| {
        none(preview.sample_answer(id, 0, GrainPolicy::Apply, point, color));
    };
    let first = only(&preview.input(read(at(2, 3)))).request_id;
    let view = preview.view();
    assert_eq!((view.decode_work.as_str(), view.viewer.reading), ("", None));
    assert_eq!(view.viewer.sample_cell, Some((2, 3)), "marked at once");
    answer(&mut preview, first, at(2, 3), color(700, 1));
    let old = preview.view().viewer;
    assert_eq!(
        old.sample_copy,
        "Picture 1 · X 2, Y 3 · RGB 1, 2, 3 · Y 700 · U 513 · V 514"
    );

    let second = only(&preview.input(read(at(4, 5)))).request_id;
    let view = preview.view();
    assert_eq!(view.decode_work, "");
    assert_eq!(view.viewer.reading, old.reading);
    assert_eq!(view.viewer.sample_copy, old.sample_copy);
    assert_eq!(view.viewer.sample_cell, Some((4, 5)));
    assert!(view.viewer.can_sample);
    answer(&mut preview, second, at(4, 5), color(701, 9));
    let new = Some((at(4, 5), color(701, 9)));
    assert_eq!(preview.view().viewer.reading, new);

    // A measurement leaves the pixel alone.
    let scope = preview.load_scope();
    assert!(matches!(only(&scope).command, Command::PictureScope { .. }));
    assert_eq!(preview.view().viewer.reading, new);
    preview.input(Input::CancelScope);
    assert_eq!(preview.view().viewer.reading, new);

    // Values never stand next to a position that they do not belong to.
    none(preview.input(Input::ReadSample {
        x: Some(u32::MAX),
        y: Some(0),
    }));
    let view = preview.view().viewer;
    assert!(view.sample_text.starts_with("Enter X from 0 to "));
    assert_eq!((view.reading, view.sample_cell), (None, None));
}

#[test]
fn a_click_during_a_zoom_is_read_from_the_new_picture() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let zoom = preview.input(Input::Zoom(4));
    let Command::Picture { view: crop, .. } = only(&zoom).command else {
        unreachable!("{zoom:?}");
    };
    assert!(preview.view().viewer.can_sample, "the fields stay enabled");
    none(preview.input(Input::ReadSample {
        x: Some(2),
        y: Some(3),
    }));
    let mut picture = output_picture(only(&zoom).request_id, 0, None);
    picture.header.view = crop;
    let read = preview.picture(picture);
    assert!(matches!(
        only(&read).command,
        Command::PictureSample {
            point: SamplePoint { x: 2, y: 3, .. },
            ..
        }
    ));
    assert_eq!(
        preview.view().viewer.sample_cell,
        None,
        "the crop in the middle does not show this pixel"
    );
    // A click that waits is read from the picture that the user goes to.
    preview.input(Input::Zoom(8));
    none(preview.input(Input::ReadSample {
        x: Some(2),
        y: Some(3),
    }));
    let step = preview.input(Input::Step(1));
    let Some((id, view)) = step.iter().find_map(|effect| match effect.command {
        Command::Picture { view, .. } => Some((effect.request_id, view)),
        _ => None,
    }) else {
        unreachable!("{step:?}");
    };
    let mut picture = output_picture(id, 1, None);
    picture.header.view = view;
    let effects = preview.picture(picture);
    assert!(matches!(
        only(&effects).command,
        Command::PictureSample {
            ordinal: 1,
            point: SamplePoint { x: 2, y: 3, .. },
            ..
        }
    ));
}

#[test]
fn full_hd_inspection_uses_the_physical_stage_while_live_stays_bounded() {
    let viewport = PictureBox::viewport(2728, 1176);
    let resize = Input::Resized {
        stage: viewport,
        thumb: THUMB,
    };
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let fit = preview.input(resize);
    assert!(matches!(only(&fit).command, Command::Picture {
        size, view: PictureView::Fit, ..
    } if size == viewport));
    preview.picture(output_picture(only(&fit).request_id, 0, None));
    let native = preview.input(Input::Zoom(1));
    assert!(matches!(only(&native).command, Command::Picture {
        size, view: PictureView::Native { x: 0, y: 0 }, ..
    } if size == viewport));

    let (mut live, _) = shown(live_subject(1, 7, "a.y4m"));
    live.input(resize);
    assert_eq!(live.start_live(7), Some(PictureBox::PREVIEW_LIMIT));
}

#[test]
fn zoom_and_pan_map_the_painted_crop_in_visible_sample_coordinates() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let zoom = preview.input(Input::Zoom(4));
    let Command::Picture {
        view: PictureView::Zoom { x, y, factor: 4 },
        ..
    } = only(&zoom).command
    else {
        unreachable!("{zoom:?}");
    };
    let mut picture = output_picture(only(&zoom).request_id, 0, None);
    picture.header.view = PictureView::Zoom { x, y, factor: 4 };
    preview.picture(picture);
    none(preview.input(Input::PickSample {
        x: -1,
        y: 0,
        width: 8,
        height: 8,
    }));
    let pick = preview.input(Input::PickSample {
        x: 7,
        y: 5,
        width: 8,
        height: 8,
    });
    assert!(matches!(only(&pick).command,
        Command::PictureSample { point: SamplePoint { plane: SamplePlane::Y, x: sx, y: sy }, .. }
        if sx == x + 1 && sy == y + 1));
    for _ in 0..3 {
        none(preview.input(Input::Pan { dx: 1, dy: 0 }));
    }
    let pan = preview.input(Input::Pan { dx: 1, dy: -8 });
    assert!(matches!(only(&pan).command,
        Command::Picture { view: PictureView::Zoom { x: left, y: top, factor: 4 }, .. }
        if left == x + 1 && top == y - 2));
}

#[test]
fn a_picture_with_invalid_plane_metadata_cannot_be_displayed_or_sampled() {
    let cases: [fn(&mut DocumentPictureInfo); 3] = [
        |info| info.bit_depth = 12,
        |info| info.coded_width = 1920,
        |info| info.u = None,
    ];
    for damage in cases {
        let (mut preview, opening) = shown(document_subject(7));
        let mut reply = output_picture(only(&opening).request_id, 0, None);
        if let Some(info) = &mut reply.header.document_info {
            damage(info);
        }
        none(preview.picture(reply));
        let view = preview.view();
        assert_eq!(view.state, StageState::Unavailable);
        assert_eq!(view.viewer.geometry, "");
        assert!(!view.viewer.can_sample);
        assert!(view.picture.is_none());
    }
}

#[test]
fn cancelling_a_zoom_restores_the_painted_transform_until_an_explicit_retry() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let zoom = preview.input(Input::Zoom(4));
    let cancel = preview.input(Input::CancelDecode);
    assert_eq!(only(&cancel).request_id, only(&zoom).request_id);
    assert_eq!(only(&cancel).command, Command::StopPlayback);
    none(preview.input(Input::Tool(ViewerTool::Pan)));
    assert_eq!(preview.view().viewer.zoom, 0);
    assert_eq!(
        preview.view().picture.map(|p| p.header.view),
        Some(PictureView::Fit)
    );
    let retry = preview.input(Input::Zoom(4));
    assert!(only(&retry).request_id > only(&zoom).request_id);
}

#[test]
fn returning_to_the_shown_crop_cancels_an_obsolete_pan() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let zoom = preview.input(Input::Zoom(4));
    let Command::Picture { view, .. } = only(&zoom).command else {
        unreachable!("{zoom:?}");
    };
    let mut reply = output_picture(only(&zoom).request_id, 0, None);
    reply.header.view = view;
    preview.picture(reply);

    let pan = preview.input(Input::Pan { dx: 4, dy: 0 });
    let Command::Picture { view: moved, .. } = only(&pan).command else {
        unreachable!("{pan:?}");
    };
    let cancel = preview.input(Input::Pan { dx: -4, dy: 0 });
    assert_eq!(only(&cancel).command, Command::StopPlayback);
    let mut late = output_picture(only(&pan).request_id, 0, None);
    late.header.view = moved;
    none(preview.picture(late));
    assert_eq!(preview.view().picture.map(|p| p.header.view), Some(view));
}

#[test]
fn playback_continues_when_a_new_frame_requires_a_smaller_crop_origin() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let zoom = preview.input(Input::Zoom(4));
    let Command::Picture { view, .. } = only(&zoom).command else {
        unreachable!("{zoom:?}");
    };
    let mut first = output_picture(only(&zoom).request_id, 0, None);
    first.header.view = view;
    preview.picture(first);
    let play = preview.input(Input::PlayPause);
    let mut cropped = output_picture(only(&play).request_id, 1, None);
    cropped.header.view = PictureView::Zoom {
        x: 0,
        y: 0,
        factor: 4,
    };
    cropped.header.frame_width = 160;
    cropped.header.frame_height = 80;
    if let Some(info) = &mut cropped.header.document_info {
        info.y.width = 160;
        info.y.height = 80;
        let chroma = Some(SampleRect {
            x: 1,
            y: 2,
            width: 80,
            height: 40,
        });
        info.u = chroma;
        info.v = chroma;
    }
    none(preview.picture(cropped));
    let view = preview.view();
    assert_eq!(view.position, 1);
    assert!(view.playing);
}

#[test]
fn playback_follows_by_page_until_the_user_scrolls() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 4,
    });
    preview.sync_filmstrip_timeline(7, Some(11), true, Vec::new());
    let started = preview.input(Input::PlayPause);
    let play = only(&started);
    let Command::Play { generation, .. } = play.command else {
        unreachable!("{play:?}")
    };
    let play = play.request_id;
    let selected = |preview: &Preview| {
        let cells = preview.filmstrip().items;
        cells.iter().position(|cell| cell.committed)
    };
    for (frame, first) in [(1, 0), (3, 0), (4, 4), (6, 4), (8, 7)] {
        // The page before was there for long enough.
        preview.filmstrip.turned = None;
        preview.picture(output_picture(play, frame, None));
        let strip = preview.filmstrip();
        assert_eq!(strip.first_visible, first);
        assert_eq!(
            strip.playing.map(|cell| strip.items[cell].ordinal),
            Some(frame)
        );
        assert_eq!(selected(&preview), None, "the cells stay equal");
    }
    preview.filmstrip_input(FilmstripInput::ScrollBy(-3));
    preview.picture(output_picture(play, 9, None));
    assert_eq!(preview.filmstrip().first_visible, 4);
    assert_eq!(
        preview.filmstrip().playing,
        None,
        "the picture is out of view"
    );

    // The end of the playback selects the cell of the last picture.
    preview.picture(output_picture(play, 7, None));
    let _ = preview.take_dirty();
    // A request for a thumbnail would also refresh the strip.
    preview.filmstrip.enabled = false;
    preview.playback_ended(generation, Some(7));
    assert!(preview.take_dirty().thumbs);
    assert_eq!(
        (preview.filmstrip().playing, selected(&preview)),
        (None, Some(3))
    );
}

#[test]
fn fast_playback_keeps_a_page_and_shows_the_last_picture() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 4,
    });
    preview.sync_filmstrip_timeline(7, Some(40), true, Vec::new());
    let play = only(&preview.input(Input::PlayPause)).request_id;
    let page = |preview: &Preview| {
        let strip = preview.filmstrip();
        (strip.first_visible, strip.playing)
    };
    for (frame, expected) in [(4, (4, Some(0))), (8, (4, None)), (13, (4, None))] {
        preview.picture(output_picture(play, frame, None));
        assert_eq!(page(&preview), expected, "output {frame}");
        // A slow test machine must not end the time of the page.
        preview.filmstrip.turned = Some(Instant::now() + std::time::Duration::from_secs(3600));
    }
    preview.filmstrip_input(FilmstripInput::CenterCurrent);
    assert_eq!(page(&preview), (13, Some(0)), "the user asks for the page");

    preview.filmstrip.turned = Some(Instant::now() + std::time::Duration::from_secs(3600));
    preview.picture(output_picture(play, 20, None));
    assert_eq!(page(&preview), (13, None));
    preview.input(Input::PlayPause);
    let strip = preview.filmstrip();
    assert!(
        strip
            .items
            .iter()
            .any(|cell| cell.committed && cell.ordinal == 20)
    );
}

#[test]
fn a_scrolled_filmstrip_follows_again_when_its_picture_is_in_view() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 4,
    });
    preview.sync_filmstrip_timeline(7, Some(40), true, Vec::new());
    let strip = |preview: &Preview| {
        let strip = preview.filmstrip();
        (strip.first_visible, strip.following)
    };
    preview.filmstrip_input(FilmstripInput::ScrollBy(8));
    assert_eq!(strip(&preview), (8, false));
    preview.filmstrip_input(FilmstripInput::ScrollBy(-8));
    assert_eq!(strip(&preview), (0, true));

    // Play shows the playing picture again.
    preview.filmstrip_input(FilmstripInput::ScrollBy(8));
    let play = preview.input(Input::PlayPause);
    let play = only(&play).request_id;
    assert_eq!(strip(&preview), (0, true));

    // A page that the user chose stays until playback reaches it.
    preview.picture(output_picture(play, 2, None));
    preview.filmstrip_input(FilmstripInput::ScrollBy(1));
    assert_eq!(strip(&preview), (1, true));
    preview.filmstrip_input(FilmstripInput::ScrollBy(7));
    for (frame, expected) in [(7, (8, false)), (8, (8, true)), (12, (12, true))] {
        preview.filmstrip.turned = None;
        preview.picture(output_picture(play, frame, None));
        assert_eq!(strip(&preview), expected, "output {frame}");
    }
}

#[test]
fn playback_fills_the_filmstrip_and_a_stop_loads_only_the_rest() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let first = preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 4,
    });
    preview.sync_filmstrip_timeline(7, Some(40), true, Vec::new());
    preview.picture(output_picture(only(&first).request_id, 0, None));
    let play = preview.input(Input::PlayPause);
    let play = only(&play);
    let Command::Play {
        generation,
        thumbnails,
        ..
    } = play.command
    else {
        unreachable!("{play:?}")
    };
    assert!(thumbnails);
    let _ = preview.take_dirty();
    none(preview.played_thumbnails(vec![
        output_picture(generation, 1, None),
        output_picture(generation - 1, 2, None),
        output_picture(generation, 5, None),
        output_picture(generation, 8, None),
    ]));
    assert!(preview.take_dirty().thumbs);
    let filled = |preview: &Preview| -> Vec<u64> {
        let strip = preview.filmstrip();
        let filled = strip.items.iter().filter(|cell| cell.picture.is_some());
        filled.map(|cell| cell.ordinal).collect()
    };
    assert_eq!(filled(&preview), [0, 1]);
    none(preview.played_thumbnails(vec![output_picture(generation, 1, None)]));
    assert!(!preview.take_dirty().thumbs, "the cell has this thumbnail");
    preview.picture(output_picture(generation, 4, None));
    assert_eq!(filled(&preview), [5]);

    // After the stop only the empty cells are loaded, the ones in view first.
    preview.input(Input::PlayPause);
    let mut next = preview.playback_ended(generation, Some(4));
    let mut asked = Vec::new();
    while let [effect] = next.as_slice() {
        let Command::Picture { frame, .. } = effect.command else {
            unreachable!("{effect:?}")
        };
        let ordinal = match frame {
            PictureFrame::Filmstrip { index } | PictureFrame::SavedThumbnail { index } => {
                let decodes = matches!(frame, PictureFrame::Filmstrip { .. });
                assert_eq!(decodes, (4..8).contains(&index), "output {index}");
                asked.push(index);
                index
            }
            _ => 4,
        };
        next = preview.picture(output_picture(effect.request_id, ordinal, None));
    }
    let rest = (9..40).chain([3, 2]);
    assert_eq!(asked, [4, 6, 7].into_iter().chain(rest).collect::<Vec<_>>());

    // Every thumbnail stays, also while playback has the decoder.
    preview.input(Input::PlayPause);
    preview.filmstrip_input(FilmstripInput::ScrollBy(20));
    assert_eq!(filled(&preview).len(), 4);
}

#[test]
fn a_thumbnail_that_names_no_output_of_the_file_is_refused() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 4,
    });
    let play = preview.input(Input::PlayPause);
    let mut wrong = output_picture(only(&play).request_id, 1, None);
    wrong.header.output = None;
    preview.played_thumbnails(vec![wrong]);
    assert!(!preview.view().playing);
    assert!(preview.view().message.contains("invalid thumbnail"));
}

#[test]
fn filmstrip_shows_loading_only_when_the_first_picture_can_resume() {
    for resume in [Input::Zoom(2), Input::Retry] {
        let (mut preview, _) = shown(document_subject(7));
        preview.sync_filmstrip_timeline(7, Some(1), true, Vec::new());
        if resume == Input::Retry {
            none(preview.spawn_failed("engine not found"));
            none(preview.input(Input::Zoom(2)));
            assert_eq!(
                preview.filmstrip().items[0].state,
                FilmstripCellState::Unavailable
            );
            none(preview.input(Input::Surface(PictureSurface::Y)));
            assert!(preview.view().can_retry);
        } else {
            preview.input(Input::CancelDecode);
        }
        let cell = &preview.filmstrip().items[0];
        assert_eq!(cell.state, FilmstripCellState::Unavailable);
        assert!(!cell.pending);
        assert!(!cell.accessible.contains("loading"));
        let _ = preview.take_dirty();

        let retry = preview.input(resume);
        assert!(matches!(only(&retry).command, Command::Picture { .. }));
        assert!(preview.take_dirty().thumbs);
        let cell = &preview.filmstrip().items[0];
        assert_eq!(cell.state, FilmstripCellState::Queued);
        assert!(cell.pending);
        assert!(cell.accessible.contains("loading"));
    }
}

#[test]
fn filmstrip_decodes_visible_outputs_in_ascending_order_and_reuses_cache() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    assert!(preview.cached_bytes() > 0);

    // Enable filmstrip viewport for 4 outputs starting at ordinal 0.
    let start = preview.sync_filmstrip_timeline(7, Some(4), true, Vec::new());
    let first = only(&start);
    assert!(matches!(
        first.command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 0 },
            view: PictureView::Fit,
            ..
        }
    ));
    assert_eq!(
        preview.filmstrip().items[0].state,
        FilmstripCellState::Decoding
    );

    // Answer ordinals 0, 1, 2 in strictly ascending order; ordinal 1 fails and is never retried.
    let next1 = preview.picture(output_picture(first.request_id, 0, None));
    let req1 = only(&next1);
    assert!(matches!(
        req1.command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 1 },
            ..
        }
    ));
    let next2 = preview.unavailable(
        req1.request_id,
        PictureFailure::Unreadable,
        "bad frame",
        None,
    );
    let req2 = only(&next2);
    assert!(matches!(
        req2.command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 2 },
            ..
        }
    ));
    let next3 = preview.picture(output_picture(req2.request_id, 2, None));
    let req3 = only(&next3);
    assert!(matches!(
        req3.command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 3 },
            ..
        }
    ));
    none(preview.picture(output_picture(req3.request_id, 3, None)));

    let strip = preview.filmstrip();
    assert_eq!(strip.items.len(), 4);
    assert_eq!(strip.items[0].state, FilmstripCellState::Picture);
    assert!(strip.items[0].committed);
    assert_eq!(strip.items[1].state, FilmstripCellState::Unavailable);
    assert_eq!(strip.items[2].state, FilmstripCellState::Picture);
    assert_eq!(strip.items[3].state, FilmstripCellState::Picture);

    // Scrolling away and back reuses cached thumbnails with zero new decode requests.
    none(preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 3,
    }));
    none(preview.filmstrip_input(FilmstripInput::ScrollBy(1)));
    assert!(!preview.filmstrip().following);
    none(preview.filmstrip_input(FilmstripInput::CenterCurrent));
    assert!(preview.filmstrip().following);

    // Without grain, the old thumbnails stay, but the strip decodes new ones.
    let states = |preview: &Preview| [0, 1, 2].map(|cell| preview.filmstrip().items[cell].state);
    let grain = only(&preview.input(Input::Grain(GrainPolicy::Skip))).request_id;
    let kept = [
        FilmstripCellState::Picture,
        FilmstripCellState::Queued,
        FilmstripCellState::Picture,
    ];
    assert_eq!(states(&preview), kept);
    let bare = |id| {
        let mut picture = output_picture(id, 0, None);
        picture.header.options.grain = GrainPolicy::Skip;
        picture
    };
    let first = only(&preview.picture(bare(grain))).request_id;
    assert_eq!(states(&preview), kept);
    assert!(preview.filmstrip().status.contains("(0/3)"));
    // A thumbnail that fails does not pass the old one off as its own.
    preview.unavailable(first, PictureFailure::Unreadable, "bad frame", None);
    assert_eq!(states(&preview)[0], FilmstripCellState::Unavailable);
}

/// A thumbnail that the engine has not saved costs no decode out of view.
#[test]
fn only_the_cells_in_view_decode_a_thumbnail_that_is_not_saved() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let start = preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 40,
    });
    none(preview.sync_filmstrip_timeline(7, Some(60), true, Vec::new()));
    let mut request = only(&start).request_id;
    for ordinal in 0..40 {
        assert!(preview.making_thumbnails());
        let next = preview.picture(output_picture(request, ordinal, None));
        request = only(&next).request_id;
    }
    for ordinal in 40..60 {
        assert!(!preview.making_thumbnails());
        let message = "not saved";
        let next = preview.unavailable(request, PictureFailure::OutOfRange, message, None);
        if ordinal == 59 {
            none(next);
        } else {
            request = only(&next).request_id;
        }
    }
    let scrolled = preview.filmstrip_input(FilmstripInput::ScrollBy(1));
    assert!(matches!(
        only(&scrolled).command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 40 },
            ..
        }
    ));
    let strip = preview.filmstrip();
    assert_eq!(strip.items[39].state, FilmstripCellState::Decoding);
}

#[test]
fn filmstrip_yields_to_stage_seeks_and_invalidates_on_policy_or_close() {
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let first = only(&preview.sync_filmstrip_timeline(7, Some(3), false, Vec::new())).request_id;
    assert_eq!(preview.document_request_generation(), None);

    // Foreground stage seek preempts in-flight filmstrip decode immediately.
    let seek = only(&preview.input(Input::SeekOutput(2))).request_id;
    assert_ne!(seek, first);
    assert_eq!(preview.document_request_generation(), Some(seek));
    // Stale filmstrip picture is ignored.
    none(preview.picture(output_picture(first, 0, None)));
    // Once stage settles, background filmstrip resumes.
    let resumed = preview.picture(output_picture(seek, 1, None));
    let resumed_id = only(&resumed).request_id;

    // Fail the resumed filmstrip decode and verify cell 0 becomes Unavailable.
    let next = preview.unavailable(resumed_id, PictureFailure::Unreadable, "bad grain", None);
    assert_eq!(next.len(), 1);
    assert_eq!(
        preview.filmstrip().items[0].state,
        FilmstripCellState::Unavailable
    );

    // Changing grain policy triggers stage decode under the new policy and clears old filmstrip failures.
    let grain = only(&preview.input(Input::Grain(GrainPolicy::Skip))).request_id;
    assert_ne!(grain, seek);
    let mut grain_pic = output_picture(grain, 1, None);
    grain_pic.header.options.grain = GrainPolicy::Skip;
    let retried = preview.picture(grain_pic);
    assert!(matches!(
        only(&retried).command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 0 },
            ..
        }
    ));
    assert_eq!(
        preview.filmstrip().items[0].state,
        FilmstripCellState::Decoding
    );

    // Closing the document evicts all cached document pictures.
    let _ = preview.sync(Scene::default());
    assert_eq!(preview.cached_bytes(), 0);
    assert!(!preview.filmstrip().available);
}

#[test]
fn filmstrip_worker_crash_records_failure_without_looping_max_deaths() {
    let (mut preview, opening) = shown(document_subject(9));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let first_effects = preview.sync_filmstrip_timeline(9, Some(3), true, Vec::new());
    let first = only(&first_effects);
    assert!(matches!(
        first.command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 0 },
            ..
        }
    ));

    // Crash during filmstrip cell 0 marks cell 0 failed and advances to cell 1.
    let after_crash = preview.process_ended("signal 11", false);
    assert!(matches!(
        only(&after_crash).command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 1 },
            ..
        }
    ));
    assert_eq!(
        preview.filmstrip().items[0].state,
        FilmstripCellState::Unavailable
    );
    assert_eq!(preview.view().state, StageState::Picture);
}

#[test]
fn filmstrip_allows_stage_inspection_and_sample_preempts_and_resumes_filmstrip() {
    let (mut preview, opening) = shown(document_subject(11));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let film_effects = preview.sync_filmstrip_timeline(11, Some(3), true, Vec::new());
    let film_req = only(&film_effects);
    assert!(preview.view().viewer.can_sample);
    assert!(preview.block_picture().is_some());

    // Foreground sample preempts in-flight filmstrip decode.
    let sample_effects = preview.input(Input::ReadSample {
        x: Some(2),
        y: Some(3),
    });
    assert_eq!(sample_effects.len(), 2);
    assert_eq!(sample_effects[0].request_id, film_req.request_id);
    assert!(matches!(sample_effects[0].command, Command::StopPlayback));
    let sample_gen = sample_effects[1].request_id;
    assert!(matches!(
        sample_effects[1].command,
        Command::PictureSample { .. }
    ));

    // Answering the sample resumes background filmstrip decoding.
    let resumed = preview.sample_answer(
        sample_gen,
        0,
        GrainPolicy::Apply,
        SamplePoint {
            plane: SamplePlane::Y,
            x: 2,
            y: 3,
        },
        SampleColor::single(SamplePlane::Y, 120),
    );
    assert!(matches!(
        only(&resumed).command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 0 },
            ..
        }
    ));

    // ZoomToSample replaces the resumed filmstrip decode and preserves the answered sample.
    let zoom_effects = preview.input(Input::ZoomToSample);
    assert_eq!(zoom_effects.len(), 1);
    assert!(matches!(zoom_effects[0].command, Command::Picture { .. }));
    assert!(preview.view().viewer.sample_point.is_some());
    let mut zoomed = output_picture(zoom_effects[0].request_id, 0, None);
    zoomed.header.view = PictureView::Zoom {
        x: 0,
        y: 0,
        factor: 8,
    };
    let _ = preview.picture(zoomed);
    assert_eq!(
        preview.view().viewer.sample_point,
        Some(SamplePoint {
            plane: SamplePlane::Y,
            x: 2,
            y: 3,
        })
    );
}

#[test]
fn read_sample_while_playing_stops_playback_before_sending_sample() {
    let (mut preview, opening) = shown(document_subject(12));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let play_effects = preview.input(Input::PlayPause);
    let play = only(&play_effects);
    assert!(matches!(play.command, Command::Play { .. }));
    assert!(preview.view().playing);

    let effects = preview.input(Input::ReadSample {
        x: Some(1),
        y: Some(1),
    });
    assert!(!preview.view().playing);
    assert_eq!(effects.len(), 2);
    assert!(matches!(effects[0].command, Command::StopPlayback));
    assert!(matches!(effects[1].command, Command::PictureSample { .. }));
}

#[test]
fn letterboxed_zoom_at_preserves_cursor_stage_position_and_small_stage_fits() {
    // 512x256 frame letterboxed inside a 512x512 stage at Fit paints at y=128..384.
    let stage = PictureBox::clamped(512, 512);
    let frac = super::zoom_anchor_fraction(stage, 4, (512, 256), 256, 64, 512, 256);
    // Pointer stage_y = 128 + 64 = 192 -> 192 / 512 = 0.375
    assert!((frac.1 - (192.0 / 512.0)).abs() < 1e-6, "frac={frac:?}");

    // Tiny stage boxes clamp zoom > min(w, h) safely back to Fit.
    let (mut preview, opening) = shown(document_subject(14));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let _ = preview.input(Input::Zoom(16));
    let _ = preview.input(Input::Resized {
        stage: PictureBox::clamped(8, 8),
        thumb: PictureBox::clamped(8, 8),
    });
    assert_eq!(
        preview.viewer.view(PictureBox::clamped(8, 8)),
        PictureView::Fit
    );
}

#[test]
fn filmstrip_jump_end_seeks_last_known_output_without_container_frame_count() {
    let (mut preview, opening) = shown(document_subject(13));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let _ = preview.sync_filmstrip_timeline(13, Some(5), false, Vec::new());

    let jumped = preview.filmstrip_input(FilmstripInput::JumpEnd(true));
    assert!(matches!(
        only(&jumped).command,
        Command::Picture {
            frame: PictureFrame::Index { index: 4 },
            ..
        }
    ));
}

#[test]
fn cached_document_frame_restores_valid_export_generation_and_rejects_stale_reply() {
    let subject = document_subject(15);
    let Subject::Document {
        document,
        ref path,
        fingerprint,
        ref digest,
        ..
    } = subject
    else {
        unreachable!("document subject");
    };
    let source = crate::export_jobs::ExportSource {
        document,
        source: studio_domain::export::ExportSource {
            path: path.clone(),
            fingerprint,
            digest: (**digest).clone(),
            framing: studio_domain::analysis::Framing::Ivf,
        },
        ivf_header: None,
    };
    let (mut preview, opening) = shown(subject);
    let gen_a = only(&opening).request_id;
    let _ = preview.picture(output_picture(gen_a, 0, None));
    assert_eq!(
        preview
            .export_frame_source(source.clone())
            .map(|s| s.ordinal),
        Some(0)
    );

    let seek_b = preview.input(Input::SeekOutput(2));
    let gen_b = only(&seek_b).request_id;
    let _ = preview.picture(output_picture(gen_b, 1, None));
    assert_eq!(
        preview
            .export_frame_source(source.clone())
            .map(|s| s.ordinal),
        Some(1)
    );

    // Return to cached output A: export must accept the restored frame with a fresh generation.
    let back_to_a = preview.input(Input::SeekOutput(1));
    assert_eq!(back_to_a.len(), 0);
    let exported = preview
        .export_frame_source(source.clone())
        .unwrap_or_else(|| unreachable!("cached output A must remain exportable"));
    assert_eq!(exported.ordinal, 0);
    assert!(exported.generation > gen_b);

    // A stale picture carrying an earlier generation cannot overwrite cached output A.
    let _ = preview.picture(output_picture(gen_b, 1, None));
    assert_eq!(
        preview.export_frame_source(source).map(|s| s.ordinal),
        Some(0)
    );
}

#[test]
fn repeated_filmstrip_worker_crashes_do_not_break_foreground_preview() {
    let (mut preview, opening) = shown(document_subject(16));
    let _ = preview.picture(output_picture(only(&opening).request_id, 0, None));
    let mut effects = preview.sync_filmstrip_timeline(16, Some(6), true, Vec::new());

    // Crash more than MAX_DEATHS consecutive background filmstrip requests.
    for _ in 0..(MAX_DEATHS + 2) {
        assert!(!effects.is_empty(), "expected filmstrip work");
        effects = preview.process_ended("worker crashed", false);
    }

    assert_eq!(preview.view().state, StageState::Picture);
    assert!(preview.broken.is_none());
    assert_eq!(preview.deaths, 0);
    assert!(
        preview
            .filmstrip()
            .items
            .iter()
            .any(|item| item.state == FilmstripCellState::Unavailable)
    );
}

#[test]
fn a_crash_while_reading_ahead_ends_only_the_reading_ahead() {
    let (mut preview, opening) = shown(document_subject(16));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let mut next = preview.filmstrip_input(FilmstripInput::SetViewport {
        first: 0,
        visible: 3,
    });
    none(preview.sync_filmstrip_timeline(16, Some(40), true, Vec::new()));
    while let Command::Picture {
        frame: PictureFrame::Filmstrip { index },
        ..
    } = only(&next).command
    {
        next = preview.picture(output_picture(only(&next).request_id, index, None));
    }
    assert!(matches!(
        only(&next).command,
        Command::Picture {
            frame: PictureFrame::SavedThumbnail { index: 3 },
            ..
        }
    ));
    none(preview.process_ended("worker crashed", false));
    assert_eq!(preview.view().state, StageState::Picture);
    assert_eq!(preview.deaths, 0);

    // A cell that comes into view still loads.
    let scrolled = preview.filmstrip_input(FilmstripInput::ScrollBy(1));
    assert!(matches!(
        only(&scrolled).command,
        Command::Picture {
            frame: PictureFrame::Filmstrip { index: 3 },
            ..
        }
    ));
}

#[test]
fn filmstrip_timeline_sync_merges_metadata_and_out_of_range_seek_does_not_inflate_total() {
    let (mut preview, opening) = shown(document_subject(17));
    let _ = preview.picture(output_picture(only(&opening).request_id, 0, None));
    let _ = preview.sync_filmstrip_timeline(
        17,
        Some(5),
        false,
        vec![super::FilmstripMeta {
            ordinal: 0,
            rap: true,
            redisplay: false,
            time_text: Some("0:00.00".to_owned()),
        }],
    );
    // Second page contains only ordinal 1; ordinal 0's metadata must remain cached.
    let _ = preview.sync_filmstrip_timeline(
        17,
        Some(5),
        false,
        vec![super::FilmstripMeta {
            ordinal: 1,
            rap: false,
            redisplay: true,
            time_text: Some("0:00.04".to_owned()),
        }],
    );
    let items = preview.filmstrip().items;
    assert!(items[0].rap);
    assert_eq!(items[0].time_text, "0:00.00");
    assert!(items[1].redisplay);
    assert_eq!(items[1].time_text, "0:00.04");

    // Seeking beyond the stream must not inflate filmstrip_total before confirmation or after OutOfRange.
    let bad_seek = preview.input(Input::SeekOutput(100));
    assert_eq!(preview.filmstrip_total(), 5);
    let _ = preview.unavailable(
        only(&bad_seek).request_id,
        PictureFailure::OutOfRange,
        "past end",
        None,
    );
    assert_eq!(preview.filmstrip_total(), 5);
    let jumped = preview.filmstrip_input(FilmstripInput::JumpEnd(true));
    assert!(matches!(
        only(&jumped).command,
        Command::Picture {
            frame: PictureFrame::Index { index: 4 },
            ..
        }
    ));
}

/// An answer that the file of a document changed names its path, once.
/// An answer to an older request names nothing.
#[test]
fn a_changed_document_file_names_its_path_once() {
    let subject = document_subject(7);
    let Subject::Document { document, path, .. } = &subject else {
        unreachable!("a document subject");
    };
    let (document, path) = (*document, path.clone());
    let (mut preview, opening) = shown(subject);
    let generation = only(&opening).request_id;
    let _ = preview.unavailable(generation + 100, PictureFailure::SourceChanged, "old", None);
    assert_eq!(preview.take_changed_file(), None);
    let _ = preview.unavailable(
        generation,
        PictureFailure::SourceChanged,
        "changed",
        Some(path.clone()),
    );
    assert_eq!(
        preview.take_changed_file(),
        Some((document, path.clone(), Some(path)))
    );
    assert_eq!(preview.take_changed_file(), None);
}

fn canvas_picture(generation: u64, key: studio_domain::preview::CanvasKey) -> Picture {
    picture(PictureHeader {
        time: None,
        frame_count: None,
        document_info: Some(Box::new(DocumentPictureInfo {
            film_grain: false,
            ..test_picture_info()
        })),
        options: PictureOptions {
            grain: GrainPolicy::Skip,
            ..PictureOptions::default()
        },
        ..header(generation, PictureOrigin::Canvas(key), 0, 2, 2)
    })
}

#[test]
fn change_grain_while_following_a_canvas_sample() {
    use studio_domain::identity::DecodeLayers;
    use studio_domain::preview::{CanvasKey, CanvasSource};
    let key = CanvasKey {
        id: 5,
        layout: 37,
        offset: 37,
    };
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let next = only(&preview.restore_history_view(7, HistoryView::canvas(key))).request_id;
    preview.picture(canvas_picture(next, key));
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 2,
        y: 1,
    };
    let read = preview.input(Input::ReadSample {
        x: Some(2),
        y: Some(1),
    });
    let source = CanvasSource {
        segment: 1,
        output: 1,
        coded: 15,
        display: 22,
        layers: DecodeLayers {
            extended: 0,
            embedded: 0,
            temporal: 1,
        },
        point,
    };
    let (_, _, view) = preview
        .canvas_answer(
            only(&read).request_id,
            key,
            point,
            SampleColor::single(SamplePlane::Y, 512),
            CanvasInputs::Single { source },
            &mut Vec::new(),
        )
        .unwrap_or_else(|| unreachable!("expected a contributor"));
    let pending = only(&preview.restore_history_view(7, view)).request_id;
    let latest = only(&preview.input(Input::Grain(GrainPolicy::Apply))).request_id;
    let mut stale = output_picture(pending, 1, None);
    stale.header.options.grain = GrainPolicy::Skip;
    preview.picture(stale);
    preview.picture(output_picture(latest, 1, None));
    let view = preview.view();
    assert_eq!(view.output.map(|output| output.ordinal), Some(1));
    assert!(view.viewer.grain);
    assert_eq!(view.viewer.sample_point, None);
}

#[test]
fn canvas_cancellation_and_changed_policy_drop_late_pixels_and_samples() {
    use studio_domain::preview::CanvasKey;
    let key = CanvasKey {
        id: 5,
        layout: 37,
        offset: 37,
    };
    let canvas = |generation| canvas_picture(generation, key);
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let first = only(&preview.restore_history_view(7, HistoryView::canvas(key))).request_id;
    assert_eq!(
        only(&preview.input(Input::CancelDecode)).command,
        Command::StopPlayback
    );
    none(preview.picture(canvas(first)));
    assert!(preview.view().picture.is_none());
    let request = preview.input(Input::SeekOutput(1));
    let mut output = output_picture(only(&request).request_id, 0, None);
    output.header.options.grain = GrainPolicy::Skip;
    preview.picture(output);
    let next = only(&preview.restore_history_view(7, HistoryView::canvas(key))).request_id;
    preview.picture(canvas(next));
    assert!(preview.view().viewer.canvas);
    assert!(preview.view().output.is_none());
    assert_eq!(preview.active_output_ordinal(), None);
    assert!(preview.block_picture().is_none());
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 2,
        y: 1,
    };
    let read = Input::ReadSample {
        x: Some(2),
        y: Some(1),
    };
    let old = only(&preview.input(read)).request_id;
    let latest = only(&preview.input(read)).request_id;
    let mut effects = Vec::new();
    assert!(
        preview
            .canvas_answer(
                old,
                key,
                point,
                SampleColor::single(SamplePlane::Y, 11),
                CanvasInputs::Background,
                &mut effects
            )
            .is_none()
    );
    assert!(preview.waiting());
    preview.canvas_answer(
        latest,
        key,
        point,
        SampleColor::single(SamplePlane::Y, 512),
        CanvasInputs::Background,
        &mut effects,
    );
    assert!(preview.view().viewer.sample_text.contains("background"));
    let pending = only(&preview.input(read)).request_id;
    let view = preview.view();
    assert!(
        view.viewer.sample_text.contains("background"),
        "stays until the answer"
    );
    assert_eq!((view.decode_work.as_str(), code(&preview)), ("", Some(512)));
    let mut subject = document_subject(7);
    if let Subject::Document { selection, .. } = &mut subject {
        *selection = LayerDecodeSelection::OperatingPoint {
            scope: studio_domain::layers::LayerScope::Global,
            set: 0,
            point: 1,
        };
    }
    preview.sync(stage(subject));
    preview.canvas_answer(
        pending,
        key,
        point,
        SampleColor::single(SamplePlane::Y, 27),
        CanvasInputs::Background,
        &mut effects,
    );
    none(effects);
    preview.picture(canvas(next));
    assert!(preview.view().picture.is_none());
    assert!(!preview.view().viewer.canvas);
    assert_eq!(preview.view().viewer.sample_text, "");
}

#[test]
fn canvas_resize_replaces_pending_sample_and_background_restarts_thumbnails() {
    use studio_domain::preview::CanvasKey;
    let key = CanvasKey {
        id: 5,
        layout: 37,
        offset: 37,
    };
    let (mut preview, opening) = shown(document_subject(7));
    preview.picture(output_picture(only(&opening).request_id, 0, None));
    let next = only(&preview.restore_history_view(7, HistoryView::canvas(key))).request_id;
    preview.picture(canvas_picture(next, key));
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 2,
        y: 1,
    };
    let read = Input::ReadSample {
        x: Some(2),
        y: Some(1),
    };
    let pending = only(&preview.input(read)).request_id;
    let resize = preview.input(Input::Resized {
        stage: PictureBox::clamped(640, 360),
        thumb: THUMB,
    });
    // The click is not lost: the new view of the canvas reads it again.
    let again = preview.picture(canvas_picture(only(&resize).request_id, key));
    assert!(matches!(only(&again).command,
        Command::CanvasSample { point: sent, .. } if sent == point));
    let mut effects = Vec::new();
    preview.canvas_answer(
        pending,
        key,
        point,
        SampleColor::single(SamplePlane::Y, 42),
        CanvasInputs::Background,
        &mut effects,
    );
    none(effects);
    assert_eq!(preview.view().viewer.sample_text, "");
    assert_eq!(
        only(&preview.input(Input::CancelDecode)).command,
        Command::StopPlayback
    );
    assert!(!preview.waiting());
    let mut thumbs = preview.sync_filmstrip_timeline(7, Some(3), true, Vec::new());
    let strip = preview.filmstrip();
    assert!(!strip.items.is_empty());
    assert!(
        strip
            .items
            .iter()
            .all(|cell| !cell.pending && !cell.committed)
    );
    for value in [512, 1024] {
        let ask = preview.input(read);
        assert_eq!(ask[0].request_id, only(&thumbs).request_id);
        assert_eq!(ask[0].command, Command::StopPlayback);
        thumbs.clear();
        assert!(
            preview
                .canvas_answer(
                    ask[1].request_id,
                    key,
                    point,
                    SampleColor::single(SamplePlane::Y, value),
                    CanvasInputs::Background,
                    &mut thumbs
                )
                .is_none()
        );
        assert!(matches!(
            only(&thumbs).command,
            Command::Picture {
                frame: PictureFrame::Filmstrip { index: 0 },
                ..
            }
        ));
        assert!(!preview.waiting());
    }
}
