// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

use super::*;

/// A status that is gone after a few milliseconds is a flash.
#[test]
fn short_work_reports_no_progress() {
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let sent = || shared.lock().progress.take().is_some();
    context.progress(PictureStage::Scan, 1, Some(9));
    context.progress(PictureStage::Replay, 1, None);
    assert!(!sent(), "the first call starts the clock");
    context.next_progress.set(Some(Instant::now()));
    context.progress(PictureStage::Replay, 2, None);
    assert!(sent(), "the work is late");
    context.progress(PictureStage::Replay, 3, None);
    assert!(!sent());
}

#[test]
fn canvas_lifetime_ends_with_the_verified_opening() -> Result<(), Box<dyn std::error::Error>> {
    use sha2::{Digest as _, Sha256};
    use studio_domain::analysis::SourceDigest;
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::layers::LayerDecodeSelection;
    use studio_domain::preview::CanvasKey;

    let bytes =
        include_bytes!("../../tests/inspect/fixtures/syn-atlas-multistream-side-by-side-8bit.obu");
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("atlas.obu");
    std::fs::write(&path, bytes)?;
    let fingerprint = SourceFingerprint::of(&std::fs::metadata(&path)?);
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let mut previews = Previews::default();
    let request = |document, frame| Request::Picture {
        generation: 1,
        target: PictureTarget::Document {
            document,
            path: WirePath::from_path(&path),
            fingerprint,
            digest: Box::new(SourceDigest {
                sha256: crate::artifact::hex(&Sha256::digest(bytes)),
                bytes: bytes.len() as u64,
            }),
            selection: LayerDecodeSelection::Default,
        },
        frame,
        display: Display {
            planar: false,
            view: PictureView::Fit,
            size: PictureBox::clamped(144, 64),
            options: PictureOptions {
                grain: GrainPolicy::Skip,
                ..PictureOptions::default()
            },
        },
    };
    let key = CanvasKey {
        id: 5,
        layout: 37,
        offset: 37,
    };
    previews.serve(&context, request(1, PictureFrame::Canvas { key }));
    for index in 0..OPEN_TARGETS {
        assert!(previews.canvas.is_some());
        previews.serve(
            &context,
            request(index as u64 + 2, PictureFrame::Index { index: 0 }),
        );
    }
    assert!(previews.canvas.is_none());
    previews.serve(&context, request(1, PictureFrame::Canvas { key }));
    assert!(previews.canvas.is_some());
    previews.close_document(1);
    assert!(previews.canvas.is_none());
    Ok(())
}

fn three_frame_document(
    dir: &std::path::Path,
) -> Result<PictureTarget, Box<dyn std::error::Error>> {
    document(
        dir,
        include_bytes!("../../tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"),
    )
}

fn document(
    dir: &std::path::Path,
    bytes: &[u8],
) -> Result<PictureTarget, Box<dyn std::error::Error>> {
    use sha2::{Digest as _, Sha256};
    use studio_domain::analysis::SourceDigest;
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::layers::LayerDecodeSelection;

    let path = dir.join("document.ivf");
    std::fs::write(&path, bytes)?;
    Ok(PictureTarget::Document {
        document: 1,
        path: WirePath::from_path(&path),
        fingerprint: SourceFingerprint::of(&std::fs::metadata(&path)?),
        digest: Box::new(SourceDigest {
            sha256: crate::artifact::hex(&Sha256::digest(bytes)),
            bytes: bytes.len() as u64,
        }),
        selection: LayerDecodeSelection::Default,
    })
}

#[test]
fn document_playback_continues_at_its_rate_after_a_late_picture()
-> Result<(), Box<dyn std::error::Error>> {
    let interval = Duration::from_millis(200);
    let mut bytes =
        include_bytes!("../../tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf")
            .to_vec();
    // Five pictures per second.
    bytes[16..20].copy_from_slice(&5_u32.to_le_bytes());
    let dir = tempfile::tempdir()?;
    let target = document(dir.path(), &bytes)?;
    let shared = Shared::default();
    let mut shown = Vec::new();
    let result = play_native(&shared, &target, &mut |header| {
        shown.push((header.frame, Instant::now()));
        if header.frame == 0 {
            std::thread::sleep(interval * 2);
        }
    });
    assert!(result.is_ok(), "{result:?}");
    let frames: Vec<u64> = shown.iter().map(|(frame, _)| *frame).collect();
    assert_eq!(frames, [0, 1, 2]);
    let played = shown[2].1.duration_since(shown[0].1);
    assert!(played + MAX_PLAYBACK_DELAY >= interval * 3, "{played:?}");
    Ok(())
}

/// The decode thread waits on a full queue when the stop arrives.
#[test]
fn a_stop_ends_document_playback_that_decoded_ahead() -> Result<(), Box<dyn std::error::Error>> {
    let key =
        include_bytes!("../../tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf");
    let unit = 12 + usize::try_from(u32::from_le_bytes(key[32..36].try_into()?))?;
    let mut bytes = key[..32].to_vec();
    for n in 0..READ_AHEAD_PICTURES as u64 * 4 {
        let start = bytes.len();
        bytes.extend_from_slice(&key[32..32 + unit]);
        bytes[start + 4..start + 12].copy_from_slice(&n.to_le_bytes());
    }
    let dir = tempfile::tempdir()?;
    let target = document(dir.path(), &bytes)?;
    let shared = Shared::default();
    let mut shown = 0;
    let result = play_native(&shared, &target, &mut |_| {
        shown += 1;
        std::thread::sleep(Duration::from_millis(300));
        shared.submit(2, Request::Stop);
    });
    assert!(matches!(result, Err(Stopped::Superseded)), "{result:?}");
    assert_eq!(shown, 1);
    Ok(())
}

#[test]
fn the_read_ahead_counts_the_bytes_of_each_queued_picture() -> Result<(), mpsc::SendError<usize>> {
    let (taken, freed) = mpsc::channel();
    let mut queued = 0;
    assert!(wait_for_room(&mut queued, 1, &freed));
    // A larger picture waits until the small one is out.
    taken.send(1)?;
    assert!(wait_for_room(&mut queued, READ_AHEAD_BYTES * 2, &freed));
    assert_eq!(queued, READ_AHEAD_BYTES * 2);
    drop(taken);
    assert!(!wait_for_room(&mut queued, 1, &freed));
    Ok(())
}

fn play_native(
    shared: &Shared,
    target: &PictureTarget,
    shown: &mut dyn FnMut(PictureHeader),
) -> Outcome<()> {
    let context = Context {
        shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    Previews::default().playback(&context, target, 0, display, &mut None, &mut |header, _| {
        shown(header);
    })
}

#[test]
fn filmstrip_zoom_and_pan_reuse_the_displayed_document_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = three_frame_document(dir.path())?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let mut previews = Previews::default();
    let mut show = |frame, view| {
        let display = Display {
            planar: false,
            view,
            size: PictureBox::clamped(64, 64),
            options: PictureOptions::default(),
        };
        let result = previews.picture(&context, &target, frame, display);
        assert!(result.is_ok(), "{result:?}");
        let Some(Decoded::Document(picture)) =
            previews.recent.get(&target, 0, display.options.grain)
        else {
            return Err("The displayed frame was evicted");
        };
        Ok(picture)
    };
    let stage = PictureFrame::Index { index: 0 };
    let first = show(stage, PictureView::Fit)?;
    let thumb = show(PictureFrame::Filmstrip { index: 1 }, PictureView::Fit)?;
    assert!(Arc::ptr_eq(&first, &thumb));
    for x in [28, 29] {
        let zoomed = show(
            stage,
            PictureView::Zoom {
                x,
                y: 28,
                factor: 8,
            },
        )?;
        assert!(Arc::ptr_eq(&first, &zoomed));
    }
    Ok(())
}

#[test]
fn replay_reuses_native_outputs_then_continues_the_same_decoder()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let target = three_frame_document(dir.path())?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let mut open = Target::open(&target, &context).map_err(|e| format!("{e:?}"))?;
    let mut read = |at, grain| {
        if let Some(index) = at {
            open.seek(&context, index, grain)
                .map_err(|e| format!("{e:?}"))?;
        }
        match open.next(&context) {
            Ok(Some((_, Decoded::Document(frame)))) => Ok(frame),
            _ => Err("expected a document frame".to_owned()),
        }
    };
    let first = read(Some(0), GrainPolicy::Apply)?;
    let second = read(None, GrainPolicy::Apply)?;
    assert!(Arc::ptr_eq(&first, &read(Some(0), GrainPolicy::Apply)?));
    assert!(Arc::ptr_eq(&second, &read(None, GrainPolicy::Apply)?));
    assert_eq!(read(None, GrainPolicy::Apply)?.output.ordinal, 2);
    assert!(!Arc::ptr_eq(&first, &read(Some(0), GrainPolicy::Skip)?));
    Ok(())
}

#[test]
fn zoom_keeps_the_payload_limit_in_samples() {
    let zoom = PictureView::Zoom {
        x: 0,
        y: 0,
        factor: 8,
    };
    for (view, width, height, valid) in [
        (zoom, 32768, 32768, true),
        (zoom, 32769, 5760, false),
        (zoom, 10240, 32769, false),
        (zoom, 7, 720, false),
        (PictureView::Fit, 2728, 1176, true),
        (PictureView::Native { x: 0, y: 0 }, 2728, 1176, true),
        (PictureView::Fit, 4097, 720, false),
        (PictureView::Native { x: 0, y: 0 }, 1280, 4097, false),
    ] {
        let display = Display {
            planar: false,
            view,
            size: PictureBox { width, height },
            options: PictureOptions::default(),
        };
        assert_eq!(
            display.check_view().is_ok(),
            valid,
            "{view:?} {width}x{height}"
        );
    }
}

#[test]
fn superseded_samples_are_not_queued() {
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    shared.submit(2, Request::Stop);
    context.event(Event::PictureSample {
        generation: 1,
        ordinal: 0,
        grain: GrainPolicy::Skip,
        point: SamplePoint {
            plane: SamplePlane::Y,
            x: 0,
            y: 0,
        },
        color: studio_domain::preview::SampleColor::single(SamplePlane::Y, 17),
    });
    assert!(shared.lock().queue.is_empty());

    context.event(Event::PlaybackEnded {
        generation: 1,
        frame: None,
    });
    assert!(matches!(
        shared.lock().queue.front(),
        Some(Item::Event(Envelope {
            body: Event::PlaybackEnded { .. },
            ..
        }))
    ));
}

/// A stop that arrives with a change of the played file drops the refusal.
/// The playback that the stop replaced still ends.
#[test]
fn a_stop_that_races_a_file_change_still_ends_the_playback()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::analysis::SourceDigest;
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::layers::LayerDecodeSelection;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("document.ivf");
    std::fs::write(&path, b"changed")?;
    let play = |fingerprint| Request::Play {
        generation: 7,
        // The document that Analyze accepted had another length.
        target: PictureTarget::Document {
            document: 1,
            path: WirePath::from_path(&path),
            fingerprint,
            digest: Box::new(SourceDigest {
                sha256: "0".repeat(64),
                bytes: 8,
            }),
            selection: LayerDecodeSelection::Default,
        },
        from: 0,
        display: Display {
            planar: false,
            view: PictureView::Fit,
            size: PictureBox::clamped(2, 2),
            options: PictureOptions::default(),
        },
        thumbnails: false,
    };
    let accepted = SourceFingerprint {
        len: 8,
        modified: None,
    };
    let serve = |superseded: bool| {
        let shared = Shared::default();
        let context = Context {
            shared: &shared,
            serial: 0,
            request_id: 1,
            generation: 7,
            next_progress: Cell::default(),
        };
        if superseded {
            shared.submit(2, Request::Stop);
        }
        Previews::default().serve(&context, play(accepted));
        let mut state = shared.lock();
        let events: Vec<Event> = state
            .queue
            .drain(..)
            .filter_map(|item| match item {
                Item::Event(envelope) => Some(envelope.body),
                Item::Picture(..) | Item::Thumbnail(..) | Item::Pair(..) => None,
            })
            .collect();
        events
    };
    assert!(matches!(
        serve(false).as_slice(),
        [Event::PictureUnavailable {
            generation: 7,
            code: PictureFailure::SourceChanged,
            ..
        }]
    ));
    assert_eq!(
        serve(true),
        [Event::PlaybackEnded {
            generation: 7,
            frame: None,
        }]
    );
    Ok(())
}

fn reference_target(
    path: &std::path::Path,
    reference: studio_domain::compare::ExternalReference,
    bytes: &[u8],
) -> Result<PictureTarget, Box<dyn std::error::Error>> {
    std::fs::write(path, bytes)?;
    let facts = reference::Reader::open(&reference, None, &|| false, &mut |_, _| {})?.facts();
    Ok(PictureTarget::Reference {
        reference: Box::new(reference),
        fingerprint: facts.fingerprint,
        digest: Box::new(facts.digest.ok_or("Read the reference digest.")?),
    })
}

fn y4m_reference_target(
    path: &std::path::Path,
    frame_rate: Option<studio_domain::job::Rational>,
) -> Result<PictureTarget, Box<dyn std::error::Error>> {
    use studio_domain::compare::{ExternalReference, ReferenceFormat};
    use studio_domain::job::WirePath;

    let mut bytes = match frame_rate {
        Some(rate) => format!(
            "YUV4MPEG2 W2 H2 F{}:{} Ip C420 XCOLORRANGE=LIMITED\n",
            rate.num, rate.den
        )
        .into_bytes(),
        None => b"YUV4MPEG2 W2 H2 F0:0 Ip C420 XCOLORRANGE=LIMITED\n".to_vec(),
    };
    bytes.extend_from_slice(b"FRAME\n\x10\x10\x10\x10\x80\x80FRAME\n\x11\x11\x11\x11\x80\x80");
    reference_target(
        path,
        ExternalReference {
            path: WirePath::from_path(path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Y4m,
        },
        &bytes,
    )
}

fn clockless_raw_target(
    path: &std::path::Path,
) -> Result<PictureTarget, Box<dyn std::error::Error>> {
    use studio_domain::compare::{ExternalReference, RawReferenceLayout, ReferenceFormat};
    use studio_domain::job::WirePath;
    let mut layout: RawReferenceLayout = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/c01-reference-layout/layout-8bit.json"
    ))?;
    layout.frame_rate = None;
    reference_target(
        path,
        ExternalReference {
            path: WirePath::from_path(path),
            grain: GrainPolicy::Skip,
            format: ReferenceFormat::Raw(layout),
        },
        include_bytes!("../../../../tests/fixtures/c01-reference-layout/layout-8bit-a.yuv"),
    )
}

#[test]
fn cached_reference_pictures_and_samples_check_record_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::PairedOutput;

    type Ask = fn(&mut Previews, &Context<'_>, &compare::Sides, Display) -> Outcome<()>;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("reference.yuv");
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(2, 2),
        options: PictureOptions {
            surface: PictureSurface::Y,
            grain: GrainPolicy::Skip,
        },
    };
    let asks: [Ask; 3] = [
        |previews, context, sides, display| {
            let target = &sides[0].as_ref().ok_or_else(no_side_a)?.target;
            previews.picture(context, target, PictureFrame::Index { index: 0 }, display)
        },
        |previews, context, sides, display| {
            previews.pair_pictures(context, sides, PairContent::Sides, display)
        },
        |previews, context, sides, _| {
            let point = SamplePoint {
                plane: SamplePlane::Y,
                x: 0,
                y: 0,
            };
            previews.pair_sample(context, sides, GrainPolicy::Skip, point, false)
        },
    ];
    // Each consumer gets its own warm worker. A refusal closes the reader,
    // so a second consumer of one worker would read a cold file.
    for ask in asks {
        let target = clockless_raw_target(&path)?;
        let sides = [
            Some(PairedOutput {
                target: target.clone(),
                ordinal: 0,
            }),
            None,
        ];
        let mut previews = Previews::default();
        // This keeps both the rendered picture and the decoded frame for a sample request.
        let warm = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
        assert!(warm.is_ok(), "{warm:?}");
        assert!(previews.cache.get(&target, 0, display).is_some());
        let [
            Entry {
                target: Target::Reference(open),
                ..
            },
        ] = previews.targets.as_mut_slice()
        else {
            return Err("Expected the warm reference reader.".into());
        };
        reference::replace_bytes(&mut open.reader, 0, &[17])?;
        open.reader.resume(&|| false)?;
        let outcome = ask(&mut previews, &context, &sides, display);
        assert!(
            matches!(
                outcome,
                Err(Stopped::Unavailable(PictureFailure::SourceChanged, _))
            ),
            "{outcome:?}"
        );
    }
    Ok(())
}

fn no_side_a() -> Stopped {
    Stopped::unavailable(PictureFailure::InvalidRequest, "The row names no side A.")
}

#[test]
fn a_reference_picture_reports_its_imported_grain_variant() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    // The fixture reference was imported with GrainPolicy::Skip.
    let target = clockless_raw_target(&directory.path().join("reference.yuv"))?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(2, 2),
        options: PictureOptions::default(),
    };
    assert_eq!(display.options.grain, GrainPolicy::Apply);
    let mut previews = Previews::default();
    let shown = previews.picture(&context, &target, PictureFrame::Index { index: 0 }, display);
    assert!(shown.is_ok(), "{shown:?}");
    let (header, _) = previews
        .cache
        .get(&target, 0, display)
        .ok_or("Expected the rendered reference picture.")?;
    assert_eq!(header.options.grain, GrainPolicy::Skip);
    Ok(())
}

#[test]
fn a_superseded_reference_resume_keeps_the_verified_index() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let target = clockless_raw_target(&directory.path().join("reference.yuv"))?;
    let shared = Shared::default();
    let context = |serial| Context {
        shared: &shared,
        serial,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(2, 2),
        options: PictureOptions {
            surface: PictureSurface::Y,
            grain: GrainPolicy::Skip,
        },
    };
    let mut previews = Previews::default();
    let warm = previews.picture(
        &context(0),
        &target,
        PictureFrame::Index { index: 0 },
        display,
    );
    assert!(warm.is_ok(), "{warm:?}");
    previews.release_references();

    // A newer request arrived before this one resumed the idle reference.
    let resumed = open(
        &mut previews.targets,
        &mut previews.cache,
        &target,
        &context(1),
    );
    assert!(matches!(resumed, Err(Stopped::Superseded)));
    let [
        Entry {
            target: Target::Reference(kept),
            ..
        },
    ] = previews.targets.as_slice()
    else {
        return Err("Expected the verified reference to stay open.".into());
    };
    assert!(!kept.reader.has_open_file());
    assert!(previews.cache.get(&target, 0, display).is_some());

    // The next request verifies the kept reader again and keeps its rendered pictures.
    let resumed = open(
        &mut previews.targets,
        &mut previews.cache,
        &target,
        &context(0),
    );
    assert!(resumed.is_ok());
    assert!(previews.cache.get(&target, 0, display).is_some());

    // An unchanged file that does not open keeps the index and pictures too.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        previews.release_references();
        let path = directory.path().join("reference.yuv");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))?;
        // A privileged user opens the file anyway.
        if std::fs::File::open(&path).is_err() {
            let resumed = open(
                &mut previews.targets,
                &mut previews.cache,
                &target,
                &context(0),
            );
            assert!(
                matches!(
                    resumed,
                    Err(Stopped::Unavailable(PictureFailure::Unreadable, _))
                ),
                "{:?}",
                resumed.err()
            );
            assert_eq!(previews.targets.len(), 1);
            assert!(previews.cache.get(&target, 0, display).is_some());
        }
    }
    Ok(())
}

/// A result answers a replaced file as unreadable. The entry closes, so
/// the next request opens the new file.
#[test]
fn a_replaced_result_opens_again_on_the_next_request() -> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::job::WirePath;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("result.ivf");
    std::fs::write(
        &path,
        include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf"),
    )?;
    let target = PictureTarget::Result {
        path: WirePath::from_path(&path),
        source: None,
    };
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    let frame = PictureFrame::Index { index: 0 };
    let mut previews = Previews::default();
    let first = previews.picture(&context, &target, frame, display);
    assert!(first.is_ok(), "{first:?}");

    std::fs::write(
        &path,
        include_bytes!(
            "../../../../tests/fixtures/c01-reference-layout/c01-reference-layout-8bit.ivf"
        ),
    )?;
    let changed = previews.picture(&context, &target, frame, display);
    assert!(
        matches!(
            changed,
            Err(Stopped::Unavailable(PictureFailure::Unreadable, _))
        ),
        "{changed:?}"
    );
    let reopened = previews.picture(&context, &target, frame, display);
    assert!(reopened.is_ok(), "{reopened:?}");
    Ok(())
}

/// A row that resumes a changed side B ends as a change: side A does not
/// answer alone. When side B opens again on another file at the same path,
/// the row decodes that file. It does not show the frame decoded from the
/// file before.
#[test]
fn a_reopened_result_side_does_not_reuse_its_old_frame() -> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::PairedOutput;
    use studio_domain::job::WirePath;

    // A failed test on this thread can leave its hook.
    compare::BEFORE_OPEN.set(None);
    let directory = tempfile::tempdir()?;
    let (a_path, b_path) = (
        directory.path().join("a.ivf"),
        directory.path().join("b.ivf"),
    );
    let stream = include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
    std::fs::write(&a_path, stream)?;
    std::fs::write(&b_path, stream)?;
    let output = |path: &std::path::Path| PairedOutput {
        target: PictureTarget::Result {
            path: WirePath::from_path(path),
            source: None,
        },
        ordinal: 0,
    };
    let sides = [Some(output(&a_path)), Some(output(&b_path))];
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let row = |previews: &mut Previews| {
        let answer = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
        assert!(answer.is_ok(), "{answer:?}");
        let pair = shared.lock().pair.take();
        pair.map(|(_, header, pixels)| (header, pixels))
            .ok_or("The row sent no pictures.")
    };
    let mut previews = Previews::default();
    let (first, _) = row(&mut previews)?;
    let old = first.b.ok_or("Side B has no picture before the change.")?;
    assert_eq!((old.width, old.height), (64, 64));

    std::fs::write(
        &b_path,
        include_bytes!(
            "../../../../tests/fixtures/c01-reference-layout/c01-reference-layout-8bit.ivf"
        ),
    )?;
    let changed = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
    assert!(
        matches!(&changed, Err(Stopped::Unavailable(PictureFailure::SourceChanged, message))
            if message.starts_with("Side B: ")),
        "{changed:?}"
    );
    assert!(shared.lock().pair.is_none());
    let (reopened, pixels) = row(&mut previews)?;
    let (fresh, fresh_pixels) = row(&mut Previews::default())?;
    let replacement = reopened
        .b
        .as_ref()
        .ok_or("Side B has no picture of the new file.")?;
    assert_eq!((replacement.width, replacement.height), (64, 48));
    assert_eq!(reopened.b, fresh.b);
    assert!(
        pixels == fresh_pixels,
        "Side B shows the frame of the old file."
    );
    Ok(())
}

/// A change of any file the row opened ends the row, also after the
/// other side failed. A side that did not open keeps its refusal.
#[cfg(unix)]
#[test]
fn a_change_of_an_opened_side_ends_the_row() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    use studio_domain::compare::{DifferenceDisplay, PairedOutput, Side};
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::preview::SourceRef;

    type Ask = fn(&mut Previews, &Context<'_>, &compare::Sides, Display) -> Outcome<()>;

    // A failed test on this thread can leave its hook.
    compare::BEFORE_OPEN.set(None);
    let directory = tempfile::tempdir()?;
    let reference = directory.path().join("reference.y4m");
    let source = directory.path().join("source.y4m");
    let mut source_bytes = b"YUV4MPEG2 W16 H16 F24:1 Ip C420\nFRAME\n".to_vec();
    source_bytes.resize(source_bytes.len() + 16 * 16 * 3 / 2, 0x40);
    // Side B never opens. It is refused on its own.
    let b = PairedOutput {
        target: PictureTarget::Result {
            path: WirePath::from_path(&directory.path().join("missing.ivf")),
            source: None,
        },
        ordinal: 0,
    };
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(16, 16),
        options: PictureOptions {
            surface: PictureSurface::Y,
            grain: GrainPolicy::Skip,
        },
    };
    let refused = |outcome: Outcome<()>, code, side: Side| match outcome {
        Err(Stopped::Unavailable(found, message)) => {
            found == code && message.starts_with(&format!("Side {side}: "))
        }
        _ => false,
    };
    let only_b = [None, Some(b.clone())];
    let answer = Previews::default().pair_pictures(&context, &only_b, PairContent::Sides, display);
    assert!(refused(answer, PictureFailure::Unreadable, Side::B));

    let asks: [Ask; 3] = [
        |previews, context, sides, display| {
            previews.pair_pictures(context, sides, PairContent::Sides, display)
        },
        |previews, context, sides, display| {
            let difference = PairContent::Difference {
                display: DifferenceDisplay {
                    signed: true,
                    gain: 1,
                },
            };
            previews.pair_pictures(context, sides, difference, display)
        },
        |previews, context, sides, _| {
            let point = SamplePoint {
                plane: SamplePlane::Y,
                x: 0,
                y: 0,
            };
            previews.pair_sample(context, sides, GrainPolicy::Skip, point, true)
        },
    ];
    for ask in asks {
        let a_reference = y4m_reference_target(&reference, None)?;
        std::fs::write(&source, &source_bytes)?;
        let a_source = PictureTarget::Source {
            source: SourceRef {
                path: WirePath::from_path(&source),
                fingerprint: SourceFingerprint::of(&std::fs::metadata(&source)?),
                video_stream: 0,
            },
        };
        for (target, path) in [(a_reference, reference.clone()), (a_source, source.clone())] {
            let sides = [Some(PairedOutput { target, ordinal: 0 }), Some(b.clone())];
            let change: Box<dyn FnOnce()> =
                Box::new(move || assert!(std::fs::write(path, b"changed").is_ok()));
            compare::BEFORE_OPEN.set(Some((Side::B, change)));
            let answer = ask(&mut Previews::default(), &context, &sides, display);
            assert!(refused(answer, PictureFailure::SourceChanged, Side::A));
        }
    }

    // A kept reader that did not open in this request has no file to check.
    let a = PairedOutput {
        target: y4m_reference_target(&reference, None)?,
        ordinal: 0,
    };
    let sides = [Some(a), Some(b)];
    let mut previews = Previews::default();
    let warm = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
    assert!(warm.is_ok(), "{warm:?}");
    previews.release_references();
    std::fs::set_permissions(&reference, std::fs::Permissions::from_mode(0o000))?;
    // A privileged user opens the file anyway.
    if std::fs::File::open(&reference).is_err() {
        let answer = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
        assert!(refused(answer, PictureFailure::Unreadable, Side::A));
    }
    Ok(())
}

/// A protocol peer can name a Studio output in a row. A change or removal
/// of that output after it opened ends the row as a change. A stat that the
/// folder refuses is not a change, but it ends the row too: the picture of
/// that output is not verified.
#[cfg(unix)]
#[test]
fn a_changed_or_removed_result_output_ends_the_row() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    use studio_domain::compare::{PairedOutput, Side};
    use studio_domain::job::WirePath;

    const STREAM: &[u8] =
        include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
    // A failed test on this thread can leave its hook.
    compare::BEFORE_OPEN.set(None);
    let directory = tempfile::tempdir()?;
    let folder = directory.path().join("a");
    std::fs::create_dir(&folder)?;
    let a_path = folder.join("a.ivf");
    let b_path = directory.path().join("b.ivf");
    std::fs::write(&b_path, STREAM)?;
    let output = |path: &std::path::Path| PairedOutput {
        target: PictureTarget::Result {
            path: WirePath::from_path(path),
            source: None,
        },
        ordinal: 0,
    };
    let sides = [Some(output(&a_path)), Some(output(&b_path))];
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    let ask = |change: Box<dyn FnOnce()>| {
        assert!(std::fs::write(&a_path, STREAM).is_ok());
        compare::BEFORE_OPEN.set(Some((Side::B, change)));
        let answer =
            Previews::default().pair_pictures(&context, &sides, PairContent::Sides, display);
        assert!(
            compare::BEFORE_OPEN.take().is_none(),
            "The change did not run."
        );
        answer
    };
    let replace = a_path.clone();
    let remove = a_path.clone();
    for change in [
        Box::new(move || assert!(std::fs::write(replace, b"changed").is_ok())) as Box<dyn FnOnce()>,
        Box::new(move || assert!(std::fs::remove_file(remove).is_ok())),
    ] {
        let answer = ask(change);
        assert!(
            matches!(&answer, Err(Stopped::Unavailable(PictureFailure::SourceChanged, message))
                if message.starts_with("Side A: ")),
            "{answer:?}"
        );
    }

    let lock = folder.clone();
    let answer = ask(Box::new(move || {
        assert!(std::fs::set_permissions(lock, std::fs::Permissions::from_mode(0o000)).is_ok());
    }));
    let stat_refused = std::fs::metadata(&a_path).is_err();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))?;
    // A privileged user reads the folder anyway.
    if stat_refused {
        assert!(
            matches!(&answer, Err(Stopped::Unavailable(PictureFailure::Unreadable, message))
                if message.starts_with("Side A: ")),
            "{answer:?}"
        );
    }
    Ok(())
}

/// Side A reads its file, then a folder that refuses a stat hides it before
/// side B opens. The row ends as unreadable: the picture of side A is not
/// verified. This holds when side B names the same output, whose refused
/// check closes the file before the end of the row, and for a document.
#[cfg(unix)]
#[test]
fn an_unchecked_output_or_document_ends_the_row() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::PermissionsExt;

    use sha2::{Digest as _, Sha256};
    use studio_domain::analysis::SourceDigest;
    use studio_domain::compare::{PairedOutput, Side};
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::layers::LayerDecodeSelection;

    const STREAM: &[u8] =
        include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
    // A failed test on this thread can leave its hook.
    compare::BEFORE_OPEN.set(None);
    let directory = tempfile::tempdir()?;
    let folder = directory.path().join("a");
    std::fs::create_dir(&folder)?;
    let a_path = folder.join("a.ivf");
    let b_path = directory.path().join("b.ivf");
    std::fs::write(&a_path, STREAM)?;
    std::fs::write(&b_path, STREAM)?;
    let output = |path: &std::path::Path| PairedOutput {
        target: PictureTarget::Result {
            path: WirePath::from_path(path),
            source: None,
        },
        ordinal: 0,
    };
    let document = PairedOutput {
        target: PictureTarget::Document {
            document: 1,
            path: WirePath::from_path(&a_path),
            fingerprint: SourceFingerprint::of(&std::fs::metadata(&a_path)?),
            digest: Box::new(SourceDigest {
                sha256: crate::artifact::hex(&Sha256::digest(STREAM)),
                bytes: STREAM.len() as u64,
            }),
            selection: LayerDecodeSelection::Default,
        },
        ordinal: 0,
    };
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    for sides in [
        [Some(output(&a_path)), Some(output(&a_path))],
        [Some(document.clone()), Some(output(&b_path))],
    ] {
        let lock = folder.clone();
        compare::BEFORE_OPEN.set(Some((
            Side::B,
            Box::new(move || {
                assert!(
                    std::fs::set_permissions(lock, std::fs::Permissions::from_mode(0o000)).is_ok()
                );
            }),
        )));
        let answer =
            Previews::default().pair_pictures(&context, &sides, PairContent::Sides, display);
        let stat_refused = std::fs::metadata(&a_path).is_err();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755))?;
        assert!(
            compare::BEFORE_OPEN.take().is_none(),
            "The change did not run."
        );
        // A privileged user reads the folder anyway.
        if stat_refused {
            assert!(
                matches!(&answer, Err(Stopped::Unavailable(PictureFailure::Unreadable, message))
                    if message.starts_with("Side A: ")),
                "{answer:?}"
            );
        }
    }
    Ok(())
}

/// A row that resumes an open output checks the identity of the file. A
/// replacement with the same size and modification time ends the row.
#[cfg(unix)]
#[test]
fn a_resumed_result_that_another_file_replaced_ends_the_row()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::PairedOutput;
    use studio_domain::job::WirePath;

    const STREAM: &[u8] =
        include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf");
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("a.ivf");
    let replacement = directory.path().join("replacement.ivf");
    std::fs::write(&path, STREAM)?;
    std::fs::write(&replacement, STREAM)?;
    std::fs::File::options()
        .write(true)
        .open(&replacement)?
        .set_modified(std::fs::metadata(&path)?.modified()?)?;
    let sides = [
        Some(PairedOutput {
            target: PictureTarget::Result {
                path: WirePath::from_path(&path),
                source: None,
            },
            ordinal: 0,
        }),
        None,
    ];
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    let mut previews = Previews::default();
    let first = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
    assert!(first.is_ok(), "{first:?}");
    std::fs::rename(&replacement, &path)?;
    let replaced = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
    assert!(
        matches!(&replaced, Err(Stopped::Unavailable(PictureFailure::SourceChanged, message))
            if message.starts_with("Side A: ")),
        "{replaced:?}"
    );
    let reopened = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
    assert!(reopened.is_ok(), "{reopened:?}");
    Ok(())
}

/// A later open in the same request can release the reference reader after
/// a refusal that is not a change. The row then keeps that side refusal: a
/// released reader is not a changed reference.
#[cfg(unix)]
#[test]
fn a_released_reference_reader_keeps_the_ordinary_refusal() -> Result<(), Box<dyn std::error::Error>>
{
    use std::os::unix::fs::PermissionsExt;

    use studio_domain::compare::{PairedOutput, Side, SideRefusal};
    use studio_domain::job::WirePath;

    // A failed test on this thread can leave its hook.
    compare::BEFORE_OPEN.set(None);
    let directory = tempfile::tempdir()?;
    let folder = directory.path().join("a");
    std::fs::create_dir(&folder)?;
    let a = PairedOutput {
        target: y4m_reference_target(&folder.join("reference.y4m"), None)?,
        ordinal: 0,
    };
    let b_path = directory.path().join("b.ivf");
    std::fs::write(
        &b_path,
        include_bytes!("../../tests/preview/fixtures/syn-frame-sef-families-64x64.ivf"),
    )?;
    let b = PairedOutput {
        target: PictureTarget::Result {
            path: WirePath::from_path(&b_path),
            source: None,
        },
        ordinal: 0,
    };
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(2, 2),
        options: PictureOptions {
            surface: PictureSurface::Y,
            grain: GrainPolicy::Skip,
        },
    };
    let search = |mode| std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode));
    // The first open of side A succeeds. Before the second open, the folder
    // refuses the stat, so that open releases the reader.
    let locked = folder.clone();
    let lock: Box<dyn FnOnce()> = Box::new(move || {
        assert!(std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o000)).is_ok());
    });
    let arm: Box<dyn FnOnce()> = Box::new(move || compare::BEFORE_OPEN.set(Some((Side::A, lock))));
    compare::BEFORE_OPEN.set(Some((Side::A, arm)));
    let sides = [Some(a), Some(b)];
    let mut previews = Previews::default();
    let answer = previews.pair_pictures(&context, &sides, PairContent::Sides, display);
    // A privileged user searches the folder anyway.
    let refused = std::fs::metadata(folder.join("reference.y4m")).is_err();
    search(0o700)?;
    // Both hooks ran, with or without the privilege.
    assert!(compare::BEFORE_OPEN.take().is_none());
    // Side A is refused in the pair header, and the row still answers.
    if refused {
        assert!(answer.is_ok(), "{answer:?}");
        let (_, header, _) = shared.lock().pair.take().ok_or("Expected a row.")?;
        assert!(header.a.is_none() && header.b.is_some(), "{header:?}");
        assert!(
            matches!(
                &header.refused,
                [Some(SideRefusal { code: PictureFailure::Unreadable, message }), None]
                    if message.starts_with("Side A: ")
            ),
            "{:?}",
            header.refused
        );
    }
    Ok(())
}

/// A reference on side A needs an AV2 stream on side B. The row is
/// refused before either file opens.
#[test]
fn a_reference_with_a_source_on_side_b_is_refused_before_any_open()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::{DifferenceDisplay, PairedOutput};
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::preview::SourceRef;

    let directory = tempfile::tempdir()?;
    let a = PairedOutput {
        target: clockless_raw_target(&directory.path().join("reference.yuv"))?,
        ordinal: 0,
    };
    let b = PairedOutput {
        target: PictureTarget::Source {
            source: SourceRef {
                path: WirePath::from_path(&directory.path().join("source.y4m")),
                fingerprint: SourceFingerprint {
                    len: 1,
                    modified: None,
                },
                video_stream: 0,
            },
        },
        ordinal: 0,
    };
    let sides = [Some(a), Some(b)];
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(2, 2),
        options: PictureOptions {
            surface: PictureSurface::Y,
            grain: GrainPolicy::Skip,
        },
    };
    let difference = PairContent::Difference {
        display: DifferenceDisplay {
            signed: true,
            gain: 1,
        },
    };
    let point = SamplePoint {
        plane: SamplePlane::Y,
        x: 0,
        y: 0,
    };
    let mut previews = Previews::default();
    for answer in [
        previews.pair_pictures(&context, &sides, PairContent::Sides, display),
        previews.pair_pictures(&context, &sides, difference, display),
        previews.pair_sample(&context, &sides, GrainPolicy::Skip, point, false),
        previews.pair_sample(&context, &sides, GrainPolicy::Skip, point, true),
    ] {
        assert!(
            matches!(&answer, Err(Stopped::Unavailable(PictureFailure::InvalidRequest, message))
                if message == "Side B must be an AV2 stream."),
            "{answer:?}"
        );
    }
    assert!(previews.targets.is_empty());
    Ok(())
}

/// The end of a row checks only the sides this request opened, and a
/// newer request passes without a check.
#[cfg(unix)]
#[test]
fn the_end_of_a_row_checks_only_opened_sides() -> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::PairedOutput;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("reference.y4m");
    let a = PairedOutput {
        target: y4m_reference_target(&path, None)?,
        ordinal: 0,
    };
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let mut previews = Previews::default();
    let sides = [Some(a.clone()), None];
    let error = || -> Outcome<()> {
        Err(Stopped::unavailable(
            PictureFailure::OutOfRange,
            "Side B: The sample coordinate is outside the visible plane.",
        ))
    };
    let kept = |outcome: Outcome<()>| {
        matches!(outcome, Err(Stopped::Unavailable(PictureFailure::OutOfRange, message))
            if message.starts_with("Side B: "))
    };
    let opened = open(
        &mut previews.targets,
        &mut previews.cache,
        &a.target,
        &context,
    );
    assert!(opened.is_ok());
    let opened = [true, false];
    assert!(kept(previews.finish(
        &context,
        &sides,
        opened,
        error(),
        drop
    )));
    std::fs::remove_file(&path)?;
    assert!(kept(previews.finish(
        &context,
        &sides,
        [false; 2],
        error(),
        drop
    )));
    let changed = previews.finish(&context, &sides, opened, error(), drop);
    assert!(
        matches!(&changed, Err(Stopped::Unavailable(PictureFailure::SourceChanged, message))
            if message.starts_with("Side A: ")),
        "{changed:?}"
    );
    let superseded: Outcome<()> = Err(Stopped::Superseded);
    assert!(matches!(
        previews.finish(&context, &sides, opened, superseded, drop),
        Err(Stopped::Superseded)
    ));
    Ok(())
}

/// A progressive Y4M reference without `XCOLORRANGE` has no RGB picture.
/// The AV2 stream of side B still renders, at both depths.
#[test]
fn a_reference_without_a_declared_range_keeps_side_b_in_rgb()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::{ExternalReference, PairedOutput, ReferenceFormat, SideRefusal};
    use studio_domain::job::WirePath;

    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/c01-reference-layout");
    let directory = tempfile::tempdir()?;
    let display = Display {
        planar: false,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 64),
        options: PictureOptions::default(),
    };
    let shared = Shared::default();
    // Six samples of one 4:2:0 frame of 2x2, each 64.
    for (stream, header, sample) in [
        ("c01-reference-layout-8bit.ivf", "C420", &[0x40][..]),
        (
            "c01-reference-layout-10bit.ivf",
            "C420p10",
            &[0x40, 0x00][..],
        ),
    ] {
        let path = directory.path().join(format!("{header}.y4m"));
        let mut bytes = format!("YUV4MPEG2 W2 H2 F24:1 Ip {header}\nFRAME\n").into_bytes();
        bytes.extend(sample.repeat(6));
        let a = PairedOutput {
            target: reference_target(
                &path,
                ExternalReference {
                    path: WirePath::from_path(&path),
                    grain: GrainPolicy::Skip,
                    format: ReferenceFormat::Y4m,
                },
                &bytes,
            )?,
            ordinal: 0,
        };
        let b = PairedOutput {
            target: PictureTarget::Result {
                path: WirePath::from_path(&fixtures.join(stream)),
                source: None,
            },
            ordinal: 0,
        };
        let sides = [Some(a), Some(b)];
        let context = |serial| Context {
            shared: &shared,
            serial,
            request_id: 1,
            generation: 1,
            next_progress: Cell::default(),
        };
        let mut previews = Previews::default();
        let outcome = previews.pair_pictures(&context(0), &sides, PairContent::Sides, display);
        assert!(outcome.is_ok(), "{stream}: {outcome:?}");
        let (_, header, pixels) = shared.lock().pair.take().ok_or("Expected a row.")?;
        assert!(header.a.is_none(), "{stream}");
        let picture_b = header.b.ok_or("Expected the picture of side B.")?;
        assert_eq!(
            Some(pixels.len()),
            picture_b.payload_len().map(|len| len as usize)
        );
        assert!(
            matches!(
                &header.refused,
                [Some(SideRefusal { code: PictureFailure::Unsupported, message }), None]
                    if message.starts_with("Side A: ")
                        && message.contains("declared color range")
            ),
            "{stream}: {:?}",
            header.refused
        );

        // A newer request still ends the whole row: no side is answered.
        let outcome = previews.pair_pictures(&context(1), &sides, PairContent::Sides, display);
        assert!(matches!(outcome, Err(Stopped::Superseded)), "{outcome:?}");
        assert!(shared.lock().pair.is_none());
    }
    Ok(())
}

#[test]
fn playback_releases_the_retained_reference_handle_at_end() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let target = y4m_reference_target(
        &directory.path().join("reference.y4m"),
        Some(studio_domain::job::Rational { num: 24, den: 1 }),
    )?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let mut previews = Previews::default();
    let mut frames = Vec::new();
    let outcome = previews.play_with(
        &context,
        &target,
        0,
        Display {
            planar: false,
            view: PictureView::Fit,
            size: PictureBox::clamped(2, 2),
            options: PictureOptions::default(),
        },
        &mut None,
        &mut |header, _| frames.push(header.frame),
    );
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(frames, [0, 1]);
    assert!(matches!(
        shared.lock().queue.back(),
        Some(Item::Event(Envelope {
            body: Event::PlaybackEnded { frame: Some(1), .. },
            ..
        }))
    ));
    let [
        Entry {
            target: Target::Reference(reference),
            ..
        },
    ] = previews.targets.as_slice()
    else {
        return Err("The reference reader was not retained.".into());
    };
    assert!(!reference.reader.has_open_file());
    Ok(())
}

#[test]
fn playback_reports_a_reference_read_error_after_the_first_picture()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let target = y4m_reference_target(
        &directory.path().join("reference.y4m"),
        Some(studio_domain::job::Rational { num: 24, den: 1 }),
    )?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let mut previews = Previews::default();
    let interrupted = reference::Error::Read(std::io::Error::other("The reference read failed."));
    let outcome = previews.finish_playback(
        &context,
        &target,
        Some(0),
        Err(Stopped::from_reference(&interrupted)),
    );
    assert!(matches!(
        outcome,
        Err(Stopped::Unavailable(PictureFailure::Unreadable, _))
    ));
    assert!(shared.lock().queue.is_empty());
    Ok(())
}

#[test]
fn playback_reports_clockless_reference_timing_guidance() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let y4m = y4m_reference_target(&directory.path().join("reference.y4m"), None)?;
    let raw = clockless_raw_target(&directory.path().join("reference.raw"))?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    for target in [y4m, raw] {
        let outcome = Previews::default().play_with(
            &context,
            &target,
            0,
            Display {
                planar: false,
                view: PictureView::Fit,
                size: PictureBox::clamped(2, 2),
                options: PictureOptions::default(),
            },
            &mut None,
            &mut |_, _| {},
        );
        assert!(matches!(
            outcome,
            Err(Stopped::Unavailable(PictureFailure::NoTiming, message))
                if message == "The reference has no declared playback timing. You can still inspect individual frames."
        ));
    }
    Ok(())
}

#[test]
fn playback_refuses_a_reference_ordinal_out_of_range_before_timing()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::job::Rational;

    let directory = tempfile::tempdir()?;
    // Two frames each. 48:2 overflows the start time of u64::MAX.
    let timed = y4m_reference_target(
        &directory.path().join("timed.y4m"),
        Some(Rational { num: 48, den: 2 }),
    )?;
    let clockless = y4m_reference_target(&directory.path().join("clockless.y4m"), None)?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    for (target, from) in [(&timed, u64::MAX), (&timed, 2), (&clockless, u64::MAX)] {
        let outcome = Previews::default().play_with(
            &context,
            target,
            from,
            Display {
                planar: false,
                view: PictureView::Fit,
                size: PictureBox::clamped(2, 2),
                options: PictureOptions::default(),
            },
            &mut None,
            &mut |_, _| {},
        );
        assert!(
            matches!(
                outcome,
                Err(Stopped::Unavailable(PictureFailure::OutOfRange, _))
            ),
            "{from}: {outcome:?}"
        );
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn playback_reports_a_reference_change_after_the_first_picture()
-> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("reference.y4m");
    let replacement = directory.path().join("replacement.y4m");
    let target = y4m_reference_target(
        &path,
        Some(studio_domain::job::Rational { num: 24, den: 1 }),
    )?;
    std::fs::copy(&path, &replacement)?;
    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 1,
        generation: 1,
        next_progress: Cell::default(),
    };
    let mut replaced = None;
    let result = Previews::default().play_with(
        &context,
        &target,
        0,
        Display {
            planar: false,
            view: PictureView::Fit,
            size: PictureBox::clamped(2, 2),
            options: PictureOptions::default(),
        },
        &mut None,
        &mut |header, pixels| {
            assert_eq!(header.frame, 0);
            context.picture(header, pixels);
            replaced = Some(std::fs::rename(&replacement, &path));
        },
    );
    replaced.ok_or("The first picture was not emitted.")??;
    assert!(matches!(
        result,
        Err(Stopped::Unavailable(PictureFailure::SourceChanged, _))
    ));
    assert!(shared.lock().queue.is_empty());
    Ok(())
}

#[test]
fn a_reversed_pts_does_not_delay_later_pictures() {
    let mut clock = DocumentClock::default();
    for (unit, pts, due) in [(0, 0, 0), (1, 2, 2), (2, 1, 2), (3, 3, 3)] {
        assert_eq!(
            clock.advance(unit, Some(MediaTime { num: pts, den: 1 }), None),
            Duration::from_secs(due)
        );
    }
}

#[test]
fn a_known_time_ends_the_drift_of_pictures_without_one() {
    let mut clock = DocumentClock::default();
    let at = |num| Some(MediaTime { num, den: 1 });
    assert_eq!(clock.advance(0, at(0), None), Duration::ZERO);
    assert_eq!(clock.advance(1, None, None), ASSUMED_INTERVAL);
    assert_eq!(clock.advance(1, None, None), ASSUMED_INTERVAL * 2);
    assert_eq!(clock.advance(2, at(1), None), Duration::from_secs(1));
    assert_eq!(clock.advance(3, at(2), None), Duration::from_secs(2));
}

#[test]
fn document_clock_uses_exact_pts_or_signaled_intervals() {
    let ms = |num| Some(MediaTime { num, den: 1000 });
    let mut ivf = DocumentClock::default();
    assert_eq!(ivf.advance(44, ms(120), None), Duration::ZERO);
    assert_eq!(ivf.advance(44, ms(120), None), Duration::ZERO);
    assert_eq!(ivf.advance(92, ms(147), None), Duration::from_millis(27));
    assert_eq!(ivf.advance(61, ms(180), None), Duration::from_millis(60));

    let mut annex_b = DocumentClock::default();
    assert_eq!(annex_b.advance(0, None, ms(40)), Duration::ZERO);
    assert_eq!(annex_b.advance(0, None, ms(40)), Duration::ZERO);
    assert_eq!(
        annex_b.advance(100, None, ms(40)),
        Duration::from_millis(40)
    );

    let mut untimed = DocumentClock::default();
    assert_eq!(untimed.advance(0, None, None), Duration::ZERO);
    assert_eq!(untimed.advance(0, None, None), ASSUMED_INTERVAL);
    assert_eq!(untimed.advance(100, None, None), ASSUMED_INTERVAL * 2);
}

/// Builds the deterministic `c05-paired-clock` 64x48 Y4M ramp with a moving
/// numbered marker at `(n * 4, 8)` and exact 30/1 fps (`1/30` s) timestamps.
fn c05_paired_clock_y4m(frames: usize, ten_bit: bool) -> Vec<u8> {
    let (w, h) = (64_usize, 48_usize);
    let (cw, ch) = (w / 2, h / 2);
    let cs = if ten_bit { "420p10" } else { "420" };
    let mut bytes =
        format!("YUV4MPEG2 W{w} H{h} F30:1 Ip A1:1 C{cs} XCOLORRANGE=LIMITED\n").into_bytes();
    let shift = if ten_bit { 2 } else { 0 };
    for n in 0..frames {
        bytes.extend_from_slice(b"FRAME\n");
        let mx = n * 4;
        let my = 8_usize;
        for y in 0..h {
            for x in 0..w {
                let in_marker = x >= mx && x < mx + 4 && y >= my && y < my + 4;
                let v = if in_marker {
                    // Distinct marker value uniquely identifying output `n`.
                    (180 + n * 6) << shift
                } else {
                    (20 + ((x * 2 + y + n * 9) % 140)) << shift
                };
                if ten_bit {
                    bytes.extend_from_slice(&u16::try_from(v).unwrap_or(0).to_le_bytes());
                } else {
                    bytes.push(u8::try_from(v).unwrap_or(0));
                }
            }
        }
        for (offset, plane_seed) in [(0_usize, 110_usize), (1, 130)] {
            for y in 0..ch {
                for x in 0..cw {
                    let v =
                        u16::try_from((plane_seed + (x + y + n * 3 + offset * 7) % 30) << shift)
                            .unwrap_or(0);
                    if ten_bit {
                        bytes.extend_from_slice(&v.to_le_bytes());
                    } else {
                        bytes.push(u8::try_from(v).unwrap_or(0));
                    }
                }
            }
        }
    }
    bytes
}

fn c05_source_target(path: &std::path::Path) -> Result<PictureTarget, Box<dyn std::error::Error>> {
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::preview::SourceRef;

    let meta = std::fs::metadata(path)?;
    Ok(PictureTarget::Source {
        source: SourceRef {
            path: WirePath::from_path(path),
            fingerprint: SourceFingerprint::of(&meta),
            video_stream: 0,
        },
    })
}

/// Required vector `c05-paired-clock` (in-process engine with injected delays
/// on side B at outputs 0, 3 and 7): verifies exact paired identity (never
/// A(n)/B(n-1)), explicit buffering/drop policy, and bounded cache/pair state.
#[test]
#[allow(clippy::too_many_lines)]
fn c05_paired_clock_delays_b_at_0_3_and_7_and_preserves_alignment()
-> Result<(), Box<dyn std::error::Error>> {
    use std::sync::Mutex;
    use studio_domain::compare::{
        ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, PairPlaybackPolicy,
        WaitingSide, align_by_offset,
    };

    struct FinishGuard<'a>(&'a Shared);
    impl Drop for FinishGuard<'_> {
        fn drop(&mut self) {
            self.0.finish();
        }
    }

    let dir = tempfile::tempdir()?;
    for (label, ten_bit) in [("8bit", false), ("10bit", true)] {
        let path_a = dir.path().join(format!("c05-{label}-a.y4m"));
        let path_b = dir.path().join(format!("c05-{label}-b.y4m"));
        std::fs::write(&path_a, c05_paired_clock_y4m(10, ten_bit))?;
        std::fs::write(&path_b, c05_paired_clock_y4m(10, ten_bit))?;
        let target_a = c05_source_target(&path_a)?;
        let target_b = c05_source_target(&path_b)?;

        let shared = Shared::default();
        let observed_pairs: Arc<Mutex<Vec<PairHeader>>> = Arc::default();
        let observed_events: Arc<Mutex<Vec<Event>>> = Arc::default();
        let buffering_row: Arc<(Mutex<Option<u64>>, Condvar)> = Arc::default();
        let pairs_writer = Arc::clone(&observed_pairs);
        let events_writer = Arc::clone(&observed_events);
        let buffering_signal = Arc::clone(&buffering_row);
        let buffering_wait = Arc::clone(&buffering_row);

        // Drain the writer side concurrently so row replacement and
        // coalesced status updates behave exactly like the real preview worker.
        let result = thread::scope(|scope| {
            let drain = scope.spawn(|| {
                let mut state = shared.lock();
                loop {
                    if let Some(item) = state.queue.pop_front() {
                        drop(state);
                        shared.changed.notify_all();
                        match item {
                            Item::Event(env) => events_writer
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(env.body),
                            Item::Pair(_, header, _) => pairs_writer
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .push(header),
                            Item::Picture(..) | Item::Thumbnail(..) => {}
                        }
                        state = shared.lock();
                    } else if let Some((_, header, _)) = state.take_pair() {
                        drop(state);
                        shared.changed.notify_all();
                        pairs_writer
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(header);
                        state = shared.lock();
                    } else if let Some(env) = state.progress.take() {
                        drop(state);
                        shared.changed.notify_all();
                        if let Event::ComparePlaybackStatus {
                            generation: 1,
                            row,
                            state:
                                PairPlaybackState::Buffering {
                                    waiting_for: WaitingSide::SideB,
                                },
                            ..
                        } = env.body
                        {
                            let mut seen = buffering_signal
                                .0
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            *seen = Some(row);
                            buffering_signal.1.notify_all();
                        }
                        events_writer
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(env.body);
                        state = shared.lock();
                    } else if state.finished {
                        break;
                    } else {
                        state = shared
                            .changed
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                }
            });

            let finish_guard = FinishGuard(&shared);
            // Keep each selected B output pending until the writer has
            // taken its status. A later Playing event can replace progress.
            let reported: Arc<Mutex<Vec<u64>>> = Arc::default();
            let observed = Arc::clone(&reported);
            compare::BEFORE_PLAY_SIDE.set(Some(Box::new(move |side, ordinal| {
                if side == Side::B && matches!(ordinal, 0 | 3 | 7) {
                    let seen = buffering_wait
                        .0
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let (seen, _) = buffering_wait
                        .1
                        .wait_timeout_while(seen, Duration::from_secs(2), |row| {
                            *row != Some(ordinal)
                        })
                        .unwrap_or_else(PoisonError::into_inner);
                    if *seen == Some(ordinal) {
                        observed
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push(ordinal);
                    }
                }
            })));

            let context = Context {
                shared: &shared,
                serial: 0,
                request_id: 1,
                generation: 1,
                next_progress: Cell::default(),
            };
            let clock = Clock::constant(ASSUMED_PLAYBACK_RATE);
            let request = ComparePlayRequest {
                generation: 1,
                a: target_a,
                b: target_b,
                mapping: align_by_offset(10, 10, 0),
                clock_a: clock.clone(),
                clock_b: clock,
                basis: AlignmentBasis::Timestamps,
                assumed_rate: ASSUMED_PLAYBACK_RATE,
                policy: PairPlaybackPolicy::for_content(PairContent::Sides),
                from: 0,
                grain: GrainPolicy::Apply,
                surface: PictureSurface::Rgb,
                content: PairContent::Sides,
                view: PictureView::Fit,
                size: PictureBox::clamped(64, 48),
            };
            let mut previews = Previews::default();
            previews.serve(
                &context,
                Request::PairPlay {
                    request: Box::new(request),
                },
            );
            compare::BEFORE_PLAY_SIDE.set(None);
            drop(finish_guard);
            assert!(drain.join().is_ok(), "{label}: drain thread panicked");
            assert_eq!(
                *reported.lock().unwrap_or_else(PoisonError::into_inner),
                [0, 3, 7],
                "{label}: the writer must observe each wait before B is released"
            );
            assert!(previews.targets.len() <= OPEN_TARGETS);
            Ok::<(), Box<dyn std::error::Error>>(())
        });
        result?;

        let pairs = observed_pairs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let events = observed_events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert!(!pairs.is_empty(), "{label}: expected emitted pairs");
        // Every displayed pair carries identical mapped ordinals, never A(n)/B(n-1).
        for header in &pairs {
            let row = header.row.ok_or("missing row on ComparePlay pair")?;
            let a = header.a.as_ref().ok_or("missing side A")?;
            let b = header.b.as_ref().ok_or("missing side B")?;
            assert_eq!(a.frame, row, "{label}: side A ordinal drifted");
            assert_eq!(b.frame, row, "{label}: side B ordinal drifted");
            assert!(header.refused.iter().all(Option::is_none));
        }
        // Ends cleanly on row 9 with bounded displayed + dropped totals.
        let ended = events.iter().find_map(|event| match event {
            Event::ComparePlaybackEnded {
                generation: 1,
                row,
                reason,
                displayed,
                dropped,
            } => Some((*row, *reason, *displayed, *dropped)),
            _ => None,
        });
        let (last_row, reason, displayed, dropped) = ended.ok_or("missing ComparePlaybackEnded")?;
        assert_eq!(reason, PairPlaybackEndReason::EndOfMapping, "{label}");
        assert_eq!(last_row, Some(9), "{label}");
        assert!(displayed >= 1 && displayed + dropped <= 10, "{label}");
    }
    Ok(())
}

fn check_playback_flush(state: &mut State) -> Result<(), Box<dyn std::error::Error>> {
    let mut pairs = Vec::new();
    for row in [5, 9] {
        let Some(Item::Pair(11, header, pixels)) = state.queue.pop_front() else {
            return Err(format!("Missing row {row}").into());
        };
        assert_eq!(header.generation, 10);
        assert_eq!(header.row, Some(row));
        assert_eq!(header.a.as_ref().map(|h| h.frame), Some(row));
        pairs.push((11, header, pixels));
    }
    assert!(matches!(
        state.queue.pop_front(),
        Some(Item::Event(Envelope {
            request_id: 11,
            body: Event::ComparePlaybackEnded {
                generation: 10,
                row: Some(9),
                reason: PairPlaybackEndReason::EndOfMapping,
                displayed: 2,
                ..
            },
            ..
        }))
    ));
    assert_eq!(state.queue.len(), 0);

    check_pending_pair_writes(pairs)
}

fn check_pending_pair_writes(mut pairs: Vec<PairAnswer>) -> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::protocol::read_event;

    let shared = Shared::default();
    {
        let mut state = shared.lock();
        state.pair = pairs.pop();
        state.first_pair = pairs.pop();
    }
    shared.finish();
    let mut wire = Vec::new();
    shared.write_all(&mut wire)?;
    let mut reader = wire.as_slice();
    for row in [5, 9] {
        let Some((envelope, Some(bytes))) = read_event(&mut reader)? else {
            return Err(format!("Missing picture data for row {row}").into());
        };
        let Event::ComparePictures { pictures } = envelope.body else {
            return Err(format!("Expected pictures for row {row}").into());
        };
        assert_eq!(envelope.request_id, 11);
        assert_eq!(pictures.row, Some(row));
        assert_eq!(pictures.a.as_ref().map(|h| h.frame), Some(row));
        assert_eq!(pictures.b.as_ref().map(|h| h.frame), Some(row));
        assert_eq!(bytes.len(), 2 * 64 * 48 * 3);
    }
    assert_eq!(reader.len(), 0);
    Ok(())
}

/// Keep the writer idle until playback ends. The worker must send the seek
/// target first and retain only the latest of the following rows.
#[test]
fn c05_slow_writer_keeps_the_seek_target_and_the_last_pair()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::{
        ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, PairPlaybackPolicy,
        align_by_offset,
    };

    let dir = tempfile::tempdir()?;
    for (ten_bit, stop) in [(false, false), (true, false), (true, true)] {
        let path_a = dir.path().join("seek-a.y4m");
        let path_b = dir.path().join("seek-b.y4m");
        let bytes = c05_paired_clock_y4m(10, ten_bit);
        std::fs::write(&path_a, &bytes)?;
        std::fs::write(&path_b, &bytes)?;
        let clock = Clock::constant(ASSUMED_PLAYBACK_RATE);
        let request = ComparePlayRequest {
            generation: 10,
            a: c05_source_target(&path_a)?,
            b: c05_source_target(&path_b)?,
            mapping: align_by_offset(10, 10, 0),
            clock_a: clock.clone(),
            clock_b: clock,
            basis: AlignmentBasis::Timestamps,
            assumed_rate: ASSUMED_PLAYBACK_RATE,
            policy: PairPlaybackPolicy::for_content(PairContent::Sides),
            from: 5,
            grain: GrainPolicy::Apply,
            surface: PictureSurface::Rgb,
            content: PairContent::Sides,
            view: PictureView::Fit,
            size: PictureBox::clamped(64, 48),
        };
        let shared = Arc::new(Shared::default());
        if stop {
            let input = Arc::clone(&shared);
            compare::BEFORE_PLAY_SIDE.set(Some(Box::new(move |side, ordinal| {
                if side == Side::A && ordinal == 8 {
                    input.submit(12, Request::Stop);
                }
            })));
        }
        let context = Context {
            shared: &shared,
            serial: 0,
            request_id: 11,
            generation: 10,
            next_progress: Cell::default(),
        };
        Previews::default().serve(
            &context,
            Request::PairPlay {
                request: Box::new(request),
            },
        );
        compare::BEFORE_PLAY_SIDE.set(None);
        let mut state = shared.lock();
        if stop {
            assert!(state.first_pair.is_none() && state.pair.is_none());
            assert!(matches!(
                state.queue.pop_front(),
                Some(Item::Event(Envelope {
                    request_id: 11,
                    body: Event::ComparePlaybackEnded {
                        generation: 10,
                        row: None,
                        reason: PairPlaybackEndReason::Stopped,
                        displayed: 0,
                        ..
                    },
                    ..
                }))
            ));
            assert_eq!(state.queue.len(), 0);
            continue;
        }
        check_playback_flush(&mut state)?;
    }
    Ok(())
}

/// Queued `ComparePlay` replaced by `StopPlayback` or closed via side B's
/// document ID still emits `ComparePlaybackEnded { reason: Stopped }`.
#[test]
fn c05_queued_compare_play_replaced_by_stop_or_side_b_close_emits_ended() {
    use studio_domain::analysis::SourceDigest;
    use studio_domain::compare::{
        ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, PairPlaybackPolicy,
        align_by_offset,
    };
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::layers::LayerDecodeSelection;

    let doc = |id| PictureTarget::Document {
        document: id,
        path: WirePath::Utf8(format!("/tmp/doc-{id}.ivf")),
        fingerprint: SourceFingerprint {
            len: 16,
            modified: None,
        },
        digest: Box::new(SourceDigest {
            sha256: "0".repeat(64),
            bytes: 16,
        }),
        selection: LayerDecodeSelection::Default,
    };
    let make_play = |generation| Request::PairPlay {
        request: Box::new(ComparePlayRequest {
            generation,
            a: doc(1),
            b: doc(2),
            mapping: align_by_offset(4, 4, 0),
            clock_a: Clock::Absent,
            clock_b: Clock::Absent,
            basis: AlignmentBasis::AssumedOffset { offset: 0 },
            assumed_rate: ASSUMED_PLAYBACK_RATE,
            policy: PairPlaybackPolicy::for_content(PairContent::Sides),
            from: 0,
            grain: GrainPolicy::Apply,
            surface: PictureSurface::Rgb,
            content: PairContent::Sides,
            view: PictureView::Fit,
            size: PictureBox::clamped(16, 16),
        }),
    };

    let shared = Shared::default();
    shared.submit(11, make_play(11));
    shared.submit(12, Request::Stop);
    assert!(matches!(
        shared.lock().queue.pop_front(),
        Some(Item::Event(Envelope {
            request_id: 11,
            body: Event::ComparePlaybackEnded {
                generation: 11,
                row: None,
                reason: PairPlaybackEndReason::Stopped,
                displayed: 0,
                dropped: 0,
            },
            ..
        }))
    ));

    // Closing side B's document drops the queued ComparePlay and emits Stopped.
    shared.submit(13, make_play(13));
    shared.close_document(2);
    assert!(shared.lock().request.is_none());
    assert!(matches!(
        shared.lock().queue.pop_front(),
        Some(Item::Event(Envelope {
            request_id: 13,
            body: Event::ComparePlaybackEnded {
                generation: 13,
                row: None,
                reason: PairPlaybackEndReason::Stopped,
                displayed: 0,
                dropped: 0,
            },
            ..
        }))
    ));
}

/// When side A refuses during `Sides` paired playback, side B is still decoded
/// and emitted alongside side A's refusal before stopping with `SideRefused`.
#[test]
fn c05_side_a_refusal_keeps_side_b_picture_during_paired_playback()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::compare::{
        ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, PairPlaybackPolicy,
        SideRefusal, align_by_offset,
    };

    let dir = tempfile::tempdir()?;
    let path_a = dir.path().join("trunc-a.y4m");
    let path_b = dir.path().join("full-b.y4m");
    std::fs::write(&path_a, c05_paired_clock_y4m(8, false))?;
    std::fs::write(&path_b, c05_paired_clock_y4m(10, false))?;

    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 3,
        generation: 3,
        next_progress: Cell::default(),
    };
    let clock = Clock::constant(ASSUMED_PLAYBACK_RATE);
    let request = ComparePlayRequest {
        generation: 3,
        a: c05_source_target(&path_a)?,
        b: c05_source_target(&path_b)?,
        mapping: align_by_offset(10, 10, 0),
        clock_a: clock.clone(),
        clock_b: clock,
        basis: AlignmentBasis::Timestamps,
        assumed_rate: ASSUMED_PLAYBACK_RATE,
        policy: PairPlaybackPolicy::for_content(PairContent::Sides),
        from: 8,
        grain: GrainPolicy::Apply,
        surface: PictureSurface::Rgb,
        content: PairContent::Sides,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 48),
    };
    Previews::default().serve(
        &context,
        Request::PairPlay {
            request: Box::new(request),
        },
    );

    let mut state = shared.lock();
    let mut pairs = Vec::new();
    let mut ended = None;
    for item in state.queue.drain(..) {
        match item {
            Item::Pair(_, header, _) => pairs.push(header),
            Item::Event(Envelope {
                body:
                    Event::ComparePlaybackEnded {
                        generation: 3,
                        row,
                        reason,
                        ..
                    },
                ..
            }) => ended = Some((row, reason)),
            _ => {}
        }
    }
    let partial = pairs.last().ok_or("expected partial pair with side B")?;
    assert_eq!(partial.row, Some(8));
    assert!(partial.a.is_none());
    assert_eq!(partial.b.as_ref().map(|h| h.frame), Some(8));
    assert!(matches!(
        &partial.refused,
        [
            Some(SideRefusal {
                code: PictureFailure::OutOfRange,
                ..
            }),
            None
        ]
    ));
    assert_eq!(ended, Some((Some(8), PairPlaybackEndReason::SideRefused)));
    Ok(())
}

/// Runtime truncation on side B (mapping expects 10 outputs while B ends at 8)
/// never pairs A(8) with B(7): row 8 carries A(8) + SideRefusal(OutOfRange)
/// for B and ends with `SideRefused`.
#[test]
fn c05_paired_play_runtime_truncation_never_pairs_stale_b() -> Result<(), Box<dyn std::error::Error>>
{
    use studio_domain::compare::{
        ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, PairPlaybackPolicy,
        SideRefusal, align_by_offset,
    };

    let dir = tempfile::tempdir()?;
    let path_a = dir.path().join("full-a.y4m");
    let path_b = dir.path().join("trunc-b.y4m");
    std::fs::write(&path_a, c05_paired_clock_y4m(10, false))?;
    std::fs::write(&path_b, c05_paired_clock_y4m(8, false))?;

    let shared = Shared::default();
    let context = Context {
        shared: &shared,
        serial: 0,
        request_id: 2,
        generation: 2,
        next_progress: Cell::default(),
    };
    let clock = Clock::constant(ASSUMED_PLAYBACK_RATE);
    let request = ComparePlayRequest {
        generation: 2,
        a: c05_source_target(&path_a)?,
        b: c05_source_target(&path_b)?,
        // Mapping claims 10 matched rows, but B actually ends at 8.
        mapping: align_by_offset(10, 10, 0),
        clock_a: clock.clone(),
        clock_b: clock,
        basis: AlignmentBasis::Timestamps,
        assumed_rate: ASSUMED_PLAYBACK_RATE,
        policy: PairPlaybackPolicy::for_content(PairContent::Sides),
        from: 7,
        grain: GrainPolicy::Apply,
        surface: PictureSurface::Rgb,
        content: PairContent::Sides,
        view: PictureView::Fit,
        size: PictureBox::clamped(64, 48),
    };
    let mut previews = Previews::default();
    previews.serve(
        &context,
        Request::PairPlay {
            request: Box::new(request),
        },
    );

    let mut state = shared.lock();
    let mut pairs = Vec::new();
    let mut ended = None;
    for item in state.queue.drain(..) {
        match item {
            Item::Pair(_, header, _) => pairs.push(header),
            Item::Event(Envelope {
                body:
                    Event::ComparePlaybackEnded {
                        generation: 2,
                        row,
                        reason,
                        ..
                    },
                ..
            }) => ended = Some((row, reason)),
            _ => {}
        }
    }
    if let Some((_, header, _)) = state.pair.take() {
        pairs.push(header);
    }
    let last_pair = pairs.last().ok_or("expected partial pair at row 8")?;
    assert_eq!(last_pair.row, Some(8));
    assert_eq!(last_pair.a.as_ref().map(|h| h.frame), Some(8));
    assert!(last_pair.b.is_none(), "B(7) must never be paired with A(8)");
    assert!(matches!(
        &last_pair.refused,
        [
            None,
            Some(SideRefusal {
                code: PictureFailure::OutOfRange,
                ..
            })
        ]
    ));
    assert_eq!(ended, Some((Some(8), PairPlaybackEndReason::SideRefused)));
    Ok(())
}

/// A stop that races a file change during paired playback drops the refusal
/// and still emits `ComparePlaybackEnded { reason: Stopped }`.
#[test]
fn c05_paired_play_stop_racing_file_change_still_ends_playback()
-> Result<(), Box<dyn std::error::Error>> {
    use studio_domain::analysis::SourceDigest;
    use studio_domain::compare::{
        ASSUMED_PLAYBACK_RATE, AlignmentBasis, Clock, ComparePlayRequest, PairPlaybackPolicy,
        align_by_offset,
    };
    use studio_domain::job::{SourceFingerprint, WirePath};
    use studio_domain::layers::LayerDecodeSelection;

    let directory = tempfile::tempdir()?;
    let path = directory.path().join("stream.ivf");
    std::fs::write(&path, b"changed")?;
    let make_doc = |id| PictureTarget::Document {
        document: id,
        path: WirePath::from_path(&path),
        fingerprint: SourceFingerprint {
            len: 8,
            modified: None,
        },
        digest: Box::new(SourceDigest {
            sha256: "0".repeat(64),
            bytes: 8,
        }),
        selection: LayerDecodeSelection::Default,
    };
    let make_req = || Request::PairPlay {
        request: Box::new(ComparePlayRequest {
            generation: 9,
            a: make_doc(1),
            b: make_doc(2),
            mapping: align_by_offset(4, 4, 0),
            clock_a: Clock::Absent,
            clock_b: Clock::Absent,
            basis: AlignmentBasis::AssumedOffset { offset: 0 },
            assumed_rate: ASSUMED_PLAYBACK_RATE,
            policy: PairPlaybackPolicy::for_content(PairContent::Sides),
            from: 0,
            grain: GrainPolicy::Apply,
            surface: PictureSurface::Rgb,
            content: PairContent::Sides,
            view: PictureView::Fit,
            size: PictureBox::clamped(16, 16),
        }),
    };
    let serve = |superseded: bool| {
        let shared = Shared::default();
        let context = Context {
            shared: &shared,
            serial: 0,
            request_id: 9,
            generation: 9,
            next_progress: Cell::default(),
        };
        if superseded {
            shared.submit(10, Request::Stop);
        }
        Previews::default().serve(&context, make_req());
        let mut state = shared.lock();
        state
            .queue
            .drain(..)
            .filter_map(|item| match item {
                Item::Event(env) => Some(env.body),
                Item::Picture(..) | Item::Thumbnail(..) | Item::Pair(..) => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(matches!(
        serve(false).as_slice(),
        [Event::PictureUnavailable {
            generation: 9,
            code: PictureFailure::SourceChanged,
            ..
        }]
    ));
    assert_eq!(
        serve(true),
        [Event::ComparePlaybackEnded {
            generation: 9,
            row: None,
            reason: PairPlaybackEndReason::Stopped,
            displayed: 0,
            dropped: 0,
        }]
    );
    Ok(())
}
